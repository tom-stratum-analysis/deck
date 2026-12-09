//! C7b: admin audit-log viewer + CSV export.
//!
//! Both routes are admin-gated (the same `admin_user` gate as the rest of
//! the admin console). The list endpoint is keyset-paged over `id DESC`;
//! the export streams RFC 4180 CSV in 128 KiB chunks (the FileChunkStream
//! pattern in files_api.rs) and stops after [`EXPORT_CAP`] rows — an export
//! is a snapshot tool, not a backup (full history is a pg_dump, not a CSV).

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::BytesMut;
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::admin::admin_user;
use crate::app::{ApiError, AppState};
use crate::audit::csv_field;
use crate::bearer::Bearer;

/// Hard cap on exported rows (see module docs).
const EXPORT_CAP: i64 = 50_000;
/// CSV is emitted in 128 KiB chunks (same size as file downloads).
const CHUNK_SIZE: usize = 128 * 1024;
/// Rows fetched per batch by the export stream (keeps each database round
/// trip small; the stream owns the pool and borrows a connection only for
/// the duration of each batch query, so the response body can be 'static
/// while the handler has already returned).
const EXPORT_BATCH: i64 = 1_000;

/// Query parameters for the list + export endpoints.
#[derive(Debug, Deserialize)]
pub struct AuditQuery {
    /// Filter by exact action string (e.g. `auth.login`).
    pub action: Option<String>,
    /// Filter by the acting account.
    pub actor_id: Option<Uuid>,
    /// Page size for the list endpoint (clamped to 1..=200, default 50).
    /// Ignored by the export (it always uses the export cap).
    #[serde(default)]
    pub limit: Option<u64>,
    /// Keyset cursor: return rows with id < before_id.
    pub before_id: Option<i64>,
}

/// One audit row as read from Postgres.
#[derive(Debug, sqlx::FromRow)]
struct AuditRow {
    id: i64,
    actor_id: Option<Uuid>,
    actor_source: String,
    actor_email: Option<String>,
    action: String,
    target_type: Option<String>,
    target_id: Option<String>,
    meta: serde_json::Value,
    created_at: DateTime<Utc>,
}

/// One audit row as sent to the client.
#[derive(Debug, Clone, Serialize)]
pub struct AuditJson {
    pub id: i64,
    pub created_at: DateTime<Utc>,
    pub actor_id: Option<Uuid>,
    pub actor_source: String,
    pub actor_email: Option<String>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub meta: serde_json::Value,
}

