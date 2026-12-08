//! Deck — single-company self-hosted chat.
//!
//! CLI entry point: `deck serve` (default) starts the HTTP server;
//! `deck init` runs the first-run setup wizard.

mod app;
mod config;
mod envfile;
mod init;
mod validate;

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

    let addr = SocketAddr::new(config.host, config.port);
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => {
            println!(
                "deck {v} listening on http://{addr}/",
                v = env!("CARGO_PKG_VERSION")
            );
            match axum::serve(listener, app::router()).await {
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
