//! Admin console API (C6): user management (search / invite / deactivate /
//! enable / role), password change, team + channel creation, and company
//! settings.
//!
//! Every /admin route requires a valid Bearer token whose user has role
//! 'admin' (401 without a session, 403 otherwise) — see `admin_user`.

use std::collections::HashSet;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use rand::Rng;

use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction, AuditEvent};
use crate::auth;
use crate::auth_api::TokenResponse;
use crate::bearer::Bearer;
use crate::db;
use crate::validate;

/// Resolve the presenting Bearer token and verify admin role.
/// Returns the admin's user id + email (C7b: both are needed as the actor
/// for the audit rows the admin endpoints write).
pub(crate) async fn admin_user(state: &AppState, token: &str) -> Result<(Uuid, String), ApiError> {
    let user_id = state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;
    let (role, email): (String, String) =
        match sqlx::query_as("SELECT role, email FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.pool)
            .await?
        {
            Some(row) => row,
            None => return Err(ApiError::unauthorized("user not found")),
        };
    match role.as_str() {
        "admin" => Ok((user_id, email)),
        _ => Err(ApiError::forbidden("admin role required")),
    }
}

fn valid_role(role: &str) -> bool {
    role == "member" || role == "admin"
}

// ── users ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct AdminUserListParams {
    /// Case-insensitive substring match on email or display_name; empty =
    /// all users (the list is capped at 200 rows, newest first).
    #[serde(default)]
    pub q: Option<String>,
}

/// One admin user-list row (see the SELECT in `list_users_admin`).
type AdminUserRow = (
    Uuid,
    String,
    String,
    String,
    Option<DateTime<Utc>>,
    bool,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
    bool,
    i64,
);

/// GET /admin/users?q=
pub async fn list_users_admin(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(params): Query<AdminUserListParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    let q = params.q.unwrap_or_default();
    let rows: Vec<AdminUserRow> = sqlx::query_as(
        "SELECT u.id, u.email, u.display_name, u.role, u.disabled_at,
                u.must_change_password, u.last_login_at, u.created_at,
                u.is_bot,
                (SELECT count(*) FROM memberships m WHERE m.user_id = u.id)
         FROM users u
         WHERE lower(u.email) LIKE '%' || lower($1) || '%'
            OR lower(u.display_name) LIKE '%' || lower($1) || '%'
         ORDER BY u.created_at DESC, u.email
         LIMIT 200",
    )
    .bind(&q)
    .fetch_all(&state.pool)
    .await?;
    let users = rows
        .into_iter()
        .map(|r| {
            serde_json::json!({
                "id": r.0,
                "email": r.1,
                "display_name": r.2,
                "role": r.3,
                "disabled_at": r.4,
                "must_change_password": r.5,
                "last_login_at": r.6,
                "created_at": r.7,
                "is_bot": r.8,
                "member_count": r.9,
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({ "users": users })))
}

#[derive(Deserialize)]
pub struct InviteBody {
    pub email: String,
    pub display_name: String,
    #[serde(default)]
    pub role: Option<String>,
}

/// A random 16-char temporary password (invite flow, C6). Unambiguous
/// alphabet (no 0/O/1/I/l) so it can be read off a screen.
fn random_temp_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    (0..16)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// POST /admin/users — invite: create a user with a random 16-char temp
/// password (must_change_password=true). The password is returned ONCE in
/// this response; it is stored only as an argon2id hash.
pub async fn invite_user(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<InviteBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let email = body.email.trim().to_string();
    validate::email(&email).map_err(ApiError::bad_request)?;
    let display_name = body.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 100 {
        return Err(ApiError::bad_request("display_name must be 1..=100 chars"));
    }
    let role = body.role.as_deref().unwrap_or("member");
    if !valid_role(role) {
        return Err(ApiError::bad_request("role must be 'member' or 'admin'"));
    }

    let temp_password = random_temp_password();
    let password_hash = auth::hash_password(&temp_password).map_err(ApiError::internal)?;
    let user_id = match db::create_user_with_core_membership(
        &state.pool,
        &email,
        display_name,
        &password_hash,
        role,
        true,
        "password",
        None,
    )
    .await
    {
        Ok(id) => id,
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            return Err(ApiError::conflict(
                "an account with this email already exists",
            ));
        }
        Err(e) => return Err(e.into()),
    };
    // Invited users start in the company-wide 'general' channel, like
    // self-registered ones.
    let general = crate::auth_api::ensure_general_channel(&state.pool).await?;
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(general)
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    // C7b: audit (best-effort — no surrounding transaction). The temp
    // password is deliberately NOT part of the meta.
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::USER_INVITED,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({ "email": email, "role": role }),
        },
    )
    .await;

    let user = crate::auth_api::fetch_user(&state.pool, user_id).await?;
    Ok(Json(serde_json::json!({
        "user": user,
        "temp_password": temp_password,
    })))
}

