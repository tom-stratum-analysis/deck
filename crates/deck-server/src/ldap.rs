//! C7a: LDAP/AD SSO — direct user bind + attribute lookup.
//!
//! Flow for `POST /auth/ldap/login {user, password}`:
//! 1. Build the user's own DN from `DECK_LDAP_USER_DN_TEMPLATE`
//!    (`{user}` RFC4515-escaped and substituted).
//! 2. Bind as that DN with the supplied password — a successful bind
//!    proves the credentials (no service account is configured; the
//!    template is the whole authentication).
//! 3. Search `DECK_LDAP_SEARCH_BASE` for `(user_attr=user)` and read the
//!    email (required) and display name (falls back to the username).
//! 4. Resolve by email through [`crate::sso::resolve_or_provision`] with
//!    `sso_provider='ldap'`, `sso_subject=user`.
//!
//! SECURITY (error opacity): EVERY bind/search/parse failure — unreachable
//! server, refused bind, wrong password, empty result, malformed entry —
//! becomes the same 401 `invalid credentials`. Distinguishing them would
//! let an attacker enumerate usernames or map which step failed. The one
//! exception is a bind that SUCCEEDS but whose entry lacks an email: that
//! is a directory data problem (400), per the spec.

use std::collections::HashMap;
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use ldap3::{LdapConnAsync, Scope, SearchEntry};
use serde::Deserialize;

use crate::app::{ApiError, AppState};
use crate::auth_api;
use crate::sso::{resolve_or_provision, SsoIdentity, SsoResolution};
use crate::validate::LdapSettings;

/// Total budget for the directory round-trip (connect + bind + search).
/// A dead AD must not pin a connection open forever.
const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(15);

/// RFC 4515 §3 assertion-value escaping for use inside an LDAP search
/// filter. Escapes the characters that are special in a FILTER VALUE:
/// backslash, +, ", *, <, >, ; and NUL.
///
/// NOTE: `|`, `=` and spaces are NOT escaped — they are special in DN
/// syntax, not in filter assertion values (this function escapes filter
/// values only; the DN template substitution has its own rules). The unit
/// tests pin all of these down.
pub fn escape_rfc4515(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\5c"),
            '+' => out.push_str("\\2b"),
            '"' => out.push_str("\\22"),
            '*' => out.push_str("\\2a"),
            '<' => out.push_str("\\3c"),
            '>' => out.push_str("\\3e"),
            ';' => out.push_str("\\3b"),
            '\0' => out.push_str("\\00"),
            _ => out.push(c),
        }
    }
    out
}

/// Substitute `{user}` in the DN template with the (escaped) username.
///
/// The escaped username goes into the DN: AD DN values use a different
/// escaping set, but the characters RFC 4515 escapes (backslash, *, etc.)
/// are also the ones that would break the DN structure or allow the
/// username to inject extra RDNs — so the same escaping is the safe
/// choice here.
pub fn user_dn(template: &str, user: &str) -> Result<String, String> {
    if !template.contains("{user}") {
        // Defense in depth: validate::ldap_settings already rejects such
        // templates at startup.
        return Err("DN template must contain {user}".into());
    }
    Ok(template.replace("{user}", &escape_rfc4515(user)))
}

/// Build the search filter `(attr=escaped_user)` (RFC 4515 equality).
pub fn user_filter(user_attr: &str, user: &str) -> String {
    format!("({user_attr}={})", escape_rfc4515(user))
}

/// Case-insensitive attribute lookup (directory servers vary in the case
/// they echo attribute types with).
fn attr_ci<'a>(attrs: &'a HashMap<String, Vec<String>>, name: &str) -> Option<&'a Vec<String>> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

/// `SearchEntry::construct` panics on malformed BER (documented in the
/// ldap3 docs). A hostile or buggy directory must not crash the process:
/// a parse panic is treated as "no usable entry".
fn parse_entry(entry: ldap3::ResultEntry) -> Option<SearchEntry> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        SearchEntry::construct(entry)
    }))
    .ok()
}

