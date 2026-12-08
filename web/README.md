# Deck Web

React 19 + Vite 7 + TypeScript (strict) + Tailwind CSS v4 frontend for
[Deck](../README.md).

## Run

```sh
npm ci
npm run dev      # dev server on :5173; API + WS proxied to 127.0.0.1:8080
npm run build    # tsc --noEmit && vite build -> dist/
npm test         # vitest (WS resume state machine)
```

The dev server expects a deck binary listening on `127.0.0.1:8080`
(start it per the repo README: `cargo run -p deck-server`). In
production, run `npm run build` once — the server detects `web/dist/` at
startup and serves the SPA itself (same origin; non-API GET routes fall
back to `index.html`).

## Structure

- `src/api.ts` — REST client. Access token lives in memory; the rotating
  refresh token lives in localStorage (see the trade-off comment there).
  Any 401 rotates once via `POST /auth/refresh` and retries the call.
- `src/auth.tsx` — session context. Boot restores the session
  (refresh → `GET /me`); logout is `POST /auth/logout`.
- `src/ws/machine.ts` — **pure** state machine for connect / resume /
  gap / reconnect (deterministic; covered by `machine.test.ts`).
- `src/ws/client.ts` — live WebSocket client around the machine:
  exponential backoff with jitter (1s → 30s cap), `resume` with last
  seen seq per channel on reconnect, 4401 → token-rotate → reconnect.
- `src/components/` — `Shell` (layout + socket lifecycle), `Sidebar`
  (channels), `TopBar` (name/topic + live indicator), `ChannelView`
  (Virtuoso message list, REST paging, WS merge, optimistic send,
  gap refetch), `Composer`, `LoginPage`.

## Deliberate deviation from the plan

PLAN §2 lists shadcn/ui; C3 uses hand-rolled design tokens
(`@theme` block in `src/index.css`) + Tailwind v4 instead. shadcn
components land in C4/C8 when component density demands it — this keeps
the chunk bounded and the bundle lean.

## C3 scope notes (seams for C4+)

- No threads UI / reactions / presence / unread badges yet. Seams are
  marked in `ChannelView.tsx` and `MessageRow.tsx` (`thread_root_id`
  already arrives in every message).
- A WS `gap` refetches at most one page (100) via `?since=last_seq`;
  after a very long disconnect, live frames continue over any remaining
  hole (bounded by the server's 1000-frame ring either way).
- Date dividers and grouping land with the C4 message-row density work.
