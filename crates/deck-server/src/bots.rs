//! C9: bot API — bot identity, incoming webhook, /remind slash command.
//!
//! BOTS ARE USERS: a bot is an ordinary `users` row flagged `is_bot`
//! (migration 0013). It appears in the directory (with a BOT badge on the
//! web), can be @mentioned, and its messages are ordinary messages. It can
//! never log in: its password is an argon2id hash of 32 random bytes (the
//! same unguessable-posture as SSO auto-provisioning in `sso.rs`), and it
//! only acts through a webhook token.
//!
//! TOKENS ARE THEIR OWN CREDENTIAL SCHEME: `deckbot_<64hex>` tokens are
//! presented as `Authorization: Bearer *** but resolved through
//! `bot_tokens.token_hash` (SHA-256 of the plaintext), NOT through the
//! human session store (`bearer.rs` / `sessions.rs`). A human session can
//! never act as a bot and a bot token can never act as a human. Constant-
//! time comparison is not required: the lookup is on the SHA-256 hash and
//! its preimage resistance is the protection (the same posture as
//! `refresh_tokens`), and the `deckbot_` prefix is checked first so junk
//! never reaches the database.
//!
//! MEMBERSHIP BYPASS: bots post into ANY channel without a
//! `channel_members` row (company-wide internal tools — CI, status,
//! monitoring). See [`crate::messages::ensure_member_or_bot`] for the
//! security posture: only a valid webhook token can act as a bot user.
//!
//! AUDIT POLICY (stated): `bot.created` and `bot.revoked` are recorded.
//! Individual webhook posts are deliberately NOT audited — a CI bot
//! posting on every build would flood the append-only log, and the message
//! history itself is the durable record. Reminder sweeps are likewise
//! unaudited (the posted message is the visible artifact).
//!
//! NO NEW WS KIND: bot posts and reminder posts are ordinary `message`
//! envelopes on the channel — clients treat them exactly like any other
//! send (seq, ring, and resume all apply).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

use sha2::Digest;

use crate::admin::admin_user;
use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction, AuditEvent};
use crate::auth;
use crate::bearer::Bearer;
use crate::db;
use crate::hub::Hub;
use crate::messages::{ensure_member, message_envelope, MAX_MESSAGE_LEN};

/// Webhook token prefix. A credential that does not start with this cannot
/// be a bot token — it fails fast with 401 before any database access.
pub const TOKEN_PREFIX: &str = "deckbot_";

/// A fresh webhook token: `deckbot_` + 64 hex chars (32 random bytes). The
/// plaintext is returned ONCE at creation; only its SHA-256 is stored.
pub fn new_bot_token() -> String {
    let bytes: [u8; 32] = rand::random();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{TOKEN_PREFIX}{hex}")
}

/// SHA-256 of a token, hex. This is the value stored in
/// `bot_tokens.token_hash` and looked up at auth time (see module docs for
/// why hashing, not constant-time compare, is the protection).
pub fn token_sha256_hex(token: &str) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(token.as_bytes());
    let out = hasher.finalize();
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Cheap structural check on a presented credential (see module docs).
pub fn looks_like_bot_token(token: &str) -> bool {
    token.starts_with(TOKEN_PREFIX)
}

/// Bot display name -> slug: lowercase, non-ASCII-alphanumeric runs
/// collapse to '-', trimmed. Used only to build the placeholder email.
pub fn bot_slug(name: &str) -> String {
    let mut out = String::new();
    let mut prev_hyphen = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            prev_hyphen = false;
        } else if !prev_hyphen && !out.is_empty() {
            out.push('-');
            prev_hyphen = true;
        }
    }
    out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "bot".to_string()
    } else {
        out
    }
}

/// The placeholder email for a bot: `bot-<slug>@bots.local`. The slug keeps
/// it unique per bot name; the internal `.local` TLD is a reserved
/// non-resolvable namespace (RFC 6762), so it can never be a real address.
pub fn bot_email(name: &str) -> String {
    format!("bot-{}@bots.local", bot_slug(name))
}

// ── /remind duration parsing (pure, unit-tested) ──────────────────────────

