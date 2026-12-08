//! C7b: audit log.
//!
//! Every security- and admin-relevant mutation appends an immutable row to
//! `audit_events` (migration 0010). Rows are append-only: nothing in the
//! codebase updates or deletes audit rows — the retention sweep purges
//! messages, never audit history.
//!
//! FAILURE POLICY (stated): when the caller already runs in a transaction,
//! use [`record_tx`] — an audit INSERT failure there rolls the primary
//! action back, which is deliberate: a mutation whose audit row cannot be
//! written is not one we want committed silently. Handlers without a
//! transaction use [`record_best_effort`], which logs the failure instead of
//! propagating it so the audit trail can never take a primary path down.
//!
//! CONTENT RULE: never audit-log passwords, tokens, or any meta containing
//! secrets. `meta` is free-form JSONB and is kept to small descriptive
//! values: ids, enums, field names, counts.

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// The actor source — matches the CHECK constraint in migration 0010.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorSource {
    /// A human acting through their own credentials.
    User,
    /// A background job (the retention sweep).
    System,
    /// Provisioned or mutated via SCIM (no end-user credentials).
    Scim,
    /// An SSO login (OIDC / LDAP), no password involved.
    Sso,
}

impl ActorSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            ActorSource::User => "user",
            ActorSource::System => "system",
            ActorSource::Scim => "scim",
            ActorSource::Sso => "sso",
        }
    }
}

/// A closed set of audit actions (newtype over the stored string).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditAction(&'static str);

impl AuditAction {
    pub const REGISTER: Self = Self("auth.register");
    pub const LOGIN: Self = Self("auth.login");
    pub const LOGIN_FAILED: Self = Self("auth.login_failed");
    pub const LOGOUT: Self = Self("auth.logout");
    pub const PASSWORD_CHANGED: Self = Self("auth.password_changed");
    /// Security signal: a refresh token was replayed and its whole family
    /// was revoked (the account may be compromised).
    pub const REFRESH_REPLAY: Self = Self("auth.refresh_replay");
    pub const SSO_LOGIN: Self = Self("sso.login");
    pub const SCIM_CREATE: Self = Self("scim.create");
    pub const SCIM_PATCH: Self = Self("scim.patch");
    pub const SCIM_DELETE: Self = Self("scim.delete");
    pub const USER_INVITED: Self = Self("admin.user_invited");
    pub const USER_DEACTIVATED: Self = Self("admin.user_deactivated");
    pub const USER_ENABLED: Self = Self("admin.user_enabled");
    pub const USER_ROLE_CHANGED: Self = Self("admin.user_role_changed");
    pub const TEAM_CREATED: Self = Self("admin.team_created");
    pub const CHANNEL_CREATED: Self = Self("admin.channel_created");
    pub const SETTINGS_CHANGED: Self = Self("admin.settings_changed");
    /// Written by the retention sweep after each non-empty purge.
    pub const RETENTION_PURGED: Self = Self("retention.purged");
    /// C8a: a request was filed into the visible backlog board.
    pub const REQUEST_CREATED: Self = Self("request.created");
    /// C8a: an admin triaged a request (status / assignee / close).
    pub const REQUEST_TRIAGED: Self = Self("request.triaged");
    // NOTE (C10a): there is deliberately NO `push.subscription_added`
    // (or removed) action. A push subscription is a private per-user
    // client preference — the actor is always the user themselves, and
    // the stored payload is a device credential. Accumulating per-user
    // device-credential churn in the append-only, admin-readable audit
    // log would be a privacy regression for zero security value (the
    // rows live in push_subscriptions, scoped to the owning user, and
    // cascade-delete with the user). Same posture as pin/bookmark
    // activity: recorded where it matters, not audited.
    /// C8b: an admin pinned a message in a channel.
    pub const MESSAGE_PINNED: Self = Self("message.pinned");
    /// C8b: an admin removed a channel pin.
    pub const MESSAGE_UNPINNED: Self = Self("message.unpinned");
    /// C8b: a channel member exported the channel's full history.
    pub const CHANNEL_EXPORTED: Self = Self("channel.exported");
    /// C9: an admin created a bot identity + its first webhook token.
    pub const BOT_CREATED: Self = Self("bot.created");
    /// C9: an admin revoked a bot webhook token.
    ///
    /// AUDIT POLICY (stated): individual bot message posts and reminder
    /// sweeps are deliberately NOT audited — a CI bot posting on every
    /// build would flood the append-only log, and the message history /
    /// the posted reminder message is the durable record (see bots.rs).
    pub const BOT_REVOKED: Self = Self("bot.revoked");

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Every known action (unit-tested for non-empty + unique).
pub const ALL_ACTIONS: &[AuditAction] = &[
    AuditAction::REGISTER,
    AuditAction::LOGIN,
    AuditAction::LOGIN_FAILED,
    AuditAction::LOGOUT,
    AuditAction::PASSWORD_CHANGED,
    AuditAction::REFRESH_REPLAY,
    AuditAction::SSO_LOGIN,
    AuditAction::SCIM_CREATE,
    AuditAction::SCIM_PATCH,
    AuditAction::SCIM_DELETE,
    AuditAction::USER_INVITED,
    AuditAction::USER_DEACTIVATED,
    AuditAction::USER_ENABLED,
    AuditAction::USER_ROLE_CHANGED,
    AuditAction::TEAM_CREATED,
    AuditAction::CHANNEL_CREATED,
    AuditAction::SETTINGS_CHANGED,
    AuditAction::RETENTION_PURGED,
    AuditAction::REQUEST_CREATED,
    AuditAction::REQUEST_TRIAGED,
    AuditAction::MESSAGE_PINNED,
    AuditAction::MESSAGE_UNPINNED,
    AuditAction::CHANNEL_EXPORTED,
    AuditAction::BOT_CREATED,
    AuditAction::BOT_REVOKED,
];

/// One audit event (the row shape of `audit_events`).
#[derive(Debug, Clone)]
pub struct AuditEvent {
    /// The responsible account (NULL when unknown — e.g. a failed login).
    pub actor_id: Option<Uuid>,
    pub source: ActorSource,
    /// Denormalized for rows whose actor_id is NULL or whose account is
    /// deleted later (the FK is ON DELETE SET NULL).
    pub actor_email: Option<String>,
    pub action: AuditAction,
    /// What kind of thing was affected ('user', 'team', 'channel', ...).
    /// A closed vocabulary, so a static slice keeps every call site
    /// allocation-free.
    pub target_type: Option<&'static str>,
    pub target_id: Option<String>,
    /// Small descriptive JSON — never secrets (see module docs).
    pub meta: serde_json::Value,
}

const INSERT_SQL: &str = "INSERT INTO audit_events
    (actor_id, actor_source, actor_email, action, target_type, target_id, meta)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";

/// The single INSERT shared by [`record_tx`] and [`record_pool`].
fn insert<'e>(e: &'e AuditEvent) -> sqlx::query::Query<'e, Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(INSERT_SQL)
        .bind(e.actor_id)
        .bind(e.source.as_str())
        .bind(&e.actor_email)
        .bind(e.action.as_str())
        .bind(e.target_type)
        .bind(&e.target_id)
        .bind(&e.meta)
}

