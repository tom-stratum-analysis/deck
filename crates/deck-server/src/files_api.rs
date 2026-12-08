//! File attachment endpoints (C5): multipart upload with streaming SHA-256,
//! content-addressed dedup, and authenticated streaming download.
//!
//! Deliberate choices (per PLAN.md "Files: local content-addressed disk v1"):
//! - **Dedup by hash**: files live at `{files_dir}/{sha256[0..2]}/{sha256}`
//!   and the `files` table has `sha256 UNIQUE`, so re-uploading identical
//!   bytes is a no-op — one row, one disk copy, ever.
//! - **Temp-then-move**: uploads stream into a temp file under
//!   `{files_dir}/.tmp/` and are renamed into the content-addressed path
//!   only after a successful `INSERT` — a crash or 413 mid-upload never
//!   leaves a half-written file that a DB row could claim.
//! - **Cap enforced while streaming**: the size cap is checked chunk by
//!   chunk; a too-large body is rejected with 413 before it completes, so
//!   the worst-case I/O cost of an attack is one cap's worth of bytes.
//! - **Token-in-URL for media**: `GET /files/{id}` also accepts
//!   `?access_token=<token> because `<img>` tags cannot send an Authorization
//!   header. The value is the SAME short-lived in-memory session credential
//!   the WS endpoint uses (sessions.rs) — never a password. This is the one
//!   deliberate plaintext-credential-in-URL choice, documented here once.

use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::multipart::Multipart;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::BytesMut;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::digest::Update;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::io::{AsyncRead, AsyncWriteExt};
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::bearer::{self, Bearer};

/// Max files attachable to a single message (client + server enforce).
pub const MAX_FILES_PER_MESSAGE: usize = 10;
/// Max display filename length (chars) after sanitization.
pub const MAX_FILENAME_CHARS: usize = 255;

/// One attachment as it appears in the upload response and in
/// `message.files`. `url` is the authenticated download endpoint; `<img>`
/// sources append `?access_token=<token> (see module docs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileJson {
    pub id: Uuid,
    pub name: String,
    pub size: i64,
    pub content_type: String,
    pub url: String,
}

/// The one helper that shapes a file row into JSON. Used everywhere (upload
/// response, batched page loader, post_message) so the shape cannot drift.
pub fn file_json(id: Uuid, name: &str, size: i64, content_type: &str) -> FileJson {
    FileJson {
        id,
        name: name.to_string(),
        size,
        content_type: content_type.to_string(),
        url: format!("/files/{id}"),
    }
}

/// Batch-load attachments for a page of message ids (one indexed query, in
/// display order). Messages without attachments are simply absent from the
/// map — the caller fills `Vec::new()` via `unwrap_or_default`.
pub async fn files_for(
    pool: &PgPool,
    message_ids: &[String],
) -> Result<std::collections::HashMap<String, Vec<FileJson>>, ApiError> {
    let mut out = std::collections::HashMap::new();
    if message_ids.is_empty() {
        return Ok(out);
    }
    let rows: Vec<(String, Uuid, String, i64, String)> = sqlx::query_as(
        "SELECT mf.message_id, f.id, f.name, f.size, f.content_type
         FROM message_files mf
         JOIN files f ON f.id = mf.file_id
         WHERE mf.message_id = ANY($1)
         ORDER BY mf.position, mf.file_id",
    )
    .bind(message_ids)
    .fetch_all(pool)
    .await?;
    for (message_id, id, name, size, content_type) in rows {
        out.entry(message_id)
            .or_default()
            .push(file_json(id, &name, size, &content_type));
    }
    Ok(out)
}

