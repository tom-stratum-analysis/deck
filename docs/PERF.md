# Deck — performance audit (C12b)

Scope: what the bundle ships, which index serves each hot query, the one
micro-fix applied (migration 0015), and what is deliberately out of scope.
Every claim below is anchored to a migration or source file, so it can be
checked without a database.

## Honesty line — read first

This audit was produced in a development environment with **no local
Postgres**. It is therefore **schema-level, not plan-level**: no `EXPLAIN`
output, no latency numbers, no byte sizes measured on a running server.
Query shapes and index choices were audited by reading the migrations and
the SQL in `crates/deck-server/src/`. The database-backed behavior (the
analytics queries in particular) is exercised by the CI Postgres service
(`postgres:16-alpine` in `.github/workflows/ci.yml`); locally it is
verifiable only where a database is available.

## Web bundle

Fresh `npm run build` (web/, Vite 7, production):

| Chunk | Minified | Gzip | Loading |
| --- | --- | --- | --- |
| `dist/index.html` | 1.08 kB | 0.56 kB | entry HTML |
| `dist/assets/index-*.css` | 41.85 kB | 7.78 kB | eager (linked) |
| `dist/assets/index-*.js` (main) | 434.95 kB | 129.87 kB | eager |
| `dist/assets/event-*.js` | 1.49 kB | 0.68 kB | dynamic |
| `dist/assets/livekit-*.js` | 645.54 kB | 171.09 kB | dynamic |

Eager vs dynamic:

- **Main JS (434.95 kB, gzip 129.87 kB)** is the only sizeable eager chunk:
  React, the whole app shell, and every screen — including the admin
  console and its new Analytics tab — is statically imported.
- **`event-*.js` (1.49 kB)** is split off by the `await
  import("@tauri-apps/api/event")` in `web/src/desktop-bridge.ts`; it
  never loads in a plain browser tab.
- **`livekit-*.js` (645.54 kB)** is split off by the `await
  import("livekit-client")` in `web/src/components/HuddleModal.tsx`; it
  loads only when a huddle opens. This is the sole chunk above Vite's
  500 kB warning threshold, and it is already off the critical path, so
  no change is warranted.

Observations (report, not refactor):

1. The main chunk is the right size for now and grew only modestly with
   the Analytics tab. If it keeps growing, the natural next split is the
   admin console (admin-only screens behind a dynamic import) — an
   ordinary user never pays for it.
2. The daily-activity chart in the Analytics tab is pure CSS (div
   heights as a percentage of the window max), deliberately: a chart
   library would add tens of kB to the eager main chunk to draw 30
   bars. The comment lives at `web/src/components/AdminConsole.tsx`.
3. CSS (41.85 kB) is a single eager file; no icon fonts or images are
   shipped. No action.

## Server hot paths — query shape vs serving index

All SQL in `deck-server` is a static literal (the established sqlx 0.9
convention); the parameterized shapes below are copied from the source.

