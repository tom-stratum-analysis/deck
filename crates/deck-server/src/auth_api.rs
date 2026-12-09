//! Auth endpoints: register / login / refresh / logout / me.
//!
//! Registration (C6): gated by `company_settings.registration_open` (the
//! admin console's company settings) — 403 'registration is closed' when
//! off. Bootstrap seam: an account whose email matches `DECK_ADMIN_EMAIL`
//! (case-insensitive) self-registers with the admin role; all other
//! registrations land as members. Once registration is closed, new users
//! arrive via admin invites (see `admin`).

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction, AuditEvent};
use crate::auth;
use crate::bearer::Bearer;
use crate::db;
use crate::validate;

/// The user JSON shape returned by the auth endpoints and GET /me.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserJson {
    pub id: Uuid,
    pub email: String,
    pub display_name: String,
    /// C6: 'member' or 'admin' (drives the web admin rail).
    pub role: String,
    /// C6: true until the first password change (admin-invited accounts).
    pub must_change_password: bool,
    /// C9: true for bot identities (web renders a BOT badge; bots can
    /// never log in, so this field never matters to their own session).
    #[serde(default)]
    pub is_bot: bool,
}

#[derive(Serialize)]
pub struct TokenResponse {
    access_token: String,
    refresh_token: String,
    user: UserJson,
}

impl TokenResponse {
    /// C7a: the raw token pair (the OIDC callback needs the strings for
    /// the fragment redirect; the struct's fields stay private so only
    /// the constructor in this module can mint a response).
    pub(crate) fn tokens(&self) -> (&str, &str) {
        (&self.access_token, &self.refresh_token)
    }
}

#[derive(Deserialize)]
pub struct RegisterBody {
    email: String,
    password: String,
    display_name: String,
}

#[derive(Deserialize)]
pub struct LoginBody {
    email: String,
    password: String,
}

#[derive(Deserialize)]
pub struct RefreshBody {
    refresh_token: String,
}

#[derive(Deserialize)]
pub struct LogoutBody {
    access_token: Option<String>,
    refresh_token: Option<String>,
}

/// Resolve a session token to a user id, or 401.
fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

pub async fn fetch_user(pool: &PgPool, id: Uuid) -> Result<UserJson, ApiError> {
    let row: Option<(String, String, String, bool, bool)> = sqlx::query_as(
        "SELECT email, display_name, role, must_change_password, is_bot
         FROM users WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(
        |(email, display_name, role, must_change_password, is_bot)| UserJson {
            id,
            email,
            display_name,
            role,
            must_change_password,
            is_bot,
        },
    )
    .ok_or_else(|| ApiError::not_found("user not found"))
}

/// Build the token-pair response for a freshly authenticated user.
pub async fn token_response(state: &AppState, user_id: Uuid) -> Result<TokenResponse, ApiError> {
    let access_token = state.sessions.issue(user_id);
    let refresh_token = auth::issue_refresh(&state.pool, user_id)
        .await
        .map_err(ApiError::internal)?;
    let user = fetch_user(&state.pool, user_id).await?;
    Ok(TokenResponse {
        access_token,
        refresh_token,
        user,
    })
}

/// Ensure the company-wide 'general' channel exists and return its id.
///
/// (team_id, name) never conflicts for NULL team_id (NULLs are distinct in
/// unique indexes), so de-duplication is application-level: an advisory
/// transaction lock serializes concurrent first registrations.
pub async fn ensure_general_channel(pool: &PgPool) -> Result<Uuid, ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('deck:general-channel'))")
        .execute(&mut *tx)
        .await?;
    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM channels WHERE team_id IS NULL AND name = 'general'")
            .fetch_optional(&mut *tx)
            .await?;
    let id = match existing {
        Some(id) => id,
        None => {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO channels (name, is_private, topic, team_id)
                 VALUES ('general', false, 'Company-wide general chat', NULL)
                 RETURNING id",
            )
            .fetch_one(&mut *tx)
            .await?;
            id
        }
    };
    tx.commit().await?;
    Ok(id)
}

/// Ensure the company-wide 'feature-requests' channel exists and return
/// its id (C8a: the home of the visible backlog board; new members
/// auto-join it alongside 'general'). Same advisory-lock pattern as
/// `ensure_general_channel`.
pub async fn ensure_feature_requests_channel(pool: &PgPool) -> Result<Uuid, ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('deck:feature-requests-channel'))")
        .execute(&mut *tx)
        .await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM channels WHERE team_id IS NULL AND name = 'feature-requests'",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let id = match existing {
        Some(id) => id,
        None => {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO channels (name, is_private, topic, team_id)
                 VALUES ('feature-requests', false,
                         'Feature and bug requests — the backlog board lives here', NULL)
                 RETURNING id",
            )
            .fetch_one(&mut *tx)
            .await?;
            id
        }
    };
    tx.commit().await?;
    Ok(id)
}

