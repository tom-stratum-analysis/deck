//! C7a: SCIM v2 Users provisioning — the account directory for enterprise
//! IdPs (Entra ID, Okta, ...).
//!
//! Enabled ONLY when `DECK_SCIM_TOKEN` is set (config); otherwise the whole
//! `/scim` tree 404s. Auth is `Authorization: Bearer <token>` compared in
//! constant time; failure is a 401 with a SCIM-shaped error body (not the
//! Deck API error shape — SCIM clients parse this).
//!
//! POLICY DECISIONS (commented per spec)
//! - SCIM `DELETE` = DEACTIVATE, never hard-delete. Deleting a user row
//!   would orphan their messages, file ownership, and audit trail; the
//!   account stays, disabled exactly like an admin deactivation (sessions
//!   and WS connections revoked).
//! - `sso_subject` for SCIM-created users is a fresh Deck-generated UUID:
//!   in v1 we do NOT trust an external IdP-supplied id as the account's
//!   cross-system identity (there is no way to verify it is stable and
//!   unique to the same human across IdP reinstalls).
//! - A supplied `password` sets `must_change_password=true` (the human
//!   must choose their own on first login); an absent one stores an
//!   un-guessable random hash so password login is impossible until set.

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::Response;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::auth;
use crate::db;
use crate::validate;

const SCIM_USER_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:1.0:User";
const SCIM_LIST_SCHEMA: &str = "urn:ietf:params:scim:schemas:core:1.0:ListResponse";
const SCIM_ERROR_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:Error";

/// SCIM error body: `{schemas, status, detail, scimType?}`.
fn scim_error(status: StatusCode, detail: impl Into<String>, scim_type: Option<&str>) -> Response {
    let mut body = json!({
        "schemas": [SCIM_ERROR_SCHEMA],
        "status": status.as_str(),
        "detail": detail.into(),
    });
    if let Some(t) = scim_type {
        body["scimType"] = json!(t);
    }
    (status, Json(body)).into_response()
}

/// Map a Deck-internal failure to an opaque SCIM 500 (the detail is never
/// echoed — it can carry SQL/paths).
fn scim_internal(_e: &ApiError) -> Response {
    scim_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal server error",
        None,
    )
}

/// SCIM bearer-token check: constant-time compare (subtle) — a timing
/// side channel on an admin-facing token is not worth accepting.
fn scim_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(expected) = &state.sso.scim_token else {
        return false;
    };
    let Some(presented) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
    else {
        return false;
    };
    let a = expected.as_bytes();
    let b = presented.as_bytes();
    // `ct_eq` is constant-time in the value and returns a zero mask for
    // length mismatches (subtle's documented behavior).
    bool::from(a.ct_eq(b))
}

