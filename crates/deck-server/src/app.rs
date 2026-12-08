//! HTTP routes.

use axum::{routing::get, Json, Router};
use serde::Serialize;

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

/// Application router.
pub fn router() -> Router {
    Router::new().route("/healthz", get(healthz))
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
