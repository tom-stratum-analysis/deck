//! Channel + message REST endpoints (members-only).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::sync::atomic::Ordering;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::bearer::Bearer;
use crate::files_api::{file_json, files_for, FileJson, MAX_FILES_PER_MESSAGE};
use crate::hub::Envelope;

/// Maximum message body length (chars).
pub const MAX_MESSAGE_LEN: usize = 40_000;
/// One reaction on a message. `user_ids` (not a per-user `me` flag) keeps
/// the shared REST/WS body neutral: the same broadcast envelope must serve
/// every channel member, and each client derives "I reacted" locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReactionJson {
    pub emoji: String,
    pub count: i64,
    pub user_ids: Vec<Uuid>,
}

/// The message JSON shape shared by REST responses and WS envelopes.
///
/// Thread shape (C4): a root message has `thread_root_id: null`; replies
/// point at their root. Main-channel lists never contain replies — a reply's
/// WS envelope DOES arrive (with its real channel seq) and carries
/// `thread_root_id` so clients route it into the open thread pane.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageJson {
    pub id: String,
    pub channel_id: Uuid,
    pub seq: i64,
    pub thread_root_id: Option<String>,
    /// Replies to this message so far (0 on a reply row; flat threads).
    pub thread_reply_count: i64,
    pub user_id: Uuid,
    pub body: String,
    /// C5: attachments in display order (empty for plain messages).
    pub files: Vec<FileJson>,
    pub reactions: Vec<ReactionJson>,
    pub created_at: DateTime<Utc>,
}

/// The bare message row shape shared by every list query in this module.
/// `pub(crate)` so the C8b export can fetch full history with the same row
/// shape instead of duplicating the column list.
pub(crate) type MessageRow = (
    String,
    Uuid,
    i64,
    Option<String>,
    Uuid,
    String,
    DateTime<Utc>,
);

/// A bare row; reactions/counts are attached in batched follow-up queries
/// (one per page, not one per row). `pub(crate)` for the C8b export.
pub(crate) fn row_to_json(row: MessageRow) -> MessageJson {
    MessageJson {
        id: row.0,
        channel_id: row.1,
        seq: row.2,
        thread_root_id: row.3,
        thread_reply_count: 0,
        user_id: row.4,
        body: row.5,
        files: Vec::new(),
        reactions: Vec::new(),
        created_at: row.6,
    }
}

/// Batch-load reactions for a page of message ids (one indexed query).
/// `pub(crate)` for the C8b export.
pub(crate) async fn reactions_for(
    pool: &PgPool,
    ids: &[String],
) -> Result<std::collections::HashMap<String, Vec<ReactionJson>>, ApiError> {
    let mut out = std::collections::HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows: Vec<(String, String, i32, String)> = sqlx::query_as(
        "SELECT message_id, emoji, count(*)::int, array_to_json(array_agg(user_id))::text
         FROM reactions
         WHERE message_id = ANY($1)
         GROUP BY message_id, emoji
         ORDER BY count(*) DESC, emoji",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    for (message_id, emoji, count, user_ids_json) in rows {
        let user_ids: Vec<Uuid> = serde_json::from_str(&user_ids_json).unwrap_or_default();
        out.entry(message_id).or_default().push(ReactionJson {
            emoji,
            count: count as i64,
            user_ids,
        });
    }
    Ok(out)
}

/// Reply counts for a page of root messages (one indexed query; a root with
/// zero replies is simply absent from the map). `pub(crate)` for the C8b
/// export.
pub(crate) async fn reply_counts_for(
    pool: &PgPool,
    channel_id: Uuid,
    root_ids: &[String],
) -> Result<std::collections::HashMap<String, i64>, ApiError> {
    let mut out = std::collections::HashMap::new();
    if root_ids.is_empty() {
        return Ok(out);
    }
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT thread_root_id, count(*)
         FROM messages
         WHERE channel_id = $1 AND thread_root_id = ANY($2)
         GROUP BY thread_root_id",
    )
    .bind(channel_id)
    .bind(root_ids)
    .fetch_all(pool)
    .await?;
    for (root_id, count) in rows {
        out.insert(root_id, count);
    }
    Ok(out)
}