/// Bind as the user, then look up their email + display name.
///
/// Returns 401 `invalid credentials` for every directory-side failure
/// (see the module docs) and 400 when a verified bind has no email.
async fn directory_identity(
    cfg: &LdapSettings,
    user: &str,
    password: &str,
) -> Result<(String, String), ApiError> {
    let invalid = || ApiError::unauthorized("invalid credentials");
    let bind_dn = user_dn(&cfg.user_dn_template, user).map_err(|_| invalid())?;
    let filter = user_filter(&cfg.user_attr, user);

    // The whole directory round-trip under one timeout. Every error in
    // the block collapses to `()` — the caller only sees "failed".
    let entries = match tokio::time::timeout(DIRECTORY_TIMEOUT, async {
        let (conn, mut ldap) = LdapConnAsync::new(&cfg.url).await.ok()?;
        // Spawns the connection reader task; it exits when `ldap` is
        // dropped.
        ldap3::drive!(conn);
        ldap.simple_bind(&bind_dn, password)
            .await
            .ok()?
            .success()
            .ok()?;
        let (entries, _res) = ldap
            .search(
                &cfg.search_base,
                Scope::Subtree,
                &filter,
                vec![cfg.email_attr.clone(), cfg.name_attr.clone()],
            )
            .await
            .ok()?
            .success()
            .ok()?;
        Some(entries)
    })
    .await
    {
        Ok(Some(entries)) => entries,
        // Ok(None) = a directory-side failure; Err(_) = the timeout.
        // Both are indistinguishable on purpose.
        _ => return Err(invalid()),
    };

    let Some(entry) = entries.into_iter().find_map(parse_entry) else {
        return Err(invalid());
    };
    let email = attr_ci(&entry.attrs, &cfg.email_attr)
        .and_then(|values| values.first())
        .map(|s| s.to_string())
        .ok_or_else(|| {
            // Bind proved the account exists but the entry has no email —
            // a directory data problem, reported as 400 per spec.
            ApiError::bad_request("directory entry has no email address")
        })?;
    let display_name = attr_ci(&entry.attrs, &cfg.name_attr)
        .and_then(|values| values.first())
        .map(|s| s.to_string())
        .unwrap_or_else(|| user.to_string());
    Ok((email, display_name))
}

#[derive(Deserialize)]
pub struct LdapLoginBody {
    pub user: String,
    pub password: String,
}

/// POST /auth/ldap/login — returns the same token JSON as /auth/login.
pub async fn login(
    State(state): State<AppState>,
    Json(body): Json<LdapLoginBody>,
) -> Result<Json<auth_api::TokenResponse>, ApiError> {
    let Some(cfg) = state.sso.ldap.as_ref() else {
        // LDAP SSO off: 404 (feature probing stays opaque, like OIDC).
        return Err(ApiError::not_found("not found"));
    };
    let user = body.user.trim().to_string();
    if user.is_empty() {
        return Err(ApiError::bad_request("user is required"));
    }
    let (email, display_name) = directory_identity(cfg, &user, &body.password).await?;
    let identity = SsoIdentity {
        provider: "ldap",
        subject: user,
        email,
        display_name,
    };
    let user_id = match resolve_or_provision(&state, &identity).await {
        Ok(SsoResolution::Login(u)) | Ok(SsoResolution::Provisioned(u)) => u,
        Err(e) => return Err(e),
    };
    let tokens = auth_api::token_response(&state, user_id).await?;
    Ok(Json(tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4515 §3 escaper table. The `|`, `=` and space cases are pinned
    /// as UNCHANGED: they are special in DN syntax, not in filter values.
    #[test]
    fn escape_rfc4515_table() {
        let cases: &[(&str, &str)] = &[
            (r"a\b", r"a\5cb"),
            ("a+b", r"a\2bb"),
            ("a\"b", r"a\22b"),
            ("a*b", r"a\2ab"),
            ("a<b", r"a\3cb"),
            ("a>b", r"a\3eb"),
            ("a;b", r"a\3bb"),
            ("a\0b", r"a\00b"),
            // Not filter-value specials — pass through:
            ("a|b", "a|b"),
            ("a=b", "a=b"),
            (" lead", " lead"),
            ("trail ", "trail "),
            ("a b", "a b"),
            // Runs and repeats:
            ("\\\\", r"\5c\5c"),
            ("++", r"\2b\2b"),
            ("a+b;c<d>e", r"a\2bb\3bc\3cd\3ee"),
            ("*", r"\2a"),
            ("", ""),
        ];
        for (input, want) in cases {
            assert_eq!(escape_rfc4515(input), *want, "input {input:?}");
        }
    }

    #[test]
    fn user_dn_substitution() {
        let template = "CN={user},OU=People,DC=example,DC=com";
        assert_eq!(
            user_dn(template, "alice").expect("substitutes"),
            "CN=alice,OU=People,DC=example,DC=com"
        );
        // The username is escaped on the way into the DN.
        assert_eq!(
            user_dn(template, "a;b").expect("substitutes"),
            "CN=a\\3bb,OU=People,DC=example,DC=com"
        );
        // A template without {user} is rejected (defense in depth —
        // startup validation already blocks it).
        assert!(user_dn("CN=Static,DC=x", "alice").is_err());
    }

    #[test]
    fn user_filter_shape() {
        assert_eq!(
            user_filter("sAMAccountName", "alice"),
            "(sAMAccountName=alice)"
        );
        assert_eq!(
            user_filter("sAMAccountName", "a;b"),
            "(sAMAccountName=a\\3bb)"
        );
    }

    #[test]
    fn attr_ci_is_case_insensitive() {
        let mut attrs = HashMap::new();
        attrs.insert("mail".to_string(), vec!["a@example.com".to_string()]);
        attrs.insert("DISPLAYNAME".to_string(), vec!["A".to_string()]);
        assert_eq!(
            attr_ci(&attrs, "Mail")
                .and_then(|v| v.first())
                .map(String::as_str),
            Some("a@example.com")
        );
        assert_eq!(
            attr_ci(&attrs, "displayName")
                .and_then(|v| v.first())
                .map(String::as_str),
            Some("A")
        );
        assert!(attr_ci(&attrs, "telephoneNumber").is_none());
    }
}
