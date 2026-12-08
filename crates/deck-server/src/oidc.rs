//! C7a: OIDC SSO — authorization code flow against a discovered provider.
//!
//! Flow: `GET /auth/oidc/start` builds the provider authorization URL and
//! remembers `state -> nonce` in memory; `GET /auth/oidc/callback` exchanges
//! the code, verifies the ID token (signature, audience, nonce) and resolves
//! the identity through [`crate::sso::resolve_or_provision`].
//!
//! SECURITY NOTES
//! - `state` and `nonce` are 32 random bytes each (CsrfToken/Nonce from the
//!   openidconnect crate). Unknown or expired `state` is a 400 — no code is
//!   ever exchanged for an unauthenticated redirect.
//! - The client-side `state` string is a random secret, so it can sit in the
//!   query string of the callback (standard OIDC). The tokens, by contrast,
//!   go to the frontend in a URL FRAGMENT (see `callback`), never a query.
//! - The discovery fetch runs with redirects disabled: a hostile or
//!   misconfigured issuer must not be able to point the metadata/JWKS
//!   fetch at another host (SSRF).
//! - `email_verified == Some(false)` is rejected: an unverified email at
//!   the IdP means anyone holding that email address could claim the
//!   account. `None` is allowed (some providers omit the claim).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, IssuerUrl, Nonce, RedirectUrl, Scope, TokenResponse,
};
use serde::Deserialize;

use crate::app::{ApiError, AppState};
use crate::sso::SsoIdentity;
use crate::validate::OidcSettings;

/// A client built from discovered provider metadata.
///
/// Marker types record what discovery guarantees: the authorization
/// endpoint is mandatory (Set), the token endpoint may be absent
/// (MaybeSet — a client-credentials-only provider), device /
/// introspection / revocation are not exposed, and userinfo may be absent.
/// The markers are phantom: `from_provider_metadata` returns `Self`, so
/// every method call below must go through THIS type, never the bare
/// `CoreClient` alias (whose defaults are all `EndpointNotSet` and would
/// hide `authorize_url`/`exchange_code` from the compiler).
type DiscoveredClient = CoreClient<
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

/// How long an issued `state` stays valid at the callback (10 minutes).
pub const STATE_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub(crate) struct PendingLogin {
    nonce: Nonce,
    created: Instant,
}

/// In-memory `state -> nonce` store for in-flight OIDC logins.
///
/// Deliberately separate from the network code so the TTL/purging rules are
/// unit-testable without a provider. Entries are created ONLY on
/// `/auth/oidc/start` and consumed exactly once at the callback, so the map
/// cannot grow unboundedly; `insert` also lazily purges expired entries.
#[derive(Default)]
pub struct PendingStore {
    inner: tokio::sync::Mutex<HashMap<String, PendingLogin>>,
}

impl PendingStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a fresh random state with its nonce, and purge expired
    /// entries while we hold the lock.
    pub async fn insert(&self, state: String, nonce: Nonce) {
        let mut m = self.inner.lock().await;
        let now = Instant::now();
        m.retain(|_, p| now.duration_since(p.created) < STATE_TTL);
        m.insert(
            state,
            PendingLogin {
                nonce,
                created: now,
            },
        );
    }

    /// Consume the pending login for `state`; `None` = unknown or expired
    /// (single-use: a taken state never validates twice).
    pub async fn take(&self, state: &str) -> Option<PendingLogin> {
        let mut m = self.inner.lock().await;
        let now = Instant::now();
        m.retain(|_, p| now.duration_since(p.created) < STATE_TTL);
        m.remove(state)
    }

    /// Test helper: count live entries.
    #[cfg(test)]
    async fn len(&self) -> usize {
        self.inner.lock().await.len()
    }
}

/// The provider identity after ID-token verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdpIdentity {
    pub subject: String,
    pub email: String,
    pub display_name: Option<String>,
}

/// OpenID Connect SSO: config + lazily discovered client + pending states.
///
/// Not `Clone`: the discovered client is built once per process and shared
/// through `Arc<Oidc>` (see `SsoState`). The endpoint markers record what
/// `from_provider_metadata` actually discovered: auth + token endpoints
/// set, device/introspection/revocation absent, userinfo "maybe".
pub struct Oidc {
    settings: OidcSettings,
    http: reqwest::Client,
    client: tokio::sync::OnceCell<DiscoveredClient>,
    pub pending: PendingStore,
}