/// Channel JSON for GET /channels — annotated with the requesting user's
/// unread state (C4):
/// - `last_message_seq`: newest seq in the channel (= channels_seq.next_seq - 1);
/// - `last_read_seq`: the user's read watermark (0 = never read);
/// - `unread_count`: messages with seq > watermark, capped at 100;
/// - `thread_reply_count`: thread replies among those, capped at 100.
///
/// This single query is the documented source for the sidebar unread badges
/// (badge = min(count, 99) + "+", kept live client-side via WS message
/// envelopes); a dedicated per-channel endpoint was deliberately NOT added.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelJson {
    pub id: Uuid,
    pub name: String,
    pub is_private: bool,
    pub topic: Option<String>,
    pub team_id: Option<Uuid>,
    pub last_message_seq: i64,
    pub last_read_seq: i64,
    pub unread_count: i64,
    pub thread_reply_count: i64,
}

type ChannelRow = (
    Uuid,
    String,
    bool,
    Option<String>,
    Option<Uuid>,
    i64,
    i64,
    i64,
    i64,
);

/// Resolve the Bearer token to a user id, or 401. `pub(crate)` so the C8b
/// export/pins handlers share the exact same 401 wording.
pub(crate) fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

/// Permission check (C2 level: channel membership; C6 reuses this for the
/// per-channel notification level). 404 if the channel does not exist,
/// 403 if the user is not a member.
pub async fn ensure_member(pool: &PgPool, channel_id: Uuid, user_id: Uuid) -> Result<(), ApiError> {
    let (exists, members): (bool, i64) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE id = $1),
                (SELECT count(*) FROM channel_members
                 WHERE channel_id = $1 AND user_id = $2)",
    )
    .bind(channel_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    if !exists {
        return Err(ApiError::not_found("channel not found"));
    }
    if members == 0 {
        return Err(ApiError::forbidden("you are not a member of this channel"));
    }
    Ok(())
}

/// C9: the send-path permission check with the bot carve-out. Same as
/// [`ensure_member`] EXCEPT that an `is_bot` sender (looked up once, in the
/// same query) may post into ANY channel: bots are company-wide internal
/// tools (CI, status, monitoring) that a bot-token holder points at a
/// channel by name — they are never "members" in the `channel_members`
/// sense.
///
/// Security posture: only a valid webhook token can act as a bot user
/// (token auth is a separate scheme from human sessions — see `bots`), and
/// a bot's password is an unguessable random hash, so a human can neither
/// log in as a bot nor obtain a bot session. Humans are checked exactly as
/// before.
pub async fn ensure_member_or_bot(
    pool: &PgPool,
    channel_id: Uuid,
    user_id: Uuid,
) -> Result<(), ApiError> {
    let (exists, members, is_bot): (bool, i64, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM channels WHERE id = $1),
                (SELECT count(*) FROM channel_members
                 WHERE channel_id = $1 AND user_id = $2),
                COALESCE((SELECT is_bot FROM users WHERE id = $2), false)",
    )
    .bind(channel_id)
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    if !exists {
        return Err(ApiError::not_found("channel not found"));
    }
    if members == 0 && !is_bot {
        return Err(ApiError::forbidden("you are not a member of this channel"));
    }
    Ok(())
}

/// C9: thread-root validation (C4 rules) shared by human posts and the bot
/// webhook: the root must exist in THIS channel (404) and threads are flat
/// — a reply cannot anchor a thread of its own (400). The FK check on
/// insert stays as a safety net.
pub(crate) async fn validate_thread_root(
    pool: &PgPool,
    channel_id: Uuid,
    root_id: &str,
) -> Result<(), ApiError> {
    let (root_count, root_is_reply): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE thread_root_id IS NOT NULL)
         FROM messages
         WHERE id = $1 AND channel_id = $2",
    )
    .bind(root_id)
    .bind(channel_id)
    .fetch_one(pool)
    .await?;
    if root_count == 0 {
        return Err(ApiError::not_found("thread root not found in this channel"));
    }
    if root_is_reply > 0 {
        return Err(ApiError::bad_request(
            "cannot reply inside a thread reply (threads are one level deep)",
        ));
    }
    Ok(())
}

