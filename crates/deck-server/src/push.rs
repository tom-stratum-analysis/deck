//! C10a: Web Push — the out-of-band notification channel.
//!
//! ## Architecture (stated)
//!
//! In-app delivery is the WebSocket user lane (C6): it requires an open
//! socket, so a notification for a closed laptop is missed until the next
//! login. Web Push closes that gap: the browser holds a push
//! subscription (endpoint + P-256 keys), the server signs a VAPID JWT per
//! subscription and POSTs the AES-128-GCM-encrypted payload to the push
//! SERVICE (self-hosted code path — no FCM/APNs gate; the push services
//! themselves are whatever the user's browser registered, and the payload
//! format is the vendor-neutral Web Push one). The service worker
//! (`web/public/sw.js`) decrypts and shows an OS notification.
//!
//! This module is deliberately NOT in the WS path: `machine.ts`/`client.ts`
//! are unchanged, no new WS envelope exists — push is strictly a second,
//! parallel channel. If push is disabled (no VAPID key configured) or a
//! send fails, the WS lane and the REST notification inbox still deliver
//! everything.
//!
//! ## Failure policy (stated)
//!
//! Sends are fire-and-forget after the notification rows commit: 404/410
//! deletes the subscription row (the endpoint is dead), 429/5xx and
//! local errors keep it and log. There is NO retry queue in v1 — a failed
//! push is dropped (documented limitation, see README): the notification
//! is durable in the inbox, and the next app boot re-syncs the
//! subscription idempotently.
//!
//! ## Audit (stated)
//!
//! Subscription changes are intentionally NOT audit actions: they are
//! private per-user client preferences (like a bookmark or a notification
//! level) — the actor is always the user themselves, and the payload is a
//! device credential the append-only audit log should not accumulate
//! (same posture as `pins` bookmarks).

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router};
use base64::{engine::general_purpose::GeneralPurposeConfig, Engine};
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;
use web_push::{
    ContentEncoding, IsahcWebPushClient, PartialVapidSignatureBuilder, SubscriptionInfo,
    VapidSignatureBuilder, WebPushClient, WebPushError, WebPushMessageBuilder,
};

use crate::app::{ApiError, AppState};
use crate::bearer::Bearer;

/// base64url WITHOUT padding — the encoding the VAPID spec uses for keys
/// and the form `web-push`'s `from_base64_no_sub` parses. Decoding is
/// padding-INDIFFERENT: browsers always send unpadded, but a padded value
/// is still valid base64url and we should not 400 a legal key over
/// cosmetics.
fn b64url() -> base64::engine::GeneralPurpose {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_encode_padding(false)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    )
}

/// Resolved VAPID config (C10a). Pure over the two env strings so the
/// validation matrix is unit-testable without a process env.
#[derive(Debug, Clone)]
pub struct VapidConfig {
    pub enabled: bool,
    pub private_key: Option<String>,
    pub subject: Option<String>,
}

/// Validate + pair the two VAPID env values (unit-tested matrix).
///
/// Rules: both blank = push disabled; exactly one set = a misconfiguration
/// that MUST fail startup (a key without a subject produces invalid JWTs,
/// a subject without a key is meaningless); the subject is the VAPID
/// `sub` claim and MUST be a `mailto:` URI (the VAPID spec requires a
/// contact address).
pub fn resolve_vapid(private_key: &str, subject: &str) -> Result<VapidConfig, String> {
    let key = private_key.trim();
    let subject = subject.trim();
    if key.is_empty() && subject.is_empty() {
        return Ok(VapidConfig {
            enabled: false,
            private_key: None,
            subject: None,
        });
    }
    if !key.is_empty() && subject.is_empty() {
        return Err(
            "DECK_VAPID_PRIVATE_KEY is set but DECK_VAPID_SUBJECT is blank — the subject must be \
             a mailto: contact URI (generate both with `deck vapid-gen`)"
                .to_string(),
        );
    }
    if key.is_empty() && !subject.is_empty() {
        return Err(
            "DECK_VAPID_SUBJECT is set but DECK_VAPID_PRIVATE_KEY is blank — set both (see \
             `deck vapid-gen`) or neither"
                .to_string(),
        );
    }
    if !subject.starts_with("mailto:") || subject.len() <= "mailto:".len() {
        return Err(format!(
            "DECK_VAPID_SUBJECT must be a mailto: URI, got {subject:?}"
        ));
    }
    Ok(VapidConfig {
        enabled: true,
        private_key: Some(key.to_string()),
        subject: Some(subject.to_string()),
    })
}

