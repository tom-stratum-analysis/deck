//! C8b: channel pins (admin-managed, channel-level) + per-user bookmarks /
//! saved items.
//!
//! ACCESS:
//!  - PIN WRITE (POST/DELETE) — company ADMIN only, and the admin must be a
//!    member of the channel (pins are a channel feature: `admin_user` for
//!    the role gate, `ensure_member` for the channel gate). Audit rows
//!    `message.pinned` / `message.unpinned` record who did it.
//!  - PIN READ (GET) — any channel member. The list intentionally carries
//!    NO message bodies (id + pin metadata only): the UI already has the
//!    messages in its window, and a pin of an old message is resolved by
//!    the focus-jump, not by a second body fetch.
//!  - BOOKMARKS — the calling user themselves. Per-user and private:
//!    deliberately NOT audited (a saved list is personal, like a bookmark
//!    bar; auditing it would write a row per save and bloat the trail
//!    without any compliance value).
//!
//! NO WS EVENTS (deliberate, v1): pins and bookmarks are low-frequency,
//! local+API state — the acting client updates optimistically and the
//! strip/list refetch on action. Other clients see the next pin at their
//! next channel load. A push channel earns its keep only if this becomes
//! visibly stale in practice; not worth the hub plumbing now.
//!
//! IDEMPOTENCY: pin/bookmark POSTs are `ON CONFLICT DO NOTHING` — a
//! repeat POST returns 200 with the same body (never 409, never a dup
//! row), which is exactly what an optimistic UI needs on a double-click.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::admin::admin_user;
use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction, AuditEvent};
use crate::bearer::Bearer;
use crate::messages::user_from_token;

/// One pin row (no message body — see module docs). `FromRow` for the
/// direct query_as fetch in `list_pins`.
#[derive(Serialize, sqlx::FromRow)]
pub struct PinJson {
    pub message_id: String,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Deserialize)]
pub struct BookmarkBody {
    pub channel_id: Uuid,
    pub message_id: String,
}

/// GET /channels/{id}/pins — the channel's pins (member-gated), in pin
/// order (created_at ASC, message_id ASC for stability across ties).
pub async fn list_pins(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    crate::messages::ensure_member(&state.pool, channel_id, user_id).await?;

    let pins: Vec<PinJson> = sqlx::query_as(
        "SELECT message_id, created_by, created_at
         FROM message_pins
         WHERE channel_id = $1
         ORDER BY created_at ASC, message_id ASC",
    )
    .bind(channel_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(serde_json::json!({ "pins": pins })))
}

/// POST /channels/{id}/pins/{message_id} — pin a message (admin, member).
/// 201 on create; 200 (same body) when the pin already exists (idempotent).
pub async fn pin_message(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path((channel_id, message_id)): Path<(Uuid, String)>,
) -> Result<(StatusCode, Json<PinJson>), ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    crate::messages::ensure_member(&state.pool, channel_id, admin_id).await?;
    let msg: Option<(String,)> =
        sqlx::query_as("SELECT id FROM messages WHERE channel_id = $1 AND id = $2")
            .bind(channel_id)
            .bind(&message_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((message_id,)) = msg else {
        return Err(ApiError::not_found("message not found in this channel"));
    };

    // Idempotent at the SQL level: the composite PK + DO NOTHING.
    let created: Option<(String, Option<Uuid>, DateTime<Utc>)> = sqlx::query_as(
        "INSERT INTO message_pins (channel_id, message_id, created_by)
         VALUES ($1, $2, $3)
         ON CONFLICT (channel_id, message_id) DO NOTHING
         RETURNING message_id, created_by, created_at",
    )
    .bind(channel_id)
    .bind(&message_id)
    .bind(admin_id)
    .fetch_optional(&state.pool)
    .await?;

    let (row, status) = match created {
        Some(row) => (row, StatusCode::CREATED),
        None => {
            // Re-pin: the row already exists — read it back so the 200
            // body matches the 201 body exactly (the optimistic UI treats
            // them identically).
            let existing: (String, Option<Uuid>, DateTime<Utc>) = sqlx::query_as(
                "SELECT message_id, created_by, created_at
                 FROM message_pins
                 WHERE channel_id = $1 AND message_id = $2",
            )
            .bind(channel_id)
            .bind(&message_id)
            .fetch_one(&state.pool)
            .await?;
            (existing, StatusCode::OK)
        }
    };
    let (message_id, created_by, created_at) = row;
    if status == StatusCode::CREATED {
        // A no-op re-pin appends no audit row: the pinned state did not
        // change, and an audit trail records transitions, not retries.
        audit::record_best_effort(
            &state.pool,
            &AuditEvent {
                actor_id: Some(admin_id),
                source: ActorSource::User,
                actor_email: Some(admin_email),
                action: AuditAction::MESSAGE_PINNED,
                target_type: Some("message"),
                target_id: Some(message_id.clone()),
                meta: serde_json::json!({ "channel_id": channel_id, "message_id": message_id }),
            },
        )
        .await;
    }
    Ok((
        status,
        Json(PinJson {
            message_id,
            created_by,
            created_at,
        }),
    ))
}