/// How long a reminder lives before it fires.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DurationUnit {
    Seconds,
    Minutes,
    Hours,
    Days,
}

/// A parsed `<N><unit>` token.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct DurationSpec {
    pub amount: u64,
    pub unit: DurationUnit,
}

/// Why a duration token was rejected (each maps to a 400 usage error).
#[derive(Debug, PartialEq, Eq)]
pub enum DurationError {
    /// '' — no token at all.
    Empty,
    /// 'h' — a bare unit with no number.
    MissingUnit,
    /// '1.5m' / 'min' — the number is not a plain unsigned integer, or the
    /// last char is not s/m/h/d. Multi-word durations ('30 min') are NOT
    /// supported: the command takes exactly one duration token.
    NotANumber,
    /// '0m' — a reminder for zero time is meaningless.
    Zero,
    /// '91d' (or the same cap expressed in s/m/h) — beyond 90 days.
    TooLong,
}

/// Reminders may not reach further than 90 days out.
pub const MAX_REMIND_DAYS: u64 = 90;

/// Parse `<N>s|m|h|d` (case-insensitive, single token, N >= 1, max 90 d).
pub fn parse_reminder_duration(tok: &str) -> Result<DurationSpec, DurationError> {
    let t = tok.trim();
    if t.is_empty() {
        return Err(DurationError::Empty);
    }
    // Char-based split: byte-based `split_at(len-1)` would panic on
    // multi-byte units (e.g. '5é'); char boundaries are always safe.
    let chars: Vec<char> = t.chars().collect();
    let unit = match *chars.last().expect("non-empty after the check above") {
        's' | 'S' => DurationUnit::Seconds,
        'm' | 'M' => DurationUnit::Minutes,
        'h' | 'H' => DurationUnit::Hours,
        'd' | 'D' => DurationUnit::Days,
        _ => return Err(DurationError::NotANumber),
    };
    let num: String = chars[..chars.len() - 1].iter().collect();
    let amount: u64 = num.parse().map_err(|_| {
        if num.is_empty() {
            DurationError::MissingUnit
        } else {
            DurationError::NotANumber
        }
    })?;
    if amount == 0 {
        return Err(DurationError::Zero);
    }
    // Cap every unit at 90 days so a huge seconds value cannot schedule a
    // year-out "reminder" (or overflow the arithmetic below).
    let cap = match unit {
        DurationUnit::Seconds => MAX_REMIND_DAYS * 86_400,
        DurationUnit::Minutes => MAX_REMIND_DAYS * 1_440,
        DurationUnit::Hours => MAX_REMIND_DAYS * 24,
        DurationUnit::Days => MAX_REMIND_DAYS,
    };
    if amount > cap {
        return Err(DurationError::TooLong);
    }
    Ok(DurationSpec { amount, unit })
}

/// The spec expressed in whole seconds. `parse_reminder_duration` caps
/// every unit at 90 days (7 776 000 s), so this multiply cannot overflow.
pub fn duration_seconds(spec: DurationSpec) -> i64 {
    let unit = match spec.unit {
        DurationUnit::Seconds => 1,
        DurationUnit::Minutes => 60,
        DurationUnit::Hours => 3_600,
        DurationUnit::Days => 86_400,
    };
    spec.amount as i64 * unit
}

/// due_at = now + the parsed duration.
pub fn due_at_for(spec: DurationSpec, now: DateTime<Utc>) -> DateTime<Utc> {
    now + TimeDelta::seconds(duration_seconds(spec))
}

// ── command dispatch (pure, unit-tested) ──────────────────────────────────

/// What a composer submission is. The handler only translates the variants
/// to statuses, so the routing logic itself is unit-testable without a DB.
#[derive(Debug, PartialEq)]
pub enum CommandResult {
    /// '/remind 15m ship it' — ready to schedule.
    Remind {
        duration: DurationSpec,
        text: String,
    },
    /// '/foo' (any unknown slash command; the string is the command name).
    Unknown(String),
    /// Plain text — the composer should never send this here (400).
    NonSlash,
    /// '/remind' with malformed or missing args (400, body = usage string).
    Usage,
}