/// POST /auth/register — self-registration, gated by company settings (C6).
pub async fn register(
    State(state): State<AppState>,
    Json(body): Json<RegisterBody>,
) -> Result<Json<TokenResponse>, ApiError> {
    let email = body.email.trim().to_string();
    validate::email(&email).map_err(ApiError::bad_request)?;
    if body.password.chars().count() < 8 {
        return Err(ApiError::bad_request(
            "password must be at least 8 characters long",
        ));
    }
    let display_name = body.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 100 {
        return Err(ApiError::bad_request("display_name must be 1..=100 chars"));
    }

    // C6 gate: the admin console's company settings decide whether
    // self-registration is open (closes the C2 bootstrap-only note).
    let open: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT registration_open FROM company_settings WHERE id = 1), true)",
    )
    .fetch_one(&state.pool)
    .await?;
    if !open {
        return Err(ApiError::forbidden("registration is closed"));
    }

    let password_hash = auth::hash_password(&body.password).map_err(ApiError::internal)?;
    // Bootstrap seam (C6): the account matching DECK_ADMIN_EMAIL
    // self-registers with the admin role; everyone else lands as a member.
    let bootstrap_admin = std::env::var("DECK_ADMIN_EMAIL")
        .ok()
        .filter(|s| !s.is_empty())
        .is_some_and(|a| a.eq_ignore_ascii_case(&email));
    let role = if bootstrap_admin { "admin" } else { "member" };
    let user_id = match db::create_user_with_core_membership(
        &state.pool,
        &email,
        display_name,
        &password_hash,
        role,
        false,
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

    // Auto-join the seeded company-wide 'general' channel (create if missing).
    let general = ensure_general_channel(&state.pool).await?;
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(general)
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    // C8a: auto-join the 'feature-requests' channel too (the visible
    // backlog board's home). Deployed databases get existing users via
    // the backfill in migration 0011.
    let feature_requests = ensure_feature_requests_channel(&state.pool).await?;
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(feature_requests)
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    // C6: a self-registration counts as a first login (admin console).
    let _ = sqlx::query("UPDATE users SET last_login_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await;
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(user_id),
            source: ActorSource::User,
            actor_email: Some(email.clone()),
            action: AuditAction::REGISTER,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({ "role": role }),
        },
    )
    .await;

    Ok(Json(token_response(&state, user_id).await?))
}

/// POST /auth/login.
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<TokenResponse>, ApiError> {
    let email = body.email.trim().to_string();
    let row: Option<(Uuid, String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        "SELECT id, password_hash, disabled_at FROM users WHERE lower(email) = lower($1)",
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await?;
    let Some((user_id, stored_hash, disabled_at)) = row else {
        // C7b: audit the failed attempt (actor unknown — the account does
        // not exist; the attempted email is recorded instead).
        audit::record_best_effort(
            &state.pool,
            &AuditEvent {
                actor_id: None,
                source: ActorSource::User,
                actor_email: Some(email),
                action: AuditAction::LOGIN_FAILED,
                target_type: Some("user"),
                target_id: None,
                meta: serde_json::json!({ "reason": "unknown_email_or_password" }),
            },
        )
        .await;
        return Err(ApiError::unauthorized("invalid email or password"));
    };
    // C6: disabled accounts cannot authenticate at all.
    if disabled_at.is_some() {
        audit::record_best_effort(
            &state.pool,
            &AuditEvent {
                actor_id: Some(user_id),
                source: ActorSource::User,
                actor_email: Some(email),
                action: AuditAction::LOGIN_FAILED,
                target_type: Some("user"),
                target_id: Some(user_id.to_string()),
                meta: serde_json::json!({ "reason": "account_disabled" }),
            },
        )
        .await;
        return Err(ApiError::unauthorized("account disabled"));
    }
    // Constant-shape failure: wrong password and unknown email are identical.
    let valid = auth::verify_password(&body.password, &stored_hash)
        .map_err(|_| ApiError::unauthorized("invalid email or password"))?;
    if !valid {
        // C7b: audit the failed attempt (actor known — the account exists).
        audit::record_best_effort(
            &state.pool,
            &AuditEvent {
                actor_id: Some(user_id),
                source: ActorSource::User,
                actor_email: Some(email),
                action: AuditAction::LOGIN_FAILED,
                target_type: Some("user"),
                target_id: Some(user_id.to_string()),
                meta: serde_json::json!({ "reason": "invalid_credentials" }),
            },
        )
        .await;
        return Err(ApiError::unauthorized("invalid email or password"));
    }
    // C6: stamp the last login (informational for the admin console).
    let _ = sqlx::query("UPDATE users SET last_login_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await;
    // C7b: audit (best-effort — no surrounding transaction).
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(user_id),
            source: ActorSource::User,
            actor_email: Some(email),
            action: AuditAction::LOGIN,
            target_type: Some("user"),
            target_id: Some(user_id.to_string()),
            meta: serde_json::json!({}),
        },
    )
    .await;
    Ok(Json(token_response(&state, user_id).await?))
}

