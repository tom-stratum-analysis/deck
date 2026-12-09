//! Notifications (C6): per-user inbox (list / mark read), user notification
//! settings (DND override + daily window + digest flag), per-channel
//! notification levels, and the mention-routing hook `post_message` calls
//! inside the message-insert transaction.
//!
//! Routing summary (see `route_message_notifications`): targets come from
//! `mentions::parse_mention_targets`; the sender never pings themselves;
//! per-channel level and DND can suppress a user; DND silences everything
//! (Slack behavior). After the commit, the caller publishes a USER-SCOPED
//! ephemeral WS event per notified user via `Hub::publish_user`.

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::bearer::Bearer;
use crate::mentions::{self, MentionKind};
use crate::messages;

/// Preview length for WS notification events and the REST inbox (C6).
pub const PREVIEW_CHARS: usize = 80;

/// A user that received a notification row for a freshly posted message.
/// Returned by `route_message_notifications` so the caller can publish the
/// user-lane WS event AFTER the commit (publishing inside the transaction
/// would notify users even if the commit later fails).
pub struct Notified {
    pub user_id: Uuid,
    pub notification_id: i64,
    pub kind: MentionKind,
}

/// Truncate a message body to the preview length (char-safe). Deliberately
/// plain truncation — no whitespace collapsing (kept for C12 polish).
pub fn truncate_preview(body: &str, max_chars: usize) -> String {
    body.chars().take(max_chars).collect()
}

fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

// ── mention routing hook (called from messages::post_message) ──────────────

/// Parse HH:MM (24 h) into minutes since midnight; `None` on bad shape.
fn parse_hhmm(s: &str) -> Option<i32> {
    if s.len() != 5 || s.as_bytes()[2] != b':' {
        return None;
    }
    let h = s[..2].parse::<i32>().ok()?;
    let m = s[3..].parse::<i32>().ok()?;
    if (0..24).contains(&h) && (0..60).contains(&m) {
        Some(h * 60 + m)
    } else {
        None
    }
}

/// Pure window math: is `now_min` (minutes since midnight) inside the DND
/// window? A window may wrap midnight (23:00 -> 07:00). `start == end` is
/// treated as OFF — a zero-length window would otherwise be always-on.
pub fn window_active(start_min: i32, end_min: i32, now_min: i32) -> bool {
    if start_min == end_min {
        return false;
    }
    if start_min < end_min {
        now_min >= start_min && now_min < end_min
    } else {
        // Wraps midnight: inside when past start OR before end.
        now_min >= start_min || now_min < end_min
    }
}

/// Effective daily-DND check at `now` (server-local time; the window may
/// wrap midnight). Missing or malformed bounds mean OFF.
///
/// Deliberate simplification (single node): the window is evaluated in the
/// SERVER's local timezone; per-user timezones are not supported.
pub fn is_dnd_now(start: Option<&str>, end: Option<&str>, now: &DateTime<Local>) -> bool {
    let Some(s) = start.and_then(parse_hhmm) else {
        return false;
    };
    let Some(e) = end.and_then(parse_hhmm) else {
        return false;
    };
    let now_min = now.hour() as i32 * 60 + now.minute() as i32;
    window_active(s, e, now_min)
}

/// Combined DND check for one user (C8a): the manual override
/// (`dnd_override_until > now_utc`) OR the daily window, evaluated at the
/// given instants. Same rule `route_message_notifications` applies — factored
/// out so the request-queue notifications honor exactly the same silence.
pub fn in_dnd(
    override_until: Option<DateTime<Utc>>,
    daily_start: Option<&str>,
    daily_end: Option<&str>,
    now_utc: &DateTime<Utc>,
    now_local: &DateTime<Local>,
) -> bool {
    override_until.map(|u| u > *now_utc).unwrap_or(false)
        || is_dnd_now(daily_start, daily_end, now_local)
}