/// The 400 body for malformed /remind args.
pub const REMIND_USAGE: &str = "usage: /remind <N s|m|h|d> <text>";

/// Route a composer submission (pure function, unit-tested).
pub fn dispatch_command(command: &str) -> CommandResult {
    let trimmed = command.trim();
    if !trimmed.starts_with('/') {
        return CommandResult::NonSlash;
    }
    let rest = trimmed[1..].trim();
    let (head, tail) = match rest.split_once(' ') {
        Some((h, t)) => (h, t),
        None => (rest, ""),
    };
    if head != "remind" {
        // '/foo', '/remindx', '/foo bar' — the name is the first token
        // after the slash.
        return CommandResult::Unknown(head.to_string());
    }
    let (tok, text) = match tail.split_once(' ') {
        Some((t, t_rest)) => (t, t_rest),
        None => (tail, ""),
    };
    if parse_reminder_duration(tok).is_err() {
        return CommandResult::Usage;
    }
    let text = text.trim();
    if text.is_empty() {
        return CommandResult::Usage;
    }
    // Re-parse after the checks: parse is infallible here (err => Usage
    // above), so this cannot fail.
    CommandResult::Remind {
        duration: parse_reminder_duration(tok).expect("validated just above"),
        text: text.to_string(),
    }
}

// ── token auth (separate scheme from human bearer sessions) ───────────────

/// Resolve the `Authorization: Bearer *** credential to the bot's user id.
/// 401 for missing / wrong-prefix / unknown / revoked tokens (see module
/// docs for why the hashed lookup needs no constant-time compare).
async fn bot_user_from_token(pool: &PgPool, authorization: Option<&str>) -> Result<Uuid, ApiError> {
    let token = authorization
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::unauthorized("missing bot token"))?;
    if !looks_like_bot_token(token) {
        return Err(ApiError::unauthorized("invalid bot token"));
    }
    let hash = token_sha256_hex(token);
    sqlx::query_scalar(
        "SELECT bot_user_id FROM bot_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(&hash)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| ApiError::unauthorized("invalid bot token"))
}

// ── admin: create / list / revoke ─────────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateBotBody {
    pub name: String,
}

/// POST /admin/bots — create a bot identity + its first webhook token.
///
/// ONE-TIME TOKEN: the plaintext `deckbot_...` is returned in this response
/// and ONLY here; the database keeps its SHA-256 (the web admin shows a
/// copy box with a "shown only once" warning). Losing it means revoke +
/// create.
pub async fn create_bot(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Json(body): Json<CreateBotBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let name = body.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(ApiError::bad_request("name must be 1..=100 chars"));
    }
    let email = bot_email(&name);

    // Bot user + core membership + is_bot flag + token + audit in ONE
    // transaction: a bot with no token is useless, a token with no bot is
    // dangling — neither may be committed on its own.
    let mut tx = state.pool.begin().await?;

    // UNGUESSABLE PASSWORD (same posture as SSO auto-provision): 32 random
    // bytes, argon2id-hashed. A bot can never log in with a password; its
    // only credential is the webhook token inserted below.
    let random: [u8; 32] = rand::random();
    let secret: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let password_hash = auth::hash_password(&secret).map_err(ApiError::internal)?;

    let bot_user_id = match db::create_user_with_core_membership_tx(
        &mut tx,
        &email,
        &name,
        &password_hash,
        "member",
        false,
        "password",
        None,
    )
    .await
    {
        Ok(id) => id,
        // Same bot name twice -> same placeholder email -> unique
        // violation. Surface it as a conflict, not a 500.
        Err(e) if matches!(&e, sqlx::Error::Database(d) if d.is_unique_violation()) => {
            let _ = tx.rollback().await;
            return Err(ApiError::conflict("a bot with this name already exists"));
        }
        Err(e) => {
            let _ = tx.rollback().await;
            return Err(e.into());
        }
    };

    sqlx::query("UPDATE users SET is_bot = true WHERE id = $1")
        .bind(bot_user_id)
        .execute(&mut *tx)
        .await?;

    let token = new_bot_token();
    let token_id = ulid::Ulid::new().to_string();
    sqlx::query(
        "INSERT INTO bot_tokens (id, bot_user_id, name, token_hash, created_by)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&token_id)
    .bind(bot_user_id)
    .bind(&name)
    .bind(token_sha256_hex(&token))
    .bind(admin_id)
    .execute(&mut *tx)
    .await?;

    audit::record_tx(
        &mut tx,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::BOT_CREATED,
            target_type: Some("bot"),
            target_id: Some(token_id.clone()),
            meta: serde_json::json!({ "name": name, "bot_user_id": bot_user_id }),
        },
    )
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "bot": { "id": token_id, "name": name, "bot_user_id": bot_user_id },
            // One-time plaintext — never log it, never store it back.
            "token": token,
        })),
    ))
}

