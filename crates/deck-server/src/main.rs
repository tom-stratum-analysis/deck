//! Deck — single-company self-hosted chat.
//!
//! CLI entry point: `deck serve` (default) starts the HTTP server;
//! `deck init` runs the first-run setup wizard.

mod admin;
mod app;
mod auth;
mod auth_api;
mod bearer;
mod config;
mod db;
mod digest;
mod envfile;
mod files_api;
mod hub;
mod init;
mod ldap;
mod mentions;
mod messages;
mod metrics;
mod notifications;
mod oidc;
mod scim;
mod sessions;
mod sso;
mod static_srv;
mod validate;
mod ws;

use std::sync::Arc;

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "deck",
    version,
    about = "Deck — self-hosted chat for a single company"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Start the server (default when no subcommand is given)
    Serve,
    /// First-run setup wizard: interactively create the local deck.env
    Init,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Command::Serve) => serve(),
        Some(Command::Init) => init::run(),
    }
}

#[tokio::main]
async fn serve() -> ExitCode {
    // Load the local env file (if present) before reading config, so values
    // written by `deck init` take effect without an extra shell step.
    let env_file = config::env_path();
    if Path::new(&env_file).is_file() {
        if let Err(e) = envfile::apply(&env_file) {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    }

    let config = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Connect to Postgres and apply migrations BEFORE binding the socket, so
    // a server that cannot reach its database never half-starts.
    let pg_url = match std::env::var("DECK_POSTGRES_URL") {
        Ok(u) if !u.is_empty() => u,
        _ => {
            eprintln!(
                "error: DECK_POSTGRES_URL is not set — run `deck init` or set it in deck.env"
            );
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = validate::postgres_url(&pg_url) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    // Visible before the connect attempt: a boot that is about to wait on
    // the database says so up front. Never log the URL itself (it may
    // carry credentials) — host:port at most, and here nothing.
    println!("deck: connecting to Postgres…");
    let pool = match db::connect(&pg_url).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: cannot connect to Postgres: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(e) = db::migrate(&pool).await {
        eprintln!("error: database migrations failed: {e}");
        return ExitCode::FAILURE;
    }
    println!("database migrations up to date");

    // C5: uploads land in the content-addressed dir. Creating it at boot
    // surfaces a bad DECK_FILES_DIR as a boot error, not on first upload.
    if let Err(e) = std::fs::create_dir_all(&config.files_dir) {
        eprintln!(
            "error: cannot create files dir {}: {e}",
            config.files_dir.display()
        );
        return ExitCode::FAILURE;
    }
    println!(
        "file storage: {} (upload cap {} MiB)",
        config.files_dir.display(),
        config.max_upload_mb
    );

    // C6: bundled email digest. When DECK_SMTP_URL is set, spawn the hourly
    // digest task (first run after 60 s — see digest.rs); the task owns its
    // own pool clone and never blocks the server. Unset = logged and off.
    if let Some(ref smtp_url) = config.smtp_url {
        let from = config
            .smtp_from
            .clone()
            .unwrap_or_else(|| digest::default_from(smtp_url));
        digest::spawn(pool.clone(), smtp_url.clone(), from.clone());
        println!("email digest: hourly via {smtp_url} (from: {from})");
    } else {
        println!("email digest disabled (no DECK_SMTP_URL)");
    }

    // C7a: SSO (OIDC + LDAP/AD) and SCIM state. Each provider is
    // independently off until its config is set; startup log lines below
    // make the resulting login surface visible (secrets are never logged).
    let sso = sso::SsoState::from_config(&config);
    let mut login_methods = vec!["password".to_string()];
    if sso.oidc_enabled() {
        login_methods.push("oidc".to_string());
    }
    if sso.ldap_enabled() {
        login_methods.push("ldap".to_string());
    }
    println!("sso: login via {}", login_methods.join(", "));
    println!(
        "scim: {}",
        if sso.scim_enabled() {
            "enabled (DECK_SCIM_TOKEN set)"
        } else {
            "disabled (no DECK_SCIM_TOKEN)"
        }
    );

    // Shared state: Postgres is the only durable store; hub/sessions/metrics
    // are in-memory (single node by design — multi-node later = stateless
    // WS nodes + pub/sub).
    let state = app::AppState {
        pool,
        hub: Arc::new(hub::Hub::new()),
        sessions: Arc::new(sessions::Sessions::new()),
        metrics: Arc::new(metrics::Metrics::new()),
        files_dir: config.files_dir.clone(),
        max_upload_mb: config.max_upload_mb,
        sso,
    };

    let addr = SocketAddr::new(config.host, config.port);
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => {
            println!(
                "deck {v} listening on http://{addr}/",
                v = env!("CARGO_PKG_VERSION")
            );
            match config.web_dist {
                Some(ref dir) => println!(
                    "serving web UI from {} (SPA fallback active)",
                    dir.display()
                ),
                None => println!(
                    "web/dist not found — API-only mode (build it with `npm run build` in web/)"
                ),
            }
            let router = app::router(state, config.web_dist);
            match axum::serve(listener, router).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: server failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(e) => {
            eprintln!("error: cannot bind {addr}: {e}");
            ExitCode::FAILURE
        }
    }
}