/// Compute and insert notification rows for a message just inserted into
/// `channel_id` inside `tx` (same transaction — the rows reference the
/// message and roll back with it).
///
/// Routing rules (C6, Slack-like):
/// - Targets from `mentions::parse_mention_targets` (see that module).
/// - The sender never notifies themselves.
/// - Per-channel level (`channel_prefs`, default `always`): `never` skips
///   everything; `mentions` keeps only explicit @mentions; `always` keeps
///   mention/here/all.
/// - DND silences EVERYTHING while active (Slack behavior): an override
///   (`dnd_override_until > now`) or the daily window.
pub async fn route_message_notifications(
    tx: &mut sqlx::PgTransaction<'_>,
    channel_id: Uuid,
    sender_id: Uuid,
    message_id: &str,
    body: &str,
) -> Result<Vec<Notified>, sqlx::Error> {
    let members: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, u.display_name
         FROM channel_members cm
         JOIN users u ON u.id = cm.user_id
         WHERE cm.channel_id = $1",
    )
    .bind(channel_id)
    .fetch_all(&mut **tx)
    .await?;

    let targets = mentions::parse_mention_targets(body, &members);
    if targets.is_empty() {
        return Ok(Vec::new());
    }

    let prefs: HashMap<Uuid, String> = {
        let rows: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT user_id, level FROM channel_prefs WHERE channel_id = $1")
                .bind(channel_id)
                .fetch_all(&mut **tx)
                .await?;
        rows.into_iter().collect()
    };

    let member_ids: Vec<Uuid> = members.iter().map(|(id, _)| *id).collect();
    let settings: HashMap<Uuid, DndSettings> = if member_ids.is_empty() {
        HashMap::new()
    } else {
        let rows: Vec<MemberSettingsRow> = sqlx::query_as(
            "SELECT user_id, dnd_override_until, dnd_daily_start, dnd_daily_end
                     FROM user_settings WHERE user_id = ANY($1)",
        )
        .bind(&member_ids)
        .fetch_all(&mut **tx)
        .await?;
        rows.into_iter()
            .map(|(id, until, start, end)| (id, (until, start, end)))
            .collect()
    };

    let now_utc = Utc::now();
    let now_local = Local::now();
    let mut out = Vec::new();
    for target in &targets {
        if target.user_id == sender_id {
            continue;
        }
        let level = prefs
            .get(&target.user_id)
            .map(String::as_str)
            .unwrap_or("always");
        match level {
            "never" => continue,
            "mentions" if target.kind != MentionKind::Mention => continue,
            _ => {}
        }
        if let Some((until, start, end)) = settings.get(&target.user_id) {
            let override_active = until.map(|u| u > now_utc).unwrap_or(false);
            let window_active = is_dnd_now(start.as_deref(), end.as_deref(), &now_local);
            if override_active || window_active {
                continue; // DND silences everything (Slack behavior)
            }
        }
        let notification_id: i64 = sqlx::query_scalar(
            "INSERT INTO notifications (user_id, message_id, channel_id, kind)
             VALUES ($1, $2, $3, $4)
             RETURNING id",
        )
        .bind(target.user_id)
        .bind(message_id)
        .bind(channel_id)
        .bind(target.kind.as_str())
        .fetch_one(&mut **tx)
        .await?;
        out.push(Notified {
            user_id: target.user_id,
            notification_id,
            kind: target.kind,
        });
    }
    Ok(out)
}

// ── Row shapes (factored out to keep clippy::type_complexity quiet) ────────

/// Per-member DND settings: (dnd_override_until, dnd_daily_start, daily_end).
type DndSettings = (Option<DateTime<Utc>>, Option<String>, Option<String>);
/// One `user_settings` row: (user_id, dnd_override_until, start, end).
type MemberSettingsRow = (Uuid, Option<DateTime<Utc>>, Option<String>, Option<String>);
/// One notification inbox row (see the SELECT in `list_notifications`).
/// C8a: `message_id` and the preview source are nullable — a
/// 'request_update' row points at a REQUEST, not a message.
type NotificationRow = (
    i64,
    String,
    Uuid,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
);
/// One `user_settings` row: (override_until, start, end, email_digest).
type UserSettingsRow = (Option<DateTime<Utc>>, Option<String>, Option<String>, bool);