/// One row of the `list_bots` SELECT (token id, token name, bot user,
/// bot display name, created, revoked).
type BotTokenRow = (
    String,
    String,
    Uuid,
    String,
    DateTime<Utc>,
    Option<DateTime<Utc>>,
);

/// GET /admin/bots — list bots + their tokens' state. NO token material
/// (not hashes, not plaintext) ever leaves this endpoint.
pub async fn list_bots(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    let rows: Vec<BotTokenRow> = sqlx::query_as(
        "SELECT t.id, t.name, u.id, u.display_name, t.created_at, t.revoked_at
         FROM bot_tokens t
         JOIN users u ON u.id = t.bot_user_id
         ORDER BY t.created_at DESC, t.id",
    )
    .fetch_all(&state.pool)
    .await?;
    let bots: Vec<serde_json::Value> = rows
        .into_iter()
        .map(
            |(id, name, bot_user_id, display_name, created_at, revoked_at)| {
                serde_json::json!({
                    "id": id,
                    "name": name,
                    "bot_user": { "id": bot_user_id, "display_name": display_name },
                    "created_at": created_at,
                    "revoked_at": revoked_at,
                })
            },
        )
        .collect();
    Ok(Json(serde_json::json!({ "bots": bots })))
}

/// POST /admin/bots/{id}/revoke — 200, idempotent. Re-revoking an already
/// revoked token is a no-op (still 200) so a UI "retry" is safe; the audit
/// row is written only on the actual transition (auditing the no-op would
/// just be noise). An unknown id is 404.
pub async fn revoke_bot(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(bot_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (admin_id, admin_email) = admin_user(&state, &token).await?;
    let result = sqlx::query(
        "UPDATE bot_tokens SET revoked_at = now() WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(&bot_id)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bot_tokens WHERE id = $1)")
                .bind(&bot_id)
                .fetch_one(&state.pool)
                .await?;
        if !exists {
            return Err(ApiError::not_found("bot token not found"));
        }
        return Ok(Json(serde_json::json!({ "ok": true, "revoked": false })));
    }
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(admin_id),
            source: ActorSource::User,
            actor_email: Some(admin_email),
            action: AuditAction::BOT_REVOKED,
            target_type: Some("bot"),
            target_id: Some(bot_id),
            meta: serde_json::json!({}),
        },
    )
    .await;
    Ok(Json(serde_json::json!({ "ok": true, "revoked": true })))
}

// ── incoming webhook (post-as-bot) ────────────────────────────────────────

#[derive(Deserialize)]
pub struct BotPostBody {
    /// Channel name (preferred — 'general') or channel id (UUID string).
    pub channel: String,
    /// 1..=MAX_MESSAGE_LEN chars.
    pub text: String,
    /// Optional thread root (a message id in the same channel).
    #[serde(default)]
    pub thread_root_id: Option<String>,
}

/// Resolve `channel` (name first, then UUID id) to a channel id, or 404.
/// A name collision across team channels resolves to the company-wide one
/// when one exists — a webhook is a company-wide integration and team
/// channels are addressed by id.
async fn resolve_channel(pool: &PgPool, channel: &str) -> Result<Uuid, ApiError> {
    let by_name: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id, team_id FROM channels WHERE name = $1")
            .bind(channel)
            .fetch_all(pool)
            .await?;
    if let Some((id, None)) = by_name.iter().find(|(_, team)| team.is_none()) {
        return Ok(*id);
    }
    if by_name.len() == 1 {
        return Ok(by_name[0].0);
    }
    if let Ok(id) = Uuid::parse_str(channel) {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM channels WHERE id = $1)")
                .bind(id)
                .fetch_one(pool)
                .await?;
        if exists {
            return Ok(id);
        }
    }
    Err(ApiError::not_found("channel not found"))
}

