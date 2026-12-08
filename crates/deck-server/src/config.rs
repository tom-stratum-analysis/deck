//! Server configuration, read from the process environment.

use std::net::IpAddr;

use crate::validate;

/// Resolved server configuration.
#[derive(Debug)]
pub struct Config {
    pub host: IpAddr,
    pub port: u16,
}

/// Path of the local env file (DECK_ENV_FILE, default `./deck.env`).
pub fn env_path() -> std::path::PathBuf {
    std::env::var("DECK_ENV_FILE")
        .unwrap_or_else(|_| "./deck.env".to_string())
        .into()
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
    Ok(Config { host, port })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Single test: env vars are process-global, so keep mutations sequential.
    #[test]
    fn load_env_behavior() {
        std::env::remove_var("DECK_HOST");
        std::env::remove_var("DECK_PORT");
        let c = load().expect("load with defaults");
        assert_eq!(c.host, std::net::IpAddr::from([127, 0, 0, 1]));
        assert_eq!(c.port, 8080);

        std::env::set_var("DECK_PORT", "not-a-port");
        let err = load().expect_err("bad port must fail");
        assert!(err.contains("DECK_PORT"), "clear message: {err}");

        std::env::remove_var("DECK_PORT");
    }
}
