//! Server configuration, read from the process environment.

use std::net::IpAddr;

use crate::validate;

/// Resolved server configuration.
#[derive(Debug)]
pub struct Config {
    pub host: IpAddr,
    pub port: u16,
    /// Built web UI to serve as the SPA fallback, if it exists on disk.
    /// `None` = API-only mode (JSON 404s for unknown routes).
    pub web_dist: Option<std::path::PathBuf>,
    /// Directory holding uploaded files, content-addressed by sha256
    /// (DECK_FILES_DIR, default `.deck/data/files`). Relative paths resolve
    /// against the process working directory, like `web_dist`.
    pub files_dir: std::path::PathBuf,
    /// Upload size cap in MiB (DECK_MAX_UPLOAD_MB, default 50). Enforced
    /// WHILE streaming the upload; a larger body gets 413 before it lands.
    /// C6: the admin can override this at runtime in company settings —
    /// this env value is the fallback when the row is missing.
    pub max_upload_mb: u64,
    /// SMTP server for the bundled email digest (DECK_SMTP_URL; optional).
    /// `None` = the digest task is not spawned (logged at startup).
    pub smtp_url: Option<String>,
    /// From: address for digest mail (DECK_SMTP_FROM; optional — derived
    /// from the URL's user part when unset, then deck@localhost).
    pub smtp_from: Option<String>,
    /// C7a: OIDC SSO settings (DECK_OIDC_*). `None` = OIDC SSO off —
    /// /auth/oidc/* routes 404.
    pub oidc: Option<validate::OidcSettings>,
    /// C7a: LDAP/AD SSO settings (DECK_LDAP_*). `None` = LDAP SSO off —
    /// /auth/ldap/login 404s.
    pub ldap: Option<validate::LdapSettings>,
    /// C7a: SCIM v2 bearer token (DECK_SCIM_TOKEN). `None` = the entire
    /// /scim tree 404s.
    pub scim_token: Option<String>,
    /// C10a: resolved Web Push (VAPID) config. `enabled == false` (both
    /// env vars blank) = push off: the endpoints 503 and the fan-out is a
    /// no-op (logged at boot).
    pub push: crate::push::VapidConfig,
    /// C11: LiveKit settings (DECK_LIVEKIT_*). `None` = voice disabled:
    /// /huddle/status reports disabled and the token endpoint 503s
    /// (logged at boot). A partially set trio fails startup (validated).
    pub livekit: Option<validate::LiveKitSettings>,
}

/// Path of the local env file (DECK_ENV_FILE, default `./deck.env`).
pub fn env_path() -> std::path::PathBuf {
    std::env::var("DECK_ENV_FILE")
        .unwrap_or_else(|_| "./deck.env".to_string())
        .into()
}

/// Directory holding the built web UI (DECK_WEB_DIST, default `web/dist`).
///
/// Relative paths resolve against the process working directory — the usual
/// layout is a checkout with `web/` at the repo root. A missing directory is
/// NOT an error: the server simply runs in API-only mode (logged at
/// startup).
pub fn web_dist_path() -> Option<std::path::PathBuf> {
    let raw = std::env::var("DECK_WEB_DIST").unwrap_or_else(|_| "web/dist".to_string());
    let path = std::path::PathBuf::from(raw);
    path.is_dir().then_some(path)
}