/// DELETE /channels/{id}/pins/{message_id} — unpin (admin). 204; 404 when
/// the message is not pinned in this channel.
pub async fn unpin_message(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path((channel_id, message_id)): Path<(Uuid, String)>,
) -> Result<StatusCode, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    crate::messages::ensure_member(&state.pool, channel_id, admin_id).await?;

    let deleted: Option<(String,)> = sqlx::query_as(
        "DELETE FROM message_pins
         WHERE channel_id = $1 AND message_id = $2
         RETURNING message_id",
    )
    .bind(channel_id)
    .bind(&message_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((message_id,)) = deleted else {
        return Err(ApiError::not_found("message is not pinned in this channel"));
    };
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::MESSAGE_UNPINNED,
            target_type: Some("message"),
            target_id: Some(message_id.clone()),
            meta: serde_json::json!({ "channel_id": channel_id, "message_id": message_id }),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /me/bookmarks {channel_id, message_id} — save a message (self,
/// member). 201 on create; 200 on the idempotent repeat. No audit (private
/// — see module docs).
pub async fn add_bookmark(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<BookmarkBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let user_id = user_from_token(&state, &token)?;
    crate::messages::ensure_member(&state.pool, body.channel_id, user_id).await?;
    let msg: Option<(String,)> =
        sqlx::query_as("SELECT id FROM messages WHERE channel_id = $1 AND id = $2")
            .bind(body.channel_id)
            .bind(&body.message_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((message_id,)) = msg else {
        return Err(ApiError::not_found("message not found in this channel"));
    };

    let created: Option<(Uuid, Uuid, String, DateTime<Utc>)> = sqlx::query_as(
        "INSERT INTO bookmarks (user_id, channel_id, message_id)
         VALUES ($1, $2, $3)
         ON CONFLICT (user_id, channel_id, message_id) DO NOTHING
         RETURNING user_id, channel_id, message_id, created_at",
    )
    .bind(user_id)
    .bind(body.channel_id)
    .bind(&message_id)
    .fetch_optional(&state.pool)
    .await?;

    let status = if created.is_some() {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let (_, channel_id, message_id, created_at) = match created {
        Some(row) => row,
        None => {
            // Read back the existing row so the 200 body matches the 201's.
            let existing: (Uuid, Uuid, String, DateTime<Utc>) = sqlx::query_as(
                "SELECT user_id, channel_id, message_id, created_at
                 FROM bookmarks
                 WHERE user_id = $1 AND channel_id = $2 AND message_id = $3",
            )
            .bind(user_id)
            .bind(body.channel_id)
            .bind(&message_id)
            .fetch_one(&state.pool)
            .await?;
            existing
        }
    };
    Ok((
        status,
        Json(serde_json::json!({
            "channel_id": channel_id,
            "message_id": message_id,
            "saved_at": created_at,
        })),
    ))
}

/// DELETE /me/bookmarks?channel_id=&message_id= — remove a saved item.
/// 204; 404 when it is not in the caller's saved list.
pub async fn remove_bookmark(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(q): Query<BookmarkBody>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let deleted: Option<(String,)> = sqlx::query_as(
        "DELETE FROM bookmarks
         WHERE user_id = $1 AND channel_id = $2 AND message_id = $3
         RETURNING message_id",
    )
    .bind(user_id)
    .bind(q.channel_id)
    .bind(&q.message_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(_) = deleted else {
        return Err(ApiError::not_found("message is not in your saved items"));
    };
    Ok(StatusCode::NO_CONTENT)
}

/// Keyset cursor for GET /me/saved: the page orders (created_at DESC,
/// message_id DESC), so the cursor must carry BOTH components to page
/// exactly (two saves in the same millisecond are possible — the id
/// tie-break keeps the pages gap-free and overlap-free). Wire format:
/// `{saved_at RFC3339, microsecond precision}:{message_id}`. Full
/// precision matters: truncating the cursor timestamp could skip rows
/// saved between the truncated and the real instant. Message ids are
/// ULIDs (no ':'), so the last ':' splits cleanly; kept URL-safe without
/// base64.
pub fn encode_cursor(saved_at: DateTime<Utc>, message_id: &str) -> String {
    // to_rfc3339_opts (not Display): deterministic RFC3339 with fixed
    // microsecond precision, independent of this chrono's Display style.
    format!(
        "{}:{}",
        saved_at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        message_id
    )
}

pub fn parse_cursor(cursor: &str) -> Option<(DateTime<Utc>, String)> {
    let (ts, id) = cursor.rsplit_once(':')?;
    let saved_at = DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|d| d.with_timezone(&Utc))?;
    if id.is_empty() {
        return None;
    }
    Some((saved_at, id.to_string()))
}

#[derive(Deserialize)]
pub struct SavedQuery {
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    before: Option<String>,
}

/// One row of /me/saved (see list_saved). Named fields instead of the
/// 8-tuple (clippy::type_complexity); aliases in the SELECT match them.
#[derive(sqlx::FromRow)]
struct SavedRow {
    channel_id: Uuid,
    channel_name: String,
    team_name: Option<String>,
    message_id: String,
    body: String,
    author: String,
    created_at: DateTime<Utc>,
    saved_at: DateTime<Utc>,
}

/// GET /me/saved — the caller's saved items, newest first, keyset-paged
/// (see cursor docs). Each item carries just enough to render: the channel
/// label + a message-lite (no reactions/thread counts — not needed for a
/// list preview) + saved_at.
pub async fn list_saved(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(q): Query<SavedQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200); // 1..=200, default 50 — a list, not an export.

    let before = match &q.before {
        Some(c) => {
            Some(parse_cursor(c).ok_or_else(|| ApiError::bad_request("invalid before cursor"))?)
        }
        None => None,
    };

    // Aliases line up with SavedRow's field names (sqlx FromRow). Two
    // full static literals: sqlx 0.9 only accepts statically-audited SQL
    // (SqlSafeStr), so no format!-built strings here.
    let rows: Vec<SavedRow> = match before {
        Some((ts, id)) => {
            sqlx::query_as(
                "SELECT b.channel_id, c.name AS channel_name, t.name AS team_name, b.message_id, m.body, u.display_name AS author, m.created_at, b.created_at AS saved_at
                 FROM bookmarks b
                 JOIN channels c ON c.id = b.channel_id
                 LEFT JOIN teams t ON t.id = c.team_id
                 JOIN messages m ON m.id = b.message_id AND m.channel_id = b.channel_id
                 JOIN users u ON u.id = m.user_id
                 WHERE b.user_id = $1
                   AND (b.created_at, b.message_id) < ($2, $3)
                 ORDER BY b.created_at DESC, b.message_id DESC
                 LIMIT $4",
            )
            .bind(user_id)
            .bind(ts)
            .bind(id)
            .bind(limit)
            .fetch_all(&state.pool)
            .await?
        }
        None => {
            sqlx::query_as(
                "SELECT b.channel_id, c.name AS channel_name, t.name AS team_name, b.message_id, m.body, u.display_name AS author, m.created_at, b.created_at AS saved_at
                 FROM bookmarks b
                 JOIN channels c ON c.id = b.channel_id
                 LEFT JOIN teams t ON t.id = c.team_id
                 JOIN messages m ON m.id = b.message_id AND m.channel_id = b.channel_id
                 JOIN users u ON u.id = m.user_id
                 WHERE b.user_id = $1
                 ORDER BY b.created_at DESC, b.message_id DESC
                 LIMIT $2",
            )
            .bind(user_id)
            .bind(limit)
            .fetch_all(&state.pool)
            .await?
        }
    };

    // Attachment names for the page (one indexed batch, like files_for —
    // names only: the preview shows "photo.png", not file bytes).
    let msg_ids: Vec<String> = rows.iter().map(|r| r.message_id.clone()).collect();
    let mut file_names: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    if !msg_ids.is_empty() {
        let names: Vec<(String, String)> = sqlx::query_as(
            "SELECT mf.message_id, f.name
                 FROM message_files mf
                 JOIN files f ON f.id = mf.file_id
                 WHERE mf.message_id = ANY($1)
                 ORDER BY mf.position",
        )
        .bind(&msg_ids)
        .fetch_all(&state.pool)
        .await?;
        for (mid, name) in names {
            file_names.entry(mid).or_default().push(name);
        }
    }

    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        items.push(serde_json::json!({
            "channel": { "id": r.channel_id, "name": r.channel_name, "team_name": r.team_name },
            "message": {
                "id": r.message_id,
                "body": r.body,
                "author": r.author,
                "created_at": r.created_at,
                "files": file_names.get(&r.message_id).cloned().unwrap_or_default(),
            },
            "saved_at": r.saved_at,
        }));
    }
    // next_before is derived from "the page came back full": a full page
    // MAYS be the last page, in which case the client's 'Load older' gets
    // an empty next page — harmless, and it keeps the list O(limit) with
    // no extra COUNT query. (The cursor format is documented above.)
    let next_before = if rows.len() as i64 == limit {
        rows.last()
            .map(|r| encode_cursor(r.saved_at, &r.message_id))
    } else {
        None
    };

    Ok(Json(serde_json::json!({
        "items": items,
        "next_before": next_before,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%SZ")
            .expect("valid ts")
            .and_utc()
    }

    #[test]
    fn cursor_roundtrip() {
        // Second-precision instant: encoded with fixed microsecond
        // precision (see encode_cursor), parsed back exactly.
        let ts = at("2026-12-08T12:00:00Z");
        let c = encode_cursor(ts, "01J5ABCD");
        assert_eq!(c, "2026-12-08T12:00:00.000000Z:01J5ABCD");
        assert_eq!(parse_cursor(&c), Some((ts, "01J5ABCD".to_string())));
    }

    #[test]
    fn cursor_rejects_garbage() {
        assert!(parse_cursor("").is_none());
        assert!(parse_cursor("not-a-timestamp:01J5ABCD").is_none());
        assert!(parse_cursor("2026-12-08T12:00:00Z:").is_none());
        assert!(parse_cursor("2026-12-08T12:00:00Z").is_none());
        // The RFC3339 timestamp contains no ':' in its date part... it does
        // (HH:MM:SS) — but the ID never does, so rsplit on the LAST ':'
        // still lands on the id boundary.
        let ts = at("2026-12-08T12:00:00Z");
        let c = encode_cursor(ts, "01J5ABCD");
        assert_eq!(parse_cursor(&c), Some((ts, "01J5ABCD".to_string())));
    }
}