/// POST /admin/users/:id/deactivate — 204. Sets disabled_at, revokes ALL
/// refresh tokens + in-memory access tokens, and force-closes every live
/// WS connection of the user (close 4403, see hub::remove_user).
pub async fn deactivate_user(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(user_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let target: Option<(String, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT role, disabled_at FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some((role, disabled_at)) = target else {
        return Err(ApiError::not_found("user not found"));
    };
    if disabled_at.is_some() {
        return Err(ApiError::conflict("user is already disabled"));
    }
    // Never strand the company with zero active admins.
    if role == "admin" {
        let active_admins: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
        )
        .fetch_one(&state.pool)
        .await?;
        if active_admins <= 1 {
            return Err(ApiError::conflict(
                "cannot deactivate the last active admin",
            ));
        }
    }
    sqlx::query("UPDATE users SET disabled_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    auth::revoke_all_for_user(&state.pool, user_id)
        .await
        .map_err(ApiError::internal)?;
    state.sessions.revoke_user(user_id);
    state.hub.remove_user(user_id);
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::USER_DEACTIVATED,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({ "role": role }),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /admin/users/:id/enable — 204. Clears disabled_at (the
/// must_change_password flow is separate and untouched).
pub async fn enable_user(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(user_id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let result = sqlx::query(
        "UPDATE users SET disabled_at = NULL WHERE id = $1 AND disabled_at IS NOT NULL",
    )
    .bind(user_id)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::not_found("user not found"));
    }
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::USER_ENABLED,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({}),
        },
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct RoleBody {
    pub role: String,
}

/// POST /admin/users/:id/role — promote/demote. Demoting the last active
/// admin is rejected (409).
pub async fn set_user_role(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(user_id): Path<Uuid>,
    Json(body): Json<RoleBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    if !valid_role(&body.role) {
        return Err(ApiError::bad_request("role must be 'member' or 'admin'"));
    }
    let (current_role, disabled_at): (String, Option<DateTime<Utc>>) =
        match sqlx::query_as("SELECT role, disabled_at FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.pool)
            .await?
        {
            Some(row) => row,
            None => return Err(ApiError::not_found("user not found")),
        };
    if body.role == "member" && current_role == "admin" && disabled_at.is_none() {
        let active_admins: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM users WHERE role = 'admin' AND disabled_at IS NULL",
        )
        .fetch_one(&state.pool)
        .await?;
        if active_admins <= 1 {
            return Err(ApiError::conflict("cannot demote the last active admin"));
        }
    }
    sqlx::query("UPDATE users SET role = $2 WHERE id = $1")
        .bind(user_id)
        .bind(&body.role)
        .execute(&state.pool)
        .await?;
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::USER_ROLE_CHANGED,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({ "old": current_role, "new": body.role }),
        },
    )
    .await;
    Ok(Json(
        serde_json::json!({ "id": user_id, "role": body.role }),
    ))
}

/// POST /me/password — change the presenting user's password (works for
/// non-admins too; it lives here next to the other account flow).
/// Sets must_change_password=false and revokes ALL sessions (access +
/// refresh) except the presenting client, which receives a fresh token
/// pair to swap into.
#[derive(Deserialize)]
pub struct ChangePasswordBody {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<ChangePasswordBody>,
) -> Result<Json<TokenResponse>, ApiError> {
    let user_id = state
        .sessions
        .lookup(&token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))?;
    if body.new_password.chars().count() < 8 {
        return Err(ApiError::bad_request(
            "new password must be at least 8 characters long",
        ));
    }
    let stored: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(&state.pool)
            .await?;
    let Some(stored_hash) = stored else {
        return Err(ApiError::unauthorized("user not found"));
    };
    let ok = auth::verify_password(&body.current_password, &stored_hash)
        .map_err(|_| ApiError::unauthorized("current password is incorrect"))?;
    if !ok {
        return Err(ApiError::unauthorized("current password is incorrect"));
    }
    let new_hash = auth::hash_password(&body.new_password).map_err(ApiError::internal)?;
    sqlx::query("UPDATE users SET password_hash = $2, must_change_password = false WHERE id = $1")
        .bind(user_id)
        .bind(&new_hash)
        .execute(&state.pool)
        .await?;
    // Rotate everything out, then issue the presenting client its new pair.
    auth::revoke_all_for_user(&state.pool, user_id)
        .await
        .map_err(ApiError::internal)?;
    state.sessions.revoke_user(user_id);
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(user_id),
            source: ActorSource::User,
            actor_email: None,
            action: AuditAction::PASSWORD_CHANGED,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({}),
        },
    )
    .await;
    Ok(Json(
        crate::auth_api::token_response(&state, user_id).await?,
    ))
}