impl From<AuditRow> for AuditJson {
    fn from(r: AuditRow) -> Self {
        Self {
            id: r.id,
            created_at: r.created_at,
            actor_id: r.actor_id,
            actor_source: r.actor_source,
            actor_email: r.actor_email,
            action: r.action,
            target_type: r.target_type,
            target_id: r.target_id,
            meta: r.meta,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AuditListResponse {
    pub items: Vec<AuditJson>,
    /// Keyset cursor for the next (older) page: the last item's id when an
    /// older page EXISTS (the fetch is limit+1, so this is exact — the
    /// final page, even when full, carries no cursor); None otherwise.
    pub next_before_id: Option<i64>,
}

/// Build the keyset page response (pure — unit-tested).
///
/// `items` is the raw `limit + 1` fetch (newest first); `has_more` says
/// whether that fetch overflowed `limit`. The response truncates to
/// `limit` items and carries a cursor exactly when an older page exists —
/// the old heuristic (full page => cursor) emitted a cursor on the final
/// page whenever it happened to be full, forcing a useless empty request.
pub fn build_keyset_response(
    mut items: Vec<AuditJson>,
    page_limit: i64,
    has_more: bool,
) -> AuditListResponse {
    let next_before_id = if has_more {
        items.truncate(page_limit as usize);
        items.last().map(|m| m.id)
    } else {
        None
    };
    AuditListResponse {
        items,
        next_before_id,
    }
}

/// The fixed SELECT prefix shared by the list query and the export
/// stream's batch queries.
const AUDIT_SELECT: &str = "SELECT id, actor_id, actor_source, actor_email, action,\
         target_type, target_id, meta, created_at FROM audit_events WHERE 1 = 1";

/// Apply the optional action / actor filters to a query builder (shared by
/// the list handler and the export stream's batches).
fn with_filters(qb: &mut QueryBuilder<Postgres>, q: &AuditQuery) {
    if let Some(action) = &q.action {
        qb.push(" AND action = ");
        qb.push_bind(action.clone());
    }
    if let Some(actor_id) = q.actor_id {
        qb.push(" AND actor_id = ");
        qb.push_bind(actor_id);
    }
}

/// GET /admin/audit — paged audit list (newest first).
pub async fn list_audit(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(q): Query<AuditQuery>,
) -> Result<Json<AuditListResponse>, ApiError> {
    let _admin = admin_user(&state, &token).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200) as i64;
    let mut qb = QueryBuilder::<Postgres>::new(AUDIT_SELECT);
    with_filters(&mut qb, &q);
    if let Some(before_id) = q.before_id {
        qb.push(" AND id < ");
        qb.push_bind(before_id);
    }
    // Fetch limit+1 so the response knows EXACTLY whether an older page
    // exists (a full final page must not carry a cursor).
    qb.push(" ORDER BY id DESC LIMIT ");
    qb.push_bind(limit + 1);
    let rows: Vec<AuditRow> = qb.build_query_as().fetch_all(&state.pool).await?;
    let items: Vec<AuditJson> = rows.into_iter().map(Into::into).collect();
    let has_more = items.len() as i64 > limit;
    Ok(Json(build_keyset_response(items, limit, has_more)))
}

const CSV_HEADER: &str =
    "id,created_at,actor_source,actor_email,action,target_type,target_id,meta\n";

/// One CSV data row: RFC 4180 via `csv_field`, `created_at` RFC 3339,
/// `meta` compact JSON.
fn csv_row(row: &AuditRow) -> String {
    let mut s = String::with_capacity(256);
    s.push_str(&row.id.to_string());
    s.push(',');
    s.push_str(&csv_field(
        &row.created_at
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    ));
    s.push(',');
    s.push_str(&csv_field(&row.actor_source));
    s.push(',');
    s.push_str(&csv_field(row.actor_email.as_deref().unwrap_or("")));
    s.push(',');
    s.push_str(&csv_field(&row.action));
    s.push(',');
    s.push_str(&csv_field(row.target_type.as_deref().unwrap_or("")));
    s.push(',');
    s.push_str(&csv_field(row.target_id.as_deref().unwrap_or("")));
    s.push(',');
    s.push_str(&csv_field(&row.meta.to_string()));
    s.push('\n');
    s
}

/// CSV body: header row, then one row per audit event, emitted in
/// 128 KiB chunks and stopping after [`EXPORT_CAP`] rows.
///
/// The stream OWNS its pool clone and pulls the data in keyset batches:
/// sqlx 0.9 has no `'static` executor for a pool borrow, so a
/// `fetch()`-backed stream cannot outlive its handler. Each batch borrows
/// a connection only for the duration of its query.
struct AuditCsvStream {
    pool: sqlx::PgPool,
    /// The action / actor filters for the batch queries (owned clones —
    /// the stream outlives the handler).
    action: Option<String>,
    actor_id: Option<Uuid>,
    /// Keyset cursor: rows with id < this value; None until the first
    /// batch has been fetched.
    next_before: Option<i64>,
    /// Rows of the current batch, drained before the next fetch.
    batch: std::vec::IntoIter<AuditRow>,
    /// In-flight batch fetch (at most one at a time).
    pending: Option<BoxFuture<'static, Result<Vec<AuditRow>, sqlx::Error>>>,
    /// True once a batch came back empty (no older rows).
    exhausted: bool,
    /// True until the header row has been emitted.
    header: bool,
    buf: BytesMut,
    /// Rows emitted so far (the export cap).
    written: u64,
    cap: u64,
}

impl Stream for AuditCsvStream {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let me = &mut *self;
        if me.header {
            me.header = false;
            me.buf.extend_from_slice(CSV_HEADER.as_bytes());
        }
        loop {
            if me.buf.len() >= CHUNK_SIZE {
                return Poll::Ready(Some(Ok(me.buf.split().freeze())));
            }
            if me.written >= me.cap || me.exhausted {
                // Cap reached or no more rows: flush the tail, then end.
                if me.buf.is_empty() {
                    return Poll::Ready(None);
                }
                return Poll::Ready(Some(Ok(me.buf.split().freeze())));
            }
            match me.batch.next() {
                Some(row) => {
                    me.written += 1;
                    let line = csv_row(&row);
                    me.buf.extend_from_slice(line.as_bytes());
                }
                None => {
                    // Batch drained: pull the next one (or mark exhausted).
                    if me.pending.is_none() {
                        let pool = me.pool.clone();
                        let action = me.action.clone();
                        let actor_id = me.actor_id;
                        let before = me.next_before;
                        me.pending = Some(Box::pin(async move {
                            let mut qb = QueryBuilder::<Postgres>::new(AUDIT_SELECT);
                            if let Some(action) = action {
                                qb.push(" AND action = ");
                                qb.push_bind(action);
                            }
                            if let Some(actor_id) = actor_id {
                                qb.push(" AND actor_id = ");
                                qb.push_bind(actor_id);
                            }
                            if let Some(before) = before {
                                qb.push(" AND id < ");
                                qb.push_bind(before);
                            }
                            qb.push(" ORDER BY id DESC LIMIT ");
                            qb.push_bind(EXPORT_BATCH);
                            qb.build_query_as().fetch_all(&pool).await
                        }));
                    }
                    // The future was set in the branch above when it was
                    // missing; this `expect` is infallible. Pin::new is
                    // sound because Pin<Box<..>> is Unpin (Box is always
                    // Unpin), and it gives poll its `Pin<&mut _>` receiver.
                    let pending = me
                        .pending
                        .as_mut()
                        .expect("pending future set in the branch above");
                    match futures_util::ready!(std::pin::Pin::new(pending).poll(cx)) {
                        Ok(rows) if rows.is_empty() => me.exhausted = true,
                        Ok(rows) => {
                            // id is the identity PK (strictly increasing):
                            // the batch's last row is the next keyset bound.
                            if let Some(last) = rows.last() {
                                me.next_before = Some(last.id);
                            }
                            me.batch = rows.into_iter();
                            me.pending = None;
                        }
                        Err(e) => {
                            return Poll::Ready(Some(Err(std::io::Error::other(e.to_string()))))
                        }
                    }
                }
            }
        }
    }
}

/// GET /admin/audit/export — streamed CSV (text/csv, attachment download).
pub async fn export_audit(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(q): Query<AuditQuery>,
) -> Response {
    if admin_user(&state, &token).await.is_err() {
        return ApiError::forbidden("admin role required").into_response();
    }
    let body = Body::from_stream(AuditCsvStream {
        pool: state.pool.clone(),
        action: q.action.clone(),
        actor_id: q.actor_id,
        next_before: q.before_id,
        batch: Vec::new().into_iter(),
        pending: None,
        exhausted: false,
        header: true,
        buf: BytesMut::with_capacity(CHUNK_SIZE),
        written: 0,
        cap: EXPORT_CAP as u64,
    });
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"deck-audit.csv\"",
            ),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn item(id: i64) -> AuditJson {
        AuditJson {
            id,
            created_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap(),
            actor_id: None,
            actor_source: "user".to_string(),
            actor_email: None,
            action: "auth.login".to_string(),
            target_type: None,
            target_id: None,
            meta: serde_json::json!({}),
        }
    }