/// POST /bot/messages — incoming webhook (post-as-bot).
///
/// (Route is top-level like every other Deck API — the codebase has no
/// `/api` prefix; see `static_srv::API_PREFIXES` for the `/bot` entry.)
///
/// Authentication is the bot token (NOT a human session — see module
/// docs). The bot bypasses channel membership (company-wide internal
/// tooling), and NO notification rows are created for its posts: a CI bot
/// notifying every build would spam every member's inbox. The digest still
/// counts the messages normally (it reads the message table, not the
/// notification table).
pub async fn bot_post_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<BotPostBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let bot_user_id = bot_user_from_token(&state.pool, auth_header).await?;

    let text = body.text;
    if text.trim().is_empty() {
        return Err(ApiError::bad_request("text must not be empty"));
    }
    if text.chars().count() > MAX_MESSAGE_LEN {
        return Err(ApiError::bad_request(format!(
            "text exceeds {MAX_MESSAGE_LEN} chars"
        )));
    }
    let channel_id = resolve_channel(&state.pool, &body.channel).await?;

    // Thread-root validation: the same rules as human posts (404 unknown
    // root in-channel, 400 reply-anchoring-a-thread).
    if let Some(root_id) = &body.thread_root_id {
        crate::messages::validate_thread_root(&state.pool, channel_id, root_id).await?;
    }

    // INSERT-then-broadcast, reusing the exact shape of a normal send so
    // clients and the WS ring see no difference between a bot post and a
    // human one (the envelope builder lives in messages.rs).
    let mut tx = state.pool.begin().await?;
    let seq: i64 = sqlx::query_scalar("SELECT next_channel_seq($1)")
        .bind(channel_id)
        .fetch_one(&mut *tx)
        .await?;
    let id = ulid::Ulid::new().to_string();
    sqlx::query(
        "INSERT INTO messages (id, channel_id, seq, thread_root_id, user_id, body)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(&id)
    .bind(channel_id)
    .bind(seq)
    .bind(&body.thread_root_id)
    .bind(bot_user_id)
    .bind(&text)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let created_at = Utc::now();
    let message = crate::messages::MessageJson {
        id: id.clone(),
        channel_id,
        seq,
        thread_root_id: body.thread_root_id.clone(),
        thread_reply_count: 0,
        user_id: bot_user_id,
        body: text.clone(),
        files: Vec::new(),
        reactions: Vec::new(),
        created_at,
    };
    state
        .metrics
        .messages_published_total
        .fetch_add(1, Ordering::SeqCst);
    state.hub.publish(
        channel_id,
        message_envelope(channel_id, seq, created_at, &message)?,
    );
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "message_id": id,
            "channel_id": channel_id,
            "seq": seq,
        })),
    ))
}

// ── /remind slash command ─────────────────────────────────────────────────

/// Reminders carry at most 2000 chars (the CHECK constraint on `reminders`).
const MAX_REMIND_TEXT: usize = 2000;

#[derive(Deserialize)]
pub struct CommandBody {
    /// The raw composer submission, e.g. '/remind 15m ship it'.
    pub command: String,
}