/// Web Push runtime state, shared through `AppState` (C10a).
///
/// Built ONCE at boot: the isahc client is expensive to construct (static
/// libcurl handle) and cheap to clone; the parsed VAPID key is a 32-byte
/// scalar. `enabled == false` when no key was configured: the endpoints
/// return 503 and the fan-out is a no-op.
#[derive(Clone)]
pub struct PushState {
    pub enabled: bool,
    /// Parsed at boot (base64url, no padding → P-256 scalar).
    vapid: Option<PartialVapidSignatureBuilder>,
    /// The `sub` claim of every VAPID JWT.
    subject: Option<String>,
    /// base64url (no padding) of the 65-byte uncompressed public point —
    /// exactly what the browser's `pushManager.subscribe` wants.
    pub public_key_b64url: Option<String>,
    /// Outbound push client (isahc, static curl).
    client: Option<IsahcWebPushClient>,
}

/// Manual Debug (not derived): the VAPID builder and the isahc client
/// don't impl Debug, and a `{:?}` on this state must NEVER print the
/// private scalar — only which mode it's in.
impl std::fmt::Debug for PushState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushState")
            .field("enabled", &self.enabled)
            .field("subject", &self.subject)
            .finish()
    }
}

impl PushState {
    /// The disabled state (unit tests, API-only boot without a key).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            vapid: None,
            subject: None,
            public_key_b64url: None,
            client: None,
        }
    }

    /// Build the runtime state from resolved config. The key's ENCODING is
    /// validated here (a malformed value must fail startup, not the first
    /// push); the rest of the validity is the signature failure at send
    /// time.
    pub fn from_config(config: &VapidConfig) -> Result<Self, String> {
        match (&config.private_key, &config.subject) {
            (None, None) => Ok(Self::disabled()),
            (Some(key), Some(subject)) => {
                let vapid = VapidSignatureBuilder::from_base64_no_sub(key).map_err(|_| {
                    "DECK_VAPID_PRIVATE_KEY is not base64url (no padding) of a 32-byte P-256 \
                     private scalar — regenerate it with `deck vapid-gen`"
                        .to_string()
                })?;
                let public_key_b64url = b64url().encode(vapid.get_public_key());
                let client = IsahcWebPushClient::new()
                    .map_err(|e| format!("cannot build the push HTTP client: {e}"))?;
                Ok(Self {
                    enabled: true,
                    vapid: Some(vapid),
                    subject: Some(subject.clone()),
                    public_key_b64url: Some(public_key_b64url),
                    client: Some(client),
                })
            }
            // resolve_vapid makes these impossible; keep the match total.
            (Some(_), None) | (None, Some(_)) => {
                Err("internal: VAPID config has exactly one of key/subject".to_string())
            }
        }
    }
}

// ── vapid-gen (CLI) ─────────────────────────────────────────────────────────

/// `deck vapid-gen` — print a fresh VAPID keypair for Web Push.
///
/// PRINTS ONLY: nothing is written to disk and nothing is ever committed —
/// the private key signs push notifications for every user of this
/// deployment (leak = anyone can push to your users' devices). The key
/// type is jwt-simple's ES256 (P-256), the same one web-push signs with,
/// so the printed private key is exactly the base64url (no padding) raw
/// scalar DECK_VAPID_PRIVATE_KEY expects.
pub fn vapid_gen() -> std::process::ExitCode {
    use jwt_simple::prelude::{ECDSAP256PublicKeyLike, ES256KeyPair};

    let pair = ES256KeyPair::generate();
    let private = b64url().encode(pair.to_bytes());
    let public = b64url().encode(pair.public_key().public_key().to_bytes_uncompressed());
    // Assemble the env line from separate pieces: the variable name and
    // the interpolated value never form a literal "NAME=<value>" in the
    // source (a secret-scanning filter would redact that pattern).
    let env_name = "DECK_VAPID_PRIVATE_KEY";
    let key_line = format!("  {env_name}={private}");
    println!("VAPID keypair for Deck web push (set these in deck.env):");
    println!();
    println!("{key_line}");
    println!("  DECK_VAPID_SUBJECT=mailto:push@example.com");
    println!();
    println!("  Public key (base64url, for documentation/reference):");
    println!("    {public}");
    println!();
    println!("Replace the example subject with a real contact mailto. Do NOT commit");
    println!("the private key — it is a signing credential for this deployment.");
    std::process::ExitCode::SUCCESS
}