// ── teams ──────────────────────────────────────────────────────────────────

/// GET /admin/teams — list with member counts.
pub async fn list_teams(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT t.id, t.name, (SELECT count(*) FROM memberships m WHERE m.team_id = t.id)
         FROM teams t ORDER BY t.name COLLATE \"C\", t.id",
    )
    .fetch_all(&state.pool)
    .await?;
    let teams = rows
        .into_iter()
        .map(|(id, name, count)| serde_json::json!({ "id": id, "name": name, "member_count": count }))
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({ "teams": teams })))
}

#[derive(Deserialize)]
pub struct CreateTeamBody {
    pub name: String,
    pub member_ids: Vec<Uuid>,
    /// Team-admin ids; must be a subset of `member_ids`.
    #[serde(default)]
    pub admin_ids: Vec<Uuid>,
}

/// POST /admin/teams — create a team + memberships in one transaction.
pub async fn create_team(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<CreateTeamBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request("name must be 1..=100 chars"));
    }
    // De-duplicate member ids, keeping first-seen order.
    let mut member_ids: Vec<Uuid> = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    for id in &body.member_ids {
        if seen.insert(*id) {
            member_ids.push(*id);
        }
    }
    if member_ids.is_empty() {
        return Err(ApiError::bad_request("a team needs at least one member"));
    }
    for admin_id in &body.admin_ids {
        if !member_ids.contains(admin_id) {
            return Err(ApiError::bad_request(
                "admin_ids must be a subset of member_ids",
            ));
        }
    }
    let known: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = ANY($1)")
        .bind(&member_ids)
        .fetch_one(&state.pool)
        .await?;
    if known != member_ids.len() as i64 {
        return Err(ApiError::not_found(
            "one or more member_ids do not reference a user",
        ));
    }
    let admin_set: HashSet<Uuid> = body.admin_ids.into_iter().collect();

    let mut tx = state.pool.begin().await?;
    let team_id: Uuid =
        match sqlx::query_scalar("INSERT INTO teams (name) VALUES ($1) RETURNING id")
            .bind(name)
            .fetch_one(&mut *tx)
            .await
        {
            Ok(id) => id,
            Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
                return Err(ApiError::conflict("a team with this name already exists"));
            }
            Err(e) => return Err(e.into()),
        };
    for member_id in &member_ids {
        let role = if admin_set.contains(member_id) {
            "admin"
        } else {
            "member"
        };
        sqlx::query("INSERT INTO memberships (team_id, user_id, role) VALUES ($1, $2, $3)")
            .bind(team_id)
            .bind(member_id)
            .bind(role)
            .execute(&mut *tx)
            .await?;
    }
    // C7b: audit in the SAME transaction. If the audit INSERT fails the
    // team creation rolls back (deliberate — see the policy in audit.rs).
    audit::record_tx(
        &mut tx,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::TEAM_CREATED,
            target_type: Some("team"),
            target_id: Some(team_id.to_string()),
            meta: serde_json::json!({ "name": name, "member_count": member_ids.len() }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "team": {
                "id": team_id,
                "name": name,
                "member_count": member_ids.len(),
            }
        })),
    ))
}

// ── channels (admin) ──────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct AdminChannelBody {
    pub name: String,
    /// NULL = company-wide channel (no team).
    #[serde(default)]
    pub team_id: Option<Uuid>,
    #[serde(default)]
    pub is_private: bool,
}

/// POST /admin/channels — admin channel creation. The creator auto-joins;
/// other members join via POST /channels/:id/join (channels are joinable,
/// Slack-style — no company-wide auto-join).
pub async fn create_channel_admin(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<AdminChannelBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let name = body.name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request("name must be 1..=100 chars"));
    }
    let mut tx = state.pool.begin().await?;
    let channel_id: Uuid = match sqlx::query_scalar(
        "INSERT INTO channels (name, is_private, topic, team_id) VALUES ($1, $2, NULL, $3)
         RETURNING id",
    )
    .bind(name)
    .bind(body.is_private)
    .bind(body.team_id)
    .fetch_one(&mut *tx)
    .await
    {
        Ok(id) => id,
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            return Err(ApiError::conflict(
                "a channel with this name already exists in that scope",
            ));
        }
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_foreign_key_violation()) => {
            return Err(ApiError::bad_request(
                "team_id does not reference an existing team",
            ));
        }
        Err(e) => return Err(e.into()),
    };
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(channel_id)
        .bind(admin_id)
        .execute(&mut *tx)
        .await?;
    // C7b: audit in the SAME transaction (deliberate — see audit.rs policy).
    audit::record_tx(
        &mut tx,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::CHANNEL_CREATED,
            target_type: Some("channel"),
            target_id: Some(channel_id.to_string()),
            meta: serde_json::json!({ "name": name, "is_private": body.is_private }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "channel": { "id": channel_id } })),
    ))
}

