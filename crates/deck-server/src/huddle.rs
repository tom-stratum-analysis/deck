//! C11: voice huddles — audio-only, per-channel huddle rooms on a
//! self-hosted LiveKit server.
//!
//! ## Architecture (stated)
//!
//! Deck does NO WebRTC of its own: audio flows between the browser and the
//! LiveKit container directly (LiveKit's own WebSocket signal + WebRTC
//! media). Deck's role is exactly two things:
//!
//! 1. `GET /huddle/status` — tell the web app whether voice is configured
//!    (any authenticated user) so the mic button can be hidden when it is
//!    not; and
//! 2. `POST /channels/{id}/huddle/token` — mint a short-lived LiveKit
//!    access token (JWT, HS256) for a MEMBER of that channel, binding the
//!    token to this channel's huddle room.
//!
//! One huddle per channel (Slack-style): the room name is a PURE function
//! of the channel id ([`huddle_room`]), so everyone in the channel lands in
//! the SAME room, and there is no per-room state to store in Deck.
//!
//! DECISION — no explicit CreateRoom API call: the LiveKit server
//! auto-creates a room on first join with defaults (`empty_timeout`,
//! ~5 min by default, closes an emptied room; the default participant cap
//! is far above any company huddle). Calling CreateRoom per huddle would
//! add an HTTP dependency on the LiveKit API for no benefit. Webhook-driven
//! "huddle started/stopped" channel messages are a documented future item,
//! not this chunk.
//!
//! DECISION — no TURN in v1: media relies on WebRTC host candidates over
//! the company tailnet. Participants joining from outside the tailnet would
//! need a TURN server (see the README); that is a deployment concern, not a
//! code change here.
//!
//! `machine.ts`/`client.ts` are deliberately UNCHANGED: huddles ride
//! LiveKit's own WebSocket/WebRTC connection, not Deck's WS lane, so the
//! client machine model has no huddle state to model.
//!
//! ## Failure policy
//!
//! LiveKit unconfigured (all three DECK_LIVEKIT_* blank) = voice disabled:
//! `/huddle/status` reports `{enabled:false, livekit_url:null}` and the
//! token endpoint returns `503 {"error":"voice disabled"}` (same
//! disabled-mode posture as Web Push in `push.rs`). The web app hides the
//! mic button. A PARTIALLY configured trio fails startup with a clear
//! message (validated by `validate::livekit_settings` at config load).
//!
//! ## Offline verifiability
//!
//! [`build_huddle_token`] is a pure function so the JWT path can be
//! built AND decoded in a unit test without any LiveKit server (the
//! livekit-token crate signs and verifies HS256 locally). The gated
//! integration tests exercise the endpoints against the real binary with
//! fake credentials — token issuance never contacts the network.

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use livekit_api::access_token::{AccessToken, VideoGrants};
use serde::Serialize;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::bearer::Bearer;
use crate::messages;
use crate::validate;

/// C11: LiveKit access-token lifetime — 1 hour. Huddles are ephemeral; a
/// leaked token stops working after an hour at most, and a participant who
/// stays longer simply gets a fresh token on re-join (the modal requests
/// one per join).
const TOKEN_TTL: Duration = Duration::from_secs(3600);

/// Derive the browser-facing WebSocket URL from the configured LiveKit API
/// URL (pure, unit-tested): `http` -> `ws`, `https` -> `wss`, preserving
/// host, port and path; a trailing slash is normalized away.
///
/// `url::Url::authority()` is used (not host + port reassembled by hand)
/// so IPv6 hosts keep their brackets and credentials (which must never
/// appear in the client URL anyway) are dropped.
pub fn client_ws_url(api_url: &str) -> Result<String, String> {
    let parsed = url::Url::parse(api_url)
        .map_err(|_| format!("DECK_LIVEKIT_URL must be a valid URL, got {api_url:?}"))?;
    let scheme = match parsed.scheme() {
        "http" => "ws",
        "https" => "wss",
        other => {
            return Err(format!(
                "DECK_LIVEKIT_URL must use the http or https scheme, got {other:?}"
            ))
        }
    };
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("{scheme}://{}{path}", parsed.authority()))
}