/// Read DECK_HOST (default 127.0.0.1) and DECK_PORT (default 8080),
/// validating both.
pub fn load() -> Result<Config, String> {
    let host = std::env::var("DECK_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port = std::env::var("DECK_PORT").unwrap_or_else(|_| "8080".to_string());
    let host = host
        .parse::<IpAddr>()
        .map_err(|_| format!("DECK_HOST must be an IP address, got {host:?}"))?;
    let port = validate::port(&port)?;
    let files_dir = std::env::var("DECK_FILES_DIR")
        .unwrap_or_else(|_| ".deck/data/files".to_string())
        .into();
    let max_upload_mb_raw =
        std::env::var("DECK_MAX_UPLOAD_MB").unwrap_or_else(|_| "50".to_string());
    let max_upload_mb = validate::max_upload_mb(&max_upload_mb_raw)?;
    // C6: optional bundled-email-digest SMTP config.
    let smtp_url = match std::env::var("DECK_SMTP_URL") {
        Ok(u) if !u.trim().is_empty() => {
            validate::smtp_url(&u)?;
            Some(u)
        }
        _ => None,
    };
    let smtp_from = match std::env::var("DECK_SMTP_FROM") {
        Ok(f) if !f.trim().is_empty() => {
            validate::smtp_from(&f)?;
            Some(f)
        }
        _ => None,
    };
    // C7a: SSO configuration. Each provider is off until its anchor var is
    // set; the validators fail startup with a clear message when the anchor
    // is set but a companion var is missing (no half-configured SSO).
    let oidc = validate::oidc_settings(
        &std::env::var("DECK_OIDC_ISSUER").unwrap_or_default(),
        &std::env::var("DECK_OIDC_CLIENT_ID").unwrap_or_default(),
        &std::env::var("DECK_OIDC_CLIENT_SECRET").unwrap_or_default(),
        &std::env::var("DECK_OIDC_REDIRECT_URI").unwrap_or_default(),
    )?;
    let ldap = validate::ldap_settings(
        &std::env::var("DECK_LDAP_URL").unwrap_or_default(),
        &std::env::var("DECK_LDAP_BASE_DN").unwrap_or_default(),
        &std::env::var("DECK_LDAP_USER_DN_TEMPLATE").unwrap_or_default(),
        &std::env::var("DECK_LDAP_SEARCH_BASE").unwrap_or_default(),
        &std::env::var("DECK_LDAP_USER_ATTR").unwrap_or_default(),
        &std::env::var("DECK_LDAP_EMAIL_ATTR").unwrap_or_default(),
        &std::env::var("DECK_LDAP_NAME_ATTR").unwrap_or_default(),
    )?;
    let scim_token = std::env::var("DECK_SCIM_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    // C10a: Web Push (VAPID). Blank/blank = disabled (resolved by the
    // pure, unit-tested `push::resolve_vapid`; a half-set pair or a
    // non-mailto subject fails startup with a clear message).
    let push = crate::push::resolve_vapid(
        &std::env::var("DECK_VAPID_PRIVATE_KEY").unwrap_or_default(),
        &std::env::var("DECK_VAPID_SUBJECT").unwrap_or_default(),
    )?;
    // C11: LiveKit voice huddles. All three blank = disabled (the web app
    // hides the mic button; the token endpoint 503s). A partially set trio
    // or a malformed value fails startup (see validate::livekit_settings).
    let livekit = validate::livekit_settings(
        &std::env::var("DECK_LIVEKIT_URL").unwrap_or_default(),
        &std::env::var("DECK_LIVEKIT_API_KEY").unwrap_or_default(),
        &std::env::var("DECK_LIVEKIT_API_SECRET").unwrap_or_default(),
    )?;
    Ok(Config {
        host,
        port,
        web_dist: web_dist_path(),
        files_dir,
        max_upload_mb,
        smtp_url,
        smtp_from,
        oidc,
        ldap,
        scim_token,
        push,
        livekit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Single test: env vars are process-global, so keep mutations sequential.
    #[test]
    fn load_env_behavior() {
        std::env::remove_var("DECK_HOST");
        std::env::remove_var("DECK_PORT");
        std::env::remove_var("DECK_FILES_DIR");
        std::env::remove_var("DECK_MAX_UPLOAD_MB");
        std::env::remove_var("DECK_SMTP_URL");
        std::env::remove_var("DECK_SMTP_FROM");
        // C7a: SSO is off unless configured.
        std::env::remove_var("DECK_OIDC_ISSUER");
        std::env::remove_var("DECK_OIDC_CLIENT_ID");
        std::env::remove_var("DECK_OIDC_CLIENT_SECRET");
        std::env::remove_var("DECK_OIDC_REDIRECT_URI");
        std::env::remove_var("DECK_LDAP_URL");
        std::env::remove_var("DECK_LDAP_BASE_DN");
        std::env::remove_var("DECK_LDAP_USER_DN_TEMPLATE");
        std::env::remove_var("DECK_LDAP_SEARCH_BASE");
        std::env::remove_var("DECK_LDAP_USER_ATTR");
        std::env::remove_var("DECK_LDAP_EMAIL_ATTR");
        std::env::remove_var("DECK_LDAP_NAME_ATTR");
        std::env::remove_var("DECK_SCIM_TOKEN");
        // C10a: push is off unless configured.
        std::env::remove_var("DECK_VAPID_PRIVATE_KEY");
        std::env::remove_var("DECK_VAPID_SUBJECT");
        // C11: voice is off unless configured.
        std::env::remove_var("DECK_LIVEKIT_URL");
        std::env::remove_var("DECK_LIVEKIT_API_KEY");
        std::env::remove_var("DECK_LIVEKIT_API_SECRET");
        let c = load().expect("load with defaults");
        assert_eq!(c.host, std::net::IpAddr::from([127, 0, 0, 1]));
        assert_eq!(c.port, 8080);
        // C5 defaults: files under the local state dir, 50 MiB upload cap.
        assert_eq!(c.files_dir, std::path::PathBuf::from(".deck/data/files"));
        assert_eq!(c.max_upload_mb, 50);
        // C6: SMTP is optional — unset means the digest task is off.
        assert!(c.smtp_url.is_none());
        assert!(c.smtp_from.is_none());
        // C7a: SSO is off by default (every provider disabled).
        assert!(c.oidc.is_none());
        assert!(c.ldap.is_none());
        assert!(c.scim_token.is_none());
        // C10a: push is disabled by default (no VAPID key configured).
        assert!(!c.push.enabled);
        // C11: voice is disabled by default (no LiveKit configured).
        assert!(c.livekit.is_none());

        std::env::set_var("DECK_PORT", "not-a-port");
        let err = load().expect_err("bad port must fail");
        assert!(err.contains("DECK_PORT"), "clear message: {err}");
        std::env::remove_var("DECK_PORT");

        std::env::set_var("DECK_FILES_DIR", "custom/files");
        std::env::set_var("DECK_MAX_UPLOAD_MB", "7");
        let c = load().expect("load with overrides");
        assert_eq!(c.files_dir, std::path::PathBuf::from("custom/files"));
        assert_eq!(c.max_upload_mb, 7);
        std::env::remove_var("DECK_FILES_DIR");

        std::env::set_var("DECK_MAX_UPLOAD_MB", "0");
        let err = load().expect_err("zero cap must fail");
        assert!(err.contains("DECK_MAX_UPLOAD_MB"), "clear message: {err}");
        std::env::remove_var("DECK_MAX_UPLOAD_MB");

        // C6: bad SMTP config must fail with a clear message; a loopback
        // placeholder URL is accepted (tests/demos run a local relay).
        std::env::set_var("DECK_SMTP_URL", "not-a-url");
        let err = load().expect_err("bad smtp url must fail");
        assert!(err.contains("DECK_SMTP_URL"), "clear message: {err}");
        std::env::remove_var("DECK_SMTP_URL");
        std::env::set_var("DECK_SMTP_URL", "smtp://127.0.0.1:1025");
        std::env::set_var("DECK_SMTP_FROM", "deck@localhost");
        let c = load().expect("load with smtp config");
        assert_eq!(c.smtp_url.as_deref(), Some("smtp://127.0.0.1:1025"));
        assert_eq!(c.smtp_from.as_deref(), Some("deck@localhost"));
        std::env::remove_var("DECK_SMTP_URL");
        std::env::remove_var("DECK_SMTP_FROM");
    }
}