// ── company settings ──────────────────────────────────────────────────────

#[derive(serde::Serialize)]
pub struct CompanySettingsJson {
    pub company_name: String,
    pub registration_open: bool,
    pub max_upload_mb: i32,
    /// C7b: NULL = keep messages forever (the default).
    pub retention_days: Option<i32>,
}

/// GET /admin/settings — row 1 (seeded by migration 0008).
pub async fn get_admin_settings(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<CompanySettingsJson>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    Ok(Json(get_admin_settings_inner(&state.pool).await?))
}

#[derive(Deserialize)]
pub struct CompanySettingsBody {
    /// Omitted fields keep their current value.
    pub company_name: Option<String>,
    pub registration_open: Option<bool>,
    pub max_upload_mb: Option<i32>,
    /// Tri-state: field omitted = keep the current policy; explicit null =
    /// keep-forever; a number = the retention policy in days (1..=3650).
    #[serde(default)]
    pub retention_days: Option<Option<i32>>,
}

/// PUT /admin/settings — partial update of row 1.
pub async fn put_admin_settings(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<CompanySettingsBody>,
) -> Result<Json<CompanySettingsJson>, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let company_name = body.company_name.as_deref().map(str::trim);
    if let Some(name) = company_name {
        if name.is_empty() || name.chars().count() > 100 {
            return Err(ApiError::bad_request("company_name must be 1..=100 chars"));
        }
    }
    if let Some(mb) = body.max_upload_mb {
        if !(1..=1024).contains(&mb) {
            return Err(ApiError::bad_request("max_upload_mb must be 1..=1024"));
        }
    }
    if let Some(Some(days)) = &body.retention_days {
        if !(1..=3650).contains(days) {
            return Err(ApiError::bad_request(
                "retention_days must be 1..=3650 (null = keep forever)",
            ));
        }
    }
    sqlx::query(
        "UPDATE company_settings
         SET company_name = COALESCE($1, company_name),
             registration_open = COALESCE($2, registration_open),
             max_upload_mb = COALESCE($3, max_upload_mb),
             retention_days = CASE
                 WHEN $4 THEN retention_days
                 WHEN $5 IS NULL THEN NULL
                 ELSE $5
             END,
             updated_at = now()
         WHERE id = 1",
    )
    .bind(body.company_name.as_deref())
    .bind(body.registration_open)
    .bind(body.max_upload_mb)
    .bind(body.retention_days.is_none())
    .bind(body.retention_days.unwrap_or(None))
    .execute(&state.pool)
    .await?;
    // C7b: audit which fields changed (best-effort — no tx here).
    let mut fields: Vec<&str> = Vec::new();
    if body.company_name.is_some() {
        fields.push("company_name");
    }
    if body.registration_open.is_some() {
        fields.push("registration_open");
    }
    if body.max_upload_mb.is_some() {
        fields.push("max_upload_mb");
    }
    if body.retention_days.is_some() {
        fields.push("retention_days");
    }
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::SETTINGS_CHANGED,
            target_type: Some("company_settings"),
            target_id: None,
            meta: serde_json::json!({ "fields": fields }),
        },
    )
    .await;
    get_admin_settings_inner(&state.pool).await.map(Json)
}

/// Shared read for GET/PUT (kept private; the handlers carry the auth).
async fn get_admin_settings_inner(pool: &sqlx::PgPool) -> Result<CompanySettingsJson, ApiError> {
    let (company_name, registration_open, max_upload_mb, retention_days): (
        String,
        bool,
        i32,
        Option<i32>,
    ) = sqlx::query_as(
        "SELECT company_name, registration_open, max_upload_mb, retention_days
             FROM company_settings WHERE id = 1",
    )
    .fetch_one(pool)
    .await?;
    Ok(CompanySettingsJson {
        company_name,
        registration_open,
        max_upload_mb,
        retention_days,
    })
}