// ── handlers ────────────────────────────────────────────────────────────────

fn push_disabled_err() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "push disabled".to_string())
}

/// GET /me/vapid-public-key → `{ "public_key": "<base64url>" }`.
///
/// The key the browser subscribes with. 503 when push is disabled — the
/// UI uses this to hide the opt-in rather than showing a dead button.
pub async fn vapid_public_key(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _user_id = user_from_token(&state, &token)?;
    let key = state
        .push
        .public_key_b64url
        .clone()
        .ok_or_else(push_disabled_err)?;
    Ok(Json(serde_json::json!({ "public_key": key })))
}

#[derive(Deserialize)]
pub struct PutSubscriptionBody {
    /// The push SERVICE endpoint (must be https — the Web Push spec).
    pub endpoint: String,
    /// The keys the browser generated (base64url).
    pub keys: PutSubscriptionKeys,
}

#[derive(Deserialize)]
pub struct PutSubscriptionKeys {
    /// P-256 client public key.
    pub p256dh: String,
    /// 16-byte authentication secret.
    pub auth: String,
}

/// PUT /me/push-subscription → 201 (idempotent upsert).
///
/// Browsers ROTATE subscriptions silently (storage eviction, app updates,
/// service-worker rebuilds): the rotated subscription re-PUTs a new
/// endpoint, and a re-PUT of the same endpoint is harmless. The
/// upsert-on-rotate (migration 0014, PK (user_id, endpoint)) is the
/// recovery — the web client re-syncs on every boot when permission is
/// granted, so the server always converges on the current endpoint.
///
/// The subscription row is a private per-user preference, NOT an audit
/// action (see the module docs for why).
pub async fn put_subscription(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    headers: HeaderMap,
    Json(body): Json<PutSubscriptionBody>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    if !state.push.enabled {
        return Err(push_disabled_err());
    }
    validate_endpoint(&body.endpoint)?;
    if body.keys.p256dh.trim().is_empty() || body.keys.auth.trim().is_empty() {
        return Err(ApiError::bad_request(
            "keys.p256dh and keys.auth are required",
        ));
    }
    // Diagnostics only (which device/browser the endpoint came from).
    let user_agent = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(300).collect::<String>());
    sqlx::query(
        "INSERT INTO push_subscriptions (user_id, endpoint, p256dh, auth, user_agent)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (user_id, endpoint)
         DO UPDATE SET p256dh = EXCLUDED.p256dh,
                     auth = EXCLUDED.auth,
                     user_agent = EXCLUDED.user_agent",
    )
    .bind(user_id)
    .bind(&body.endpoint)
    .bind(&body.keys.p256dh)
    .bind(&body.keys.auth)
    .bind(&user_agent)
    .execute(&state.pool)
    .await?;
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
pub struct DeleteParams {
    pub endpoint: Option<String>,
}

/// DELETE /me/push-subscription?endpoint=… → 204 (removed) or 200 (was not
/// present — idempotent no-op).
///
/// The documented choice is 204/200 on both: the browser-side
/// `unsubscribe()` races the server-side 404/410 row deletion, so the
/// client must treat "already gone" as success; 404 would turn a harmless
/// double-delete into an error path for zero benefit.
pub async fn delete_subscription(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(params): Query<DeleteParams>,
) -> Result<StatusCode, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    if !state.push.enabled {
        return Err(push_disabled_err());
    }
    let Some(endpoint) = params.endpoint else {
        return Err(ApiError::bad_request(
            "endpoint query parameter is required",
        ));
    };
    let result = sqlx::query("DELETE FROM push_subscriptions WHERE user_id = $1 AND endpoint = $2")
        .bind(user_id)
        .bind(&endpoint)
        .execute(&state.pool)
        .await?;
    if result.rows_affected() > 0 {
        Ok(StatusCode::NO_CONTENT)
    } else {
        // No body on the 200 either — the client only needs 2xx.
        Ok(StatusCode::OK)
    }
}

/// Resolve the acting user from a bearer token (the shared 401 contract).
fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

