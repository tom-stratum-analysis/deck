//! Auth core: argon2id password hashing, TOTP 2FA, rotating refresh tokens.
//!
//! Passwords: argon2id with OWASP-recommended parameters (m = 19 MiB,
//! t = 2, p = 1). 2FA: TOTP with a 30 s step and ±1 step skew (RFC 6238
//! recommendation). Refresh tokens: single-use, family-scoped rotation with
//! replay detection — presenting an already-revoked token revokes the whole
//! family.
//!
//! The public surface is consumed by the gateway chunk (C2 onward); keep it
//! warning-free until then.
#![allow(dead_code)]

use argon2::password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier};
use argon2::{Algorithm, Argon2, ParamsBuilder, Version};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use totp_rs::{Builder, Secret as TotpSecret};
use uuid::Uuid;

/// OWASP-recommended argon2id parameters.
const MEMORY_COST_KIB: u32 = 19_456; // 19 MiB
const TIME_COST: u32 = 2;
const PARALLELISM: u32 = 1;

/// Refresh token lifetime.
pub const REFRESH_TTL_DAYS: i64 = 30;

/// Build the argon2 hasher with the fixed OWASP parameters.
fn hasher() -> Result<Argon2<'static>, argon2::password_hash::Error> {
    let params = ParamsBuilder::new()
        .m_cost(MEMORY_COST_KIB)
        .t_cost(TIME_COST)
        .p_cost(PARALLELISM)
        .build()?;
    Ok(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

/// Hash a password with argon2id; returns the PHC string for storage.
/// The salt is generated internally (random, unique per hash).
pub fn hash_password(password: &str) -> Result<String, String> {
    let hash = hasher()
        .map_err(|e| format!("invalid argon2 parameters: {e}"))?
        .hash_password(password.as_bytes())
        .map_err(|e| format!("password hashing failed: {e}"))?;
    Ok(hash.to_string())
}

/// Verify a password against a stored PHC hash.
///
/// `Ok(false)` means the password is wrong; `Err` means the stored hash is
/// malformed or verification hit an internal error.
pub fn verify_password(password: &str, stored: &str) -> Result<bool, String> {
    let stored: PasswordHash = stored
        .parse()
        .map_err(|e| format!("stored hash is malformed: {e}"))?;
    match hasher()
        .map_err(|e| format!("invalid argon2 parameters: {e}"))?
        .verify_password(password.as_bytes(), &stored)
    {
        Ok(()) => Ok(true),
        Err(argon2::password_hash::Error::PasswordInvalid) => Ok(false),
        Err(e) => Err(format!("password verification failed: {e}")),
    }
}

/// Generate a fresh TOTP secret (160 random bits) as a base32 string.
pub fn generate_totp_secret() -> String {
    TotpSecret::generate().to_base32()
}

/// Verify a TOTP code against a stored base32 secret: 30 s step, ±1 step skew
/// (the default builder configuration), so codes from the adjacent 30 s
/// windows are accepted. Never panics on bad input.
pub fn verify_totp(secret_b32: &str, code: &str) -> bool {
    let secret = match TotpSecret::try_from_base32(secret_b32) {
        Ok(s) => s,
        Err(_) => return false,
    };
    match Builder::new().with_secret(secret).build() {
        Ok(totp) => totp.check_current(code).is_some(),
        Err(_) => false,
    }
}

/// Generate a new refresh token: 32 random bytes, hex-encoded (64 chars).
pub fn generate_refresh_token() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 hex digest of a token. Only the hash is ever stored.
pub fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Expiry for a token issued at `now` (30-day lifetime).
pub fn refresh_expiry(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::days(REFRESH_TTL_DAYS)
}

/// Issue a new refresh token for `user_id` (starts a new rotation family).
pub async fn issue_refresh(pool: &PgPool, user_id: Uuid) -> Result<String, String> {
    let token = generate_refresh_token();
    let now = Utc::now();
    sqlx::query(
        "INSERT INTO refresh_tokens (user_id, token_hash, family_id, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(hash_token(&token))
    .bind(Uuid::new_v4())
    .bind(refresh_expiry(now))
    .execute(pool)
    .await
    .map_err(|e| format!("cannot issue refresh token: {e}"))?;
    Ok(token)
}

/// A refresh_tokens row as read during rotation (user, family, expiry, revoked flag).
type RefreshRow = (Uuid, Uuid, DateTime<Utc>, Option<DateTime<Utc>>);

/// Rotate a presented refresh token into a new one in the same family.
///
/// The presented token is single-use: when it is valid it is revoked and a
/// new token is issued in the same family, atomically. When an already
/// revoked token is presented again (replay or theft) the WHOLE family is
/// revoked and the call fails. Expired tokens fail without revoking anything
/// extra.
pub async fn rotate_refresh(pool: &PgPool, presented: &str) -> Result<String, String> {
    let presented_hash = hash_token(presented);
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("cannot start rotation: {e}"))?;

    let found: Option<RefreshRow> = sqlx::query_as(
        "SELECT user_id, family_id, expires_at, revoked_at
         FROM refresh_tokens
         WHERE token_hash = $1",
    )
    .bind(&presented_hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format!("cannot look up refresh token: {e}"))?;

    let Some((user_id, family_id, expires_at, revoked_at)) = found else {
        let _ = tx.rollback().await;
        return Err("unknown refresh token".to_string());
    };
    let now = Utc::now();

    if revoked_at.is_some() {
        // Replay: revoke the entire rotation family, then reject.
        sqlx::query(
            "UPDATE refresh_tokens
             SET revoked_at = $1
             WHERE family_id = $2 AND revoked_at IS NULL",
        )
        .bind(now)
        .bind(family_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("cannot revoke token family: {e}"))?;
        tx.commit()
            .await
            .map_err(|e| format!("cannot commit family revocation: {e}"))?;
        // C7b: security signal — a replay means the family is compromised.
        // The revocation is already committed, so the audit write is
        // best-effort: a failed row here must not (and cannot) un-revoke
        // the family.
        crate::audit::record_best_effort(
            pool,
            &crate::audit::AuditEvent {
                actor_id: Some(user_id),
                source: crate::audit::ActorSource::User,
                actor_email: None,
                action: crate::audit::AuditAction::REFRESH_REPLAY,
                target_type: Some("refresh_token_family"),
                target_id: Some(family_id.to_string()),
                meta: serde_json::json!({}),
            },
        )
        .await;
        return Err("reused refresh token — entire token family revoked".to_string());
    }

    if expires_at <= now {
        let _ = tx.rollback().await;
        return Err("refresh token expired".to_string());
    }

    let new_token = generate_refresh_token();
    sqlx::query("UPDATE refresh_tokens SET revoked_at = $1 WHERE token_hash = $2")
        .bind(now)
        .bind(&presented_hash)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("cannot revoke presented token: {e}"))?;
    sqlx::query(
        "INSERT INTO refresh_tokens (user_id, token_hash, family_id, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(hash_token(&new_token))
    .bind(family_id)
    .bind(refresh_expiry(now))
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("cannot insert rotated token: {e}"))?;

    tx.commit()
        .await
        .map_err(|e| format!("cannot commit rotation: {e}"))?;
    Ok(new_token)
}