| Hot path | Query shape | Served by |
| --- | --- | --- |
| Message list / pagination (the heavy one) | `WHERE channel_id=$1 AND seq>$2 [AND seq<$3] [AND thread_root_id IS NULL] ORDER BY seq ASC/DESC LIMIT n` | `messages_channel_seq_idx (channel_id, seq DESC)` (0004). Btree range scan; `LIMIT` stops it. The thread filter is applied after the index — a top-level listing keeps scanning only its channel's rows. |
| Thread reply listing | `WHERE channel_id=$1 AND thread_root_id=$2 AND seq>$3 ORDER BY seq ASC LIMIT n` | `messages_thread_root_idx (thread_root_id) WHERE thread_root_id IS NOT NULL` (0004) — partial btree over replies only. |
| Batched reply counts (per page) | `SELECT thread_root_id, count(*) FROM messages WHERE thread_root_id = ANY($1) GROUP BY 1` | same `messages_thread_root_idx` (0004), bitmap probe over the id list. |
| `/channels` unread + thread annotations | per-channel capped probe: `SELECT count(*) FROM (SELECT 1 FROM messages WHERE channel_id=c.id AND seq > watermark LIMIT 101) capped` | `messages_channel_seq_idx` (0004). The `LIMIT 101` cap (0004-era design in `messages.rs::list_channels`) makes the list O(channels) bounded index probes, never O(history) — a channel with a million messages costs one 101-row index scan. |
| Reactions per page | `SELECT message_id, emoji, count(*), array_agg(user_id) FROM reactions WHERE message_id = ANY($1) GROUP BY 1,2` | `reactions` PK `(message_id, emoji, user_id)` (0004). |
| Digest build | per user: `notifications n JOIN messages m ON m.id=n.message_id JOIN channels c ON c.id=n.channel_id WHERE n.user_id = ...` | `notifications_created_idx (user_id, created_at DESC)` (0008, prefix on `user_id`) for the notification side; `messages`/`channels` joins are primary-key lookups. |
| Retention sweep (daily) | `SELECT id FROM messages WHERE created_at < $1 LIMIT batch FOR UPDATE SKIP LOCKED` then delete by id | **`idx_messages_created_at (created_at)` (0015, applied in this chunk)**. Before 0015 this was a seq scan; now it is a btree range scan that locks only the one batch it deletes. |
| Analytics overview (C12b) | one statement: `count(*) FILTER (WHERE created_at >= …)` ×3 + `count(DISTINCT user_id) FILTER (…) ×2 FROM messages`; plus small-table counts | **`idx_messages_created_at` (0015)** for the range scan (the `FILTER` clauses are evaluated over the scanned rows — one scan, five windows, same snapshot). |
| Analytics daily activity (C12b) | `SELECT (created_at AT TIME ZONE 'UTC')::date, count(*), count(DISTINCT user_id) FROM messages WHERE created_at >= $1 GROUP BY 1` (14/30/90-day window) | **`idx_messages_created_at` (0015)**; zero-fill happens Rust-side (comment in `analytics.rs::zero_fill_series`). |
| Analytics top channels (C12b) | `SELECT channel_id, count(*) FROM messages WHERE created_at >= $1 GROUP BY channel_id ORDER BY count DESC, channel_id LIMIT 10` | `idx_messages_created_at` (0015) supplies the window rows; grouping is a hash aggregate over at most a 30-day window. No `(channel_id, created_at)` composite — see below. |

Every hot path above has a suitable index. Nothing on the list is served
by a bare seq scan after migration 0015.

## Applied micro-fixes

1. **Migration 0015 — `idx_messages_created_at` on `messages(created_at)`
   (`btree`, `CREATE INDEX IF NOT EXISTS`).** Justification: three real
   read sites need a `created_at` range scan — the analytics window
   counts (overview + activity), the top-channels window, and the
   retention sweep's cutoff — and 0004 created no index usable for
   them: `messages_channel_seq_idx` leads with `channel_id`, so a
   `created_at`-only predicate cannot use it. It is the single-column
   btree, not a `(channel_id, created_at)` composite, on purpose:
   (a) the retention and analytics predicates carry no channel
   restriction, so a composite would not serve them; (b) the
   top-channels query is the only one a composite could shorten, and it
   aggregates a bounded 30-day window on a single-node deployment —
   trading every-message-insert write cost on the hottest table in the
   system to save a hash aggregate over tens of thousands of rows is a
   bad trade. If top-channels ever shows up in a profile, the composite
   is the documented next step, not the starting point.
2. **No query rewrites.** The `/channels` annotation cap (`LIMIT 101`,
   0004-era design) and the batched per-page enrichment queries
   (reactions, reply counts, files — all `= ANY(…)` over the page's ids,
   never per-row) were audited and left as is: both patterns already
   bound their work.

## Non-goals (deliberate)

- **Single-node in-memory hub.** Fan-out (typing, presence, reactions,
  notifications, `request_update`) is an in-process broadcast map in
  `hub.rs`. Multi-node would mean a stateless WS endpoint + Postgres
  `LISTEN/NOTIFY` or an external pub/sub (e.g. Redis) + sticky sessions.
  Not built; the plan (section 3) is a single home-server node.
- **No TURN for huddles.** Deck does no WebRTC (`huddle.rs`): audio flows
  browser ↔ the self-hosted LiveKit container (its own signal + media
  path); Deck only mints the room-bound JWT. TURN allocation is LiveKit's
  concern (`compose.yaml`), not this server's.
- **No message-text search.** The schema already carries the payload —
  `body_ts TSVECTOR` maintained on insert/update plus
  `messages_body_ts_idx USING GIN` (0004) — but there is no search API,
  and none is in scope for the plan. What would be needed: a
  `GET /search` endpoint running `plainto_tsquery` against `body_ts`
  with the existing GIN index (the read path it exists for), per-user
  visibility filtering (channel membership), rank ordering, and
  keyset-style pagination with a hard result cap. The write cost of
  maintaining `body_ts` is already paid on every message insert.
- **No caching of analytics.** Both endpoints re-query on every load.
  At single-company scale the index-backed aggregations over 14–90-day
  windows are cheap; the first optimization if they ever get heavy is a
  materialized view refreshed on a schedule, not per-request caching.