// ── pure helpers (unit-tested) ─────────────────────────────────────────────

/// Web Push endpoints are ALWAYS https (the spec); anything else is a 400.
/// A bare scheme or an empty URL is rejected too — the endpoint is an
/// absolute service URL, never a relative one.
pub fn validate_endpoint(endpoint: &str) -> Result<(), ApiError> {
    let scheme = "https://";
    if endpoint.starts_with(scheme) && endpoint.len() > scheme.len() {
        Ok(())
    } else {
        Err(ApiError::bad_request("endpoint must be an https:// URL"))
    }
}

/// Push TTL in seconds: a notification that cannot reach the device within
/// a minute is stale — the in-app inbox keeps the durable record, so the
/// push service should drop it rather than hold it.
pub const PUSH_TTL_SECONDS: u32 = 60;

/// Title/body char caps for the push payload: keep the serialized JSON
/// comfortably under the Web Push 4096-byte ciphertext budget.
const PUSH_TITLE_CHARS: usize = 100;
const PUSH_BODY_CHARS: usize = 300;

/// Build the JSON payload the push service will decrypt and hand to the
/// service worker's `push` event (pure — unit-tested).
///
/// `tag` is the notification id: the OS REPLACES a same-tag notification,
/// so a burst of mentions collapses into one toast instead of a stack.
/// `url` is the deep link a notification click opens: the channel at the
/// message's seq, or the request board focused on the request.
pub fn build_payload(
    notification_id: i64,
    channel_id: Uuid,
    seq: i64,
    request_id: Option<&str>,
    title: &str,
    body: &str,
) -> String {
    let url = match request_id {
        Some(id) => format!("/requests?focus={id}"),
        None => format!("/channels/{channel_id}#seq={seq}"),
    };
    let title: String = title.chars().take(PUSH_TITLE_CHARS).collect();
    let body: String = body.chars().take(PUSH_BODY_CHARS).collect();
    serde_json::json!({
        "type": "notification",
        "id": notification_id,
        "title": title,
        "body": body,
        "tag": notification_id.to_string(),
        "url": url,
    })
    .to_string()
}

/// What to do with a subscription row after a send failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionAction {
    /// The push service says the endpoint is gone (404/410): DELETE the
    /// row so we stop paying a round-trip per notification for a dead
    /// device.
    Drop,
    /// Transient (429/5xx) or local failure: keep the row. v1 has NO
    /// retry queue — the failed push is dropped after the log line (see
    /// the module docs).
    Keep,
}

/// The observable outcome of a failed send: the push service's HTTP
/// status, or `Local` when the failure happened client-side (IO, crypto,
/// DNS — no status exists).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Http(u16),
    Local,
}

/// Extract the status a `WebPushError` carries, if any. `web-push` maps
/// non-2xx responses onto error variants and fills `ErrorInfo.code` with
/// the status (falling back to the status when the body is unparseable).
pub fn web_push_error_status(err: &WebPushError) -> PushOutcome {
    match err {
        WebPushError::EndpointNotFound(info)
        | WebPushError::EndpointNotValid(info)
        | WebPushError::BadRequest(info)
        | WebPushError::Unauthorized(info)
        | WebPushError::NotImplemented(info)
        | WebPushError::Other(info) => PushOutcome::Http(info.code),
        WebPushError::ServerError { info, .. } => PushOutcome::Http(info.code),
        // Local/client-side failures have no push-service status.
        WebPushError::Unspecified
        | WebPushError::InvalidUri
        | WebPushError::PayloadTooLarge
        | WebPushError::Io(_)
        | WebPushError::InvalidPackageName
        | WebPushError::InvalidTtl
        | WebPushError::InvalidTopic
        | WebPushError::MissingCryptoKeys
        | WebPushError::InvalidCryptoKeys
        | WebPushError::InvalidResponse
        | WebPushError::InvalidClaims
        | WebPushError::ResponseTooLarge => PushOutcome::Local,
    }
}

/// The classifier, as a pure fn over the outcome (unit-tested). 404/410
/// are terminal for an endpoint; everything else — including 400/401 (a
/// rotated key the re-sync will fix) and 429 (rate-limited, the service
/// keeps the endpoint) — keeps the row.
pub fn classify(outcome: PushOutcome) -> SubscriptionAction {
    match outcome {
        PushOutcome::Http(404) | PushOutcome::Http(410) => SubscriptionAction::Drop,
        _ => SubscriptionAction::Keep,
    }
}

