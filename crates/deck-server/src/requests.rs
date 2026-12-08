//! Feature/bug request queue (C8a): in-app submission, a visible backlog
//! board, admin triage, and upvote voting.
//!
//! Design (PLAN §6):
//! - Any member files a request; every member can read the whole backlog.
//! - Only admins triage (status transitions, assignment, close reason).
//! - One upvote per user, toggleable — the 'reactions-as-voting' idea
//!   simplified to the single vote that matters (see 0011 decision).
//! - Terminal states: `done`/`declined` never transition further (409).
//! - Create + triage notify the requester through the C6 notification
//!   machinery (a `request_update` row + a user-lane WS event), so the
//!   bell entry and the live event are the SAME event: one DB row, one
//!   publish. DND is honored exactly like C6 (override, then daily window
//!   in the server timezone) — a requester in DND gets neither.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Local, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction};
use crate::bearer::Bearer;
use crate::hub::{Envelope, Hub};
use crate::notifications;

/// Known request kinds (vocabulary is closed — the CHECK says so too).
pub const KINDS: [&str; 3] = ["feature", "bug", "question"];
/// Known statuses, in board order (the two trailing ones are terminal).
pub const STATUSES: [&str; 5] = ["pending", "accepted", "in_progress", "done", "declined"];
pub const MAX_TITLE_LEN: usize = 200;
pub const MAX_BODY_LEN: usize = 20000;
pub const MAX_CLOSE_REASON_LEN: usize = 500;
/// Per-user cap on OPEN (non-terminal) requests. Deliberate: the backlog
/// is curated, not a firehose — a 409 with the current count tells the
/// user exactly what to close first.
pub const MAX_OPEN_PER_USER: u32 = 5;

/// `done` and `declined` are terminal; everything else is "open".
pub fn is_open_status(status: &str) -> bool {
    !matches!(status, "done" | "declined")
}

/// Transition matrix (pure, unit-tested as the full 5x5): any OPEN status
/// may move to any known status — including a no-op re-set of itself
/// (idempotent PATCH). Once terminal (`done`/`declined`), NO further
/// transition is possible, so `closed_at` is written once and never
/// cleared.
pub fn can_transition(from: &str, to: &str) -> bool {
    is_open_status(from) && STATUSES.contains(&to)
}

/// Validate a create payload (pure, unit-tested at the boundaries):
/// trimmed title of 1..=200 chars, trimmed body of <=20000 chars, kind in
/// the closed vocabulary.
pub fn validate_request(
    title: &str,
    body: &str,
    kind: &str,
) -> Result<(String, String, String), String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_LEN {
        return Err(format!("title must be 1..={MAX_TITLE_LEN} characters"));
    }
    let body = body.trim();
    if body.chars().count() > MAX_BODY_LEN {
        return Err(format!("body must be at most {MAX_BODY_LEN} characters"));
    }
    if !KINDS.contains(&kind) {
        return Err(format!("kind must be one of: {}", KINDS.join(", ")));
    }
    Ok((title.to_string(), body.to_string(), kind.to_string()))
}