impl Oidc {
    pub fn new(settings: OidcSettings) -> Self {
        // SECURITY: redirects disabled on the metadata/JWKS fetches (SSRF
        // note in the module docs).
        let http = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client builds");
        Oidc {
            settings,
            http,
            client: tokio::sync::OnceCell::new(),
            pending: PendingStore::new(),
        }
    }

    /// Discovery + client build, cached for the process lifetime. Failures
    /// are NOT cached: the next request retries discovery.
    async fn client(&self) -> Result<DiscoveredClient, ApiError> {
        let client = self
            .client
            .get_or_try_init(|| async {
                let pm = CoreProviderMetadata::discover_async(
                    IssuerUrl::new(self.settings.issuer.clone())
                        .map_err(|e| ApiError::internal(format!("invalid OIDC issuer URL: {e}")))?,
                    &self.http,
                )
                .await
                .map_err(|_| {
                    ApiError(
                        StatusCode::BAD_GATEWAY,
                        "SSO provider is unreachable".to_string(),
                    )
                })?;
                let redirect = RedirectUrl::new(self.settings.redirect_uri.clone())
                    .map_err(|e| ApiError::internal(format!("invalid OIDC redirect URI: {e}")))?;
                Ok::<_, ApiError>(
                    CoreClient::from_provider_metadata(
                        pm,
                        ClientId::new(self.settings.client_id.clone()),
                        Some(ClientSecret::new(self.settings.client_secret.clone())),
                    )
                    .set_redirect_uri(redirect),
                )
            })
            .await?;
        Ok(client.clone())
    }

    /// Build the provider authorization URL and remember `state -> nonce`.
    pub async fn begin(&self) -> Result<url::Url, ApiError> {
        let client = self.client().await?;
        let (url, csrf, nonce) = client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            // `openid` is mandatory; `email` carries the join key;
            // `profile` carries the preferred display name.
            .add_scope(Scope::new("openid".to_string()))
            .add_scope(Scope::new("email".to_string()))
            .add_scope(Scope::new("profile".to_string()))
            .url();
        // The `state` query param IS the csrf secret — store the exact
        // string the provider will echo back at the callback.
        let state = csrf.secret().to_string();
        self.pending.insert(state, nonce).await;
        Ok(url)
    }

    /// Validate `state`, exchange the code and verify the ID token.
    pub async fn finish(&self, state: &str, code: &str) -> Result<IdpIdentity, ApiError> {
        let Some(p) = self.pending.take(state).await else {
            // Unknown or expired state: a CSRF attempt or a stale tab.
            return Err(ApiError::bad_request("unknown or expired SSO state"));
        };
        let client = self.client().await?;
        let token_response = client
            .exchange_code(AuthorizationCode::new(code.to_string()))
            .map_err(|e| ApiError::internal(format!("failed to prepare token exchange: {e}")))?
            .request_async(&self.http)
            .await
            .map_err(|_| {
                ApiError(
                    StatusCode::BAD_GATEWAY,
                    "SSO provider rejected the sign-in".to_string(),
                )
            })?;
        let id_token = token_response.id_token().ok_or_else(|| {
            ApiError(
                StatusCode::BAD_GATEWAY,
                "SSO provider returned no ID token".to_string(),
            )
        })?;
        let claims = id_token
            .claims(&client.id_token_verifier(), &p.nonce)
            .map_err(|_| ApiError::unauthorized("invalid SSO token from provider"))?;
        let subject = claims.subject().as_str().to_string();
        // The email is the join key to the users table: REQUIRED.
        let email = claims
            .email()
            .map(|e| e.as_str().to_string())
            .ok_or_else(|| ApiError::bad_request("provider did not return an email"))?;
        if claims.email_verified() == Some(false) {
            // SECURITY: reject unverified emails (see module docs).
            return Err(ApiError::unauthorized(
                "email is not verified at the provider",
            ));
        }
        let display_name = claims
            .name()
            .and_then(|n| n.get(None))
            .map(|n| n.as_str().to_string());
        Ok(IdpIdentity {
            subject,
            email,
            display_name,
        })
    }
}

