//! Pure validation helpers shared by config loading and `deck init`.
//!
//! Every function returns `Result<(), String>` with a human-readable error;
//! nothing here panics.

use std::net::IpAddr;

/// C7a: resolved OIDC (OpenID Connect) settings. All values trimmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcSettings {
    /// Issuer URL (the `iss` of the provider; discovery runs against it).
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    /// Where the provider redirects back to (`/auth/oidc/callback`).
    pub redirect_uri: String,
}

/// C7a: resolved LDAP/AD settings. All values trimmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LdapSettings {
    /// `ldap://` (plain) or `ldaps://` (TLS) server URL.
    pub url: String,
    /// Directory base DN (validated at startup; scopes the directory).
    pub base_dn: String,
    /// Template for the user's OWN DN: `{user}` is replaced with the
    /// username (RFC4515-escaped), and the bind runs as that DN with the
    /// user's password — a successful bind proves the credentials.
    pub user_dn_template: String,
    /// Base DN the login search runs under.
    pub search_base: String,
    /// Attribute matched against the username (default sAMAccountName).
    pub user_attr: String,
    /// Attribute holding the email (default mail).
    pub email_attr: String,
    /// Attribute holding the display name (default displayName).
    pub name_attr: String,
}

/// An LDAP attribute name: 1..=64 alphanumeric characters (attribute
/// names in search filters are NOT values — a bad name breaks the filter
/// grammar or lets the config inject filter syntax).
fn ldap_attr(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 || !name.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "LDAP attribute name must be 1..=64 alphanumeric characters, got {name:?}"
        ));
    }
    Ok(())
}

/// C7a: parse + validate the OIDC env vars. `Ok(None)` when the issuer is
/// blank/absent (SSO off); `Err` with a clear message when the issuer is
/// set but any other required value is missing or malformed.
pub fn oidc_settings(
    issuer: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
) -> Result<Option<OidcSettings>, String> {
    let issuer = issuer.trim();
    if issuer.is_empty() {
        return Ok(None);
    }
    let client_id = client_id.trim();
    let client_secret = client_secret.trim();
    let redirect_uri = redirect_uri.trim();
    let parsed = url::Url::parse(issuer)
        .map_err(|_| format!("DECK_OIDC_ISSUER must be an absolute http(s) URL, got {issuer:?}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!(
            "DECK_OIDC_ISSUER must use the http or https scheme, got {issuer:?}"
        ));
    }
    match parsed.host_str() {
        Some(host) if !host.is_empty() => {}
        _ => return Err(format!("DECK_OIDC_ISSUER has no host, got {issuer:?}")),
    }
    if client_id.is_empty() {
        return Err("DECK_OIDC_CLIENT_ID is required when DECK_OIDC_ISSUER is set".into());
    }
    if client_secret.is_empty() {
        return Err("DECK_OIDC_CLIENT_SECRET is required when DECK_OIDC_ISSUER is set".into());
    }
    if redirect_uri.is_empty() {
        return Err("DECK_OIDC_REDIRECT_URI is required when DECK_OIDC_ISSUER is set".into());
    }
    let redirect = url::Url::parse(redirect_uri).map_err(|_| {
        format!(
            "DECK_OIDC_REDIRECT_URI must be an absolute URL (e.g. https://deck.example.com/auth/oidc/callback), got {redirect_uri:?}"
        )
    })?;
    if redirect.scheme() != "https" && redirect.scheme() != "http" {
        return Err(format!(
            "DECK_OIDC_REDIRECT_URI must use the http or https scheme, got {redirect_uri:?}"
        ));
    }
    Ok(Some(OidcSettings {
        issuer: issuer.to_string(),
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
        redirect_uri: redirect_uri.to_string(),
    }))
}

/// C11: resolved LiveKit settings (DECK_LIVEKIT_*). All values trimmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveKitSettings {
    /// LiveKit server API base (http(s)://host[:port][/path]).
    pub api_url: String,
    /// API key — exactly 10 alphanumeric characters (LiveKit's documented
    /// key format; the key is never served to clients, only used to sign).
    pub api_key: String,
    /// API secret — at least 20 alphanumeric characters.
    pub api_secret: String,
}