/// POST /channels/{id}/commands — /remind-style slash command.
///
/// Human bearer + channel membership (bots cannot hold sessions, and a bot
/// reminding itself would be a loop). On success NO channel message is
/// posted — the client renders the confirmation as an ephemeral line above
/// the composer (keeping channels clean; Slack-compatible enough). The
/// reminder surfaces later as an ordinary message from the user's own
/// account when it fires (see [`reminder_sweep`]).
pub async fn run_command(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Json(body): Json<CommandBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let user_id = crate::messages::user_from_token(&state, &token)?;
    ensure_member(&state.pool, channel_id, user_id).await?;

    match dispatch_command(&body.command) {
        // The composer only routes '/' submissions here; plain text
        // arriving on this route is a client bug, reported as 400.
        CommandResult::NonSlash => Err(ApiError::bad_request(
            "not a command — commands start with '/' (plain text goes in the message box)",
        )),
        CommandResult::Unknown(name) => Err(ApiError::bad_request(format!(
            "unknown command '{name}' — available: /remind"
        ))),
        CommandResult::Usage => Err(ApiError::bad_request(REMIND_USAGE)),
        CommandResult::Remind { duration, text } => {
            if text.chars().count() > MAX_REMIND_TEXT {
                return Err(ApiError::bad_request(REMIND_USAGE));
            }
            let due_at = due_at_for(duration, Utc::now());
            let reminder_id = ulid::Ulid::new().to_string();
            sqlx::query(
                "INSERT INTO reminders (id, user_id, channel_id, text, due_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&reminder_id)
            .bind(user_id)
            .bind(channel_id)
            .bind(&text)
            .bind(due_at)
            .execute(&state.pool)
            .await?;
            Ok(Json(serde_json::json!({
                "ok": true,
                "due_at": due_at,
                "text": text,
            })))
        }
    }
}

// ── reminder sweep ────────────────────────────────────────────────────────

/// Post due reminders. Spawned from `main` (first run 10 s after boot, then
/// every 30 s — see [`spawn`]) and called directly by the gated integration
/// test.
///
/// Returns the number of reminders posted (0 = nothing due). ONE transaction
/// for the whole batch, selected with `FOR UPDATE SKIP LOCKED` (a second
/// sweeper, if one were ever running, would just see an empty set rather
/// than a lock wait), ordered due-first, capped at 100 per pass. Each row:
/// - the user is STILL a member of the channel -> the reminder text is
///   posted AS THE USER (their account, `next_channel_seq`) and
///   `posted_message_id` is stamped; the user sees their own reminder
///   arrive live in the channel, even in another tab;
/// - the user LEFT the channel -> the row is deleted and logged: a
///   reminder for a channel they no longer see is worthless noise, and
///   posting into it without membership would violate the product rule
///   that only members' messages land in a channel (the bot carve-out
///   applies to bots, not to humans).
///
/// Membership is re-checked at post time, not at schedule time. WS
/// publishes happen AFTER the commit (the same rule as post_message: no
/// client is ever told about a message that rolled back); the `messages_
/// published_total` counter is left alone here — it counts the HTTP send
/// path, and this is a low-traffic background job.
pub async fn reminder_sweep(pool: &PgPool, hub: &Hub) -> usize {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(e) => {
            eprintln!("reminders: sweep begin failed: {e}");
            return 0;
        }
    };
    let rows: Vec<(String, Uuid, Uuid, String)> = match sqlx::query_as(
        "SELECT id, user_id, channel_id, text
         FROM reminders
         WHERE due_at <= now() AND posted_message_id IS NULL
         ORDER BY due_at
         LIMIT 100
         FOR UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            let _ = tx.rollback().await;
            eprintln!("reminders: sweep select failed: {e}");
            return 0;
        }
    };
    // (message_id, channel_id, seq, user_id, text) — published after the
    // commit.
    let mut posted: Vec<(String, Uuid, i64, Uuid, String)> = Vec::new();
    let mut failed: Option<String> = None;
    for (id, user_id, channel_id, text) in rows {
        // DROP-ON-LEAVE (see fn docs).
        let is_member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM channel_members WHERE channel_id = $1 AND user_id = $2)",
        )
        .bind(channel_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await
        .unwrap_or(false);
        if !is_member {
            if sqlx::query("DELETE FROM reminders WHERE id = $1 AND posted_message_id IS NULL")
                .bind(&id)
                .execute(&mut *tx)
                .await
                .is_err()
            {
                failed = Some(format!("drop failed for reminder {id}"));
                break;
            }
            eprintln!(
                "reminders: dropped reminder {id} for user {user_id} — no longer a member of channel {channel_id}"
            );
            continue;
        }
        let seq = match sqlx::query_scalar("SELECT next_channel_seq($1)")
            .bind(channel_id)
            .fetch_one(&mut *tx)
            .await
        {
            Ok(seq) => seq,
            // A statement failure ABORTS the whole Postgres tx: every
            // later statement in it would fail too, so stop, roll back,
            // and let the next pass (30 s) retry the whole batch.
            Err(e) => {
                failed = Some(format!("next_channel_seq failed for {id}: {e}"));
                break;
            }
        };
        let msg_id = ulid::Ulid::new().to_string();
        if sqlx::query(
            "INSERT INTO messages (id, channel_id, seq, thread_root_id, user_id, body)
             VALUES ($1, $2, $3, NULL, $4, $5)",
        )
        .bind(&msg_id)
        .bind(channel_id)
        .bind(seq)
        .bind(user_id)
        .bind(&text)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            failed = Some(format!("message insert failed for {id}"));
            break;
        }
        // The stamp is what keeps a concurrent (or retried) sweep from
        // posting the same reminder twice.
        if sqlx::query(
            "UPDATE reminders SET posted_message_id = $2 WHERE id = $1 AND posted_message_id IS NULL",
        )
        .bind(&id)
        .bind(&msg_id)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            failed = Some(format!("stamp update failed for {id}"));
            break;
        }
        posted.push((msg_id, channel_id, seq, user_id, text));
    }
    if let Some(err) = failed {
        let _ = tx.rollback().await;
        eprintln!("reminders: sweep aborted ({err}) — remaining rows retry next pass");
        return 0;
    }
    if tx.commit().await.is_err() {
        return 0;
    }

    // Broadcast AFTER the commit: an ordinary 'message' envelope on the
    // channel (NO new WS kind — to the client a reminder is a normal
    // message from the user).
    for (msg_id, channel_id, seq, user_id, text) in &posted {
        let created_at = Utc::now();
        let message = crate::messages::MessageJson {
            id: msg_id.clone(),
            channel_id: *channel_id,
            seq: *seq,
            thread_root_id: None,
            thread_reply_count: 0,
            user_id: *user_id,
            body: text.clone(),
            files: Vec::new(),
            reactions: Vec::new(),
            created_at,
        };
        match message_envelope(*channel_id, *seq, created_at, &message) {
            Ok(env) => hub.publish(*channel_id, env),
            Err(e) => eprintln!("reminders: cannot serialize message: {}", e.1),
        }
    }
    posted.len()
}