/// C9: the shared `message` WS envelope for a freshly committed row, used
/// by post_message, the bot webhook, and the reminder sweep so the
/// broadcast shape lives in exactly one place (NO new WS kind — a bot or
/// reminder post is an ordinary channel message to the client).
pub fn message_envelope(
    channel_id: Uuid,
    seq: i64,
    created_at: DateTime<Utc>,
    message: &MessageJson,
) -> Result<Envelope, ApiError> {
    Ok(Envelope {
        r#type: "message".into(),
        channel_id,
        seq,
        ts_ms: created_at.timestamp_millis(),
        body: serde_json::to_value(message)
            .map_err(|_| ApiError::internal("cannot serialize message"))?,
    })
}

/// POST /channels/:id/messages — assign seq in a tx, commit, then broadcast.
pub async fn post_message(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Json(req): Json<PostMessageBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let body = req.body;
    let thread_root_id = req.thread_root_id;
    // C5: attachments — deduped (order kept), capped at
    // MAX_FILES_PER_MESSAGE (400). An empty body is allowed ONLY when files
    // are attached (a file-only message is a real product case).
    let mut file_ids: Vec<Uuid> = req.file_ids.unwrap_or_default();
    if file_ids.len() > MAX_FILES_PER_MESSAGE {
        return Err(ApiError::bad_request(format!(
            "a message can attach at most {MAX_FILES_PER_MESSAGE} files"
        )));
    }
    {
        let mut seen = std::collections::HashSet::new();
        file_ids.retain(|id| seen.insert(*id));
    }
    if body.trim().is_empty() && file_ids.is_empty() {
        return Err(ApiError::bad_request(
            "body must not be empty (or attach a file)",
        ));
    }
    if body.chars().count() > MAX_MESSAGE_LEN {
        return Err(ApiError::bad_request(format!(
            "body exceeds {MAX_MESSAGE_LEN} chars"
        )));
    }
    // C9: bots (is_bot senders, authenticated by webhook token in bots.rs)
    // bypass channel membership — company-wide internal tools; humans are
    // checked exactly as before.
    ensure_member_or_bot(&state.pool, channel_id, user_id).await?;

    // Thread-root validation (C4): the root must exist in THIS channel
    // (404), and threads are flat — a reply cannot anchor a thread of its
    // own (400). The FK check below stays as a safety net.
    if let Some(root_id) = &thread_root_id {
        validate_thread_root(&state.pool, channel_id, root_id).await?;
    }

    // INSERT-then-broadcast: seq comes from next_channel_seq() (per-channel
    // row lock), the commit precedes the hub publish, so every envelope's
    // seq is durable before any client sees it.
    let mut tx = state.pool.begin().await?;
    let seq: i64 = sqlx::query_scalar("SELECT next_channel_seq($1)")
        .bind(channel_id)
        .fetch_one(&mut *tx)
        .await?;
    let id = ulid::Ulid::new().to_string();

    // C5: every attached file must exist — checked in the SAME transaction
    // as the message insert, so a missing id never leaves a half-attached
    // message behind. 404: the id references a resource that is missing.
    let file_rows: Vec<(Uuid, String, i64, String)> = if file_ids.is_empty() {
        Vec::new()
    } else {
        let rows: Vec<(Uuid, String, i64, String)> =
            sqlx::query_as("SELECT id, name, size, content_type FROM files WHERE id = ANY($1)")
                .bind(&file_ids)
                .fetch_all(&mut *tx)
                .await?;
        if rows.len() != file_ids.len() {
            let _ = tx.rollback().await;
            return Err(ApiError::not_found(
                "one or more file_ids do not reference an uploaded file",
            ));
        }
        rows
    };
    let files_by_id: std::collections::HashMap<Uuid, FileJson> = file_rows
        .iter()
        .map(|(fid, name, size, ct)| (*fid, file_json(*fid, name, *size, ct)))
        .collect();

    let insert = sqlx::query(
        "INSERT INTO messages (id, channel_id, seq, thread_root_id, user_id, body)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&id)
    .bind(channel_id)
    .bind(seq)
    .bind(&thread_root_id)
    .bind(user_id)
    .bind(&body)
    .execute(&mut *tx);
    match insert.await {
        Ok(_) => {}
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_foreign_key_violation()) => {
            let _ = tx.rollback().await;
            return Err(ApiError::bad_request(
                "thread_root_id does not reference a message in this channel",
            ));
        }
        Err(e) => return Err(e.into()),
    }
    // C5: attachment links in client-supplied order (positions 0..n).
    for (pos, file_id) in file_ids.iter().enumerate() {
        sqlx::query(
            "INSERT INTO message_files (message_id, file_id, position)
             VALUES ($1, $2, $3)",
        )
        .bind(&id)
        .bind(file_id)
        .bind(pos as i16)
        .execute(&mut *tx)
        .await?;
    }
    // C6: mention routing in the SAME transaction — notification rows
    // reference the message, so they roll back with it (per-channel levels
    // and DND are applied inside; see notifications).
    let notified =
        crate::notifications::route_message_notifications(&mut tx, channel_id, user_id, &id, &body)
            .await?;
    tx.commit().await?;

    let created_at = Utc::now();
    // Rebuild the attachment list in the request's order from the verified
    // rows (file_ids is deduped, so every id resolves exactly once).
    let files: Vec<FileJson> = file_ids
        .iter()
        .filter_map(|fid| files_by_id.get(fid).cloned())
        .collect();
    let message = MessageJson {
        id: id.clone(),
        channel_id,
        seq,
        thread_root_id: thread_root_id.clone(),
        // Fresh: zero replies, zero reactions (nobody can have reacted yet).
        thread_reply_count: 0,
        user_id,
        body: body.clone(),
        files,
        reactions: Vec::new(),
        created_at,
    };
    state
        .metrics
        .messages_published_total
        .fetch_add(1, Ordering::SeqCst);
    state.hub.publish(
        channel_id,
        message_envelope(channel_id, seq, created_at, &message)?,
    );
    // C6: user-scoped notification events on the USER lane (seq 0, never
    // touches the channel ring). Published only after the commit, so no
    // user is ever notified about a message that rolled back.
    if !notified.is_empty() {
        let sender_name: String =
            sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_one(&state.pool)
                .await?;
        for n in &notified {
            state.hub.publish_user(
                n.user_id,
                Envelope {
                    r#type: "notification".into(),
                    channel_id,
                    seq: 0, // user-lane ephemeral
                    ts_ms: created_at.timestamp_millis(),
                    body: serde_json::json!({
                        "notification_id": n.notification_id,
                        "kind": n.kind.as_str(),
                        "message_id": id,
                        "channel_id": channel_id,
                        "preview": crate::notifications::truncate_preview(
                            &body,
                            crate::notifications::PREVIEW_CHARS,
                        ),
                        "sender_display_name": sender_name,
                    }),
                },
            );
            // C10a: Web Push fan-out — the OUT-OF-BAND twin of the user-lane
            // publish above (machine.ts/client.ts are deliberately
            // unchanged: push is the off-device channel, the WS envelope
            // stays the in-app truth). Spawned after the commit, same
            // guard: a rolled-back message never pushed. Best effort —
            // see push.rs for the unbounded-spawn + no-retry rationale.
            crate::push::spawn_push(
                state.pool.clone(),
                state.push.clone(),
                crate::push::PushEvent {
                    user_id: n.user_id,
                    notification_id: n.notification_id,
                    channel_id,
                    seq,
                    request_id: None,
                    title: sender_name.clone(),
                    body: crate::notifications::truncate_preview(
                        &body,
                        crate::notifications::PREVIEW_CHARS,
                    ),
                },
            );
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "message": message })),
    ))
}

