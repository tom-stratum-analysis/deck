//! Auth endpoints: register / login / refresh / logout / me.
//!
//! NOTE (C2): open registration is BOOTSTRAP-ONLY. C6 gates it behind an
//! admin console (roles/invites); until then anyone with network access can
//! create an account.

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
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
}

#[derive(Serialize)]
pub struct TokenResponse {
    access_token: String,
    refresh_token: String,
    user: UserJson,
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

async fn fetch_user(pool: &PgPool, id: Uuid) -> Result<UserJson, ApiError> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT email, display_name FROM users WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    row.map(|(email, display_name)| UserJson {
        id,
        email,
        display_name,
    })
    .ok_or_else(|| ApiError::not_found("user not found"))
}

/// Build the token-pair response for a freshly authenticated user.
async fn token_response(state: &AppState, user_id: Uuid) -> Result<TokenResponse, ApiError> {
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
async fn ensure_general_channel(pool: &PgPool) -> Result<Uuid, ApiError> {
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

/// POST /auth/register — bootstrap-only (see module note).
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

    let password_hash = auth::hash_password(&body.password).map_err(ApiError::internal)?;
    let user_id = match db::create_user_with_core_membership(
        &state.pool,
        &email,
        display_name,
        &password_hash,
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

    Ok(Json(token_response(&state, user_id).await?))
}

/// POST /auth/login.
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LoginBody>,
) -> Result<Json<TokenResponse>, ApiError> {
    let email = body.email.trim().to_string();
    let row: Option<(Uuid, String)> =
        sqlx::query_as("SELECT id, password_hash FROM users WHERE lower(email) = lower($1)")
            .bind(&email)
            .fetch_optional(&state.pool)
            .await?;
    let Some((user_id, stored_hash)) = row else {
        return Err(ApiError::unauthorized("invalid email or password"));
    };
    // Constant-shape failure: wrong password and unknown email are identical.
    let valid = auth::verify_password(&body.password, &stored_hash)
        .map_err(|_| ApiError::unauthorized("invalid email or password"))?;
    if !valid {
        return Err(ApiError::unauthorized("invalid email or password"));
    }
    Ok(Json(token_response(&state, user_id).await?))
}

/// POST /auth/refresh — rotate the refresh token (family replay detection
/// from C1: a reused token revokes the whole family).
pub async fn refresh(
    State(state): State<AppState>,
    Json(body): Json<RefreshBody>,
) -> Result<Json<TokenResponse>, ApiError> {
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
    Ok(Json(token_response(&state, user_id).await?))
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
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, display_name FROM users ORDER BY display_name COLLATE \"C\", id",
    )
    .fetch_all(&state.pool)
    .await?;
    let users = rows
        .into_iter()
        .map(|(id, display_name)| serde_json::json!({ "id": id, "display_name": display_name }))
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
        };
        let v = serde_json::to_value(&u).expect("serialize");
        assert_eq!(v["id"], u.id.to_string());
        assert_eq!(v["email"], "a@b.co");
        assert_eq!(v["display_name"], "A B");
        let back: UserJson = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back.id, u.id);
    }
}
