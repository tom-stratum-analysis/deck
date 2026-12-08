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
use crate::hub::Envelope;

/// Maximum message body length (chars).
pub const MAX_MESSAGE_LEN: usize = 40_000;

/// The message JSON shape shared by REST responses and WS envelopes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageJson {
    pub id: String,
    pub channel_id: Uuid,
    pub seq: i64,
    pub thread_root_id: Option<String>,
    pub user_id: Uuid,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

type MessageRow = (
    String,
    Uuid,
    i64,
    Option<String>,
    Uuid,
    String,
    DateTime<Utc>,
);

fn row_to_json(row: MessageRow) -> MessageJson {
    MessageJson {
        id: row.0,
        channel_id: row.1,
        seq: row.2,
        thread_root_id: row.3,
        user_id: row.4,
        body: row.5,
        created_at: row.6,
    }
}

/// Channel JSON for GET/POST /channels.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelJson {
    pub id: Uuid,
    pub name: String,
    pub is_private: bool,
    pub topic: Option<String>,
    pub team_id: Option<Uuid>,
}

type ChannelRow = (Uuid, String, bool, Option<String>, Option<Uuid>);

/// Resolve the Bearer token to a user id, or 401.
fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

/// Permission check (C2 level: channel membership; C6 hardens with roles).
/// 404 if the channel does not exist, 403 if the user is not a member.
async fn ensure_member(pool: &PgPool, channel_id: Uuid, user_id: Uuid) -> Result<(), ApiError> {
    let (exists, members): (bool, i64) = sqlx::query_as(
        "SELECT c.id IS NOT NULL, count(m.user_id)
         FROM channels c
         LEFT JOIN channel_members m ON m.channel_id = c.id AND m.user_id = $2
         WHERE c.id = $1",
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
    if body.trim().is_empty() {
        return Err(ApiError::bad_request("body must not be empty"));
    }
    if body.chars().count() > MAX_MESSAGE_LEN {
        return Err(ApiError::bad_request(format!(
            "body exceeds {MAX_MESSAGE_LEN} chars"
        )));
    }
    ensure_member(&state.pool, channel_id, user_id).await?;

    // INSERT-then-broadcast: seq comes from next_channel_seq() (per-channel
    // row lock), the commit precedes the hub publish, so every envelope's
    // seq is durable before any client sees it.
    let mut tx = state.pool.begin().await?;
    let seq: i64 = sqlx::query_scalar("SELECT next_channel_seq($1)")
        .bind(channel_id)
        .fetch_one(&mut *tx)
        .await?;
    let id = ulid::Ulid::new().to_string();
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
    tx.commit().await?;

    let created_at = Utc::now();
    let message = MessageJson {
        id: id.clone(),
        channel_id,
        seq,
        thread_root_id: thread_root_id.clone(),
        user_id,
        body: body.clone(),
        created_at,
    };
    state
        .metrics
        .messages_published_total
        .fetch_add(1, Ordering::SeqCst);
    state.hub.publish(
        channel_id,
        Envelope {
            r#type: "message".into(),
            channel_id,
            seq,
            ts_ms: created_at.timestamp_millis(),
            body: serde_json::to_value(&message)
                .map_err(|_| ApiError::internal("cannot serialize message"))?,
        },
    );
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

/// GET /channels — channels the user is a member of (company-wide first).
pub async fn list_channels(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let rows: Vec<ChannelRow> = sqlx::query_as(
        "SELECT c.id, c.name, c.is_private, c.topic, c.team_id
         FROM channels c
         JOIN channel_members m ON m.channel_id = c.id
         WHERE m.user_id = $1
         ORDER BY (c.team_id IS NULL) DESC, c.name",
    )
    .bind(user_id)
    .fetch_all(&state.pool)
    .await?;
    let channels: Vec<ChannelJson> = rows
        .into_iter()
        .map(|(id, name, is_private, topic, team_id)| ChannelJson {
            id,
            name,
            is_private,
            topic,
            team_id,
        })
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
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "channel": channel })),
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
            user_id: Uuid::new_v4(),
            body: "hi".into(),
            created_at: Utc::now(),
        };
        let v = serde_json::to_value(&m).expect("serialize");
        assert_eq!(v["seq"], 1);
        assert_eq!(v["body"], "hi");
        let back: MessageJson = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back.id, m.id);
        assert_eq!(back.thread_root_id, None);
    }
}