/// The per-user open-count guard: `Some(error)` once the user's open
/// (non-terminal) requests reach the cap, so the next create is a 409.
pub fn open_count_error(open_count: i64) -> Option<String> {
    if (open_count as u32) >= MAX_OPEN_PER_USER {
        Some(format!("you already have {open_count} open requests"))
    } else {
        None
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// One row as returned by the list/detail queries (the `users` join gives
/// the assignee's display name for the card).
type RequestRow = (
    String,                // id
    String,                // title
    String,                // body
    String,                // kind
    String,                // status
    Option<Uuid>,          // assignee_id
    Option<String>,        // assignee_name
    Option<String>,        // requester_email
    DateTime<Utc>,         // created_at
    DateTime<Utc>,         // updated_at
    Option<DateTime<Utc>>, // closed_at
    Option<String>,        // close_reason
    i64,                   // vote_count
    bool,                  // viewer_voted
);

/// sqlx 0.9 requires STATIC SQL (SqlSafeStr) — no runtime formatting.
/// The two shapes share the SELECT list verbatim (kept in sync by eye;
/// the `concat!` macro only accepts literals, not const refs).
const REQUEST_SELECT_ONE: &str = "SELECT r.id, r.title, r.body, r.kind, r.status,
       r.assignee_id, a.display_name, r.requester_email,
       r.created_at, r.updated_at, r.closed_at, r.close_reason,
       (SELECT count(*) FROM request_votes v WHERE v.request_id = r.id),
       EXISTS (SELECT 1 FROM request_votes v
               WHERE v.request_id = r.id AND v.user_id = $1)
FROM requests r
LEFT JOIN users a ON a.id = r.assignee_id
WHERE r.id = $2";
/// Board list: `$1` viewer, then optional status/kind filters + ULID
/// keyset cursor, all `IS NULL`-tolerant so one query serves every
/// filter combination.
const REQUEST_SELECT_LIST: &str = "SELECT r.id, r.title, r.body, r.kind, r.status,
       r.assignee_id, a.display_name, r.requester_email,
       r.created_at, r.updated_at, r.closed_at, r.close_reason,
       (SELECT count(*) FROM request_votes v WHERE v.request_id = r.id),
       EXISTS (SELECT 1 FROM request_votes v
               WHERE v.request_id = r.id AND v.user_id = $1)
FROM requests r
LEFT JOIN users a ON a.id = r.assignee_id
     WHERE ($2::text IS NULL OR r.status = $2)
       AND ($3::text IS NULL OR r.kind = $3)
       AND ($4::text IS NULL OR r.id < $4)
     ORDER BY r.id DESC
     LIMIT $5";

/// The board is a single query with the viewer's id baked into the
/// `viewer_voted` EXISTS: one round-trip, one shape for list and detail.
fn request_json(row: &RequestRow) -> Value {
    json!({
        "id": row.0,
        "title": row.1,
        "body": row.2,
        "kind": row.3,
        "status": row.4,
        "assignee_id": row.5,
        "assignee_name": row.6,
        "requester_email": row.7,
        "created_at": row.8,
        "updated_at": row.9,
        "closed_at": row.10,
        "close_reason": row.11,
        "vote_count": row.12,
        "viewer_voted": row.13,
    })
}

/// The DND triple pulled from `user_settings` (manual override + the daily
/// start/end window). Factored out to keep the lookup tuple simple.
type DndSettings = Option<(Option<DateTime<Utc>>, Option<String>, Option<String>)>;

/// Notify the requester about a request change — the C6 machinery, reused
/// exactly: one `notifications` row (kind 'request_update') and one
/// user-lane WS envelope. DND suppresses BOTH (same rule as mentions).
/// C10a adds the third, out-of-band channel: a Web Push fan-out spawned
/// after the row inserts (push is strictly best-effort, like the rest).
/// Best effort: a failure here must not fail the create/triage itself.
async fn notify_request_update(
    pool: &PgPool,
    hub: &Hub,
    push: &crate::push::PushState,
    user_id: Uuid,
    request_id: &str,
    status: &str,
) {
    // The channel anchor is Option: a subselect yields NULL if (contrary
    // to the migration contract) the seed channel is missing.
    let (channel_id, settings): (Option<Uuid>, DndSettings) = match sqlx::query_as(
        "SELECT (SELECT id FROM channels
                     WHERE name = 'feature-requests' AND team_id IS NULL),
                    (s.dnd_override_until, s.dnd_daily_start, s.dnd_daily_end)
             FROM users u
             LEFT JOIN user_settings s ON s.user_id = u.id
             WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some((cid, s))) => (cid, s),
        Ok(None) => return, // user vanished (deleted) — nothing to notify
        Err(e) => {
            eprintln!("request notify: settings lookup failed: {e}");
            return;
        }
    };
    match channel_id {
        Some(channel_id) => {
            // DND is honored like every other C6 notification.
            if let Some((override_until, daily_start, daily_end)) = &settings {
                let now_utc = Utc::now();
                let now_local = Local::now();
                if notifications::in_dnd(
                    *override_until,
                    daily_start.as_deref(),
                    daily_end.as_deref(),
                    &now_utc,
                    &now_local,
                ) {
                    return;
                }
            }
            let notif_id: Option<i64> = match sqlx::query_scalar(
                "INSERT INTO notifications
                     (user_id, kind, message_id, channel_id, request_id, created_at)
                     VALUES ($1, 'request_update', NULL, $2, $3, now())
                     RETURNING id",
            )
            .bind(user_id)
            .bind(channel_id)
            .bind(request_id)
            .fetch_optional(pool)
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("request notify: insert failed: {e}");
                    return;
                }
            };
            let Some(notif_id) = notif_id else {
                eprintln!("request notify: RETURNING id returned nothing");
                return;
            };
            // The bell row and the live event are the same event: the
            // envelope carries the notification id so the client can mark
            // the bell entry read from the WS frame alone.
            let env = Envelope {
                r#type: "request_update".to_string(),
                channel_id,
                seq: 0, // user-lane ephemeral: never replayed
                ts_ms: Utc::now().timestamp_millis(),
                body: json!({
                    "kind": "request_update",
                    "id": request_id,
                    "status": status,
                    "requester_id": user_id,
                    "notification_id": notif_id,
                }),
            };
            hub.publish_user(user_id, env);
            // C10a: Web Push for the request-update notification too —
            // out-of-band, best effort, same rationale as message
            // mentions (push.rs). The deep link focuses the board on
            // this request.
            crate::push::spawn_push(
                pool.clone(),
                push.clone(),
                crate::push::PushEvent {
                    user_id,
                    notification_id: notif_id,
                    channel_id,
                    seq: 0, // request updates carry no channel seq
                    request_id: Some(request_id.to_string()),
                    title: "Your request was updated".to_string(),
                    body: format!("status: {status}"),
                },
            );
        }
        None => {
            eprintln!("request notify: feature-requests channel missing");
        }
    }
}