/// The gate shared by every /scim handler: SCIM off -> plain 404 (no
/// feature probing); bad token -> SCIM-shaped 401.
fn scim_gate(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if state.sso.scim_token.is_none() {
        return Err((StatusCode::NOT_FOUND, Json(json!({ "error": "not found" }))).into_response());
    }
    if !scim_authorized(state, headers) {
        return Err(scim_error(
            StatusCode::UNAUTHORIZED,
            "invalid credentials",
            Some("invalidCredentials"),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// SCIM User representation
// ---------------------------------------------------------------------------

/// A SCIM v2 User resource (input AND output shape).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScimUser {
    #[serde(default)]
    pub schemas: Vec<String>,
    /// Deck user id (assigned by Deck on create; ignored on input).
    ///
    /// Per SCIM (RFC 7643) the Service Provider assigns `id`; provisioning
    /// clients never send it, so it must deserialize from an absent field.
    #[serde(default)]
    pub id: String,
    /// The account email.
    pub user_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<ScimName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emails: Vec<ScimEmail>,
    #[serde(default = "default_true")]
    pub active: bool,
    /// Input only: an initial password (never serialized back out).
    #[serde(default, skip_serializing)]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<ScimMeta>,
    /// Deck role: 'member' or 'admin' (vendor extension).
    #[serde(default = "default_role")]
    pub deck_role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ScimName {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScimEmail {
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "type")]
    pub typ: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScimMeta {
    pub resource_type: String,
    /// RFC 3339 timestamps.
    pub created: String,
    pub last_modified: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScimListResponse {
    pub schemas: Vec<&'static str>,
    pub total_results: i64,
    pub start_index: u32,
    pub items: Vec<ScimUser>,
}

fn default_true() -> bool {
    true
}

fn default_role() -> String {
    "member".to_string()
}

/// The stored row behind a SCIM User.
#[derive(Debug, sqlx::FromRow)]
struct UserRow {
    id: Uuid,
    email: String,
    display_name: String,
    role: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    disabled_at: Option<DateTime<Utc>>,
}

async fn fetch_row(pool: &sqlx::PgPool, id: Uuid) -> Option<UserRow> {
    sqlx::query_as(
        "SELECT id, email, display_name, role, created_at, updated_at,
                disabled_at
         FROM users WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// Number of active (non-deactivated) admins — the last-admin guard used
/// by create/patch/delete (the admin console has the same rule).
async fn active_admin_count(pool: &sqlx::PgPool) -> Result<i64, Response> {
    sqlx::query_scalar("SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL")
        .fetch_one(pool)
        .await
        .map_err(|e| scim_internal(&e.into()))
}

/// Split a display name into SCIM givenName/familyName: first word is the
/// given name, the remaining words are the family name (single-word names
/// have no family part).
fn split_name(display_name: &str) -> (Option<String>, Option<String>) {
    let words: Vec<&str> = display_name.split_whitespace().collect();
    match words.len() {
        0 => (None, None),
        1 => (Some(words[0].to_string()), None),
        _ => (Some(words[0].to_string()), Some(words[1..].join(" "))),
    }
}

fn to_scim_user(row: &UserRow) -> ScimUser {
    let (given_name, family_name) = split_name(&row.display_name);
    ScimUser {
        schemas: vec![SCIM_USER_SCHEMA.to_string()],
        id: row.id.to_string(),
        user_name: row.email.clone(),
        name: if given_name.is_none() && family_name.is_none() {
            None
        } else {
            Some(ScimName {
                given_name,
                family_name,
            })
        },
        display_name: Some(row.display_name.clone()),
        emails: vec![ScimEmail {
            value: row.email.clone(),
            primary: Some(true),
            typ: Some("work".to_string()),
        }],
        active: row.disabled_at.is_none(),
        password: None,
        meta: Some(ScimMeta {
            resource_type: "User".to_string(),
            created: row
                .created_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            last_modified: row
                .updated_at
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        }),
        deck_role: row.role.clone(),
    }
}

fn valid_role(role: &str) -> bool {
    role == "member" || role == "admin"
}

/// Deactivate exactly like the admin console does: stamp disabled_at,
/// revoke every refresh token, drop in-memory access tokens, and
/// force-close the user's live WS connections.
async fn deactivate(state: &AppState, user_id: Uuid) -> Result<(), ApiError> {
    sqlx::query("UPDATE users SET disabled_at = now(), updated_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    auth::revoke_all_for_user(&state.pool, user_id)
        .await
        .map_err(ApiError::internal)?;
    state.sessions.revoke_user(user_id);
    state.hub.remove_user(user_id);
    Ok(())
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ListQuery {
    start_index: Option<u32>,
    count: Option<u32>,
}

/// GET /scim/v2/Users — paged directory listing (1-based startIndex).
pub async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Err(resp) = scim_gate(&state, &headers) {
        return resp;
    }
    let start_index = q.start_index.unwrap_or(1).max(1);
    let count = q.count.unwrap_or(100).clamp(1, 1000);
    let total: Result<i64, ApiError> = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&state.pool)
        .await
        .map_err(Into::into);
    let rows: Result<Vec<UserRow>, ApiError> = sqlx::query_as(
        "SELECT id, email, display_name, role, created_at, updated_at,
                disabled_at
         FROM users ORDER BY created_at, id
         LIMIT $1 OFFSET $2",
    )
    .bind(i64::from(count))
    .bind(i64::from(start_index) - 1)
    .fetch_all(&state.pool)
    .await
    .map_err(Into::into);
    let (Ok(total), Ok(rows)) = (total, rows) else {
        return scim_internal(&ApiError::internal(""));
    };
    let items = rows.iter().map(to_scim_user).collect();
    Json(ScimListResponse {
        schemas: vec![SCIM_LIST_SCHEMA],
        total_results: total,
        start_index,
        items,
    })
    .into_response()
}

/// GET /scim/v2/Users/{id}
pub async fn get_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(resp) = scim_gate(&state, &headers) {
        return resp;
    }
    match fetch_row(&state.pool, id).await {
        Some(row) => Json(to_scim_user(&row)).into_response(),
        None => scim_error(StatusCode::NOT_FOUND, "user not found", None),
    }
}

/// POST /scim/v2/Users — create (201 + Location).
pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ScimUser>,
) -> Response {
    if let Err(resp) = scim_gate(&state, &headers) {
        return resp;
    }
    // userName (the email) is the only required field; name OR displayName
    // must also be present.
    let email = body.user_name.trim().to_string();
    if email.is_empty() {
        return scim_error(
            StatusCode::BAD_REQUEST,
            "userName is required",
            Some("invalidValue"),
        );
    }
    if let Err(e) = validate::email(&email) {
        return scim_error(
            StatusCode::BAD_REQUEST,
            format!("userName is not a valid email: {e}"),
            Some("invalidValue"),
        );
    }
    let display_name = match (&body.display_name, &body.name) {
        (Some(dn), _) if !dn.trim().is_empty() => dn.trim().to_string(),
        (None, Some(name)) => {
            let mut dn = name.given_name.clone().unwrap_or_default();
            if let Some(family) = &name.family_name {
                if !dn.is_empty() {
                    dn.push(' ');
                }
                dn.push_str(family);
            }
            if dn.trim().is_empty() {
                return scim_error(
                    StatusCode::BAD_REQUEST,
                    "displayName or a non-empty name is required",
                    Some("invalidValue"),
                );
            }
            dn
        }
        _ => {
            return scim_error(
                StatusCode::BAD_REQUEST,
                "displayName or a non-empty name is required",
                Some("invalidValue"),
            )
        }
    };
    if display_name.chars().count() > 100 {
        return scim_error(
            StatusCode::BAD_REQUEST,
            "displayName must be 1..=100 chars",
            Some("invalidValue"),
        );
    }
    let role = body.deck_role.trim().to_string();
    if !valid_role(&role) {
        return scim_error(
            StatusCode::BAD_REQUEST,
            "deckRole must be 'member' or 'admin'",
            Some("invalidValue"),
        );
    }
    // Password policy (see module docs): supplied = must change on first
    // login; absent = un-guessable random hash.
    let (password_hash, must_change) = match &body.password {
        Some(pw) if pw.chars().count() >= 8 => (
            match auth::hash_password(pw) {
                Ok(h) => h,
                Err(_) => {
                    return scim_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not hash password",
                        None,
                    )
                }
            },
            true,
        ),
        Some(_) => {
            return scim_error(
                StatusCode::BAD_REQUEST,
                "password must be at least 8 characters",
                Some("tooShort"),
            )
        }
        None => {
            let random: [u8; 32] = rand::random();
            let secret: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let hash = match auth::hash_password(&secret) {
                Ok(h) => h,
                Err(_) => return scim_internal(&ApiError::internal("")),
            };
            (hash, false)
        }
    };
    // Pre-check the one case where create-then-deactivate would strand the
    // company (no active admin left): reject BEFORE creating anything.
    let active = body.active;
    if !active && role == "admin" {
        let active_admins = match active_admin_count(&state.pool).await {
            Ok(n) => n,
            Err(resp) => return resp,
        };
        if active_admins == 0 {
            return scim_error(
                StatusCode::CONFLICT,
                "cannot create an inactive admin when no other active admin exists",
                Some("uniquenessViolation"),
            );
        }
    }
    let sso_subject = Uuid::new_v4();
    // v1: SCIM-created accounts carry a Deck-generated subject; we do not
    // trust an external IdP-supplied id as the cross-system identity (see
    // module docs).
    let user_id = match db::create_user_with_core_membership(
        &state.pool,
        &email,
        &display_name,
        &password_hash,
        &role,
        must_change,
        "scim",
        Some(&sso_subject.to_string()),
    )
    .await
    {
        Ok(id) => id,
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            return scim_error(
                StatusCode::CONFLICT,
                "a user with this userName already exists",
                Some("uniquenessViolation"),
            );
        }
        Err(e) => return scim_internal(&e.into()),
    };
    let general = match crate::auth_api::ensure_general_channel(&state.pool).await {
        Ok(g) => g,
        Err(e) => return scim_internal(&e),
    };
    if let Err(e) = sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(general)
        .bind(user_id)
        .execute(&state.pool)
        .await
    {
        return scim_internal(&e.into());
    }
    if !active {
        // Create-then-deactivate (the pre-check above guarantees this
        // cannot strand the company with zero active admins).
        if let Err(e) = deactivate(&state, user_id).await {
            return scim_internal(&e);
        }
    }
    // C7b: audit (best-effort — no surrounding transaction). The SCIM
    // caller is the IdP, not a Deck account: actor_id/email stay NULL and
    // the source marks the row 'scim'. No password values are recorded.
    crate::audit::record_best_effort(
        &state.pool,
        &crate::audit::AuditEvent {
            actor_id: None,
            source: crate::audit::ActorSource::Scim,
            actor_email: None,
            action: crate::audit::AuditAction::SCIM_CREATE,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({ "email": email, "role": role, "active": active }),
        },
    )
    .await;
    let Some(row) = fetch_row(&state.pool, user_id).await else {
        return scim_internal(&ApiError::internal(""));
    };
    let location = format!("/scim/v2/Users/{}", row.id);
    (
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(to_scim_user(&row)),
    )
        .into_response()
}

#[derive(Deserialize)]
struct PatchOp {
    #[serde(default = "default_op")]
    op: String,
    path: Option<String>,
    value: Option<Value>,
}

#[derive(Deserialize)]
pub struct PatchBody {
    ops: Vec<PatchOp>,
}

fn default_op() -> String {
    "replace".to_string()
}

/// Extract the target email from a PATCH value for an emails path: either
/// a plain string or an object with a `value` field.
fn email_from_value(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Object(m) => m.get("value").and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

/// PATCH /scim/v2/Users/{id} — `replace` ops only.
///
/// Supported paths: `active` (bool), `displayName` (string),
/// `emails[0].value` / `emails[0]` (string or {value}), `password`
/// (string, 8+ chars), `deckRole` (member|admin).
pub async fn patch_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<PatchBody>,
) -> Response {
    if let Err(resp) = scim_gate(&state, &headers) {
        return resp;
    }
    let Some(mut row) = fetch_row(&state.pool, id).await else {
        return scim_error(StatusCode::NOT_FOUND, "user not found", None);
    };
    if body.ops.is_empty() {
        return scim_error(StatusCode::BAD_REQUEST, "no ops provided", Some("noTarget"));
    }
    for op in &body.ops {
        if op.op != "replace" {
            return scim_error(
                StatusCode::BAD_REQUEST,
                format!("only 'replace' operations are supported, got {:?}", op.op),
                Some("invalidValue"),
            );
        }
        let Some(path) = &op.path else {
            return scim_error(
                StatusCode::BAD_REQUEST,
                "each op requires a path",
                Some("noTarget"),
            );
        };
        let Some(value) = &op.value else {
            return scim_error(
                StatusCode::BAD_REQUEST,
                format!("op on {path} requires a value"),
                Some("invalidValue"),
            );
        };
        let err = match path.as_str() {
            "active" => {
                let Some(active) = value.as_bool() else {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "active must be a boolean",
                        Some("invalidValue"),
                    );
                };
                if !active {
                    // Deactivate (never hard-delete — see module docs).
                    if row.disabled_at.is_none() {
                        // Never strand the company with zero active admins
                        // (same rule as the admin console).
                        if row.role == "admin" {
                            let active_admins = match active_admin_count(&state.pool).await {
                                Ok(n) => n,
                                Err(resp) => return resp,
                            };
                            if active_admins <= 1 {
                                return scim_error(
                                    StatusCode::CONFLICT,
                                    "cannot deactivate the last active admin",
                                    Some("uniquenessViolation"),
                                );
                            }
                        }
                        if let Err(e) = deactivate(&state, id).await {
                            return scim_internal(&e);
                        }
                    }
                } else {
                    // Enable: clear disabled_at (no-op when already active).
                    let res = sqlx::query(
                        "UPDATE users SET disabled_at = NULL, updated_at = now()
                         WHERE id = $1 AND disabled_at IS NOT NULL",
                    )
                    .bind(id)
                    .execute(&state.pool)
                    .await
                    .map_err(|e| e.into());
                    if let Err(e) = res {
                        return scim_internal(&e);
                    }
                }
                Ok(())
            }
            "displayName" => {
                let Some(name) = value.as_str() else {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "displayName must be a string",
                        Some("invalidValue"),
                    );
                };
                let name = name.trim();
                if name.is_empty() || name.chars().count() > 100 {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "displayName must be 1..=100 chars",
                        Some("invalidValue"),
                    );
                }
                sqlx::query("UPDATE users SET display_name = $2, updated_at = now() WHERE id = $1")
                    .bind(id)
                    .bind(name)
                    .execute(&state.pool)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.into())
            }
            "emails[0].value" | "emails[0]" => {
                let Some(email) = email_from_value(value) else {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "emails value must be a string or an object with a value field",
                        Some("invalidValue"),
                    );
                };
                let email = email.trim().to_string();
                if let Err(e) = validate::email(&email) {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        format!("email is not valid: {e}"),
                        Some("invalidValue"),
                    );
                }
                let res = sqlx::query(
                    "UPDATE users SET email = lower($2), updated_at = now() WHERE id = $1",
                )
                .bind(id)
                .bind(&email)
                .execute(&state.pool)
                .await;
                match res {
                    Ok(_) => Ok(()),
                    Err(e)
                        if matches!(
                            &e,
                            sqlx::Error::Database(d) if d.is_unique_violation()
                        ) =>
                    {
                        return scim_error(
                            StatusCode::CONFLICT,
                            "a user with this email already exists",
                            Some("uniquenessViolation"),
                        );
                    }
                    Err(e) => return scim_internal(&e.into()),
                }
            }
            "password" => {
                let Some(pw) = value.as_str() else {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "password must be a string",
                        Some("invalidValue"),
                    );
                };
                if pw.chars().count() < 8 {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "password must be at least 8 characters",
                        Some("tooShort"),
                    );
                }
                let hash = match auth::hash_password(pw) {
                    Ok(h) => h,
                    Err(_) => return scim_internal(&ApiError::internal("")),
                };
                // A SCIM-set password is a reset: the user must change it.
                sqlx::query(
                    "UPDATE users SET password_hash = $2, must_change_password = true, updated_at = now()
                     WHERE id = $1",
                )
                .bind(id)
                .bind(&hash)
                .execute(&state.pool)
                .await
                .map(|_| ())
                .map_err(|e| e.into())
            }
            "deckRole" => {
                let Some(new_role) = value.as_str() else {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "deckRole must be a string",
                        Some("invalidValue"),
                    );
                };
                if !valid_role(new_role) {
                    return scim_error(
                        StatusCode::BAD_REQUEST,
                        "deckRole must be 'member' or 'admin'",
                        Some("invalidValue"),
                    );
                }
                // Same last-active-admin guard as the admin console.
                if new_role == "member" && row.role == "admin" && row.disabled_at.is_none() {
                    let active_admins = match active_admin_count(&state.pool).await {
                        Ok(n) => n,
                        Err(resp) => return resp,
                    };
                    if active_admins <= 1 {
                        return scim_error(
                            StatusCode::CONFLICT,
                            "cannot demote the last active admin",
                            Some("uniquenessViolation"),
                        );
                    }
                }
                sqlx::query("UPDATE users SET role = $2, updated_at = now() WHERE id = $1")
                    .bind(id)
                    .bind(new_role)
                    .execute(&state.pool)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.into())
            }
            _ => {
                return scim_error(
                    StatusCode::BAD_REQUEST,
                    format!("unsupported path {path:?}"),
                    Some("noTarget"),
                )
            }
        };
        if let Err(e) = err {
            return scim_internal(&e);
        }
        // Keep the in-memory row current for later ops in the same request.
        if let Some(fresh) = fetch_row(&state.pool, id).await {
            row = fresh;
        }
    }
    // C7b: audit (best-effort). Paths are recorded, never values — a
    // password op leaves no secret in the trail.
    crate::audit::record_best_effort(
        &state.pool,
        &crate::audit::AuditEvent {
            actor_id: None,
            source: crate::audit::ActorSource::Scim,
            actor_email: None,
            action: crate::audit::AuditAction::SCIM_PATCH,
            target_type: Some("user"),
            target_id: Some(id.to_string()),
            meta: serde_json::json!({
                "paths": body
                    .ops
                    .iter()
                    .map(|op| op.path.as_deref().unwrap_or(""))
                    .collect::<Vec<_>>(),
            }),
        },
    )
    .await;
    let Some(fresh) = fetch_row(&state.pool, id).await else {
        return scim_internal(&ApiError::internal(""));
    };
    Json(to_scim_user(&fresh)).into_response()
}

