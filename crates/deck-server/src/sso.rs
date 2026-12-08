//! C7a: SSO identity plumbing shared by OIDC and LDAP/AD.
//!
//! Both providers end in the same place: an identity (provider, subject,
//! email, display name) that must be resolved to a Deck user account. The
//! policy is deliberately conservative:
//!
//! - A PASSWORD account can be linked to an SSO identity. Linking writes
//!   only `sso_provider`/`sso_subject`; `password_hash` is never touched,
//!   so password login keeps working (link, don't migrate).
//! - An SSO account can only be reached through its own provider+subject.
//!   Any other provider for the same email is rejected: NO CROSS-PROVIDER
//!   LINKING in v1. (The company is single-tenant; if an identity needs
//!   to move providers, an admin updates the row by hand — the
//!   `users_sso_unique` index makes double-linking impossible either way.)
//! - An UNKNOWN email is auto-provisioned on the first SSO login: the
//!   company is single-tenant and the IdP (or the directory) is the
//!   gatekeeper, so the first SSO login joins the company as a member.
//!   The account gets an argon2id hash of 32 random bytes, which makes
//!   password auth against a provisioned account impossible.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::oidc::Oidc;
use crate::validate::LdapSettings;
use crate::{auth, db};

/// One resolved SSO identity, handed to [`resolve_or_provision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoIdentity {
    /// 'oidc' or 'ldap' (the users.sso_provider values).
    pub provider: &'static str,
    /// Provider-side identity: the OIDC `sub` or the LDAP username.
    pub subject: String,
    /// Account email (the join key; looked up case-insensitively).
    pub email: String,
    /// Display name used when auto-provisioning a new account.
    pub display_name: String,
}

/// The outcome of resolving an SSO identity.
#[derive(Debug)]
pub enum SsoResolution {
    /// Existing (enabled) account — log in as-is.
    Login(Uuid),
    /// New account created by the first SSO login.
    Provisioned(Uuid),
}

/// SSO configuration state shared by all C7a handlers. Cheap to clone
/// (Arcs); the OIDC client is built lazily on first use (see `oidc`).
#[derive(Clone)]
pub struct SsoState {
    pub oidc: Option<Arc<Oidc>>,
    pub ldap: Option<LdapSettings>,
    pub scim_token: Option<String>,
}

impl SsoState {
    /// Build the handler state from validated startup config.
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        SsoState {
            oidc: cfg.oidc.as_ref().map(|s| Arc::new(Oidc::new(s.clone()))),
            ldap: cfg.ldap.clone(),
            scim_token: cfg.scim_token.clone(),
        }
    }

    pub fn oidc_enabled(&self) -> bool {
        self.oidc.is_some()
    }

    pub fn ldap_enabled(&self) -> bool {
        self.ldap.is_some()
    }

    pub fn scim_enabled(&self) -> bool {
        self.scim_token.is_some()
    }

    /// GET /auth/sso/methods payload. `password` is always available —
    /// SSO is an additional path, never a replacement for it in v1.
    pub fn methods(&self) -> Value {
        json!({
            "password": true,
            "oidc": self.oidc_enabled(),
            "ldap": self.ldap_enabled(),
        })
    }
}

/// Link an existing password account to an SSO identity.
///
/// SECURITY: only the sso columns are written — `password_hash` is
/// deliberately untouched, so password login keeps working on linked
/// accounts (the spec says link, don't migrate).
async fn link(state: &AppState, user_id: Uuid, id: &SsoIdentity) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE users SET sso_provider = $1, sso_subject = $2, updated_at = now() WHERE id = $3",
    )
    .bind(id.provider)
    .bind(&id.subject)
    .bind(user_id)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// The outcome of one auto-provision attempt.
enum ProvisionOutcome {
    /// New account created and joined to the company-wide 'general'
    /// channel.
    Created(Uuid),
    /// Lost a race: a concurrent provisioner committed first (unique
    /// violation) — the row exists now, the caller re-resolves.
    Race,
    /// A real failure (not a race).
    Fail(ApiError),
}

