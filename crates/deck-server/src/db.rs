//! Postgres access: connection pool, embedded migration runner, and the
//! structural core-team join.
//!
//! Queries are runtime-checked (sqlx::query / query_scalar) — the
//! compile-time `query!` macro is intentionally not used.
//!
//! `create_user_with_core_membership` is consumed by registration (C6 admin
//! console / C7 SSO provisioning); keep the surface warning-free until then.
#![allow(dead_code)]

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::{migrate::MigrateError, PgPool};
use uuid::Uuid;

/// Default pool size: one Postgres, stateless app tier.
const MAX_CONNECTIONS: u32 = 10;

/// Connection timeout: an unreachable Postgres must fail the boot fast with
/// a clear error instead of sitting silent on the default 30 s acquire
/// timeout. sqlx 0.9's pool options expose no raw TCP connect timeout, so
/// `acquire_timeout` is the knob: it bounds how long the pool waits for a
/// connection — which includes ESTABLISHING a new one — so a dead DB
/// surfaces as `PoolTimedOut` after this window.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Connect to Postgres at `url` and open the pool.
pub async fn connect(url: &str) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(CONNECT_TIMEOUT)
        .connect(url)
        .await
}

/// Run the embedded migrations (crates/deck-server/migrations). Idempotent.
pub async fn migrate(pool: &PgPool) -> Result<(), MigrateError> {
    sqlx::migrate!().run(pool).await
}

/// Create a user and, in the SAME transaction, their permanent core
/// membership — the structural core-team join (see 0001_core.sql).
///
/// `role` is 'member' or 'admin' (C6); `must_change_password` marks
/// admin-invited accounts whose temp password must be changed on first
/// login. If either insert fails the whole transaction rolls back, so a
/// user without a core membership can never exist; and the trigger on
/// core_membership makes the row immutable once committed.
///
/// C7a: `sso_provider` ('password'/'oidc'/'ldap'/'scim') and
/// `sso_subject` (the provider-side identity, `None` for password accounts)
/// ride in the same insert, so the SSO identity and the core membership are
/// atomic. The `users_sso_unique` index enforces the no-double-linking
/// policy for SSO providers (see 0009_sso.sql).
///
/// 8 scalar params rather than a struct: the fields are a flat 1:1 map of
/// the `users` columns, and the call sites are the three auth paths that
/// already hold all of them locally.
#[allow(clippy::too_many_arguments)]
pub async fn create_user_with_core_membership(
    pool: &PgPool,
    email: &str,
    display_name: &str,
    password_hash: &str,
    role: &str,
    must_change_password: bool,
    sso_provider: &str,
    sso_subject: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    let mut tx = pool.begin().await?;

    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash, role, must_change_password,
                            sso_provider, sso_subject)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(email)
    .bind(display_name)
    .bind(password_hash)
    .bind(role)
    .bind(must_change_password)
    .bind(sso_provider)
    .bind(sso_subject)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query("INSERT INTO core_membership (user_id) VALUES ($1)")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(user_id)
}