/// C11: parse + validate the LiveKit env vars. `Ok(None)` when all three
/// are blank/absent (voice disabled — the web app hides the mic button and
/// the token endpoint 503s); `Err` with a clear message when only some are
/// set (no half-configured voice) or when a value is malformed: the URL
/// must be http(s) with a host, the key must be exactly 10 alphanumeric
/// characters, the secret at least 20.
pub fn livekit_settings(
    api_url: &str,
    api_key: &str,
    api_secret: &str,
) -> Result<Option<LiveKitSettings>, String> {
    let api_url = api_url.trim();
    let api_key = api_key.trim();
    let api_secret = api_secret.trim();
    if api_url.is_empty() && api_key.is_empty() && api_secret.is_empty() {
        return Ok(None);
    }
    if api_url.is_empty() || api_key.is_empty() || api_secret.is_empty() {
        return Err(
            "DECK_LIVEKIT_URL, DECK_LIVEKIT_API_KEY and DECK_LIVEKIT_API_SECRET must be set \
             together (all three, or none) — voice is disabled only when all three are blank"
                .to_string(),
        );
    }
    let parsed = url::Url::parse(api_url).map_err(|_| {
        format!("DECK_LIVEKIT_URL must be an absolute http(s) URL, got {api_url:?}")
    })?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!(
            "DECK_LIVEKIT_URL must use the http or https scheme, got {api_url:?}"
        ));
    }
    match parsed.host_str() {
        Some(host) if !host.is_empty() => {}
        _ => return Err(format!("DECK_LIVEKIT_URL has no host, got {api_url:?}")),
    }
    if api_key.len() != 10 || !api_key.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "DECK_LIVEKIT_API_KEY must be exactly 10 alphanumeric characters (LiveKit's key format), got {} chars",
            api_key.len()
        ));
    }
    if api_secret.len() < 20 || !api_secret.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "DECK_LIVEKIT_API_SECRET must be at least 20 alphanumeric characters, got {} chars",
            api_secret.len()
        ));
    }
    Ok(Some(LiveKitSettings {
        api_url: api_url.to_string(),
        api_key: api_key.to_string(),
        api_secret: api_secret.to_string(),
    }))
}

/// C7a: parse + validate the LDAP/AD env vars. `Ok(None)` when the URL is
/// blank/absent (LDAP SSO off); `Err` with a clear message otherwise.
pub fn ldap_settings(
    url: &str,
    base_dn: &str,
    user_dn_template: &str,
    search_base: &str,
    user_attr: &str,
    email_attr: &str,
    name_attr: &str,
) -> Result<Option<LdapSettings>, String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(None);
    }
    if !url.starts_with("ldap://") && !url.starts_with("ldaps://") {
        return Err(format!(
            "DECK_LDAP_URL must start with ldap:// or ldaps://, got {url:?}"
        ));
    }
    let base_dn = base_dn.trim();
    if base_dn.is_empty() {
        return Err("DECK_LDAP_BASE_DN is required when DECK_LDAP_URL is set".into());
    }
    let user_dn_template = user_dn_template.trim();
    if !user_dn_template.contains("{user}") {
        return Err(format!(
            "DECK_LDAP_USER_DN_TEMPLATE must contain {{user}} for the username substitution, got {user_dn_template:?}"
        ));
    }
    let search_base = search_base.trim();
    if search_base.is_empty() {
        return Err("DECK_LDAP_SEARCH_BASE is required when DECK_LDAP_URL is set".into());
    }
    let user_attr = user_attr.trim();
    let email_attr = email_attr.trim();
    let name_attr = name_attr.trim();
    // Attribute NAMES are config (not user input): they default to the
    // Active Directory standard set when blank.
    let user_attr = if user_attr.is_empty() {
        "sAMAccountName"
    } else {
        user_attr
    };
    let email_attr = if email_attr.is_empty() {
        "mail"
    } else {
        email_attr
    };
    let name_attr = if name_attr.is_empty() {
        "displayName"
    } else {
        name_attr
    };
    ldap_attr(user_attr)?;
    ldap_attr(email_attr)?;
    ldap_attr(name_attr)?;
    Ok(Some(LdapSettings {
        url: url.to_string(),
        base_dn: base_dn.to_string(),
        user_dn_template: user_dn_template.to_string(),
        search_base: search_base.to_string(),
        user_attr: user_attr.to_string(),
        email_attr: email_attr.to_string(),
        name_attr: name_attr.to_string(),
    }))
}