    #[test]
    fn keyset_more_rows_has_cursor() {
        // The fetch overflowed the limit: truncate to it, cursor = last id.
        let r = build_keyset_response(vec![item(5), item(4), item(3), item(2)], 3, true);
        assert_eq!(r.next_before_id, Some(3));
        assert_eq!(r.items.len(), 3);
    }

    #[test]
    fn keyset_short_page_has_no_cursor() {
        let r = build_keyset_response(vec![item(2), item(1)], 3, false);
        assert_eq!(r.next_before_id, None);
    }

    #[test]
    fn keyset_full_final_page_has_no_cursor() {
        // Exactly a full page but the LAST page (no overflow row): no
        // cursor — the client must not make an empty follow-up request.
        let r = build_keyset_response(vec![item(5), item(4), item(3)], 3, false);
        assert_eq!(r.items.len(), 3);
        assert_eq!(r.next_before_id, None);
    }

    #[test]
    fn keyset_empty_page_has_no_cursor() {
        let r = build_keyset_response(Vec::new(), 3, false);
        assert!(r.items.is_empty());
        assert_eq!(r.next_before_id, None);
    }

    #[test]
    fn csv_row_quotes_meta_but_not_plain_fields() {
        let row = AuditRow {
            id: 7,
            actor_id: None,
            actor_source: "user".to_string(),
            actor_email: None,
            action: "admin.settings_changed".to_string(),
            target_type: Some("company".to_string()),
            target_id: None,
            meta: serde_json::json!({"fields": ["registration_open", "max_upload_mb"]}),
            created_at: Utc.with_ymd_and_hms(2026, 1, 1, 12, 0, 0).single().unwrap(),
        };
        let line = csv_row(&row);
        let fields: Vec<&str> = line.trim_end_matches('\n').split_terminator(',').collect();
        // The meta field contains commas + quotes: the raw split is not the
        // point here — assert the row shape and that the meta column is the
        // quoted JSON.
        assert_eq!(fields.first(), Some(&"7"));
        assert!(line
            .ends_with("\"{\"\"fields\"\":[\"\"registration_open\"\",\"\"max_upload_mb\"\"]}\"\n"));
    }
}