/// Spawn the reminder sweep task: first run 10 s after boot, then every
/// 30 s (the fastest cadence in the server — the retention sweep is daily;
/// a one-minute reminder must fire within roughly a minute, and 30 s is
/// the worst-case delay plus slack). The task owns clones of the pool and
/// hub and never blocks the request path.
pub fn spawn(pool: PgPool, hub: Arc<Hub>) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            reminder_sweep(&pool, &hub).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_parser_valid_table() {
        assert_eq!(
            parse_reminder_duration("1s"),
            Ok(DurationSpec {
                amount: 1,
                unit: DurationUnit::Seconds
            })
        );
        assert_eq!(
            parse_reminder_duration("15m"),
            Ok(DurationSpec {
                amount: 15,
                unit: DurationUnit::Minutes
            })
        );
        assert_eq!(
            parse_reminder_duration("1h"),
            Ok(DurationSpec {
                amount: 1,
                unit: DurationUnit::Hours
            })
        );
        assert_eq!(
            parse_reminder_duration("2d"),
            Ok(DurationSpec {
                amount: 2,
                unit: DurationUnit::Days
            })
        );
        assert_eq!(
            parse_reminder_duration("90d"),
            Ok(DurationSpec {
                amount: 90,
                unit: DurationUnit::Days
            })
        );
        // Case-insensitive unit, surrounding whitespace tolerated.
        assert_eq!(
            parse_reminder_duration("15M"),
            Ok(DurationSpec {
                amount: 15,
                unit: DurationUnit::Minutes
            })
        );
        assert_eq!(
            parse_reminder_duration(" 45s "),
            Ok(DurationSpec {
                amount: 45,
                unit: DurationUnit::Seconds
            })
        );
        // The 90-day cap expressed in every unit.
        assert_eq!(
            parse_reminder_duration("90h"),
            Ok(DurationSpec {
                amount: 90,
                unit: DurationUnit::Hours
            })
        );
        assert_eq!(
            parse_reminder_duration("12960m"),
            Ok(DurationSpec {
                amount: 12960,
                unit: DurationUnit::Minutes
            })
        );
        assert_eq!(
            duration_seconds(DurationSpec {
                amount: 15,
                unit: DurationUnit::Minutes
            }),
            900
        );
        assert_eq!(
            duration_seconds(DurationSpec {
                amount: 2,
                unit: DurationUnit::Days
            }),
            172_800
        );
        let due = due_at_for(
            DurationSpec {
                amount: 15,
                unit: DurationUnit::Minutes,
            },
            DateTime::from_timestamp(0, 0).expect("epoch"),
        );
        assert_eq!(
            due,
            DateTime::from_timestamp(900, 0).expect("epoch + 900 s")
        );
    }

    #[test]
    fn duration_parser_invalid_table() {
        assert_eq!(parse_reminder_duration(""), Err(DurationError::Empty));
        assert_eq!(parse_reminder_duration("0m"), Err(DurationError::Zero));
        assert_eq!(parse_reminder_duration("91d"), Err(DurationError::TooLong));
        assert_eq!(
            parse_reminder_duration("90000000s"),
            Err(DurationError::TooLong)
        );
        assert_eq!(
            parse_reminder_duration("1.5m"),
            Err(DurationError::NotANumber)
        );
        assert_eq!(
            parse_reminder_duration("min"),
            Err(DurationError::NotANumber)
        );
        assert_eq!(
            parse_reminder_duration("h"),
            Err(DurationError::MissingUnit)
        );
        // Multi-word durations are NOT supported (single token only).
        assert_eq!(
            parse_reminder_duration("30 min"),
            Err(DurationError::NotANumber)
        );
        // Non-ASCII unit char: NotANumber, and no panic (char-boundary safe).
        assert_eq!(
            parse_reminder_duration("5é"),
            Err(DurationError::NotANumber)
        );
    }

    #[test]
    fn token_prefix_and_shape() {
        let t = new_bot_token();
        assert!(t.starts_with(TOKEN_PREFIX));
        assert_eq!(t.len(), TOKEN_PREFIX.len() + 64);
        assert!(looks_like_bot_token(&t));
        assert!(!looks_like_bot_token("Bearer x"));
        assert!(!looks_like_bot_token(""));
        // The stored hash is a stable 64-hex value (the auth-time lookup key).
        let h = token_sha256_hex("deckbot_deadbeef");
        assert_eq!(h.len(), 64);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(h, "deckbot_deadbeef");
    }

    #[test]
    fn slug_table() {
        assert_eq!(bot_slug("ci-bot"), "ci-bot");
        assert_eq!(bot_slug("My Bot!"), "my-bot");
        assert_eq!(bot_slug(""), "bot");
        assert_eq!(bot_slug("  Build  Status  "), "build-status");
        assert_eq!(bot_slug("---"), "bot");
        assert_eq!(bot_email("ci-test"), "bot-ci-test@bots.local");
    }

    #[test]
    fn dispatch_command_table() {
        assert_eq!(
            dispatch_command("/remind 15m ship it"),
            CommandResult::Remind {
                duration: DurationSpec {
                    amount: 15,
                    unit: DurationUnit::Minutes
                },
                text: "ship it".into(),
            }
        );
        assert_eq!(dispatch_command("/remind 1h"), CommandResult::Usage);
        assert_eq!(dispatch_command("/remind 15m"), CommandResult::Usage);
        assert_eq!(dispatch_command("/remind"), CommandResult::Usage);
        assert_eq!(dispatch_command("/remind 0m x"), CommandResult::Usage);
        assert_eq!(dispatch_command("/remind 91d x"), CommandResult::Usage);
        assert_eq!(
            dispatch_command("/foo"),
            CommandResult::Unknown("foo".into())
        );
        assert_eq!(
            dispatch_command("/foo bar"),
            CommandResult::Unknown("foo".into())
        );
        assert_eq!(dispatch_command("hello there"), CommandResult::NonSlash);
        assert_eq!(dispatch_command("  "), CommandResult::NonSlash);
    }
}