/// Auto-provision a new account for a first SSO login (see module docs
/// for the decision) and join it to the company-wide 'general' channel,
/// exactly like registration does.
async fn provision(state: &AppState, id: &SsoIdentity) -> Result<ProvisionOutcome, ApiError> {
    // Un-guessable password: 32 random bytes, argon2id-hashed. The hash
    // exists because the column is NOT NULL; nobody can match it.
    let random: [u8; 32] = rand::random();
    let secret: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let password_hash = auth::hash_password(&secret).map_err(ApiError::internal)?;
    let user_id = match db::create_user_with_core_membership(
        &state.pool,
        &id.email,
        &id.display_name,
        &password_hash,
        "member",
        false,
        id.provider,
        Some(&id.subject),
    )
    .await
    {
        Ok(id) => id,
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            // Lost a race: a concurrent first login of the same identity
            // (or same email) committed first. The caller re-resolves,
            // where the existing row logs in or is rejected normally.
            return Ok(ProvisionOutcome::Race);
        }
        Err(e) => return Ok(ProvisionOutcome::Fail(e.into())),
    };
    // Every new user starts in the company-wide 'general' channel
    // (same as register/invite — see auth_api::register).
    let general = crate::auth_api::ensure_general_channel(&state.pool).await?;
    sqlx::query("INSERT INTO channel_members (channel_id, user_id) VALUES ($1, $2)")
        .bind(general)
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    Ok(ProvisionOutcome::Created(user_id))
}

/// Resolve an SSO identity to an account: log in, link, or auto-provision
/// (see module docs for the policy). Stamps `last_login_at` on success.
pub async fn resolve_or_provision(
    state: &AppState,
    id: &SsoIdentity,
) -> Result<SsoResolution, ApiError> {
    resolve_inner(state, id).await
}

/// Row shape of the email lookup in `resolve_inner` (factored out of the
/// inline tuple: the chrono type makes it too complex to repeat).
type UserLookupRow = (
    Uuid,
    String,
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
);