/// The LiveKit room name for a channel's huddle (pure): `huddle_` + the
/// channel id. Deterministic, so everyone in the channel joins the SAME
/// room (the Slack-style one-huddle-per-channel decision — see the module
/// docs). The lowercase-hex UUID plus the `huddle_` prefix is a safe
/// room-name charset ([a-z0-9_-]).
pub fn huddle_room(channel_id: Uuid) -> String {
    format!("huddle_{channel_id}")
}

/// Mint a LiveKit access token for one user's huddle in one room (pure).
///
/// Claims: `identity` = the Deck user id (stable across re-joins, so the
/// server treats a re-join as the same participant), `name` = the user's
/// display name (what the huddle participant list shows), grants = join
/// THIS room + publish/subscribe audio + publish data (no admin, no room
/// create/list — a participant can only ever enter their channel's room).
/// `ttl` bounds the token's lifetime.
pub fn build_huddle_token(
    api_key: &str,
    api_secret: &str,
    room: &str,
    user_id: Uuid,
    display_name: &str,
    ttl: Duration,
) -> Result<String, String> {
    let grants = VideoGrants {
        room_join: true,
        room: room.to_string(),
        // Audio-only huddles: publish/subscribe are audio (the web modal
        // only ever publishes an audio track); data is allowed for
        // LiveKit's internal signaling and future DT (not used in v1).
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(true),
        ..Default::default()
    };
    AccessToken::with_api_key(api_key, api_secret)
        .with_ttl(ttl)
        .with_identity(user_id.to_string().as_str())
        .with_name(display_name)
        .with_grants(grants)
        .to_jwt()
        .map_err(|e| format!("failed to mint the LiveKit token: {e}"))
}

/// C11: voice huddle runtime state, shared via AppState.
///
/// `enabled == false` when LiveKit is unconfigured: status reports
/// disabled and the token endpoint 503s. The API secret never leaves this
/// struct (it only signs tokens; it is never serialized or logged).
#[derive(Clone)]
pub struct HuddleState {
    pub enabled: bool,
    api_key: Option<String>,
    api_secret: Option<String>,
    /// ws/wss URL the browser connects with (derived once at boot).
    pub client_ws_url: Option<String>,
}

impl HuddleState {
    /// Voice disabled (no LiveKit configured).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            api_key: None,
            api_secret: None,
            client_ws_url: None,
        }
    }

    /// Build runtime state from the resolved config. All shape validation
    /// already happened in `validate::livekit_settings` at config load;
    /// here we only derive the client WebSocket URL (re-checked, so a
    /// scheme regression surfaces at boot, not on first join).
    pub fn from_config(settings: &Option<validate::LiveKitSettings>) -> Result<Self, String> {
        match settings {
            None => Ok(Self::disabled()),
            Some(s) => {
                let client_ws_url = client_ws_url(&s.api_url)
                    .map_err(|e| format!("cannot derive the client WebSocket URL: {e}"))?;
                Ok(Self {
                    enabled: true,
                    api_key: Some(s.api_key.clone()),
                    api_secret: Some(s.api_secret.clone()),
                    client_ws_url: Some(client_ws_url),
                })
            }
        }
    }

    fn credentials(&self) -> Result<(&str, &str), ApiError> {
        match (self.api_key.as_deref(), self.api_secret.as_deref()) {
            (Some(k), Some(s)) => Ok((k, s)),
            // Unreachable when `enabled` (state is built from validated
            // config), but a clear 500 beats a panic in a handler.
            _ => Err(ApiError::internal(
                "voice is enabled but its LiveKit credentials are missing",
            )),
        }
    }
}

/// Response for `GET /huddle/status`.
#[derive(Serialize)]
pub struct HuddleStatus {
    /// Voice is configured and usable.
    pub enabled: bool,
    /// The ws/wss URL for the browser (only present when enabled — no
    /// reason to expose the internal address when voice is off).
    pub livekit_url: Option<String>,
}

/// Response for `POST /channels/{id}/huddle/token`.
#[derive(Serialize)]
pub struct HuddleToken {
    /// Short-lived LiveKit access token (1h TTL).
    pub token: String,
    /// The LiveKit room this token joins (`huddle_` + channel id).
    pub room: String,
    /// The ws/wss URL to connect with.
    pub livekit_url: String,
}