/// Collapse any client-supplied string to a safe display basename.
///
/// The name is display metadata ONLY: the on-disk path is derived from the
/// sha256 (server-generated), so this can never steer a filesystem path.
/// Rules: strip directory components from both ends (either separator),
/// strip control chars, truncate to {MAX_FILENAME_CHARS} chars, fall back
/// to "file" when nothing usable remains.
pub fn sanitize_filename(raw: &str) -> String {
    // Take the last path component until no separator remains (mixed
    // "a/b\c" needs more than one pass).
    let mut name = raw.to_owned();
    while let Some(idx) = name.rfind(['/', '\\']) {
        name = name[(idx + 1)..].to_string();
    }
    // Drop control chars (ASCII < 0x20 and DEL) that can break display or
    // tooling; keep everything else (unicode is fine — display only).
    let cleaned: String = name
        .chars()
        .filter(|c| *c >= ' ' && *c != '\u{7f}')
        .collect();
    // Char-safe truncation (no UTF-8 splitting), then trim (a truncation
    // boundary can leave trailing spaces).
    let truncated: String = cleaned.chars().take(MAX_FILENAME_CHARS).collect();
    let trimmed = truncated.trim();
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Cap in bytes for a MiB count.
pub fn max_upload_bytes(mb: u64) -> u64 {
    mb.saturating_mul(1024 * 1024)
}

/// True when `size` bytes exceeds the cap (a body of exactly the cap is OK).
pub fn exceeds_cap(size: u64, max_mb: u64) -> bool {
    size > max_upload_bytes(max_mb)
}

/// Client-supplied content type: trimmed and lowercased; empty/missing
/// falls back to application/octet-stream.
pub fn normalize_content_type(raw: Option<&str>) -> String {
    match raw {
        Some(s) if !s.trim().is_empty() => s.trim().to_ascii_lowercase(),
        _ => "application/octet-stream".to_string(),
    }
}

fn sha256_hex(digest: impl std::fmt::LowerHex) -> String {
    format!("{digest:x}")
}

fn io_internal(e: std::io::Error) -> ApiError {
    ApiError::internal(format!("file system error: {e}"))
}

/// Resolve the Bearer token to a user id, or 401.
fn user_from_token(state: &AppState, token: &str) -> Result<Uuid, ApiError> {
    state
        .sessions
        .lookup(token)
        .ok_or_else(|| ApiError::unauthorized("access token is invalid or expired"))
}

/// POST /files — multipart upload.
///
/// Parts: `file` (binary, required), `name` (optional display name —
/// sanitized), `content_type` (optional — falls back to
/// application/octet-stream). Response: `{"file": FileJson}`. 201 when a new
/// row is created, 200 when the content already exists (dedup hit).
pub async fn upload_file(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let user_id = user_from_token(&state, &token)?;

    // C6: the upload cap is read from company settings at request time
    // (admin-adjustable, 1..1024 MiB); the env default is the fallback when
    // the row is missing or the DB read fails.
    let max_upload_mb: u64 = sqlx::query_scalar(
        "SELECT COALESCE((SELECT max_upload_mb FROM company_settings WHERE id = 1), $1)",
    )
    .bind(state.max_upload_mb as i32)
    .fetch_one(&state.pool)
    .await
    .map(|v: i32| v.clamp(1, 1024) as u64)
    .unwrap_or(state.max_upload_mb);

    // Bounded temp file under .tmp (never RAM): the upload streams here.
    let tmp_dir = state.files_dir.join(".tmp");
    tokio::fs::create_dir_all(&tmp_dir)
        .await
        .map_err(io_internal)?;
    // Random uuid name (never client input) so concurrent uploads cannot
    // collide and the name cannot be used for path tricks.
    let tmp_path = tmp_dir.join(format!("{}.part", Uuid::new_v4().simple()));

    let mut hasher = Sha256::new();
    let mut total: u64 = 0;
    let mut file_stored = false;
    let mut name = String::new();
    let mut content_type = String::new();

    loop {
        let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|e| ApiError::bad_request(format!("invalid multipart form: {e}")))?
        else {
            break;
        };
        // Copy the part name out first: the &str borrows `field`, and the
        // arms below need mutable access to stream it.
        let part_name = field.name().map(str::to_string);
        match part_name.as_deref() {
            Some("file") => {
                let mut out = tokio::fs::File::create(&tmp_path)
                    .await
                    .map_err(io_internal)?;
                loop {
                    let Some(item) = field.next().await else {
                        break;
                    };
                    let chunk = item.map_err(|e| {
                        ApiError::bad_request(format!("invalid multipart form: {e}"))
                    })?;
                    total += chunk.len() as u64;
                    if exceeds_cap(total, max_upload_mb) {
                        // Cap crossed mid-stream: reject NOW and drop the
                        // temp file — the client gets 413 before the body
                        // can complete, at most one cap of I/O was spent.
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        return Err(ApiError(
                            StatusCode::PAYLOAD_TOO_LARGE,
                            format!("upload exceeds limit of {max_upload_mb} MiB"),
                        ));
                    }
                    Update::update(&mut hasher, chunk.as_ref());
                    out.write_all(chunk.as_ref()).await.map_err(io_internal)?;
                }
                out.flush().await.map_err(io_internal)?;
                file_stored = true;
            }
            Some("name") => {
                name = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("invalid multipart form: {e}")))?
            }
            Some("content_type") => {
                content_type = field
                    .text()
                    .await
                    .map_err(|e| ApiError::bad_request(format!("invalid multipart form: {e}")))?
            }
            _ => {
                // Unknown parts: drain (bounded: they are form fields, not
                // the file) and ignore.
                let _ = field.bytes().await;
            }
        }
    }

    if !file_stored {
        return Err(ApiError::bad_request(
            "multipart form must contain a 'file' part",
        ));
    }

    let digest = hasher.finalize();
    let sha = sha256_hex(digest);
    let display_name = sanitize_filename(&name);
    let content_type = normalize_content_type(Some(&content_type));

    // INSERT ... ON CONFLICT (sha256) DO NOTHING: UNIQUE is the dedup
    // mechanism. Returning a row = we own the new content; None = someone
    // else stored these bytes first (same request or a concurrent upload).
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO files (sha256, size, content_type, name, uploaded_by)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (sha256) DO NOTHING
         RETURNING id",
    )
    .bind(&sha)
    .bind(total as i64)
    .bind(&content_type)
    .bind(&display_name)
    .bind(user_id)
    .fetch_optional(&state.pool)
    .await?;

    let (status, file) = match inserted {
        Some(id) => {
            // New content: move temp into the content-addressed location.
            // Path safety: the destination is derived ONLY from the sha256
            // (server-generated hex) — the display name is metadata and
            // never touches the path.
            let dest_dir = state.files_dir.join(&sha[0..2]);
            tokio::fs::create_dir_all(&dest_dir)
                .await
                .map_err(io_internal)?;
            let dest = dest_dir.join(&sha);
            tokio::fs::rename(&tmp_path, &dest)
                .await
                .map_err(io_internal)?;
            let row = file_row_by_id(&state.pool, id).await?;
            (StatusCode::CREATED, row)
        }
        None => {
            // Dedup hit: the bytes are (or are being) stored under this
            // hash. Delete our temp file and return the existing row.
            let _ = tokio::fs::remove_file(&tmp_path).await;
            let row: (Uuid, String, i64, String) =
                sqlx::query_as("SELECT id, name, size, content_type FROM files WHERE sha256 = $1")
                    .bind(&sha)
                    .fetch_optional(&state.pool)
                    .await?
                    .ok_or_else(|| ApiError::internal("dedup row vanished"))?;
            (StatusCode::OK, file_json(row.0, &row.1, row.2, &row.3))
        }
    };
    Ok((status, Json(serde_json::json!({ "file": file }))))
}

