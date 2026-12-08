//! Optional static serving of the built web UI (`web/dist`) with SPA
//! fallback.
//!
//! Mode selection happens at startup (see `config` / `main`): if the dist
//! directory exists, the router gets a fallback; otherwise the API stands
//! alone (JSON 404s for unknown routes). The fallback is attached AFTER all
//! API routes, so `/auth`, `/channels`, `/me`, `/users`, `/ws`, `/healthz`
//! and `/metrics` always win. API-prefixed unknown paths get a JSON 404 (not the
//! SPA shell) so broken API URLs never render the app; unknown extension-less
//! GET paths get `index.html` (client-side routing seam); missing assets
//! (extension-like paths) keep the 404.

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use tower::Service;
use tower_http::services::{ServeDir, ServeFile};

/// Path prefixes owned by the API — the SPA fallback must never shadow them.
const API_PREFIXES: &[&str] = &[
    "/admin",
    "/auth",
    "/bot",
    "/channels",
    "/files",
    "/me",
    "/scim",
    "/users",
    "/ws",
    "/healthz",
    "/metrics",
];

/// Router-level convenience: API routes + optional SPA fallback.
///
/// The fallback is a raw-request closure handler (inlined here rather than
/// returned from a helper because axum 0.8 handler tuples carry a private
/// extraction-marker type that cannot be named in a return position). It
/// serves static files from `dist`, falls back to `index.html` for unknown
/// extension-less GET routes (client-side routing), and answers JSON 404 for
/// everything else (non-GET, and unknown API-prefixed paths).
pub fn with_static_fallback(api: Router, web_dist: Option<PathBuf>) -> Router {
    match web_dist {
        Some(dist) => {
            let dir = ServeDir::new(dist.clone()).append_index_html_on_directories(true);
            let index = ServeFile::new(dist.join("index.html"));
            api.fallback(move |req: Request| {
                let mut dir = dir.clone();
                let mut index = index.clone();
                async move {
                    // tower-http's fs body is an `http_body::Body`; axum's
                    // responses need an `axum::body::Body`. `Body::new`
                    // adapts the former to the latter (it only needs
                    // `Data = Bytes` + `Error: Into<BoxError>`).
                    let to_axum = |res: axum::http::Response<
                        tower_http::services::fs::ServeFileSystemResponseBody,
                    >|
                     -> Response {
                        let (parts, body) = res.into_parts();
                        Response::from_parts(parts, Body::new(body))
                    };

                    // Owned path: `req` is moved into the service call below.
                    let path = req.uri().path().to_string();
                    let is_api = API_PREFIXES.iter().any(|p| path.starts_with(p));
                    if req.method() == Method::GET && !is_api {
                        let res = dir.call(req).await?;
                        if res.status() != StatusCode::NOT_FOUND {
                            return Ok(to_axum(res));
                        }
                        // Missing file: only extension-less paths are treated
                        // as SPA routes; anything file-like (an asset) stays
                        // a 404.
                        let last_segment = path.rsplit('/').next().unwrap_or("");
                        if last_segment.contains('.') {
                            return Ok(to_axum(res));
                        }
                        // ServeFile ignores the request path; rebuild it.
                        let index_req = Request::builder()
                            .uri("/")
                            .body(Body::empty())
                            .expect("static request builder");
                        return Ok(to_axum(index.call(index_req).await?));
                    }
                    Ok::<_, std::convert::Infallible>(
                        (
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({ "error": "not found" })),
                        )
                            .into_response(),
                    )
                }
            })
        }
        None => api,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::fs;
    use std::process;
    use tower::ServiceExt;

    async fn body_text(res: Response) -> String {
        let bytes = res
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn get(router: Router, uri: &str) -> Response {
        let req = Request::builder()
            .uri(uri)
            .method(Method::GET)
            .body(Body::empty())
            .expect("build request");
        router.oneshot(req).await.expect("route request")
    }

    /// Temp dir containing a minimal built UI: index.html + one asset.
    fn temp_dist() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "deck-static-test-{}-{}",
            process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("assets")).expect("create temp dist");
        fs::write(
            dir.join("index.html"),
            "<!doctype html><html><head><title>deck</title></head><body><div id=\"root\"></div></body></html>",
        )
        .expect("write index.html");
        fs::write(dir.join("assets/app.css"), "body { background: #0b1120; }")
            .expect("write asset");
        dir
    }

    #[tokio::test]
    async fn spa_fallback_serves_files_and_index_and_json404() {
        let dir = temp_dist();
        let router = with_static_fallback(Router::new(), Some(dir.clone()));

        // GET / -> index.html (ServeDir directory index).
        let res = get(router.clone(), "/").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_text(res).await;
        assert!(
            body.contains("<title>deck</title>"),
            "GET / serves index.html"
        );

        // GET /assets/app.css -> the actual asset.
        let res = get(router.clone(), "/assets/app.css").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_text(res).await;
        assert!(body.contains("background"), "asset served verbatim");

        // GET /some/spa/route -> index.html (client-side route fallback).
        let res = get(router.clone(), "/some/spa/route").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_text(res).await;
        assert!(
            body.contains("<title>deck</title>"),
            "SPA route falls back to index.html"
        );

        // GET on an API-prefixed unknown path -> JSON 404, not the shell.
        let res = get(router.clone(), "/healthz").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let body = body_text(res).await;
        assert!(body.contains("not found"), "API prefix gets JSON 404");

        // GET on a missing asset (extension-like) -> plain 404.
        let res = get(router.clone(), "/assets/missing.js").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // POST to a non-API path -> JSON 404 (static serving is GET-only).
        let req = Request::builder()
            .uri("/")
            .method(Method::POST)
            .body(Body::empty())
            .expect("build request");
        let res = router.oneshot(req).await.expect("route request");
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        let _ = fs::remove_dir_all(&dir); // clean up our own temp dir
    }

    /// Full app router (with a lazy pool — no database contact): /healthz
    /// still answers JSON ahead of the static fallback, and unknown routes
    /// render the SPA shell.
    #[tokio::test]
    async fn full_router_healthz_beats_spa_fallback() {
        use crate::app::{router, AppState};
        use crate::hub::Hub;
        use crate::metrics::Metrics;
        use crate::sessions::Sessions;
        use std::sync::Arc;

        // connect_lazy parses the URL but opens no connection, so this test
        // runs without a database (healthz never touches the pool).
        // 127.0.0.1 is a loopback placeholder, allowed by the demo rule.
        fn state() -> AppState {
            let pool = sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://deck:***@127.0.0.1:5432/deck_test")
                .expect("lazy pool: valid url");
            AppState {
                pool,
                hub: Arc::new(Hub::new()),
                sessions: Arc::new(Sessions::new()),
                metrics: Arc::new(Metrics::new()),
                // C5 fields: healthz never touches the filesystem.
                files_dir: std::env::temp_dir().join("deck-static-test-files"),
                max_upload_mb: 50,
                // C7a: SSO off (no config) — healthz never touches it.
                sso: crate::sso::SsoState {
                    oidc: None,
                    ldap: None,
                    scim_token: None,
                },
                // C10a: push disabled (no VAPID key) — healthz never touches it.
                push: crate::push::PushState::disabled(),
                // C11: voice disabled (no LiveKit configured) — healthz never touches it.
                huddle: crate::huddle::HuddleState::disabled(),
            }
        }

        let dir = temp_dist();
        let app = router(state(), Some(dir.clone()));

        let res = get(app.clone(), "/healthz").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_text(res).await;
        assert!(body.contains("\"ok\":true"), "healthz still JSON: {body}");

        let res = get(app.clone(), "/some/spa/route").await;
        assert_eq!(res.status(), StatusCode::OK);
        let body = body_text(res).await;
        assert!(body.contains("<title>deck</title>"));

        // Without a dist dir, unknown routes are plain 404s (no panic).
        let api_only = router(state(), None);
        let res = get(api_only.clone(), "/some/spa/route").await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        let _ = fs::remove_dir_all(&dir);
    }
}