/// POST /auth/refresh — rotate the refresh token (family replay detection
/// from C1: a reused token revokes the whole family).
pub async fn refresh(
    State(state): State<AppState>,
    Json(body): Json<RefreshBody>,
) -> Result<Json<TokenResponse>, ApiError> {
    // C6: a deactivated user cannot rotate, even with a valid-looking
    // refresh token (checked BEFORE rotating so nothing is issued).
    let disabled: Option<bool> = sqlx::query_scalar(
        "SELECT u.disabled_at IS NOT NULL
         FROM refresh_tokens rt
         JOIN users u ON u.id = rt.user_id
         WHERE rt.token_hash = $1",
    )
    .bind(auth::hash_token(&body.refresh_token))
    .fetch_optional(&state.pool)
    .await?;
    if disabled.unwrap_or(false) {
        return Err(ApiError::unauthorized("account disabled"));
    }
    let new_token = auth::rotate_refresh(&state.pool, &body.refresh_token)
        .await
        .map_err(ApiError::unauthorized)?;
    let user_id: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM refresh_tokens WHERE token_hash = $1")
            .bind(auth::hash_token(&new_token))
            .fetch_optional(&state.pool)
            .await?;
    let Some(user_id) = user_id else {
        return Err(ApiError::internal("rotated refresh token not found"));
    };
    // Return the ROTATED token, not a freshly issued one: the response's
    // refresh token must be exactly the row rotate_refresh just created,
    // so a later replay revokes the whole family INCLUDING the token this
    // response hands back (issue_refresh would start a new family and
    // survive the replay revocation, defeating replay detection).
    let access_token = state.sessions.issue(user_id);
    let user = fetch_user(&state.pool, user_id).await?;
    Ok(Json(TokenResponse {
        access_token,
        refresh_token: new_token,
        user,
    }))
}

/// POST /auth/logout — revoke the given access token (session map) and/or
/// refresh token (Postgres).
pub async fn logout(
    State(state): State<AppState>,
    Json(body): Json<LogoutBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut revoked_access = 0;
    if let Some(token) = &body.access_token {
        if state.sessions.revoke(token) {
            revoked_access += 1;
        }
    }
    let mut revoked_refresh = 0;
    if let Some(token) = &body.refresh_token {
        revoked_refresh = auth::revoke_refresh(&state.pool, token)
            .await
            .map_err(ApiError::internal)?;
    }
    if revoked_access == 0 && revoked_refresh == 0 {
        return Err(ApiError::bad_request(
            "provide access_token and/or refresh_token",
        ));
    }
    // C7b: audit (best-effort). The actor is the user behind the access
    // token when one was provided; a refresh-only logout has no actor.
    let actor_id = body
        .access_token
        .as_deref()
        .and_then(|t| state.sessions.lookup(t));
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id,
            source: ActorSource::User,
            actor_email: None,
            action: AuditAction::LOGOUT,
            target_type: None,
            target_id: None,
            meta: serde_json::json!({}),
        },
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// GET /me (Bearer access token) -> user JSON.
pub async fn me(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<UserJson>, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    Ok(Json(fetch_user(&state.pool, user_id).await?))
}

/// GET /users (Bearer access token) -> the company directory.
///
/// Single-company scope: every user can see every other user (names only —
/// the web shell needs a directory to render message authors; C6 may add
/// profiles here).
pub async fn list_users(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    user_from_token(&state, &token)?;
    // C9: the directory carries is_bot so the web can render the BOT badge
    // next to bot-authored messages (names only — no other bot detail).
    let rows: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT id, display_name, is_bot
         FROM users ORDER BY display_name COLLATE \"C\", id",
    )
    .fetch_all(&state.pool)
    .await?;
    let users = rows
        .into_iter()
        .map(
            |(id, display_name, is_bot)| {
                serde_json::json!({ "id": id, "display_name": display_name, "is_bot": is_bot })
            },
        )
        .collect::<Vec<_>>();
    Ok(Json(serde_json::json!({ "users": users })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_json_roundtrips() {
        let u = UserJson {
            id: Uuid::new_v4(),
            email: "a@b.co".into(),
            display_name: "A B".into(),
            role: "member".into(),
            must_change_password: false,
            is_bot: false,
        };
        let v = serde_json::to_value(&u).expect("serialize");
        assert_eq!(v["id"], u.id.to_string());
        assert_eq!(v["email"], "a@b.co");
        assert_eq!(v["display_name"], "A B");
        assert_eq!(v["role"], "member");
        assert_eq!(v["must_change_password"], false);
        assert_eq!(v["is_bot"], false);
        // C9: old payloads without the field still deserialize (default).
        let mut old = v.clone();
        old.as_object_mut().expect("object").remove("is_bot");
        let back_old: UserJson = serde_json::from_value(old).expect("deserialize old");
        assert!(!back_old.is_bot);
        let back: UserJson = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back.id, u.id);
    }
}