/// Record an event in the caller's transaction. Failure here rolls the
/// primary action back on drop — acceptable and deliberate (see module docs).
///
/// (sqlx 0.9 removed the `Executor` impl for `&mut Transaction`; the
/// documented fix is a deref to the inner connection, as the rest of the
/// codebase already does. The parameter is itself a `&mut Transaction`,
/// so two derefs reach the `PgConnection`: the first peels the reference,
/// the second follows `Deref`.)
pub async fn record_tx<'t>(
    tx: &mut Transaction<'t, Postgres>,
    e: &AuditEvent,
) -> Result<(), sqlx::Error> {
    insert(e).execute(&mut **tx).await.map(|_| ())
}

/// Record an event in its own transaction on the pool.
pub async fn record_pool(pool: &PgPool, e: &AuditEvent) -> Result<(), sqlx::Error> {
    // sqlx 0.9's `execute` yields the row-count result; this sink only
    // cares that the INSERT succeeded.
    insert(e).execute(pool).await.map(|_| ())
}

/// Fire-and-forget audit write for handlers without a surrounding
/// transaction: a failure is logged and NOT propagated (the audit trail
/// must not break the primary action — see module docs).
pub async fn record_best_effort(pool: &PgPool, e: &AuditEvent) {
    if let Err(err) = record_pool(pool, e).await {
        eprintln!("audit: failed to record {}: {err}", e.action.as_str());
    }
}

/// RFC 4180 field quoting: a field is quoted when it contains a comma,
/// double quote, or a CR/LF; embedded quotes are doubled. Everything else
/// passes through unquoted (byte-safe for unicode — `&str` in, bytes out).
pub fn csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        let mut out = String::with_capacity(s.len() + 2);
        out.push('"');
        for c in s.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
        out
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn csv_field_quoting_table() {
        // Plain: unquoted.
        assert_eq!(csv_field("abc"), "abc");
        // Empty: unquoted.
        assert_eq!(csv_field(""), "");
        // Comma: quoted.
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        // Embedded quote: quoted, doubled.
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        // Newline: quoted.
        assert_eq!(csv_field("a\nb"), "\"a\nb\"");
        // Carriage return: quoted.
        assert_eq!(csv_field("a\rb"), "\"a\rb\"");
        // Unicode: passes through unquoted.
        assert_eq!(csv_field("héllo — 日本語"), "héllo — 日本語");
        // Nested quotes + comma + newline combined.
        assert_eq!(csv_field("\"x\",y\nz"), "\"\"\"x\"\",y\nz\"");
    }

    #[test]
    fn actions_are_nonempty_and_unique() {
        assert!(!ALL_ACTIONS.is_empty());
        let mut seen = HashSet::new();
        for a in ALL_ACTIONS {
            assert!(seen.insert(a.as_str()), "duplicate action: {}", a.as_str());
        }
    }
}
