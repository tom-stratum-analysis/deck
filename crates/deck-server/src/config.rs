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
    pub max_upload_mb: u64,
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
    Ok(Config {
        host,
        port,
        web_dist: web_dist_path(),
        files_dir,
        max_upload_mb,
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
        let c = load().expect("load with defaults");
        assert_eq!(c.host, std::net::IpAddr::from([127, 0, 0, 1]));
        assert_eq!(c.port, 8080);
        // C5 defaults: files under the local state dir, 50 MiB upload cap.
        assert_eq!(c.files_dir, std::path::PathBuf::from(".deck/data/files"));
        assert_eq!(c.max_upload_mb, 50);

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
    }
}
