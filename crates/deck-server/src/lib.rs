//! Deck server library target.
//!
//! All server modules live here (not in `main.rs`) so integration tests can
//! call pure or pool-backed functions directly — the audit CSV quoting rules,
//! the retention cutoff arithmetic, the keyset response builder, and the
//! `retention_sweep` itself (tests run it against a test Postgres pool).
//! `main.rs` is a thin CLI wrapper around this crate.

pub mod admin;
pub mod admin_audit;
pub mod analytics;
pub mod app;
pub mod audit;
pub mod auth;
pub mod auth_api;
pub mod bearer;
pub mod bots;
pub mod config;
pub mod db;
pub mod digest;
pub mod envfile;
pub mod export;
pub mod files_api;
pub mod hub;
pub mod huddle;
pub mod init;
pub mod ldap;
pub mod mentions;
pub mod messages;
pub mod metrics;
pub mod notifications;
pub mod oidc;
pub mod pins;
pub mod push;
pub mod requests;
pub mod retention;
pub mod scim;
pub mod sessions;
pub mod sso;
pub mod static_srv;
pub mod validate;
pub mod ws;