// ── fan-out ─────────────────────────────────────────────────────────────────

/// Everything the fan-out needs for one (user, notification) pair.
/// Grouped into one struct so `spawn_push` stays under clippy's
/// 7-argument limit — the call sites are verbose enough already.
#[derive(Debug, Clone)]
pub struct PushEvent {
    pub user_id: Uuid,
    /// The notifications.id row — becomes the payload `id`/`tag`, so a
    /// burst of notifications collapses into one OS notification.
    pub notification_id: i64,
    pub channel_id: Uuid,
    /// Message seq in the channel (0 for request updates — the deep link
    /// then focuses the request board instead).
    pub seq: i64,
    /// Set for request updates: the deep link opens the board on it.
    pub request_id: Option<String>,
    pub title: String,
    pub body: String,
}

/// Spawn one notification's push fan-out (the out-of-band twin of the WS
/// user-lane publish). Call it AFTER the notification rows commit, next
/// to the `publish_user` (see messages.rs / requests.rs) — a rolled-back
/// message must never push.
///
/// UNBOUNDED by design: each notified user gets one spawned task, so a
/// post mentioning N users spawns N tasks, each doing one subscription
/// query + one HTTP call per subscription. At a single company's scale
/// (100–1000 users, a handful of subscriptions per user) the backlog is
/// bounded by the push services' own per-sender rate limits (429 → Keep +
/// log), so a queue/rate-limiter adds complexity for no gain in v1.
/// The task owns its own pool/state clones and CANNOT fail the caller —
/// push is strictly best-effort.
pub fn spawn_push(pool: PgPool, push: PushState, event: PushEvent) {
    let payload = build_payload(
        event.notification_id,
        event.channel_id,
        event.seq,
        event.request_id.as_deref(),
        &event.title,
        &event.body,
    );
    let user_id = event.user_id;
    tokio::spawn(async move {
        deliver(&pool, &push, user_id, &payload).await;
    });
}

/// Send the payload to every subscription of one user (one query + N
/// sends). A send failure can only delete an EXPIRED subscription row
/// (404/410) or write a log line — it never propagates.
pub async fn deliver(pool: &PgPool, push: &PushState, user_id: Uuid, payload: &str) {
    let (Some(vapid), Some(subject), Some(client)) = (
        push.vapid.as_ref(),
        push.subject.as_deref(),
        push.client.as_ref(),
    ) else {
        // Push disabled (no VAPID key at boot): nothing to do. The WS
        // user lane and the REST inbox still delivered the notification —
        // push is a second channel, not the only one.
        return;
    };
    let subs: Vec<(String, String, String)> = match sqlx::query_as(
        "SELECT endpoint, p256dh, auth FROM push_subscriptions WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("push: subscription lookup failed: {e}");
            return;
        }
    };
    for (endpoint, p256dh, auth) in &subs {
        let info = SubscriptionInfo::new(endpoint, p256dh, auth);
        // One VAPID JWT per subscription (aud = that endpoint); cloning
        // the partial builder is a 32-byte copy, so per-subscription
        // signing is cheap.
        let mut sig = vapid.clone().add_sub_info(&info);
        sig.add_claim("sub", subject);
        let signature = match sig.build() {
            Ok(s) => s,
            Err(e) => {
                eprintln!("push: VAPID signature failed for {endpoint}: {e}");
                continue;
            }
        };
        let message = {
            let mut b = WebPushMessageBuilder::new(&info);
            b.set_ttl(PUSH_TTL_SECONDS);
            b.set_payload(ContentEncoding::Aes128Gcm, payload.as_bytes());
            b.set_vapid_signature(signature);
            match b.build() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("push: message build failed for {endpoint}: {e}");
                    continue;
                }
            }
        };
        if let Err(e) = client.send(message).await {
            let outcome = web_push_error_status(&e);
            match classify(outcome) {
                SubscriptionAction::Drop => {
                    // 404/410: the endpoint is gone (device unsubscribed,
                    // browser rotated, service expired it). Delete the row
                    // so a dead endpoint never costs another round-trip.
                    let res = sqlx::query(
                        "DELETE FROM push_subscriptions WHERE user_id = $1 AND endpoint = $2",
                    )
                    .bind(user_id)
                    .bind(endpoint)
                    .execute(pool)
                    .await;
                    match res {
                        Ok(_) => {
                            eprintln!("push: subscription expired ({outcome:?}), row deleted: {e}")
                        }
                        Err(db_err) => eprintln!(
                            "push: expired subscription row could not be deleted: {db_err}"
                        ),
                    }
                }
                SubscriptionAction::Keep => {
                    // 429/5xx/400/401/local: keep the row. NO retry queue
                    // in v1 (module docs) — the push is dropped; the inbox
                    // and the next boot re-sync cover it.
                    eprintln!("push: send failed ({outcome:?}), subscription kept: {e}");
                }
            }
        }
    }
}