// ── GET /me/notifications ──────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct NotificationListParams {
    /// "all" (default), "true" (unread only), "false" (read only).
    #[serde(default)]
    pub unread: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Serialize)]
pub struct NotificationJson {
    pub id: i64,
    pub kind: String,
    pub channel_id: Uuid,
    pub channel_name: String,
    /// NULL for 'request_update' rows (they point at a request, not a
    /// message) — the web client links those to the requests board.
    pub message_id: Option<String>,
    /// Set only for 'request_update' rows: the request card the bell
    /// entry links to.
    pub request_id: Option<String>,
    pub preview: String,
    pub sender_display_name: String,
    pub created_at: DateTime<Utc>,
    pub read_at: Option<DateTime<Utc>>,
}

pub async fn list_notifications(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(params): Query<NotificationListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let unread = match params.unread.as_deref() {
        None | Some("all") => "all",
        Some("true") => "true",
        Some("false") => "false",
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "unread must be all|true|false, got {other:?}"
            )))
        }
    };
    let limit = params.limit.unwrap_or(50).clamp(1, 100);
    // C8a: LEFT JOIN the message — 'request_update' rows have no message
    // (they anchor the bell entry to the #feature-requests channel only),
    // so a strict JOIN would silently drop them from the inbox. The
    // preview falls back to a fixed line and the sender to 'Deck'.
    let rows: Vec<NotificationRow> = sqlx::query_as(
        "SELECT n.id, n.kind, n.channel_id, c.name, n.request_id, n.message_id, m.body,
                COALESCE(u.display_name, 'Deck'), n.created_at, n.read_at
         FROM notifications n
         LEFT JOIN messages m ON m.id = n.message_id
         JOIN channels c ON c.id = n.channel_id
         LEFT JOIN users u ON u.id = m.user_id
         WHERE n.user_id = $1
           AND ($2 = 'all'
                OR ($2 = 'true' AND n.read_at IS NULL)
                OR ($2 = 'false' AND n.read_at IS NOT NULL))
         ORDER BY n.created_at DESC, n.id DESC
         LIMIT $3",
    )
    .bind(user_id)
    .bind(unread)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;
    let unread_total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notifications WHERE user_id = $1 AND read_at IS NULL",
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await?;
    let items: Vec<NotificationJson> = rows
        .into_iter()
        .map(|r| {
            // No message -> the request-queue line (C8a).
            let preview = match &r.6 {
                Some(body) => truncate_preview(body, PREVIEW_CHARS),
                None => "Your request was updated".to_string(),
            };
            NotificationJson {
                id: r.0,
                kind: r.1,
                channel_id: r.2,
                channel_name: r.3,
                message_id: r.5,
                request_id: r.4,
                preview,
                sender_display_name: r.7,
                created_at: r.8,
                read_at: r.9,
            }
        })
        .collect();
    Ok(Json(serde_json::json!({
        "items": items,
        "unread_total": unread_total,
    })))
}

// ── POST /me/notifications/read ────────────────────────────────────────────

#[derive(Deserialize)]
pub struct ReadBody {
    #[serde(default)]
    pub ids: Option<Vec<i64>>,
    #[serde(default)]
    pub all: Option<bool>,
}