async fn file_row_by_id(pool: &PgPool, id: Uuid) -> Result<FileJson, ApiError> {
    let (id, name, size, content_type): (Uuid, String, i64, String) =
        sqlx::query_as("SELECT id, name, size, content_type FROM files WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| ApiError::internal("file row vanished after insert"))?;
    Ok(file_json(id, &name, size, &content_type))
}

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    /// Session credential in URL form (see module docs): the `<img>` case.
    #[serde(default)]
    access_token: Option<String>,
}

/// GET /files/{id} — stream the stored file to the client.
///
/// Auth: `Authorization: Bearer <token>` OR `?access_token=<token>` (the
/// documented media case — see module docs). 404 when the row is missing
/// or the on-disk file has vanished. Response streams from disk (never
/// buffered in RAM) with `Cache-Control: private, max-age=3600`.
pub async fn get_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(bearer::parse_bearer)
        .or_else(|| query.access_token.clone());
    let Some(token) = token else {
        return Err(ApiError::unauthorized(
            "missing credentials (expected 'Authorization: Bearer <token>' or ?access_token=<token>"
        ));
    };
    if user_from_token(&state, &token).is_err() {
        return Err(ApiError::unauthorized("access token is invalid or expired"));
    }

    let (sha, size, content_type): (String, i64, String) =
        sqlx::query_as("SELECT sha256, size, content_type FROM files WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or_else(|| ApiError::not_found("file not found"))?;

    // Path derived ONLY from the sha256 (see module docs).
    let path = state.files_dir.join(&sha[0..2]).join(&sha);
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        // Row without bytes (a dedup race still settling, or manual
        // deletion) is a missing file, not a server bug.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("file not found"));
        }
        Err(e) => return Err(io_internal(e)),
    };

    let body = Body::from_stream(FileChunkStream {
        file: Some(file),
        pending: BytesMut::with_capacity(FILE_CHUNK_SIZE),
        eof: false,
    });
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::CACHE_CONTROL, "private, max-age=3600".to_string()),
        ],
        body,
    )
        .into_response())
}

/// Stream a tokio File to the client in 128KiB chunks (the bytes stay on
/// disk, never buffered whole in RAM). Re-entrancy-safe: a single
/// `poll_read` is in flight at a time, with any surplus bytes served from
/// `pending` on the next poll.
struct FileChunkStream {
    file: Option<tokio::fs::File>,
    /// Bytes read but not yet handed to the body.
    pending: BytesMut,
    /// Set once a read returned fewer bytes than requested (EOF reached).
    eof: bool,
}

const FILE_CHUNK_SIZE: usize = 128 * 1024;

/// Stream an in-memory byte buffer to the client in 128 KiB chunks (the
/// C8b export body). The buffer is already in RAM by design — this is a
/// split, not a read — so the client receives the body in bounded frames
/// exactly like a file download.
pub struct BytesChunkStream {
    bytes: bytes::Bytes,
}