/// Validate a port: a u16 in 1..=65535.
pub fn port(s: &str) -> Result<u16, String> {
    match s.parse::<u16>() {
        Ok(p) if p != 0 => Ok(p),
        _ => Err(format!(
            "DECK_PORT must be a port between 1 and 65535, got {s:?}"
        )),
    }
}

/// Validate a bind host: must parse as an IP address.
pub fn host(s: &str) -> Result<(), String> {
    s.parse::<IpAddr>()
        .map(|_| ())
        .map_err(|_| format!("{s:?} is not a valid IP address (IPv4 or IPv6)"))
}

/// Validate a Postgres URL: non-empty, postgres/postgresql scheme, no
/// CHANGE_ME placeholders left.
pub fn postgres_url(s: &str) -> Result<(), String> {
    if s.is_empty() {
        return Err("Postgres URL cannot be empty".into());
    }
    if s.contains("CHANGE_ME") {
        return Err("Postgres URL still contains CHANGE_ME — replace it with real values".into());
    }
    if s.starts_with("postgres://") || s.starts_with("postgresql://") {
        Ok(())
    } else {
        Err("Postgres URL must start with postgres:// or postgresql://".into())
    }
}

/// Validate an admin email: basic `local@domain.tld` shape.
pub fn email(s: &str) -> Result<(), String> {
    let err = || format!("{s:?} is not a valid email address");
    let (local, domain) = s.split_once('@').ok_or_else(err)?;
    if local.is_empty()
        || !local.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || b == b'.'
                || b == b'_'
                || b == b'%'
                || b == b'+'
                || b == b'-'
        })
    {
        return Err(err());
    }
    let parts: Vec<&str> = domain.split('.').collect();
    if parts.len() < 2 {
        return Err(err());
    }
    for part in &parts[..parts.len() - 1] {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(err());
        }
    }
    let tld = parts.last().unwrap();
    if tld.len() < 2 || !tld.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(err());
    }
    Ok(())
}

/// Validate a Postgres password: at least 8 chars, no CHANGE_ME placeholder.
pub fn postgres_password(s: &str) -> Result<(), String> {
    if s.contains("CHANGE_ME") {
        return Err("password must not contain CHANGE_ME".into());
    }
    if s.len() < 8 {
        return Err("password must be at least 8 characters long".into());
    }
    Ok(())
}

/// Validate the upload size cap (DECK_MAX_UPLOAD_MB): a whole number of MiB
/// >= 1. Zero would silently disable the cap; overflow is a config error.
pub fn max_upload_mb(s: &str) -> Result<u64, String> {
    match s.trim().parse::<u64>() {
        Ok(v) if v >= 1 => Ok(v),
        _ => Err(format!(
            "DECK_MAX_UPLOAD_MB must be a whole number of MiB >= 1, got {s:?}"
        )),
    }
}

/// Validate an SMTP URL (DECK_SMTP_URL): `smtp://` or `smtps://` scheme with
/// a non-empty authority (host). No CHANGE_ME placeholders left.
pub fn smtp_url(s: &str) -> Result<(), String> {
    if s.contains("CHANGE_ME") {
        return Err("DECK_SMTP_URL still contains CHANGE_ME — replace it with real values".into());
    }
    let rest = s
        .strip_prefix("smtp://")
        .or_else(|| s.strip_prefix("smtps://"))
        .ok_or_else(|| format!("DECK_SMTP_URL must start with smtp:// or smtps://, got {s:?}"))?;
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    if host_part.is_empty() {
        return Err(format!("DECK_SMTP_URL has no host, got {s:?}"));
    }
    Ok(())
}

