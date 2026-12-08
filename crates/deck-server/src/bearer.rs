//! Bearer access-token extractor: `Authorization: Bearer ***
//!
//! Rejects missing/malformed headers clearly (401 + JSON error). The token
//! itself is an in-memory session credential (see `sessions`), never a
//! password.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;

/// A parsed access token from the Authorization header.
#[derive(Debug, Clone)]
pub struct Bearer(pub String);

/// Parse a raw Authorization header value. Case-insensitive scheme
/// (RFC 9110); the token is preserved exactly as sent.
pub fn parse_bearer(header_value: &str) -> Option<String> {
    if !header_value.to_ascii_lowercase().starts_with("bearer ") {
        return None;
    }
    let token = header_value[7..].trim();
    if token.is_empty() || token.contains(' ') {
        return None;
    }
    Some(token.to_string())
}

impl<S> FromRequestParts<S> for Bearer
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_bearer)
            .ok_or_else(|| {
                (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({
                        "error": "missing or malformed Authorization header (expected 'Bearer <access_token>')"
                    })),
                )
                    .into_response()
            })?;
        Ok(Bearer(token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bearer_accepts_valid() {
        assert_eq!(parse_bearer("Bearer abc123"), Some("abc123".to_string()));
        // Scheme is case-insensitive; the token is preserved byte-for-byte.
        assert_eq!(parse_bearer("bEaReR AbC-123"), Some("AbC-123".to_string()));
    }

    #[test]
    fn parse_bearer_rejects_malformed() {
        assert_eq!(parse_bearer("token abc"), None, "wrong scheme");
        assert_eq!(parse_bearer("bearer"), None, "no token part");
        assert_eq!(parse_bearer("bearer "), None, "empty token");
        assert_eq!(parse_bearer("Bearer   "), None, "whitespace token");
        assert_eq!(parse_bearer("Bearer two words"), None, "space inside token");
        assert_eq!(parse_bearer(""), None);
    }
}