impl BytesChunkStream {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            bytes: bytes::Bytes::from(data),
        }
    }
}

impl Stream for BytesChunkStream {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.bytes.is_empty() {
            return Poll::Ready(None);
        }
        let n = FILE_CHUNK_SIZE.min(self.bytes.len());
        let chunk = self.bytes.split_to(n);
        Poll::Ready(Some(Ok(chunk)))
    }
}

impl Stream for FileChunkStream {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if !self.pending.is_empty() {
            return Poll::Ready(Some(Ok(self.pending.split().freeze())));
        }
        if self.eof {
            return Poll::Ready(None);
        }
        let Some(file) = self.file.as_mut() else {
            return Poll::Ready(None);
        };
        let mut buf = vec![0u8; FILE_CHUNK_SIZE].into_boxed_slice();
        let mut read_buf = tokio::io::ReadBuf::new(&mut buf);
        let n = match Pin::new(file).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => read_buf.filled().len(),
            Poll::Ready(Err(e)) => return Poll::Ready(Some(Err(e))),
            Poll::Pending => return Poll::Pending,
        };
        if n == 0 {
            self.eof = true;
            return Poll::Ready(None);
        }
        // A short read means the next one would return 0: EOF is known now.
        if n < buf.len() {
            self.eof = true;
        }
        self.pending.extend_from_slice(&buf[..n]);
        Poll::Ready(Some(Ok(self.pending.split().freeze())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_table() {
        // Windows backslash paths collapse to the final component.
        assert_eq!(
            sanitize_filename(r"C:\Users\someone\photos\babe.png"),
            "babe.png"
        );
        // Posix paths.
        assert_eq!(
            sanitize_filename("/home/user/downloads/report.pdf"),
            "report.pdf"
        );
        // Mixed separators: rightmost wins, loop to the last component.
        assert_eq!(sanitize_filename("a/b\\c\\d.txt"), "d.txt");
        // Traversal attempts lose their directory parts.
        assert_eq!(sanitize_filename("../evil.png"), "evil.png");
        assert_eq!(
            sanitize_filename("..\\..\\windows\\system32\\evil.dll"),
            "evil.dll"
        );
        // Control chars (NUL, BEL, ESC, DEL) are dropped.
        assert_eq!(sanitize_filename("a\x00b\x07c\x1bd.png"), "abcd.png");
        assert_eq!(sanitize_filename("de\x7fhere.txt"), "dehere.txt");
        // Overlong names truncate to 255 chars.
        let long = format!("{}.png", "x".repeat(300));
        assert_eq!(sanitize_filename(&long).chars().count(), 255);
        // Empty / whitespace / control-only fall back to "file".
        assert_eq!(sanitize_filename(""), "file");
        assert_eq!(sanitize_filename("   "), "file");
        assert_eq!(sanitize_filename("\x00\x00"), "file");
        // Plain names pass through (outer whitespace trimmed).
        assert_eq!(sanitize_filename("photo.png"), "photo.png");
        assert_eq!(sanitize_filename("  spaced name.txt  "), "spaced name.txt");
        // Unicode survives (char-safe truncation never splits UTF-8).
        assert_eq!(sanitize_filename("café ☕.png"), "café ☕.png");
    }

    #[test]
    fn size_cap_boundary() {
        assert_eq!(max_upload_bytes(1), 1024 * 1024);
        assert_eq!(max_upload_bytes(50), 50 * 1024 * 1024);
        // Exactly the cap is allowed; one byte over is rejected.
        assert!(!exceeds_cap(max_upload_bytes(1), 1));
        assert!(exceeds_cap(max_upload_bytes(1) + 1, 1));
        assert!(!exceeds_cap(0, 1));
    }

    #[test]
    fn content_type_normalization() {
        assert_eq!(normalize_content_type(None), "application/octet-stream");
        assert_eq!(normalize_content_type(Some("")), "application/octet-stream");
        assert_eq!(
            normalize_content_type(Some("   ")),
            "application/octet-stream"
        );
        assert_eq!(normalize_content_type(Some("IMAGE/PNG")), "image/png");
        assert_eq!(
            normalize_content_type(Some(" text/plain; charset=UTF-8 ")),
            "text/plain; charset=utf-8"
        );
    }

    #[test]
    fn file_json_shape_is_stable() {
        let id = Uuid::new_v4();
        let f = file_json(id, "a.png", 12, "image/png");
        let v = serde_json::to_value(&f).expect("serialize");
        assert_eq!(v["id"], serde_json::json!(id));
        assert_eq!(v["name"], "a.png");
        assert_eq!(v["size"], 12);
        assert_eq!(v["content_type"], "image/png");
        assert_eq!(v["url"], format!("/files/{id}"));
    }
}
