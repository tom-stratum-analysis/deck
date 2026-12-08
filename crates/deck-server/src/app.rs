//! HTTP routes and shared application state.

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Serialize;
use sqlx::PgPool;
use std::path::PathBuf;

use crate::{
    admin, admin_audit, analytics, auth_api, bots, export, files_api, hub::Hub, huddle, ldap,
    messages, metrics::Metrics, notifications, oidc, pins, push, requests, scim,
    sessions::Sessions, sso, static_srv, ws,
};

/// Shared application state, passed to every handler via axum State.
///
/// `pool` is the only durable state. `hub`, `sessions` and `metrics` are
/// in-memory and single-node by design — multi-node later = stateless WS
/// nodes + pub/sub (Postgres seqs stay the truth; see hub.rs/sessions.rs).
#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub hub: std::sync::Arc<Hub>,
    pub sessions: std::sync::Arc<Sessions>,
    pub metrics: std::sync::Arc<Metrics>,
    /// Upload storage root, content-addressed by sha256 (C5):
    /// `{files_dir}/{sha256[0..2]}/{sha256}`.
    pub files_dir: PathBuf,
    /// Upload size cap in MiB (C5). The byte math + streaming enforcement
    /// live in `files_api`.
    pub max_upload_mb: u64,
    /// C7a: SSO (OIDC + LDAP/AD) and SCIM state. Each feature is
    /// independently enabled/disabled by config; the handlers 404 when
    /// theirs is off.
    pub sso: sso::SsoState,
    /// C10a: Web Push (VAPID) state. `enabled == false` = the push
    /// endpoints 503 and the fan-out is a no-op.
    pub push: push::PushState,
    /// C11: voice huddle (LiveKit) state. `enabled == false` = the huddle
    /// status reports disabled and the token endpoint 503s.
    pub huddle: huddle::HuddleState,
}

/// JSON API error: `{"error": "<message>"}` with the given status.
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self(StatusCode::UNAUTHORIZED, msg.into())
    }
    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self(StatusCode::FORBIDDEN, msg.into())
    }
    pub fn not_found(msg: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }
    pub fn conflict(msg: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, msg.into())
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, msg.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("database error: {e}"),
        )
    }
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    service: &'static str,
    version: String,
}