#[derive(Deserialize)]
pub struct PostMessageBody {
    body: String,
    #[serde(default)]
    thread_root_id: Option<String>,
    /// C5: uploaded file ids to attach (order = display order, max 10).
    #[serde(default)]
    file_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize)]
pub struct ListParams {
    /// Resume cursor: return messages with seq > since (default 0).
    #[serde(default)]
    since: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    /// Latest-page cursor (C3 UI): when set, return the newest `limit`
    /// messages with seq < before — used for the initial load and for
    /// "load older" (before = the page's oldest seq). The page is still
    /// returned oldest-first (the query selects DESC, then reverses).
    #[serde(default)]
    before: Option<i64>,
}

/// GET /channels/:id/messages — two cursor modes:
/// - resume mode (default): `?since=seq` returns seq > since, oldest-first
///   (ascending) — used by WS gap recovery and catch-up.
/// - latest-page mode: `?before=seq` returns the newest up-to-`limit`
///   messages with seq < before, still oldest-first — used for the initial
///   UI load and "load older" (before = current oldest seq).
///
/// C4: the main list EXCLUDES thread replies (`thread_root_id IS NULL`) —
/// replies live in the thread pane (GET .../{thread_id}/replies). Each
/// message carries its `reactions` and, for roots, `thread_reply_count`.
///
/// `next_before` = the continuation cursor when the page is full: in
/// resume mode the page's max seq (continue with since=next_before), in
/// latest-page mode the page's min seq (continue with before=next_before).
pub async fn get_messages(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Query(params): Query<ListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    ensure_member(&state.pool, channel_id, user_id).await?;
    let since = params.since.unwrap_or(0).max(0);
    let limit = params.limit.unwrap_or(100).clamp(1, 100);
    let before = params.before.filter(|b| *b > 0);

    let rows: Vec<MessageRow> = match before {
        Some(before) => {
            sqlx::query_as(
                "SELECT id, channel_id, seq, thread_root_id, user_id, body, created_at
             FROM messages
             WHERE channel_id = $1 AND seq > $2 AND seq < $3
               AND thread_root_id IS NULL
             ORDER BY seq DESC
             LIMIT $4",
            )
            .bind(channel_id)
            .bind(since)
            .bind(before)
            .bind(limit)
            .fetch_all(&state.pool)
            .await?
        }
        None => {
            sqlx::query_as(
                "SELECT id, channel_id, seq, thread_root_id, user_id, body, created_at
             FROM messages
             WHERE channel_id = $1 AND seq > $2
               AND thread_root_id IS NULL
             ORDER BY seq ASC
             LIMIT $3",
            )
            .bind(channel_id)
            .bind(since)
            .bind(limit)
            .fetch_all(&state.pool)
            .await?
        }
    };
    let mut messages: Vec<MessageJson> = rows.into_iter().map(row_to_json).collect();
    // Latest-page mode selects DESC (to get the newest matches); hand the
    // client the same oldest-first shape as resume mode.
    if before.is_some() {
        messages.reverse();
    }
    // Batched attachments (two indexed queries per page, never per row).
    let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
    let mut reactions = reactions_for(&state.pool, &ids).await?;
    let root_ids: Vec<String> = messages
        .iter()
        .filter(|m| m.thread_root_id.is_none())
        .map(|m| m.id.clone())
        .collect();
    let reply_counts = reply_counts_for(&state.pool, channel_id, &root_ids).await?;
    // C5: attachments (third batched query per page, same pattern).
    let mut files = files_for(&state.pool, &ids).await?;
    for m in &mut messages {
        m.reactions = reactions.remove(&m.id).unwrap_or_default();
        m.thread_reply_count = reply_counts.get(&m.id).copied().unwrap_or(0);
        m.files = files.remove(&m.id).unwrap_or_default();
    }
    let next_before = if messages.len() as i64 == limit {
        match before {
            Some(_) => messages.first().map(|m| m.seq),
            None => messages.last().map(|m| m.seq),
        }
    } else {
        None
    };
    Ok(Json(
        serde_json::json!({ "messages": messages, "next_before": next_before }),
    ))
}

