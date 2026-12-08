//! Deck — single-company self-hosted chat.
//!
//! CLI entry point: `deck serve` (default) starts the HTTP server;
//! `deck init` runs the first-run setup wizard. All server modules live in
//! the `deck-server` library target (lib.rs) so integration tests can call
//! pure functions (audit CSV quoting, retention sweep) directly; this is a
//! thin CLI wrapper around it.

use std::sync::Arc;

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use deck_server::{
    app, bots, config, db, digest, envfile, hub, huddle, init, metrics, push, retention, sessions,
    sso, validate,
};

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
    /// C10a: generate a VAPID keypair for Web Push and PRINT it
    /// (nothing is written to disk; see `push::vapid_gen` for the
    /// key-type/format details)
    VapidGen,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Command::Serve) => serve(),
        Some(Command::Init) => init::run(),
        Some(Command::VapidGen) => push::vapid_gen(),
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

    // C10a: Web Push (VAPID). The private key is parsed ONCE here (a
    // malformed value fails startup, not the first push) and only the
    // derived PUBLIC key is ever served — never the private one.
    let push = match push::PushState::from_config(&config.push) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if push.enabled {
        println!("push: enabled (VAPID web push; subject set at boot)");
    } else {
        println!("push: disabled (no VAPID key)");
    }

    // C11: voice huddles (LiveKit). When configured, the client WebSocket
    // URL is derived ONCE here (a malformed value fails startup, not first
    // join) and the API key/secret stay in HuddleState — never logged,
    // never served to clients (only the derived ws URL is).
    let huddle = match huddle::HuddleState::from_config(&config.livekit) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if huddle.enabled {
        println!(
            "voice: enabled (LiveKit at {})",
            config
                .livekit
                .as_ref()
                .expect("enabled implies settings")
                .api_url
        );
    } else {
        println!("voice: disabled (LiveKit not configured)");
    }

    // C7b: message retention sweep. Daily (first run 5 min after boot, then
    // every 24h) it deletes messages older than company_settings.retention_days
    // when that policy is set; NULL (the default) = keep forever, so the
    // sweep is a no-op unless an admin opts in. See retention.rs.
    retention::spawn(pool.clone());
    // Log the policy in effect at boot (one cheap read; the sweep itself
    // re-reads it daily, so drift here is cosmetic only).
    match sqlx::query_scalar::<_, Option<i32>>(
        "SELECT retention_days FROM company_settings WHERE id = 1",
    )
    .fetch_one(&pool)
    .await
    {
        Ok(Some(days)) => {
            println!("retention: daily sweep enabled (policy: {days} days)")
        }
        Ok(None) => {
            println!("retention: daily sweep enabled (policy: keep-forever until an admin sets a retention policy)")
        }
        Err(e) => eprintln!("retention: could not read the current policy at startup: {e}"),
    }

    // C9: /remind reminder sweep — the FASTEST background job in the
    // server (first run 10 s after boot, then every 30 s; the retention
    // sweep is daily). A reminder must fire within roughly a minute of
    // its due_at; the sweep posts due reminders AS THE USER and drops
    // reminders whose author left the channel. See bots.rs.
    let hub = Arc::new(hub::Hub::new());
    bots::spawn(pool.clone(), Arc::clone(&hub));
    println!("reminders: sweep every 30 s (first run 10 s after boot)");

    // Shared state: Postgres is the only durable store; hub/sessions/metrics
    // are in-memory (single node by design — multi-node later = stateless
    // WS nodes + pub/sub).
    let state = app::AppState {
        pool,
        hub,
        sessions: Arc::new(sessions::Sessions::new()),
        metrics: Arc::new(metrics::Metrics::new()),
        files_dir: config.files_dir.clone(),
        max_upload_mb: config.max_upload_mb,
        sso,
        push,
        huddle,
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