/// GET /huddle/status — any authenticated user (the mic button's gate).
/// `livekit_url` is `null` when voice is disabled.
pub async fn huddle_status(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<HuddleStatus>, ApiError> {
    let _user_id = messages::user_from_token(&state, &token)?;
    Ok(Json(HuddleStatus {
        enabled: state.huddle.enabled,
        livekit_url: state.huddle.client_ws_url.clone(),
    }))
}

/// POST /channels/{id}/huddle/token — member-only (same gate as posting a
/// message), `503 {"error":"voice disabled"}` when LiveKit is
/// unconfigured.
pub async fn huddle_token(
    State(state): State<AppState>,
    Path(channel_id): Path<Uuid>,
    Bearer(token): Bearer,
) -> Result<Json<HuddleToken>, ApiError> {
    let user_id = messages::user_from_token(&state, &token)?;
    // GATE FIRST (before touching LiveKit): disabled voice is a 503 for
    // EVERYONE, member or not — the web app only calls this when the
    // status probe said enabled, so this order also keeps the error
    // surface minimal.
    if !state.huddle.enabled {
        return Err(ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "voice disabled".into(),
        ));
    }
    // Member check (C2 convention: 404 channel-not-found / 403 not-member).
    messages::ensure_member(&state.pool, channel_id, user_id).await?;
    // Display name for the huddle participant list (fall back to the id —
    // every registered user has a display_name, this is belt-and-suspenders).
    let display_name: Option<String> =
        sqlx::query_scalar("SELECT display_name FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&state.pool)
            .await?;
    let display_name = display_name.unwrap_or_else(|| user_id.to_string());
    let (api_key, api_secret) = state.huddle.credentials()?;
    let room = huddle_room(channel_id);
    let token = build_huddle_token(
        api_key,
        api_secret,
        &room,
        user_id,
        &display_name,
        TOKEN_TTL,
    )
    .map_err(ApiError::internal)?;
    let livekit_url = state
        .huddle
        .client_ws_url
        .clone()
        .ok_or_else(|| ApiError::internal("voice is enabled but its client URL is missing"))?;
    Ok(Json(HuddleToken {
        token,
        room,
        livekit_url,
    }))
}

/// C11 voice huddle routes (mounted via `app::router` next to push).
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/huddle/status", get(huddle_status))
        .route("/channels/{id}/huddle/token", post(huddle_token))
}

#[cfg(test)]
mod tests {
    use super::*;
    use livekit_api::access_token::TokenVerifier;