/// GET /channels/:id/messages/{thread_id}/replies — one thread's replies,
/// oldest-first, forward-paged with `since` (exclusive): returns replies
/// with seq > since, up to `limit` (default 100, max 100).
///
/// The ROOT message itself is NOT included — the main list owns it and the
/// client already has it from the clicked row. `next_since` = the page's max
/// seq when the page is full (continue with since=next_since), else null.
/// Member check on the channel; a thread id that does not exist in THIS
/// channel is 404.
pub async fn get_thread_replies(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path((channel_id, thread_id)): Path<(Uuid, String)>,
    Query(params): Query<ListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    ensure_member(&state.pool, channel_id, user_id).await?;
    // The thread id must be a ROOT message: threads are flat (replies
    // cannot be threaded — the write path 400s on `validate_thread_root`),
    // so a reply id is not a thread here and 404s like any unknown id.
    let root_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages
         WHERE id = $1 AND channel_id = $2 AND thread_root_id IS NULL",
    )
    .bind(&thread_id)
    .bind(channel_id)
    .fetch_one(&state.pool)
    .await?;
    if root_count == 0 {
        return Err(ApiError::not_found("thread not found in this channel"));
    }
    let since = params.since.unwrap_or(0).max(0);
    let limit = params.limit.unwrap_or(100).clamp(1, 100);

    let rows: Vec<MessageRow> = sqlx::query_as(
        "SELECT id, channel_id, seq, thread_root_id, user_id, body, created_at
         FROM messages
         WHERE channel_id = $1 AND thread_root_id = $2 AND seq > $3
         ORDER BY seq ASC
         LIMIT $4",
    )
    .bind(channel_id)
    .bind(&thread_id)
    .bind(since)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    let mut messages: Vec<MessageJson> = rows.into_iter().map(row_to_json).collect();
    let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
    let mut reactions = reactions_for(&state.pool, &ids).await?;
    // C5: thread replies carry attachments too (same batched pattern).
    let mut files = files_for(&state.pool, &ids).await?;
    for m in &mut messages {
        m.reactions = reactions.remove(&m.id).unwrap_or_default();
        m.files = files.remove(&m.id).unwrap_or_default();
        // thread_reply_count stays 0: threads are flat, replies don't thread.
    }
    let next_since = if messages.len() as i64 == limit {
        messages.last().map(|m| m.seq)
    } else {
        None
    };
    Ok(Json(
        serde_json::json!({ "messages": messages, "next_since": next_since }),
    ))
}