async fn resolve_inner(state: &AppState, id: &SsoIdentity) -> Result<SsoResolution, ApiError> {
    // Bounded retry instead of recursion: if the first auto-provision
    // loses a race to a concurrent login of the same identity, the next
    // attempt finds the existing row and logs in (or rejects) normally.
    // A second consecutive race is a 409 — never an infinite loop.
    for _attempt in 0..2 {
        let row: Option<UserLookupRow> = sqlx::query_as(
            "SELECT id, sso_provider, sso_subject, disabled_at
             FROM users WHERE lower(email) = lower($1)",
        )
        .bind(&id.email)
        .fetch_optional(&state.pool)
        .await?;

        let Some((user_id, provider, subject, disabled_at)) = row else {
            // First SSO login for this email: AUTO-PROVISION (see module
            // docs for the decision and the un-guessable password).
            return match provision(state, id).await {
                Ok(ProvisionOutcome::Created(user_id)) => {
                    let _ = stamp_last_login(state, user_id).await;
                    // C7b: audit (best-effort — no surrounding transaction).
                    crate::audit::record_best_effort(
                        &state.pool,
                        &crate::audit::AuditEvent {
                            actor_id: Some(user_id),
                            source: crate::audit::ActorSource::Sso,
                            actor_email: Some(id.email.clone()),
                            action: crate::audit::AuditAction::SSO_LOGIN,
                            target_type: Some("user"),
                            target_id: Some(user_id.to_string()),
                            meta: json!({ "provider": id.provider, "provisioned": true }),
                        },
                    )
                    .await;
                    Ok(SsoResolution::Provisioned(user_id))
                }
                // Lost a race: the row exists now — re-resolve it.
                Ok(ProvisionOutcome::Race) => continue,
                Ok(ProvisionOutcome::Fail(e)) => Err(e),
                Err(e) => Err(e),
            };
        };

        if disabled_at.is_some() {
            // Disabled accounts cannot authenticate via ANY path
            // (same rule as /auth/login).
            return Err(ApiError::unauthorized("account disabled"));
        }
        let user_id = if provider == id.provider {
            // Same provider: the subject decides.
            match subject.as_deref() {
                Some(s) if s == id.subject => user_id,
                // Same provider, different subject: this account is
                // bound to another identity of this provider.
                Some(_) => return Err(ApiError::unauthorized("linked to a different identity")),
                // Defensive: our code always sets both columns
                // together; a subject-less SSO row gets the subject.
                None => {
                    link(state, user_id, id).await?;
                    user_id
                }
            }
        } else {
            match subject.as_deref() {
                Some(s) if s == id.subject => {
                    // Same subject, different provider column: a
                    // repair state — treat as an existing link.
                    user_id
                }
                Some(_) => {
                    // NO CROSS-PROVIDER LINKING (v1): the email is
                    // already bound to another provider's identity.
                    return Err(ApiError::unauthorized(
                        "account exists via a different provider",
                    ));
                }
                None if provider == "password" => {
                    // Password account, unbound: link it.
                    link(state, user_id, id).await?;
                    user_id
                }
                // provider == 'scim' (or any other non-password
                // provider) with no subject: not linkable.
                _ => {
                    return Err(ApiError::unauthorized(
                        "account exists via a different provider",
                    ));
                }
            }
        };

        let _ = stamp_last_login(state, user_id).await;
        // C7b: audit (best-effort — no surrounding transaction).
        crate::audit::record_best_effort(
            &state.pool,
            &crate::audit::AuditEvent {
                actor_id: Some(user_id),
                source: crate::audit::ActorSource::Sso,
                actor_email: Some(id.email.clone()),
                action: crate::audit::AuditAction::SSO_LOGIN,
                target_type: Some("user"),
                target_id: Some(user_id.to_string()),
                meta: json!({ "provider": id.provider, "provisioned": false }),
            },
        )
        .await;
        return Ok(SsoResolution::Login(user_id));
    }
    // Two consecutive races: two identities provisioning the same
    // email at the same moment.
    Err(ApiError::conflict(
        "an account with this email already exists",
    ))
}

/// Informational stamp for the admin console (best-effort, like login).
async fn stamp_last_login(state: &AppState, user_id: Uuid) -> Result<(), ApiError> {
    let res = sqlx::query("UPDATE users SET last_login_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(&state.pool)
        .await?;
    let _ = res;
    Ok(())
}

/// GET /auth/sso/methods — which login methods are enabled. The web login
/// page renders its options from this (C7a).
pub async fn sso_methods(State(state): State<AppState>) -> Json<Value> {
    Json(state.sso.methods())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The /auth/sso/methods matrix (pure; no DB): all off, oidc on, ldap
    /// on, both on. `password` is always true.
    #[test]
    fn sso_methods_matrix() {
        let off = SsoState {
            oidc: None,
            ldap: None,
            scim_token: None,
        };
        let m = off.methods();
        assert_eq!(m["password"], json!(true));
        assert_eq!(m["oidc"], json!(false));
        assert_eq!(m["ldap"], json!(false));

        let ldap_cfg = crate::validate::ldap_settings(
            "ldap://ldap.example.com:389",
            "DC=example,DC=com",
            "CN={user},CN=Users,DC=example,DC=com",
            "DC=example,DC=com",
            "",
            "",
            "",
        )
        .expect("valid ldap config")
        .expect("ldap on");
        let both = SsoState {
            oidc: Some(Arc::new(Oidc::new(
                crate::validate::oidc_settings(
                    "https://auth.example.com",
                    "deck-client",
                    "deck-secret",
                    "https://deck.example.com/auth/oidc/callback",
                )
                .expect("valid oidc config")
                .expect("oidc on"),
            ))),
            ldap: Some(ldap_cfg),
            scim_token: None,
        };
        let m = both.methods();
        assert_eq!(m["password"], json!(true));
        assert_eq!(m["oidc"], json!(true));
        assert_eq!(m["ldap"], json!(true));
    }
}