// ── handlers ─────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateRequestBody {
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// Defaults to 'feature' when absent; an explicit unknown kind is a 400.
    #[serde(default = "default_kind")]
    pub kind: String,
}

fn default_kind() -> String {
    "feature".to_string()
}

/// POST /requests — any member files a request into the backlog.
pub async fn create_request(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(req): Json<CreateRequestBody>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user_id = state
        .sessions
        .lookup(&token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError::unauthorized("user not found"))?;

    let (title, body, kind) =
        validate_request(&req.title, req.body.as_deref().unwrap_or(""), &req.kind)
            .map_err(|e| ApiError::bad_request(&e))?;

    // Per-user open-count guard (a backlog cap, not a rate limit).
    let open_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM requests
         WHERE requester_id = $1 AND status IN ('pending', 'accepted', 'in_progress')",
    )
    .bind(user_id)
    .fetch_one(&state.pool)
    .await?;
    if let Some(msg) = open_count_error(open_count) {
        return Err(ApiError::conflict(&msg));
    }

    // ULID text PK: lexicographic = chronological (same convention as messages).
    let id = ulid::Ulid::new().to_string();
    sqlx::query(
        "INSERT INTO requests (id, requester_id, requester_email, title, body, kind)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(&email)
    .bind(&title)
    .bind(&body)
    .bind(&kind)
    .execute(&state.pool)
    .await?;

    audit::record_best_effort(
        &state.pool,
        &audit::AuditEvent {
            actor_id: Some(user_id),
            source: ActorSource::User,
            actor_email: Some(email.clone()),
            action: AuditAction::REQUEST_CREATED,
            target_type: Some("request"),
            target_id: Some(id.clone()),
            meta: json!({ "kind": kind }),
        },
    )
    .await;

    // The requester is told their request landed (bell + live event).
    notify_request_update(
        &state.pool,
        &state.hub,
        &state.push,
        user_id,
        &id,
        "pending",
    )
    .await;

    let row: RequestRow = sqlx::query_as(REQUEST_SELECT_ONE)
        .bind(user_id) // $1: viewer = creator
        .bind(&id) // $2: the new request
        .fetch_one(&state.pool)
        .await?;
    Ok((StatusCode::CREATED, Json(request_json(&row))))
}