/// GET /channels — channels the user is a member of (company-wide first),
/// each annotated with the requesting user's unread state. One query; the
/// unread/thread counts are capped sub-queries (bounded index probes per
/// channel) so the list stays O(channels), never O(history).
pub async fn list_channels(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let rows: Vec<ChannelRow> = sqlx::query_as(
        "SELECT c.id, c.name, c.is_private, c.topic, c.team_id,
                COALESCE(cs.next_seq, 1) - 1,
                COALESCE(lr.last_read_seq, 0),
                (SELECT count(*) FROM (
                     SELECT 1 FROM messages mm
                     WHERE mm.channel_id = c.id
                       AND mm.seq > COALESCE(lr.last_read_seq, 0)
                     LIMIT 101
                 ) capped),
                (SELECT count(*) FROM (
                     SELECT 1 FROM messages mm
                     WHERE mm.channel_id = c.id
                       AND mm.seq > COALESCE(lr.last_read_seq, 0)
                       AND mm.thread_root_id IS NOT NULL
                     LIMIT 101
                 ) capped)
         FROM channels c
         JOIN channel_members m ON m.channel_id = c.id
         LEFT JOIN channels_seq cs ON cs.channel_id = c.id
         LEFT JOIN last_read lr ON lr.channel_id = c.id AND lr.user_id = $1
         WHERE m.user_id = $1
         ORDER BY (c.team_id IS NULL) DESC, c.name",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await?;
    let channels: Vec<ChannelJson> = rows
        .into_iter()
        .map(
            |(
                id,
                name,
                is_private,
                topic,
                team_id,
                last_message_seq,
                last_read_seq,
                unread_count,
                thread_reply_count,
            )| ChannelJson {
                id,
                name,
                is_private,
                topic,
                team_id,
                last_message_seq,
                last_read_seq,
                unread_count,
                thread_reply_count,
            },
        )
        .collect();
    Ok(Json(serde_json::json!({ "channels": channels })))
}

#[derive(Deserialize)]
pub struct CreateChannelBody {
    name: String,
    #[serde(default)]
    is_private: bool,
    team_id: Option<Uuid>,
    topic: Option<String>,
}

/// POST /channels — create a channel and auto-join the creator (same tx).
pub async fn create_channel(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<CreateChannelBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request("name must be 1..=100 chars"));
    }

    let mut tx = state.pool.begin().await?;
    let insert = sqlx::query_scalar(
        "INSERT INTO channels (name, is_private, team_id, topic)
         VALUES ($1, $2, $3, $4)
         RETURNING id",
    )
    .bind(&name)
    .bind(body.is_private)
    .bind(body.team_id)
    .bind(&body.topic)
    .fetch_one(&mut *tx);
    let channel_id: Uuid = match insert.await {
        Ok(id) => id,
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            let _ = tx.rollback().await;
            return Err(ApiError::conflict(
                "a channel with this name already exists in this team",
            ));
        }
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_foreign_key_violation()) => {
            let _ = tx.rollback().await;
            return Err(ApiError::bad_request(
                "team_id does not reference an existing team",
            ));
        }
        Err(e) => return Err(e.into()),
    };
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(channel_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let channel = ChannelJson {
        id: channel_id,
        name,
        is_private: body.is_private,
        topic: body.topic,
        team_id: body.team_id,
        // Fresh channel: no history, no reads.
        last_message_seq: 0,
        last_read_seq: 0,
        unread_count: 0,
        thread_reply_count: 0,
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "channel": channel })),
    ))
}