#[derive(Deserialize)]
pub(crate) struct CallbackParams {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// GET /auth/oidc/start — 302 the browser to the provider.
pub async fn start(State(state): State<AppState>) -> Result<Response, ApiError> {
    let Some(oidc) = state.sso.oidc.as_ref() else {
        // SSO off: 404 (not 403) so probing cannot tell whether the
        // feature exists at all.
        return Err(ApiError::not_found("not found"));
    };
    let url = oidc.begin().await?;
    Ok(Redirect::to(url.as_str()).into_response())
}

/// The origin the browser is returned to after login.
///
/// Honors `X-Forwarded-Proto` so deployments behind a TLS-terminating
/// reverse proxy redirect over https. The tokens travel in the URL
/// fragment regardless — see the callback.
fn frontend_origin(headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .unwrap_or("http");
    let proto = if proto.eq_ignore_ascii_case("https") {
        "https"
    } else {
        "http"
    };
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    format!("{proto}://{host}")
}

/// GET /auth/oidc/callback?code&state — exchange, resolve, session, 302.
///
/// SECURITY: the redirect is to `{origin}/#token=<access>&refresh=<refresh>`
/// — the tokens are in the URL FRAGMENT, not the query string. Fragments
/// are never sent to the server: they cannot leak into access logs,
/// proxy logs, or `Referer` headers. A query string would have done all
/// three.
pub async fn callback(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<CallbackParams>,
) -> Result<Response, ApiError> {
    let Some(oidc) = state.sso.oidc.as_ref() else {
        return Err(ApiError::not_found("not found"));
    };
    if let Some(err) = &params.error {
        // The user denied consent (or the provider errored). `err` is an
        // RFC 6749 error CODE (e.g. "access_denied") — safe to echo; the
        // description param is deliberately NOT parsed (it can echo
        // tokens).
        return Err(ApiError::bad_request(format!("SSO sign-in failed: {err}")));
    }
    let (Some(code), Some(state_str)) = (&params.code, &params.state) else {
        return Err(ApiError::bad_request("missing code or state"));
    };
    let idp = oidc.finish(state_str, code).await?;
    let email = idp.email;
    // No display name from the provider: fall back to the local part
    // of the email so the account is never blank-named.
    let display_name = idp
        .display_name
        .or_else(|| email.split('@').next().map(str::to_string))
        .unwrap_or_else(|| email.clone());
    let identity = SsoIdentity {
        provider: "oidc",
        subject: idp.subject,
        email,
        display_name,
    };
    let user_id = match crate::sso::resolve_or_provision(&state, &identity).await {
        Ok(crate::sso::SsoResolution::Login(u)) | Ok(crate::sso::SsoResolution::Provisioned(u)) => {
            u
        }
        Err(e) => return Err(e),
    };
    let tokens = crate::auth_api::token_response(&state, user_id).await?;
    // SECURITY: fragment, not query (see the function docs).
    let (access, refresh) = tokens.tokens();
    let location = format!(
        "{}/#token={}&refresh={}",
        frontend_origin(&headers),
        access,
        refresh
    );
    Ok(Redirect::to(&location).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OIDC state store: insert records a usable state; take is
    /// single-use; unknown states are rejected.
    #[tokio::test]
    async fn pending_store_insert_take_single_use() {
        let store = PendingStore::new();
        let state = "test-state-a".to_string();
        store.insert(state.clone(), Nonce::new_random()).await;
        assert_eq!(store.len().await, 1);

        // Takes exactly once.
        assert!(store.take(&state).await.is_some());
        assert!(store.take(&state).await.is_none());
        assert_eq!(store.len().await, 0);

        // Unknown state: rejected.
        assert!(store.take("attacker-guess").await.is_none());
    }

    /// Expired entries are refused at `take` AND purged lazily by the next
    /// `insert`.
    #[tokio::test]
    async fn pending_store_expiry_and_cleanup() {
        let store = PendingStore::new();
        let state = "test-state-b".to_string();
        store.insert(state.clone(), Nonce::new_random()).await;

        // Age the entry past the TTL (the map is private to tests in this
        // module, so reaching in is fine).
        {
            let mut m = store.inner.lock().await;
            m.get_mut(&state).unwrap().created = Instant::now()
                .checked_sub(STATE_TTL + Duration::from_secs(1))
                .expect("clock advanced");
        }

        // Expired: take refuses.
        assert!(store.take(&state).await.is_none());
        // ...and the lazy purge removed it.
        assert_eq!(store.len().await, 0);

        // insert purges expired entries: seed one expired, insert fresh.
        let stale = "stale-state".to_string();
        store.inner.lock().await.insert(
            stale.clone(),
            PendingLogin {
                nonce: Nonce::new_random(),
                created: Instant::now()
                    .checked_sub(STATE_TTL + Duration::from_secs(60))
                    .expect("clock advanced"),
            },
        );
        store
            .insert("fresh-state".to_string(), Nonce::new_random())
            .await;
        assert_eq!(store.len().await, 1);
        assert!(store.take("fresh-state").await.is_some());
        assert!(store.take(&stale).await.is_none());
    }
}