/// Build the /healthz response body.
fn health_body() -> HealthResponse {
    HealthResponse {
        ok: true,
        service: "deck",
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

async fn healthz() -> Json<HealthResponse> {
    Json(health_body())
}

/// Prometheus text exposition (hand-rolled; see `metrics`).
async fn metrics(
    State(state): State<AppState>,
) -> ([(header::HeaderName, &'static str); 1], String) {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        state.metrics.render(state.pool.size() as u64),
    )
}

/// Application router: health, metrics, auth, channels/messages, WS.
///
/// When `web_dist` is `Some(dir)`, unknown non-API GET routes fall back to
/// the built web UI (SPA); otherwise unknown routes 404 (API-only mode).
/// The static fallback is attached last so every API/WS/healthz/metrics
/// route above it wins.
pub fn router(state: AppState, web_dist: Option<PathBuf>) -> Router {
    static_srv::with_static_fallback(
        Router::new()
            .route("/healthz", get(healthz))
            .route("/metrics", get(metrics))
            // C5: file uploads (multipart) + streaming downloads. The
            // default 2MB body limit is disabled on the upload route only —
            // the per-chunk cap check in files_api is the size enforcement
            // point (413), so a body of exactly the cap still succeeds.
            .route(
                "/files",
                post(files_api::upload_file).layer(DefaultBodyLimit::disable()),
            )
            .route("/files/{id}", get(files_api::get_file))
            .route("/auth/register", post(auth_api::register))
            .route("/auth/login", post(auth_api::login))
            .route("/auth/refresh", post(auth_api::refresh))
            .route("/auth/logout", post(auth_api::logout))
            // C7a: SSO — OIDC (discovered provider), LDAP/AD direct bind,
            // and the login-methods probe the web LoginPage renders from.
            // Each provider 404s its own routes when disabled.
            .route("/auth/sso/methods", get(sso::sso_methods))
            .route("/auth/oidc/start", get(oidc::start))
            .route("/auth/oidc/callback", get(oidc::callback))
            .route("/auth/ldap/login", post(ldap::login))
            // C7a: SCIM v2 Users for enterprise IdPs. Gated by the SCIM
            // bearer token inside each handler (401), the whole tree 404s
            // when DECK_SCIM_TOKEN is unset.
            .route(
                "/scim/v2/Users",
                get(scim::list_users).post(scim::create_user),
            )
            .route(
                "/scim/v2/Users/{id}",
                get(scim::get_user)
                    .patch(scim::patch_user)
                    .delete(scim::delete_user),
            )
            .route("/me", get(auth_api::me))
            // C6: notification inbox + user settings (DND, digest) +
            // self-service password change.
            .route("/me/notifications", get(notifications::list_notifications))
            .route(
                "/me/notifications/read",
                post(notifications::mark_notifications_read),
            )
            .route(
                "/me/settings",
                get(notifications::get_settings).put(notifications::put_settings),
            )
            .route("/me/password", post(admin::change_password))
            // C10a: Web Push (VAPID) — the public key the browser
            // subscribes with and the per-user subscription store.
            // Subscription rows are private preferences: intentionally
            // unaudited (see push.rs module docs).
            .merge(push::routes())
            // C11: voice huddles — the enabled probe (any authenticated
            // user) and the member-gated LiveKit token mint.
            .merge(huddle::routes())
            .route("/users", get(auth_api::list_users))
            // C8a: feature/bug request queue (the visible backlog board).
            // Reads are open to every member; PATCH is admin-only inside
            // the handler (triage). The vote toggle is per-user.
            .route(
                "/requests",
                get(requests::list_requests).post(requests::create_request),
            )
            .route(
                "/requests/{id}",
                get(requests::get_request).patch(requests::triage_request),
            )
            .route("/requests/{id}/vote", patch(requests::vote_request))
            .route(
                "/channels",
                get(messages::list_channels).post(messages::create_channel),
            )
            // C6: per-channel notification level + join/leave (channels are
            // joinable, not auto-joined; company-wide channels cannot be
            // left).
            .route(
                "/channels/{id}/notify",
                get(notifications::get_channel_notify).put(notifications::set_channel_notify),
            )
            .route("/channels/{id}/join", post(messages::join_channel))
            .route("/channels/{id}/leave", post(messages::leave_channel))
            .route(
                "/channels/{id}/messages",
                get(messages::get_messages).post(messages::post_message),
            )
            // C4: thread replies (forward-paged, member-checked), read
            // watermark, reactions (POST toggles, DELETE removes).
            .route(
                "/channels/{id}/messages/{thread_id}/replies",
                get(messages::get_thread_replies),
            )
            .route("/channels/{id}/read", post(messages::post_read))
            // C8b: channel export (member-gated, JSON/Markdown, 50k cap)
            // + channel pins (admin-managed, member-readable) + per-user
            // bookmarks / saved items (self, private, unaudited).
            .route("/channels/{id}/export", get(export::export_channel))
            .route("/channels/{id}/pins", get(pins::list_pins))
            .route(
                "/channels/{id}/pins/{message_id}",
                post(pins::pin_message).delete(pins::unpin_message),
            )
            .route(
                "/me/bookmarks",
                post(pins::add_bookmark).delete(pins::remove_bookmark),
            )
            .route("/me/saved", get(pins::list_saved))
            .route(
                "/messages/{id}/reactions",
                post(messages::toggle_reaction).delete(messages::remove_reaction),
            )
            // C9: /remind-style slash commands. The composer POSTs raw
            // '/remind ...' submissions here; human bearer + channel
            // membership, and NO channel message is posted on success (the
            // web shows an ephemeral confirmation — see bots.rs).
            .route("/channels/{id}/commands", post(bots::run_command))
            // C9: bot incoming webhook (post-as-bot). Authenticated by a
            // deckbot_ token — a credential scheme SEPARATE from human
            // bearer sessions (see bots.rs); no human session is involved
            // and none is ever issued to a bot.
            .route("/bot/messages", post(bots::bot_post_message))
            // C6: admin console — every handler re-checks role == 'admin'
            // (403 otherwise), so the router level is not the gate.
            .route(
                "/admin/users",
                get(admin::list_users_admin).post(admin::invite_user),
            )
            .route("/admin/users/{id}/deactivate", post(admin::deactivate_user))
            .route("/admin/users/{id}/enable", post(admin::enable_user))
            .route("/admin/users/{id}/role", post(admin::set_user_role))
            .route(
                "/admin/teams",
                get(admin::list_teams).post(admin::create_team),
            )
            .route("/admin/channels", post(admin::create_channel_admin))
            .route(
                "/admin/settings",
                get(admin::get_admin_settings).put(admin::put_admin_settings),
            )
            // C7b: audit-log viewer (keyset-paged) + CSV export. Same
            // admin gate as the rest of the console.
            .route("/admin/audit", get(admin_audit::list_audit))
            .route("/admin/audit/export", get(admin_audit::export_audit))
            // C12b: analytics (admin, read-only). Deliberately unaudited:
            // the audit log tracks mutations (C7b) — dashboard reads write
            // nothing, so logging them would only add noise (same policy as
            // push-subscription reads, push.rs).
            .route("/admin/analytics/overview", get(analytics::overview))
            .route("/admin/analytics/activity", get(analytics::activity))
            // C9: bot admin — create (returns the one-time token), list
            // (no token material), revoke (idempotent; audit bot.revoked).
            .route("/admin/bots", get(bots::list_bots).post(bots::create_bot))
            .route("/admin/bots/{id}/revoke", post(bots::revoke_bot))
            .route("/ws", get(ws::ws_upgrade))
            .with_state(state),
        web_dist,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthz_body_is_ok() {
        let body = serde_json::to_value(health_body()).expect("serialize body");
        assert_eq!(body["ok"], true);
        assert_eq!(body["service"], "deck");
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    }
}