/// Validate an SMTP From address (DECK_SMTP_FROM): a `local@domain` mailbox
/// with a single '@' and non-empty halves. Deliberately looser than
/// `email()` — internal relays accept hostnames without TLD dots
/// (e.g. `deck@localhost`).
pub fn smtp_from(s: &str) -> Result<(), String> {
    if s.matches('@').count() != 1 {
        return Err(format!(
            "DECK_SMTP_FROM must be a mailbox address like name@example.com, got {s:?}"
        ));
    }
    let (local, domain) = s.split_once('@').expect("count checked");
    if local.is_empty() || domain.is_empty() {
        return Err(format!(
            "DECK_SMTP_FROM must be a mailbox address like name@example.com, got {s:?}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_accepts_valid() {
        assert_eq!(port("8080").unwrap(), 8080);
        assert_eq!(port("1").unwrap(), 1);
        assert_eq!(port("65535").unwrap(), 65535);
    }

    #[test]
    fn port_rejects_invalid() {
        assert!(port("0").is_err());
        assert!(port("65536").is_err());
        assert!(port("abc").is_err());
        assert!(port("").is_err());
        assert!(port("-1").is_err());
    }

    #[test]
    fn host_accepts_ips() {
        assert!(host("127.0.0.1").is_ok());
        assert!(host("0.0.0.0").is_ok());
        assert!(host("::1").is_ok());
    }

    #[test]
    fn host_rejects_non_ips() {
        assert!(host("localhost").is_err());
        assert!(host("999.1.1.1").is_err());
        assert!(host("").is_err());
    }

    #[test]
    fn postgres_url_accepts_valid() {
        assert!(postgres_url("postgres://127.0.0.1:5432/deck").is_ok());
        assert!(postgres_url("postgresql://localhost:5432/deck").is_ok());
    }

    #[test]
    fn postgres_url_rejects_invalid() {
        assert!(postgres_url("").is_err());
        assert!(postgres_url("mysql://deck@localhost/deck").is_err());
        assert!(postgres_url("postgres://deck:CHANGE_ME@127.0.0.1:5432/deck").is_err());
    }

    #[test]
    fn email_accepts_valid() {
        assert!(email("admin@example.com").is_ok());
        assert!(email("a.b+c_d%e@sub.domain.org").is_ok());
        assert!(email("x@host.co").is_ok());
    }

    #[test]
    fn email_rejects_invalid() {
        assert!(email("no-at-sign").is_err());
        assert!(email("@domain.com").is_err());
        assert!(email("admin@").is_err());
        assert!(email("admin@domain").is_err());
        assert!(email("admin@domain.c").is_err());
        assert!(email("ad min@domain.com").is_err());
        assert!(email("admin@.domain.com").is_err());
    }

    #[test]
    fn postgres_password_rules() {
        assert!(postgres_password("short").is_err());
        assert!(postgres_password("CHANGE_ME").is_err());
        assert!(postgres_password("s3cret-value").is_ok());
    }

    #[test]
    fn max_upload_mb_rules() {
        assert_eq!(max_upload_mb("50").unwrap(), 50);
        assert_eq!(max_upload_mb(" 1 ").unwrap(), 1);
        assert!(max_upload_mb("0").is_err(), "zero would disable the cap");
        assert!(max_upload_mb("abc").is_err());
        assert!(max_upload_mb("1.5").is_err());
        assert!(max_upload_mb("-4").is_err());
        assert!(
            max_upload_mb("99999999999999999999999").is_err(),
            "overflow"
        );
    }

    #[test]
    fn smtp_url_rules() {
        assert!(smtp_url("smtp://127.0.0.1:1025").is_ok());
        assert!(smtp_url("smtp://user:***@127.0.0.1:25").is_ok());
        assert!(smtp_url("smtps://mailer@smtp.example.com:465").is_ok());
        assert!(smtp_url("smtp://").is_err(), "no host");
        assert!(smtp_url("http://127.0.0.1:1025").is_err(), "wrong scheme");
        assert!(smtp_url("127.0.0.1:1025").is_err(), "no scheme");
        assert!(smtp_url("smtp://CHANGE_ME:CHANGE_ME@127.0.0.1:1025").is_err());
    }

    #[test]
    fn smtp_from_rules() {
        assert!(smtp_from("deck@localhost").is_ok());
        assert!(smtp_from("deck-bounces@corp.example").is_ok());
        assert!(smtp_from("deck@").is_err(), "empty domain");
        assert!(smtp_from("@localhost").is_err(), "empty local");
        assert!(smtp_from("deck").is_err(), "no at sign");
        assert!(smtp_from("deck@a@b").is_err(), "two at signs");
    }

    // C11: LiveKit config matrix. Obviously-fake fixture credentials shaped
    // like real LiveKit keys (key: 10 alphanumeric, secret: 20+).
    const LK_KEY: &str = "FAKEKEY000";
    const LK_SECRET: &str = "fakesecret0000000000000000000";

    #[test]
    fn livekit_settings_matrix() {
        // All blank / whitespace-only -> voice disabled (None), not an error.
        assert_eq!(livekit_settings("", "", "").unwrap(), None);
        assert_eq!(livekit_settings("  ", "\t", " ").unwrap(), None);
        // Partial -> error (no half-configured voice).
        assert!(livekit_settings("http://127.0.0.1:7880", "", "").is_err());
        assert!(livekit_settings("http://127.0.0.1:7880", LK_KEY, "").is_err());
        assert!(livekit_settings("", LK_KEY, LK_SECRET).is_err());
        assert!(livekit_settings("", "", LK_SECRET).is_err());
        assert!(livekit_settings("", LK_KEY, "").is_err());
        // Bad URL shapes.
        assert!(
            livekit_settings("ftp://127.0.0.1:7880", LK_KEY, LK_SECRET).is_err(),
            "non-http scheme"
        );
        assert!(
            livekit_settings("nope", LK_KEY, LK_SECRET).is_err(),
            "unparseable"
        );
        assert!(
            livekit_settings("http://", LK_KEY, LK_SECRET).is_err(),
            "no host"
        );
        assert!(
            livekit_settings("127.0.0.1:7880", LK_KEY, LK_SECRET).is_err(),
            "no scheme"
        );
        // Key shape: exactly 10 alphanumeric.
        assert!(
            livekit_settings("http://127.0.0.1:7880", "fakekey", LK_SECRET).is_err(),
            "9 chars"
        );
        assert!(
            livekit_settings("http://127.0.0.1:7880", "FAKEKEY0000", LK_SECRET).is_err(),
            "11 chars"
        );
        assert!(
            livekit_settings("http://127.0.0.1:7880", "FAKE-KEY!!", LK_SECRET).is_err(),
            "non-alnum"
        );
        assert!(
            livekit_settings("http://127.0.0.1:7880", "", LK_SECRET).is_err(),
            "blank"
        );
        // Secret shape: 20+ alphanumeric.
        assert!(
            livekit_settings("http://127.0.0.1:7880", LK_KEY, "short").is_err(),
            "too short"
        );
        assert!(
            livekit_settings("http://127.0.0.1:7880", LK_KEY, "fakesecret").is_err(),
            "8 chars"
        );
        assert!(
            livekit_settings(
                "http://127.0.0.1:7880",
                LK_KEY,
                "fakesecret000000000000000000!"
            )
            .is_err(),
            "non-alnum"
        );
        // Valid.
        let Some(s) = livekit_settings("http://127.0.0.1:7880", LK_KEY, LK_SECRET).unwrap() else {
            panic!("valid settings must resolve");
        };
        assert_eq!(s.api_url, "http://127.0.0.1:7880");
        assert_eq!(s.api_key, LK_KEY);
        assert_eq!(s.api_secret, LK_SECRET);
        // Whitespace around values is trimmed; https is accepted.
        let Some(s) = livekit_settings(
            "  https://lk.example.com:8443/lk  ",
            " FAKEKEY000 ",
            " fakesecret0000000000000000000 ",
        )
        .unwrap() else {
            panic!("trimmed settings must resolve");
        };
        assert_eq!(s.api_url, "https://lk.example.com:8443/lk");
        assert_eq!(s.api_key, LK_KEY);
        assert_eq!(s.api_secret, LK_SECRET);
    }
}