#[derive(Deserialize)]
pub struct ListRequestsParams {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
    /// Keyset cursor: the id of the last row of the previous (newer) page.
    #[serde(default)]
    pub before_id: Option<String>,
}

fn default_limit() -> i64 {
    50
}

/// GET /requests — the visible backlog. Any member may read; the board is
/// one call with no status filter and client-side columns. Keyset by ULID
/// (newest first): older rows have smaller ids, so `id < before_id`.
pub async fn list_requests(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(params): Query<ListRequestsParams>,
) -> Result<Json<Value>, ApiError> {
    let user_id = state
        .sessions
        .lookup(&token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;

    if !(1..=200).contains(&params.limit) {
        return Err(ApiError::bad_request("limit must be 1..=200"));
    }
    if let Some(s) = &params.status {
        if !STATUSES.contains(&s.as_str()) {
            return Err(ApiError::bad_request(format!(
                "status must be one of: {}",
                STATUSES.join(", ")
            )));
        }
    }
    if let Some(k) = &params.kind {
        if !KINDS.contains(&k.as_str()) {
            return Err(ApiError::bad_request(format!(
                "kind must be one of: {}",
                KINDS.join(", ")
            )));
        }
    }
    // ULIDs are Crockford base32, fixed 26 chars; a bad cursor is a 400,
    // never a silently wrong page.
    if let Some(before) = &params.before_id {
        if ulid::Ulid::from_string(before).is_err() {
            return Err(ApiError::bad_request("before_id is not a valid ULID"));
        }
    }

    let rows: Vec<RequestRow> = sqlx::query_as(REQUEST_SELECT_LIST)
        .bind(user_id) // $1: viewer (viewer_voted)
        .bind(&params.status)
        .bind(&params.kind)
        .bind(&params.before_id)
        .bind(params.limit)
        .fetch_all(&state.pool)
        .await?;

    let items: Vec<Value> = rows.iter().map(request_json).collect();
    // A full page MIGHT have a next page (the standard keyset assumption).
    let next_before_id = if items.len() as i64 == params.limit {
        items
            .last()
            .and_then(|v| v["id"].as_str())
            .map(str::to_string)
    } else {
        None
    };
    Ok(Json(
        json!({ "items": items, "next_before_id": next_before_id }),
    ))
}

/// GET /requests/:id — 404 for unknown ids.
pub async fn get_request(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user_id = state
        .sessions
        .lookup(&token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;
    let row: Option<RequestRow> = sqlx::query_as(REQUEST_SELECT_ONE)
        .bind(user_id)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await?;
    let Some(row) = row else {
        return Err(ApiError::not_found("request not found"));
    };
    Ok(Json(request_json(&row)))
}

/// PATCH /requests/:id/vote — toggle the caller's single upvote.
pub async fn vote_request(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user_id = state
        .sessions
        .lookup(&token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;
    let exists: bool = sqlx::query_scalar("SELECT count(*) > 0 FROM requests WHERE id = $1")
        .bind(&id)
        .fetch_one(&state.pool)
        .await?;
    if !exists {
        return Err(ApiError::not_found("request not found"));
    }

    // Toggle inside one tx: delete wins if present, insert otherwise.
    let mut tx = state.pool.begin().await?;
    let deleted: u64 =
        sqlx::query("DELETE FROM request_votes WHERE request_id = $1 AND user_id = $2")
            .bind(&id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    let voted = if deleted == 0 {
        sqlx::query("INSERT INTO request_votes (request_id, user_id) VALUES ($1, $2)")
            .bind(&id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        true
    } else {
        false
    };
    tx.commit().await?;

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM request_votes WHERE request_id = $1")
        .bind(&id)
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(json!({ "voted": voted, "vote_count": count })))
}

#[derive(Deserialize)]
pub struct TriageRequestBody {
    pub status: String,
    /// `Option<Option<Uuid>>`: absent key = leave as-is, explicit null =
    /// clear the assignment.
    #[serde(default)]
    pub assignee_id: Option<Option<Uuid>>,
    #[serde(default)]
    pub close_reason: Option<Option<String>>,
}

/// PATCH /requests/:id — ADMIN-only triage (status, assignee, close reason).
/// Terminal states are one-way: `done`/`declined` reject any further
/// transition with a 409.
pub async fn triage_request(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(id): Path<String>,
    Json(req): Json<TriageRequestBody>,
) -> Result<Json<Value>, ApiError> {
    let (admin_id, admin_email) = crate::admin::admin_user(&state, &token).await?;

    if !STATUSES.contains(&req.status.as_str()) {
        return Err(ApiError::bad_request(format!(
            "status must be one of: {}",
            STATUSES.join(", ")
        )));
    }
    if let Some(Some(reason)) = &req.close_reason {
        if reason.chars().count() > MAX_CLOSE_REASON_LEN {
            return Err(ApiError::bad_request(format!(
                "close_reason must be at most {MAX_CLOSE_REASON_LEN} characters"
            )));
        }
    }

    let current: Option<(String, Option<Uuid>)> =
        sqlx::query_as("SELECT status, assignee_id FROM requests WHERE id = $1")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((from, current_assignee)) = current else {
        return Err(ApiError::not_found("request not found"));
    };
    if !can_transition(&from, &req.status) {
        return Err(ApiError::conflict(format!(
            "request is {from} (terminal) — it cannot be moved"
        )));
    }

    // Resolve the assignee: explicit value (must exist), explicit null
    // (clear), or absent (keep the current one).
    let new_assignee = match req.assignee_id {
        Some(Some(who)) => {
            // A real user must exist; 400, not a dangling FK.
            let known: bool = sqlx::query_scalar("SELECT count(*) > 0 FROM users WHERE id = $1")
                .bind(who)
                .fetch_one(&state.pool)
                .await?;
            if !known {
                return Err(ApiError::bad_request("assignee_id is not a known user"));
            }
            Some(who)
        }
        Some(None) => None,
        None => current_assignee,
    };

    // Entering a terminal status stamps closed_at once (leaving one is
    // impossible, so it is never cleared). An empty reason is stored as
    // NULL so the card never renders a blank "reason:" line.
    let closing = matches!(req.status.as_str(), "done" | "declined");
    let reason = req
        .close_reason
        .unwrap_or(None)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut tx = state.pool.begin().await?;
    sqlx::query(
        "UPDATE requests
         SET status = $2,
             assignee_id = $3,
             closed_at = CASE WHEN $4::bool THEN now() ELSE closed_at END,
             close_reason = $5,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(&id)
    .bind(&req.status)
    .bind(new_assignee)
    .bind(closing)
    .bind(&reason)
    .execute(&mut *tx)
    .await?;
    // C8a: audit in the SAME transaction (audit.rs policy — an audit INSERT
    // failure rolls the triage back; a state change we can't record is a
    // state change we don't commit).
    audit::record_tx(
        &mut tx,
        &audit::AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email.clone()),
            action: AuditAction::REQUEST_TRIAGED,
            target_type: Some("request"),
            target_id: Some(id.clone()),
            meta: json!({ "from": from, "to": req.status }),
        },
    )
    .await?;
    tx.commit().await?;

    // Tell the requester (bell + live event); suppresses under DND.
    if let Some(req_id) = sqlx::query_scalar("SELECT requester_id FROM requests WHERE id = $1")
        .bind(&id)
        .fetch_one(&state.pool)
        .await?
    {
        notify_request_update(
            &state.pool,
            &state.hub,
            &state.push,
            req_id,
            &id,
            &req.status,
        )
        .await;
    }

    let Some(row) = sqlx::query_as(REQUEST_SELECT_ONE)
        .bind(admin_id) // $1: the admin views their own triage result
        .bind(&id) // $2
        .fetch_optional(&state.pool)
        .await?
    else {
        return Err(ApiError::internal("request vanished after update"));
    };
    Ok(Json(request_json(&row)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(n: usize) -> String {
        "a".repeat(n)
    }

    // ── validation boundaries ──────────────────────────────────────────

    #[test]
    fn create_validation_boundaries() {
        // 1 char and exactly 200 are legal; empty and 201 are not.
        let ok = validate_request(&titles(1), "", "feature").unwrap();
        assert_eq!(ok.0, "a");
        assert_eq!(ok.2, "feature");
        let ok = validate_request(&titles(200), "", "bug").unwrap();
        assert_eq!(ok.0.chars().count(), 200);
        assert!(validate_request("", "", "feature").is_err());
        assert!(validate_request("   ", "", "feature").is_err());
        assert!(validate_request(&titles(201), "", "feature").is_err());
        // Body: exactly 20000 is legal, 20001 is not.
        assert!(validate_request("t", &"b".repeat(20000), "question").is_ok());
        assert!(validate_request("t", &"b".repeat(20001), "question").is_err());
        // Kind: the closed vocabulary only.
        assert!(validate_request("t", "", "feature").is_ok());
        assert!(validate_request("t", "", "bug").is_ok());
        assert!(validate_request("t", "", "question").is_ok());
        assert!(validate_request("t", "", "featurex").is_err());
        assert!(validate_request("t", "", "").is_err());
        // Trimming is part of validation.
        assert_eq!(validate_request("  hi  ", "  ", "feature").unwrap().0, "hi");
        assert_eq!(validate_request("hi", "  \n  ", "feature").unwrap().1, "");
        // Unicode counts by CHAR, not bytes (the CHECK does the same).
        let emoji = "🔥".repeat(100); // 100 chars, 400 bytes
        assert!(validate_request(&emoji, "", "feature").is_ok());
        assert!(validate_request(&"🔥".repeat(201), "", "feature").is_err());
    }

    // ── the full 5x5 transition matrix ─────────────────────────────────

    #[test]
    fn transition_matrix_full_5x5() {
        // Every OPEN status may go anywhere (including itself: idempotent
        // re-set). Every TERMINAL status may go nowhere.
        for from in STATUSES {
            for to in STATUSES {
                let expected = is_open_status(from);
                assert_eq!(
                    can_transition(from, to),
                    expected,
                    "{from} -> {to} expected {expected}"
                );
            }
        }
        // Spot checks a reader expects.
        assert!(can_transition("pending", "in_progress"));
        assert!(can_transition("accepted", "done"));
        assert!(!can_transition("done", "done")); // denied: terminal
        assert!(!can_transition("declined", "pending")); // denied
        assert!(!can_transition("done", "in_progress"));
        assert!(!can_transition("declined", "declined"));
        // Unknown targets are never transitions.
        assert!(!can_transition("pending", "bogus"));
    }

    // ── per-user open-count guard ──────────────────────────────────────

    #[test]
    fn open_count_guard() {
        assert_eq!(open_count_error(0), None);
        assert_eq!(open_count_error(4), None);
        // At the cap the next create is a 409 naming the count.
        let err = open_count_error(5).expect("cap reached");
        assert_eq!(err, "you already have 5 open requests");
        assert!(open_count_error(9).is_some());
    }
}