/// Revoke one refresh token (by its plaintext value). Returns rows affected.
pub async fn revoke_refresh(pool: &PgPool, token: &str) -> Result<u64, String> {
    let rows = sqlx::query(
        "UPDATE refresh_tokens
         SET revoked_at = $1
         WHERE token_hash = $2 AND revoked_at IS NULL",
    )
    .bind(Utc::now())
    .bind(hash_token(token))
    .execute(pool)
    .await
    .map_err(|e| format!("cannot revoke refresh token: {e}"))?;
    Ok(rows.rows_affected())
}

/// Revoke every refresh token for a user (sign-out / password change).
/// Returns rows affected.
pub async fn revoke_all_for_user(pool: &PgPool, user_id: Uuid) -> Result<u64, String> {
    let rows = sqlx::query(
        "UPDATE refresh_tokens
         SET revoked_at = $1
         WHERE user_id = $2 AND revoked_at IS NULL",
    )
    .bind(Utc::now())
    .bind(user_id)
    .execute(pool)
    .await
    .map_err(|e| format!("cannot revoke refresh tokens: {e}"))?;
    Ok(rows.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2_roundtrip_accepts_correct_password() {
        let hash = hash_password("correct horse battery staple").expect("hash");
        assert!(
            !hash.contains("correct horse"),
            "hash must not contain the password"
        );
        assert!(verify_password("correct horse battery staple", &hash).expect("verify"));
    }

    #[test]
    fn argon2_rejects_wrong_password() {
        let hash = hash_password("correct horse battery staple").expect("hash");
        assert!(!verify_password("wrong password", &hash)
            .expect("verify wrong password must be Ok(false), not Err"));
    }

    #[test]
    fn argon2_salts_are_random() {
        let a = hash_password("same-password").expect("hash a");
        let b = hash_password("same-password").expect("hash b");
        assert_ne!(a, b, "different salts per hash");
    }

    #[test]
    fn verify_password_rejects_malformed_stored_hash() {
        assert!(verify_password("x", "not-a-phc-hash").is_err());
    }

    #[test]
    fn totp_matches_rfc6238_sha1_vectors() {
        // RFC 6238 Appendix B, SHA-1 vectors (8 digits).
        let secret = TotpSecret::from(*b"12345678901234567890");
        let totp = Builder::new()
            .with_secret(secret)
            .with_digits(8)
            .build()
            .expect("build totp");
        assert!(totp.check("94287082", 59).is_some());
        assert!(totp.check("07081804", 1_111_111_109).is_some());
        assert!(totp.check("00000000", 59).is_none());
    }

    #[test]
    fn totp_verifies_generated_code_and_rejects_garbage() {
        let secret = generate_totp_secret();
        assert!(!secret.is_empty());
        let totp = Builder::new()
            .with_secret(TotpSecret::try_from_base32(&secret).expect("parse secret"))
            .build()
            .expect("build totp");
        let code = totp.generate_current().to_string();
        assert_eq!(code.len(), 6);
        assert!(verify_totp(&secret, &code), "generated code must verify");
        assert!(
            !verify_totp("!!not-base32!!", &code),
            "unparseable secret must fail, not panic"
        );
    }

    #[test]
    fn refresh_tokens_are_64_lower_hex_chars_and_unique() {
        let a = generate_refresh_token();
        let b = generate_refresh_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "token must be lowercase hex: {a}"
        );
    }

    #[test]
    fn token_hash_is_stable_sha256_hex() {
        // SHA-256("abc") — known vector, pins the exact encoding.
        assert_eq!(
            hash_token("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_ne!(hash_token("abc"), hash_token("abd"));
    }

    #[test]
    fn refresh_expiry_is_30_days_from_now() {
        let now = Utc::now();
        assert_eq!(refresh_expiry(now), now + Duration::days(REFRESH_TTL_DAYS));
    }

    #[test]
    fn family_ids_are_v4_uuids() {
        let id = Uuid::new_v4();
        assert_eq!(id.get_version(), Some(uuid::Version::Random));
        assert_ne!(id, Uuid::new_v4(), "family ids must be random");
    }
}