    /// Seconds since the Unix epoch (for the TTL bound check).
    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is after the Unix epoch")
            .as_secs()
    }

    // Obviously-fake fixture credentials shaped like real LiveKit keys
    // (key: 10 alphanumeric, secret: 20+ alphanumeric). Token issuance is
    // offline — the HS256 signature is computed locally.
    const FAKE_KEY: &str = "FAKEKEY000";
    const FAKE_SECRET: &str = "fakesecret0000000000000000000";

    #[test]
    fn client_ws_url_maps_schemes() {
        // http -> ws (default LiveKit port).
        assert_eq!(
            client_ws_url("http://127.0.0.1:7880").unwrap(),
            "ws://127.0.0.1:7880"
        );
        // https -> wss (no port).
        assert_eq!(
            client_ws_url("https://lk.example.com").unwrap(),
            "wss://lk.example.com"
        );
        // explicit port kept.
        assert_eq!(
            client_ws_url("https://lk.example.com:8443").unwrap(),
            "wss://lk.example.com:8443"
        );
        // trailing slash normalized away.
        assert_eq!(
            client_ws_url("http://127.0.0.1:7880/").unwrap(),
            "ws://127.0.0.1:7880"
        );
        // subpath kept, trailing slash gone.
        assert_eq!(
            client_ws_url("https://lk.example.com/lk/").unwrap(),
            "wss://lk.example.com/lk"
        );
        // IPv6 keeps its brackets (via authority()).
        assert_eq!(
            client_ws_url("http://[::1]:7880").unwrap(),
            "ws://[::1]:7880"
        );
        // non-http scheme rejected.
        assert!(client_ws_url("ftp://127.0.0.1:7880").is_err());
        assert!(
            client_ws_url("wss://lk.example.com").is_err(),
            "ws input is not an API URL"
        );
        // unparseable rejected.
        assert!(client_ws_url("nope").is_err());
    }

    #[test]
    fn huddle_room_is_deterministic_and_charset_safe() {
        let id = Uuid::new_v4();
        let a = huddle_room(id);
        let b = huddle_room(id);
        assert_eq!(a, b, "same channel -> same room");
        assert!(a.starts_with("huddle_"), "room is namespaced: {a}");
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-'),
            "room-name-safe charset: {a}"
        );
        assert_ne!(
            huddle_room(Uuid::new_v4()),
            a,
            "different channel -> different room"
        );
    }

    #[test]
    fn build_huddle_token_roundtrips_claims() {
        let room = huddle_room(Uuid::new_v4());
        let user = Uuid::new_v4();
        let before = now_secs();
        let token = build_huddle_token(FAKE_KEY, FAKE_SECRET, &room, user, "It User", TOKEN_TTL)
            .expect("token build");
        // Signatures are verified offline by the crate's own verifier.
        let claims = TokenVerifier::with_api_key(FAKE_KEY, FAKE_SECRET)
            .verify(&token)
            .expect("token verifies with the same key");
        assert_eq!(claims.sub, user.to_string(), "identity is the Deck user id");
        assert_eq!(claims.name, "It User", "name is the display name");
        assert_eq!(claims.iss, FAKE_KEY, "issuer is the API key");
        assert_eq!(
            claims.video.room, room,
            "granted room is the channel's huddle room"
        );
        assert!(claims.video.room_join, "room join granted");
        assert!(claims.video.can_publish(), "publish granted");
        assert!(claims.video.can_subscribe(), "subscribe granted");
        assert!(claims.video.can_publish_data(), "data publish granted");
        // No admin / room-create grants — a huddle token must not be able
        // to mint or list rooms.
        assert!(!claims.video.room_create);
        assert!(!claims.video.room_admin);
        // TTL ~= 1h: exp is now+3600 (bounded loosely for clock skew).
        // `claims.exp` is a `usize` seconds; compare in u64.
        let exp = claims.exp as u64;
        assert!(
            exp >= before + 3590 && exp <= before + 3700,
            "exp should be ~now+1h, got exp={exp} before={before}"
        );
        // A different secret must NOT verify (the token is bound to the
        // configured keypair).
        assert!(
            TokenVerifier::with_api_key(FAKE_KEY, "fakesecretxxxxxxxxxxxxxxxxxxx")
                .verify(&token)
                .is_err(),
            "wrong secret must fail verification"
        );
    }

    #[test]
    fn build_huddle_token_rejects_empty_credentials() {
        let room = huddle_room(Uuid::new_v4());
        let user = Uuid::new_v4();
        assert!(build_huddle_token("", FAKE_SECRET, &room, user, "x", TOKEN_TTL).is_err());
        assert!(build_huddle_token(FAKE_KEY, "", &room, user, "x", TOKEN_TTL).is_err());
    }

    #[test]
    fn huddle_state_disabled() {
        let s = HuddleState::disabled();
        assert!(!s.enabled);
        assert!(s.client_ws_url.is_none());
        assert!(s.credentials().is_err());
    }

    #[test]
    fn huddle_state_from_config() {
        // None -> disabled.
        let s = HuddleState::from_config(&None).expect("disabled state");
        assert!(!s.enabled);
        // Some(valid) -> enabled, with the derived ws URL.
        let settings = validate::livekit_settings("http://127.0.0.1:7880", FAKE_KEY, FAKE_SECRET)
            .unwrap()
            .expect("valid settings");
        let s = HuddleState::from_config(&Some(settings)).expect("enabled state");
        assert!(s.enabled);
        assert_eq!(s.client_ws_url.as_deref(), Some("ws://127.0.0.1:7880"));
        assert!(s.credentials().is_ok(), "credentials present when enabled");
        // https -> wss derivation.
        let settings =
            validate::livekit_settings("https://lk.example.com:8443", FAKE_KEY, FAKE_SECRET)
                .unwrap()
                .expect("valid https settings");
        let s = HuddleState::from_config(&Some(settings)).expect("enabled https state");
        assert_eq!(
            s.client_ws_url.as_deref(),
            Some("wss://lk.example.com:8443")
        );
    }
}