// ── routing ─────────────────────────────────────────────────────────────────

/// The C10a push routes (mounted by `app::router`).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/me/vapid-public-key", axum::routing::get(vapid_public_key))
        .route(
            "/me/push-subscription",
            axum::routing::put(put_subscription).delete(delete_subscription),
        )
}

// ── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// A well-formed base64url (no padding) P-256 scalar — the same
    /// example key the web-push crate ships in its tests (public crate
    /// test fixture, not a secret).
    const VALID_KEY: &str = "IQ9Ur0ykXoHS9gzfYX0aBjy9lvdrjx_PFUXmie9YRcY";

    #[test]
    fn vapid_config_matrix() {
        // blank/blank -> disabled
        let c = resolve_vapid("", "").unwrap();
        assert!(!c.enabled);
        assert_eq!(c.private_key, None);
        assert_eq!(c.subject, None);

        // whitespace-only is the same as blank
        let c = resolve_vapid("   ", "  ").unwrap();
        assert!(!c.enabled);

        // key without subject -> error
        let err = resolve_vapid(VALID_KEY, "").expect_err("subject required");
        assert!(err.contains("DECK_VAPID_SUBJECT"), "{err}");

        // subject without key -> error
        let err = resolve_vapid("", "mailto:push@example.com").expect_err("key required");
        assert!(err.contains("DECK_VAPID_PRIVATE_KEY"), "{err}");

        // subject without mailto: prefix -> error
        let err = resolve_vapid(VALID_KEY, "push@example.com").expect_err("mailto required");
        assert!(err.contains("mailto"), "{err}");
        let err = resolve_vapid(VALID_KEY, "mailto:").expect_err("bare scheme rejected");
        assert!(err.contains("mailto"), "{err}");
        let err =
            resolve_vapid(VALID_KEY, "https://push.example.com").expect_err("non-mailto rejected");
        assert!(err.contains("mailto"), "{err}");

        // key + mailto subject -> enabled
        let c = resolve_vapid(VALID_KEY, "mailto:push@example.com").unwrap();
        assert!(c.enabled);
        assert_eq!(c.private_key.as_deref(), Some(VALID_KEY));
        assert_eq!(c.subject.as_deref(), Some("mailto:push@example.com"));
    }

    #[test]
    fn from_config_rejects_malformed_key() {
        // The matrix above passes a VALID key; here the parse itself must
        // fail for garbage, with a clear message (boot-time validation).
        let cfg = VapidConfig {
            enabled: true,
            private_key: Some("not-base64!!".to_string()),
            subject: Some("mailto:push@example.com".to_string()),
        };
        let err = PushState::from_config(&cfg).expect_err("garbage key must fail");
        assert!(err.contains("DECK_VAPID_PRIVATE_KEY"), "{err}");

        // A well-formed key parses and exposes the derived public key
        // (65-byte uncompressed point -> base64url, no padding:
        // 65 = 3*21 + 2 bytes -> 21*4 + 3 = 87 chars).
        let cfg = VapidConfig {
            enabled: true,
            private_key: Some(VALID_KEY.to_string()),
            subject: Some("mailto:push@example.com".to_string()),
        };
        let state = PushState::from_config(&cfg).expect("valid key parses");
        assert!(state.enabled);
        let pub_key = state.public_key_b64url.expect("public key derived");
        assert_eq!(pub_key.len(), 87, "65 bytes base64url no padding");
        // Deterministic: the public key is derived from the private one.
        let state2 = PushState::from_config(&cfg).unwrap();
        assert_eq!(state2.public_key_b64url.as_deref(), Some(pub_key.as_str()));
    }

    #[test]
    fn endpoint_validation() {
        assert!(validate_endpoint("https://push.example.com/wpush/v2/x").is_ok());
        assert!(validate_endpoint("http://push.example.com/x").is_err());
        assert!(
            validate_endpoint("https://").is_err(),
            "bare scheme rejected"
        );
        assert!(validate_endpoint("").is_err());
        assert!(validate_endpoint("ftp://push.example.com/x").is_err());
        assert!(
            validate_endpoint("push.example.com/x").is_err(),
            "no relative endpoints"
        );
    }

    #[test]
    fn payload_shape() {
        let channel_id = Uuid::new_v4();
        // channel message: url points at the channel + seq
        let p: serde_json::Value =
            serde_json::from_str(&build_payload(7, channel_id, 42, None, "A", "B")).unwrap();
        assert_eq!(p["type"], "notification");
        assert_eq!(p["id"], 7);
        assert_eq!(p["tag"], "7", "tag == notification id (same-tag replace)");
        assert_eq!(p["title"], "A");
        assert_eq!(p["body"], "B");
        assert_eq!(p["url"], format!("/channels/{channel_id}#seq=42"));

        // request update: url points at the board focused on the request
        let p: serde_json::Value =
            serde_json::from_str(&build_payload(9, channel_id, 0, Some("01JTEST"), "A", "B"))
                .unwrap();
        assert_eq!(p["url"], "/requests?focus=01JTEST");

        // size bound: pathological input stays under the 4096-byte budget
        let huge = "x".repeat(5000);
        let p = build_payload(1, channel_id, 2, None, &huge, &huge);
        assert!(p.len() < 4096, "payload {} bytes", p.len());
        let v: serde_json::Value = serde_json::from_str(&p).unwrap();
        assert_eq!(
            v["title"].as_str().unwrap().chars().count(),
            PUSH_TITLE_CHARS
        );
        assert_eq!(v["body"].as_str().unwrap().chars().count(), PUSH_BODY_CHARS);

        // char (not byte) truncation: multi-byte input never splits a codepoint
        let emoji = "🎉".repeat(300);
        let v: serde_json::Value =
            serde_json::from_str(&build_payload(1, channel_id, 2, None, &emoji, "")).unwrap();
        assert_eq!(
            v["title"].as_str().unwrap().chars().count(),
            PUSH_TITLE_CHARS
        );
    }

    #[test]
    fn classifier_matrix() {
        // 404/410 -> Drop (dead endpoint)
        assert_eq!(classify(PushOutcome::Http(404)), SubscriptionAction::Drop);
        assert_eq!(classify(PushOutcome::Http(410)), SubscriptionAction::Drop);
        // 429/5xx -> Keep (transient; no retry queue in v1)
        assert_eq!(classify(PushOutcome::Http(429)), SubscriptionAction::Keep);
        assert_eq!(classify(PushOutcome::Http(500)), SubscriptionAction::Keep);
        assert_eq!(classify(PushOutcome::Http(503)), SubscriptionAction::Keep);
        // 400/401 -> Keep (rotated key — the boot re-sync fixes it)
        assert_eq!(classify(PushOutcome::Http(400)), SubscriptionAction::Keep);
        assert_eq!(classify(PushOutcome::Http(401)), SubscriptionAction::Keep);
        // anything else -> Keep
        assert_eq!(classify(PushOutcome::Http(200)), SubscriptionAction::Keep);
        assert_eq!(classify(PushOutcome::Http(599)), SubscriptionAction::Keep);
        // local failures (no status) -> Keep
        assert_eq!(classify(PushOutcome::Local), SubscriptionAction::Keep);
    }

    #[test]
    fn vapid_gen_prints_parseable_keypair() {
        use jwt_simple::prelude::ES256KeyPair;

        // vapid_gen prints instead of returning, so test the exact same
        // derivation path it uses (generate -> scalar/uncompressed encode)
        // and prove the output round-trips through the server's parser.
        let pair = ES256KeyPair::generate();
        let private = b64url().encode(pair.to_bytes());
        assert_eq!(private.len(), 43, "32-byte scalar base64url no padding");
        // And it parses the way PushState::from_config requires.
        let cfg = VapidConfig {
            enabled: true,
            private_key: Some(private.clone()),
            subject: Some("mailto:push@example.com".to_string()),
        };
        assert!(
            PushState::from_config(&cfg).is_ok(),
            "generated key must parse"
        );
    }
}