pub async fn mark_notifications_read(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<ReadBody>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let all = body.all.unwrap_or(false);
    let ids = body.ids.unwrap_or_default();
    if !all && ids.is_empty() {
        return Err(ApiError::bad_request("provide non-empty ids or all:true"));
    }
    if all {
        sqlx::query(
            "UPDATE notifications SET read_at = now() WHERE user_id = $1 AND read_at IS NULL",
        )
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    } else {
        sqlx::query(
            "UPDATE notifications SET read_at = now()
             WHERE user_id = $1 AND read_at IS NULL AND id = ANY($2)",
        )
        .bind(user_id)
        .bind(&ids)
        .execute(&state.pool)
        .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ── GET / PUT /me/settings ─────────────────────────────────────────────────

#[derive(Serialize, Deserialize, Clone)]
pub struct SettingsJson {
    /// Epoch ms; null = no manual override.
    pub dnd_override_until: Option<i64>,
    /// HH:MM (24 h) or null = off.
    pub dnd_daily_start: Option<String>,
    /// HH:MM (24 h) or null = off.
    pub dnd_daily_end: Option<String>,
    /// Omitted on PUT = keep the current value.
    pub email_digest: Option<bool>,
}

pub async fn get_settings(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<SettingsJson>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    let row: Option<UserSettingsRow> = sqlx::query_as(
        "SELECT dnd_override_until, dnd_daily_start, dnd_daily_end, email_digest
         FROM user_settings WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await?;
    // No row yet = factory defaults: no override, no window, digest on.
    let (until, start, end, digest) = row.unwrap_or((None, None, None, true));
    Ok(Json(SettingsJson {
        dnd_override_until: until.map(|u| u.timestamp_millis()),
        dnd_daily_start: start,
        dnd_daily_end: end,
        email_digest: Some(digest),
    }))
}

/// Full-replace settings (C6): omitted fields clear to the neutral value
/// (no override, no window), EXCEPT `email_digest`, which keeps its current
/// value when omitted.
pub async fn put_settings(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<SettingsJson>,
) -> Result<Json<SettingsJson>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    if let Some(s) = &body.dnd_daily_start {
        if parse_hhmm(s).is_none() {
            return Err(ApiError::bad_request(
                "dnd_daily_start must be HH:MM (24 h)",
            ));
        }
    }
    if let Some(e) = &body.dnd_daily_end {
        if parse_hhmm(e).is_none() {
            return Err(ApiError::bad_request("dnd_daily_end must be HH:MM (24 h)"));
        }
    }
    let email_digest: bool = match body.email_digest {
        Some(v) => v,
        None => {
            // A user with no settings row yet has no row to fetch — the
            // correlated subquery keeps the lookup one-row (default true)
            // instead of erroring on an empty result.
            sqlx::query_scalar(
                "SELECT COALESCE((SELECT email_digest FROM user_settings WHERE user_id = $1), true)",
            )
            .bind(user_id)
            .fetch_one(&state.pool)
            .await?
        }
    };
    let until: Option<DateTime<Utc>> = body
        .dnd_override_until
        .and_then(DateTime::from_timestamp_millis);
    sqlx::query(
        "INSERT INTO user_settings
             (user_id, dnd_override_until, dnd_daily_start, dnd_daily_end, email_digest, updated_at)
         VALUES ($1, $2, $3, $4, $5, now())
         ON CONFLICT (user_id) DO UPDATE SET
             dnd_override_until = EXCLUDED.dnd_override_until,
             dnd_daily_start = EXCLUDED.dnd_daily_start,
             dnd_daily_end = EXCLUDED.dnd_daily_end,
             email_digest = EXCLUDED.email_digest,
             updated_at = now()",
    )
    .bind(user_id)
    .bind(until)
    .bind(&body.dnd_daily_start)
    .bind(&body.dnd_daily_end)
    .bind(email_digest)
    .execute(&state.pool)
    .await?;
    Ok(Json(SettingsJson {
        dnd_override_until: body.dnd_override_until,
        dnd_daily_start: body.dnd_daily_start,
        dnd_daily_end: body.dnd_daily_end,
        email_digest: Some(email_digest),
    }))
}

// ── PUT /channels/:id/notify (per-channel level) ──────────────────────────

#[derive(Deserialize)]
pub struct NotifyLevelBody {
    pub level: String,
}

pub async fn set_channel_notify(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<NotifyLevelBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    match body.level.as_str() {
        "always" | "mentions" | "never" => {}
        other => {
            return Err(ApiError::bad_request(format!(
                "level must be always|mentions|never, got {other:?}"
            )))
        }
    }
    messages::ensure_member(&state.pool, channel_id, user_id).await?;
    sqlx::query(
        "INSERT INTO channel_prefs (user_id, channel_id, level) VALUES ($1, $2, $3)
         ON CONFLICT (user_id, channel_id) DO UPDATE SET level = EXCLUDED.level",
    )
    .bind(user_id)
    .bind(channel_id)
    .bind(&body.level)
    .execute(&state.pool)
    .await?;
    Ok(Json(serde_json::json!({ "level": body.level })))
}

/// GET the caller's effective level for a channel (default 'always' when no
/// pref row exists) — the TopBar menu preselects from this.
pub async fn get_channel_notify(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    messages::ensure_member(&state.pool, channel_id, user_id).await?;
    let level: Option<String> = sqlx::query_scalar(
        "SELECT level FROM channel_prefs WHERE user_id = $1 AND channel_id = $2",
    )
    .bind(user_id)
    .bind(channel_id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(Json(serde_json::json!({
        "level": level.unwrap_or_else(|| "always".to_string())
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_normal_range() {
        assert!(window_active(9 * 60, 17 * 60, 9 * 60), "start is inclusive");
        assert!(window_active(9 * 60, 17 * 60, 10 * 60 + 30));
        assert!(!window_active(9 * 60, 17 * 60, 17 * 60), "end is exclusive");
        assert!(!window_active(9 * 60, 17 * 60, 8 * 60));
        assert!(!window_active(9 * 60, 17 * 60, 18 * 60));
    }

    #[test]
    fn window_wraps_midnight() {
        let start = 23 * 60;
        let end = 7 * 60;
        assert!(window_active(start, end, 23 * 60 + 30), "late evening");
        assert!(window_active(start, end, 0), "just past midnight");
        assert!(window_active(start, end, 6 * 60 + 59), "early morning");
        assert!(!window_active(start, end, 7 * 60), "end is exclusive");
        assert!(!window_active(start, end, 12 * 60), "noon is quiet");
        assert!(!window_active(start, end, 22 * 60), "before window");
    }

    #[test]
    fn window_start_equals_end_is_off() {
        // A zero-length window would otherwise be always-on (wrap with
        // start == end covers the whole day) — define it as OFF.
        assert!(!window_active(9 * 60, 9 * 60, 9 * 60 + 1));
        assert!(!window_active(0, 0, 12 * 60));
    }

    #[test]
    fn hhmm_parsing_is_strict() {
        assert_eq!(parse_hhmm("00:00"), Some(0));
        assert_eq!(parse_hhmm("23:59"), Some(23 * 60 + 59));
        assert_eq!(parse_hhmm("09:30"), Some(9 * 60 + 30));
        assert_eq!(parse_hhmm("24:00"), None, "24 is not an hour");
        assert_eq!(parse_hhmm("9:30"), None, "no single-digit hours");
        assert_eq!(parse_hhmm("99:99"), None);
        assert_eq!(parse_hhmm("abc"), None);
        assert_eq!(parse_hhmm(""), None);
        assert_eq!(parse_hhmm("12:5"), None);
    }

    #[test]
    fn is_dnd_now_full_day_and_invalid_bounds() {
        let now = Local::now();
        // A window covering every possible minute is active right now.
        assert!(is_dnd_now(Some("00:00"), Some("23:59"), &now));
        assert!(!is_dnd_now(None, Some("23:59"), &now), "start missing: off");
        assert!(!is_dnd_now(Some("00:00"), None, &now), "end missing: off");
        assert!(
            !is_dnd_now(Some("99:99"), Some("00:00"), &now),
            "bad shape: off"
        );
    }

    #[test]
    fn preview_truncation_is_char_safe() {
        let long = "a".repeat(120);
        assert_eq!(truncate_preview(&long, PREVIEW_CHARS).len(), 80);
        assert_eq!(truncate_preview("short", PREVIEW_CHARS), "short");
        // Multibyte chars must not be split mid-codepoint.
        let wide = "é".repeat(100);
        let p = truncate_preview(&wide, 3);
        assert_eq!(p, "ééé");
    }
}