/// DELETE /scim/v2/Users/{id} — INTERNAL POLICY: deactivates, never
/// hard-deletes (see module docs). Idempotent: an already-disabled user
/// still gets 204.
pub async fn delete_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(resp) = scim_gate(&state, &headers) {
        return resp;
    }
    let Some(row) = fetch_row(&state.pool, id).await else {
        return scim_error(StatusCode::NOT_FOUND, "user not found", None);
    };
    if row.disabled_at.is_none() {
        if row.role == "admin" {
            let active_admins = match active_admin_count(&state.pool).await {
                Ok(n) => n,
                Err(resp) => return resp,
            };
            if active_admins <= 1 {
                return scim_error(
                    StatusCode::CONFLICT,
                    "cannot deactivate the last active admin",
                    Some("uniquenessViolation"),
                );
            }
        }
        if let Err(e) = deactivate(&state, id).await {
            return scim_internal(&e);
        }
        // C7b: audit (best-effort) — only when this call actually
        // deactivated something (idempotent no-ops are not audited).
        crate::audit::record_best_effort(
            &state.pool,
            &crate::audit::AuditEvent {
                actor_id: None,
                source: crate::audit::ActorSource::Scim,
                actor_email: None,
                action: crate::audit::AuditAction::SCIM_DELETE,
                target_type: Some("user"),
                target_id: Some(id.to_string()),
                meta: serde_json::json!({ "role": row.role }),
            },
        )
        .await;
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_user() -> ScimUser {
        ScimUser {
            schemas: vec![SCIM_USER_SCHEMA.to_string()],
            id: "00000000-0000-4000-8000-000000000001".to_string(),
            user_name: "user@example.com".to_string(),
            name: Some(ScimName {
                given_name: Some("Ada".to_string()),
                family_name: Some("Lovelace".to_string()),
            }),
            display_name: Some("Ada Lovelace".to_string()),
            emails: vec![ScimEmail {
                value: "user@example.com".to_string(),
                primary: Some(true),
                typ: Some("work".to_string()),
            }],
            active: true,
            password: None,
            meta: Some(ScimMeta {
                resource_type: "User".to_string(),
                created: "2026-01-01T00:00:00Z".to_string(),
                last_modified: "2026-02-01T00:00:00Z".to_string(),
            }),
            deck_role: "member".to_string(),
        }
    }

    /// Full SCIM User serde round-trip (every field, camelCase).
    #[test]
    fn user_serde_round_trip() {
        let u = sample_user();
        let v: Value = serde_json::to_value(&u).expect("serialize");
        assert_eq!(v["schemas"][0], SCIM_USER_SCHEMA);
        assert_eq!(v["userName"], "user@example.com");
        assert_eq!(v["name"]["givenName"], "Ada");
        assert_eq!(v["name"]["familyName"], "Lovelace");
        assert_eq!(v["emails"][0]["primary"], true);
        assert_eq!(v["meta"]["resourceType"], "User");
        assert_eq!(v["deckRole"], "member");
        // password is never serialized, even when set.
        let mut with_pw = u.clone();
        with_pw.password = Some("secret".to_string());
        let v: Value = serde_json::to_value(&with_pw).expect("serialize");
        assert!(v.get("password").is_none());

        let back: ScimUser = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, u);
    }

    /// Deserialization defaults: active=true, deckRole=member, id="" when
    /// absent (SCIM clients never send `id` on create — the server assigns it).
    #[test]
    fn user_deserialize_defaults() {
        let raw: Value = json!({
            "schemas": [SCIM_USER_SCHEMA],
            "userName": "u@example.com",
            "displayName": "U"
        });
        let u: ScimUser = serde_json::from_value(raw).expect("deserialize");
        assert_eq!(u.id, "");
        assert!(u.active);
        assert_eq!(u.deck_role, "member");
        assert!(u.password.is_none());
        assert!(u.name.is_none());
    }

    /// SCIM error body shape.
    #[test]
    fn error_body_shape() {
        let resp = scim_error(
            StatusCode::CONFLICT,
            "a user with this userName already exists",
            Some("uniquenessViolation"),
        );
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .expect("content type set");
        assert!(body.starts_with("application/json"), "{body}");
    }

    /// The SCIM User JSON has the exact camelCase field names IdPs expect.
    #[test]
    fn user_json_field_names() {
        let v: Value = serde_json::to_value(sample_user()).expect("serialize");
        for key in [
            "schemas",
            "id",
            "userName",
            "name",
            "displayName",
            "emails",
            "active",
            "meta",
            "deckRole",
        ] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
    }

    /// ListResponse shape.
    #[test]
    fn list_response_shape() {
        let v: Value = serde_json::to_value(ScimListResponse {
            schemas: vec![SCIM_LIST_SCHEMA],
            total_results: 2,
            start_index: 1,
            items: vec![sample_user()],
        })
        .expect("serialize");
        assert_eq!(v["schemas"][0], SCIM_LIST_SCHEMA);
        assert_eq!(v["totalResults"], 2);
        assert_eq!(v["startIndex"], 1);
        assert_eq!(v["items"][0]["userName"], "user@example.com");
    }

    #[test]
    fn split_name_cases() {
        assert_eq!(
            split_name("Ada Lovelace"),
            (Some("Ada".into()), Some("Lovelace".into()))
        );
        assert_eq!(
            split_name("Mary Jane Watson"),
            (Some("Mary".into()), Some("Jane Watson".into()))
        );
        assert_eq!(split_name("Plato"), (Some("Plato".into()), None));
        assert_eq!(split_name(""), (None, None));
    }
}
