//! Pure validation helpers shared by config loading and `deck init`.
//!
//! Every function returns `Result<(), String>` with a human-readable error;
//! nothing here panics.

use std::net::IpAddr;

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
}