/// POST /channels/{id}/join — add the caller to the channel (204).
///
/// C6: channels are joinable, not auto-joined (Slack-style); every logged-in
/// user is a company member, so membership is the only check.
pub async fn join_channel(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE id = $1)")
        .bind(channel_id)
        .fetch_one(&state.pool)
        .await?;
    if !exists {
        return Err(ApiError::not_found("channel not found"));
    }
    sqlx::query(
        "INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)
         ON CONFLICT (channel_id, user_id) DO NOTHING",
    )
    .bind(channel_id)
    .bind(user_id)
    .execute(&state.pool)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /channels/{id}/leave — remove the caller from the channel (204).
///
/// Company-wide channels (team_id IS NULL — the seeded 'general' and any
/// admin-created company channel) cannot be left: 409. Team channels can
/// always be left, including by the last member (the channel stays; members
/// can rejoin).
pub async fn leave_channel(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let team_id: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT team_id FROM channels WHERE id = $1")
            .bind(channel_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some(team_id) = team_id else {
        return Err(ApiError::not_found("channel not found"));
    };
    if team_id.is_none() {
        return Err(ApiError::conflict("company-wide channels cannot be left"));
    }
    sqlx::query("DELETE FROM channel_members WHERE channel_id = $1 AND user_id = $2")
        .bind(channel_id)
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /channels/:id/read — advance the user's read watermark for the
/// channel (monotonic: `GREATEST` upsert, so a lower/equal seq is accepted
/// but never moves the watermark backwards). Members only. Web clients call
/// this when a channel is opened and on every message that arrives while it
/// is open; the sidebar badge is last_message_seq - last_read_seq.
#[derive(Deserialize)]
pub struct ReadBody {
    pub last_read_seq: i64,
}

pub async fn post_read(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<ReadBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    if body.last_read_seq < 0 {
        return Err(ApiError::bad_request("last_read_seq must be >= 0"));
    }
    ensure_member(&state.pool, channel_id, user_id).await?;
    let current: i64 = sqlx::query_scalar(
        "INSERT INTO last_read (channel_id, user_id, last_read_seq)
         VALUES ($1, $2, $3)
         ON CONFLICT (channel_id, user_id)
         DO UPDATE SET last_read_seq = GREATEST(last_read.last_read_seq, EXCLUDED.last_read_seq)
         RETURNING last_read_seq",
    )
    .bind(channel_id)
    .bind(user_id)
    .bind(body.last_read_seq)
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(serde_json::json!({ "last_read_seq": current })))
}

/// Reaction endpoints (C4). POST toggles (existing row -> DELETE semantics),
/// DELETE removes explicitly. Both answer `{changed, count}` — count = users
/// holding this emoji on the message AFTER the change — and both broadcast
/// an EPHEMERAL `reaction` event (seq = 0, never persisted, never replayed)
/// to channel members so pills reconcile live.
const MAX_EMOJI_CHARS: usize = 64;
const MAX_DISTINCT_REACTIONS: i64 = 50;

#[derive(Deserialize)]
pub struct ReactionBody {
    pub emoji: String,
}

fn validate_emoji(emoji: &str) -> Result<(), ApiError> {
    let n = emoji.chars().count();
    if n == 0 || n > MAX_EMOJI_CHARS {
        return Err(ApiError::bad_request(format!(
            "emoji must be 1..={MAX_EMOJI_CHARS} chars"
        )));
    }
    Ok(())
}

async fn apply_reaction(
    state: &AppState,
    user_id: Uuid,
    message_id: &str,
    emoji: &str,
    remove: bool,
) -> Result<(bool, i64), ApiError> {
    validate_emoji(emoji)?;
    let channel_id: Uuid = sqlx::query_scalar("SELECT channel_id FROM messages WHERE id = $1")
        .bind(message_id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError::not_found("message not found"))?;
    ensure_member(&state.pool, channel_id, user_id).await?;

    let mut tx = state.pool.begin().await?;
    let changed = if remove {
        let res = sqlx::query(
            "DELETE FROM reactions WHERE message_id = $1 AND emoji = $2 AND user_id = $3",
        )
        .bind(message_id)
        .bind(emoji)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        res.rows_affected() > 0
    } else {
        // POST semantics: TOGGLE. Already reacted -> delete the row.
        let has: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM reactions
             WHERE message_id = $1 AND emoji = $2 AND user_id = $3",
        )
        .bind(message_id)
        .bind(emoji)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        if has > 0 {
            sqlx::query(
                "DELETE FROM reactions WHERE message_id = $1 AND emoji = $2 AND user_id = $3",
            )
            .bind(message_id)
            .bind(emoji)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
            true
        } else {
            // New distinct emoji on the message: enforce the cap (409).
            let distinct: i64 = sqlx::query_scalar(
                "SELECT count(DISTINCT emoji) FROM reactions WHERE message_id = $1",
            )
            .bind(message_id)
            .fetch_one(&mut *tx)
            .await?;
            if distinct >= MAX_DISTINCT_REACTIONS {
                let _ = tx.rollback().await;
                return Err(ApiError::conflict(format!(
                    "message already has {MAX_DISTINCT_REACTIONS} distinct reactions"
                )));
            }
            sqlx::query("INSERT INTO reactions (message_id, emoji, user_id) VALUES ($1, $2, $3)")
                .bind(message_id)
                .bind(emoji)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
            true
        }
    };
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM reactions WHERE message_id = $1 AND emoji = $2")
            .bind(message_id)
            .bind(emoji)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;

    // Ephemeral broadcast (no seq): live channel members reconcile their
    // pills from the event body; resume replay never re-delivers it.
    state.hub.publish_ephemeral(
        channel_id,
        Envelope {
            r#type: "reaction".into(),
            channel_id,
            seq: 0, // ephemeral: no seq
            ts_ms: Utc::now().timestamp_millis(),
            body: serde_json::json!({
                "message_id": message_id,
                "emoji": emoji,
                "user_id": user_id,
                "changed": changed,
                "count": count,
            }),
        },
    );
    Ok((changed, count))
}

/// POST /messages/:id/reactions {emoji} — toggle.
pub async fn toggle_reaction(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(message_id): Path<String>,
    Json(body): Json<ReactionBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let (changed, count) = apply_reaction(&state, user_id, &message_id, &body.emoji, false).await?;
    Ok(Json(
        serde_json::json!({ "changed": changed, "count": count }),
    ))
}

/// DELETE /messages/:id/reactions {emoji} — explicit removal (no-op
/// `changed:false` when the user had not reacted).
pub async fn remove_reaction(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(message_id): Path<String>,
    Json(body): Json<ReactionBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let (changed, count) = apply_reaction(&state, user_id, &message_id, &body.emoji, true).await?;
    Ok(Json(
        serde_json::json!({ "changed": changed, "count": count }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_json_roundtrips() {
        let m = MessageJson {
            id: "01DECKTESTMSG0000000000".into(),
            channel_id: Uuid::new_v4(),
            seq: 1,
            thread_root_id: None,
            thread_reply_count: 2,
            user_id: Uuid::new_v4(),
            body: "hi".into(),
            files: vec![crate::files_api::file_json(
                Uuid::new_v4(),
                "photo.png",
                1234,
                "image/png",
            )],
            reactions: vec![ReactionJson {
                emoji: "thumbsup".into(),
                count: 2,
                user_ids: vec![Uuid::new_v4(), Uuid::new_v4()],
            }],
            created_at: Utc::now(),
        };
        let v = serde_json::to_value(&m).expect("serialize");
        assert_eq!(v["seq"], 1);
        assert_eq!(v["body"], "hi");
        assert_eq!(v["thread_reply_count"], 2);
        // C5: attachments round-trip with their download url.
        assert_eq!(v["files"][0]["name"], "photo.png");
        assert_eq!(v["files"][0]["url"], format!("/files/{}", m.files[0].id));
        assert_eq!(v["reactions"][0]["emoji"], "thumbsup");
        assert_eq!(v["reactions"][0]["count"], 2);
        let back: MessageJson = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back.id, m.id);
        assert_eq!(back.thread_root_id, None);
        assert_eq!(back.thread_reply_count, 2);
        assert_eq!(back.files.len(), 1);
        assert_eq!(back.files[0].id, m.files[0].id);
        assert_eq!(back.reactions.len(), 1);
        assert_eq!(back.reactions[0].user_ids.len(), 2);
    }
}
