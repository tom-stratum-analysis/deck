//! C8b: channel export — the full message history of a channel as JSON or
//! Markdown.
//!
//! ACCESS: any MEMBER of the channel (the same `ensure_member` convention
//! as the message endpoints — 404 for an unknown channel, 403 for a
//! non-member). This is a member feature, not an admin one: members export
//! their own channel's history.
//!
//! CAP (deliberate): 50 000 messages. Larger exports would need pagination
//! and a resume story; until then a channel that grew past the cap gets a
//! plain 413 with a clear body instead of an arbitrarily cut file. The cap
//! also bounds the in-memory build: 50k messages of body + attachments is
//! well under 100 MiB, so the whole document is assembled in RAM and then
//! streamed to the client in 128 KiB chunks (never held as one giant
//! allocation on the wire — see `BytesChunkStream`).
//!
//! AUDIT: every successful export appends `channel.exported` (actor = the
//! exporter). Exporting is a read, but a full-history download is the kind
//! of bulk data movement a compliance trail should see.

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::app::{ApiError, AppState};
use crate::audit::{self, ActorSource, AuditAction, AuditEvent};
use crate::bearer::Bearer;
use crate::files_api::BytesChunkStream;
use crate::messages::{
    ensure_member, reactions_for, reply_counts_for, row_to_json, user_from_token, MessageJson,
    MessageRow,
};

/// Hard cap on messages in one export (see module docs for the rationale).
const MAX_EXPORT_MESSAGES: i64 = 50_000;

#[derive(Deserialize)]
pub struct ExportQuery {
    /// 'json' (default) or 'markdown'. Anything else is a 400.
    #[serde(default)]
    format: Option<String>,
}

/// The `channel` block of the JSON envelope. `team_name` is null for
/// company-wide channels (team_id NULL).
#[derive(serde::Serialize)]
pub struct ChannelInfo {
    id: Uuid,
    name: String,
    team_name: Option<String>,
}

/// Pure JSON envelope builder (unit-tested): the export document is the
/// channel header + the full message list, nothing else.
pub fn build_json_envelope(
    channel: ChannelInfo,
    exported_at: DateTime<Utc>,
    messages: &[MessageJson],
) -> serde_json::Value {
    serde_json::json!({
        "channel": channel,
        "exported_at": exported_at,
        "message_count": messages.len(),
        "messages": messages,
    })
}

/// One message as rendered into the Markdown export. Decoupled from
/// `MessageJson` so the pure builder takes exactly what it renders (and
/// unit tests need no DB-shaped rows).
pub struct ExportRow {
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    /// Attachment display names, in message order.
    pub attachments: Vec<String>,
    /// (emoji, count) pairs, in the message's reaction order.
    pub reactions: Vec<(String, i64)>,
    pub thread_replies: i64,
}

/// Escape the markdown special characters that a user-controlled string
/// must not carry (`display_name` is free text entered at registration —
/// a name of `**admin**` or `#spoof` would otherwise reformat the export).
/// Message BODIES are intentionally NOT escaped: they are the export's
/// content, not its structure, and escaping 50k bodies would corrupt the
/// transcript.
pub fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '#' | '>' => {
                out.push('\\');
                out.push(c);
            }
            other => out.push(other),
        }
    }
    out
}

/// Slug for the Content-Disposition filename: lowercase, runs of anything
/// not [a-z0-9] collapsed to '-', leading/trailing '-' trimmed, capped at
/// 80 chars, 'channel' when nothing usable remains (the header value must
/// stay a safe token).
pub fn channel_slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            dash = false;
        } else if !dash {
            slug.push('-');
            dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let mut out: String = slug.chars().take(80).collect();
    out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "channel".to_string()
    } else {
        out
    }
}

/// Pure Markdown builder (unit-tested). Layout, per message:
///
/// ```text
/// > **{display_name}** — {YYYY-MM-DD HH:MM UTC}
/// > {body, each line prefixed '> '}
/// > attachments: {name1}, {name2}
/// > reactions: {emoji xN}
/// > thread: {N} replies
/// ```
///
/// Blank sub-lines are omitted: no attachments → no attachments line, no
/// reactions → no reactions line, zero replies → no thread line, empty
/// body → `_no text_` (a file-only message still renders).
pub fn build_markdown(
    channel_name: &str,
    team_name: Option<&str>,
    exported_at: DateTime<Utc>,
    rows: &[ExportRow],
) -> String {
    // Company-wide channels have no team: the header drops the prefix
    // rather than inventing a name (the JSON envelope says team_name: null).
    let header = match team_name {
        Some(team) => format!(
            "# {team}: #{channel_name} — exported {}",
            exported_at.format("%Y-%m-%d")
        ),
        None => format!(
            "# #{channel_name} — exported {}",
            exported_at.format("%Y-%m-%d")
        ),
    };
    let mut out = String::with_capacity(header.len() + rows.len() * 128);
    out.push_str(&header);
    out.push_str("\n\n");
    for row in rows {
        out.push_str(&format!(
            "> **{}** — {} UTC\n",
            escape_md(&row.author),
            row.created_at.format("%Y-%m-%d %H:%M")
        ));
        if row.body.trim().is_empty() {
            out.push_str("> _no text_\n");
        } else {
            // Keep the body's own newlines; prefix every line.
            for line in row.body.split('\n') {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        }
        if !row.attachments.is_empty() {
            out.push_str(&format!("> attachments: {}\n", row.attachments.join(", ")));
        }
        if !row.reactions.is_empty() {
            let parts: Vec<String> = row
                .reactions
                .iter()
                .map(|(e, n)| format!("{e} x{n}"))
                .collect();
            out.push_str(&format!("> reactions: {}\n", parts.join(", ")));
        }
        if row.thread_replies > 0 {
            out.push_str(&format!("> thread: {} replies\n", row.thread_replies));
        }
    }
    out
}

/// Fetch the channel's FULL history (roots and replies, seq ascending) with
/// reactions, reply counts and attachments attached — the same batched
/// loader pattern as the paged list, just uncapped (the count is pre-checked
/// against MAX_EXPORT_MESSAGES by the caller).
async fn fetch_full_history(
    pool: &sqlx::PgPool,
    channel_id: Uuid,
) -> Result<Vec<MessageJson>, ApiError> {
    let rows: Vec<MessageRow> = sqlx::query_as(
        "SELECT id, channel_id, seq, thread_root_id, user_id, body, created_at
         FROM messages
         WHERE channel_id = $1
         ORDER BY seq ASC",
    )
    .bind(channel_id)
    .fetch_all(pool)
    .await?;
    let mut messages: Vec<MessageJson> = rows.into_iter().map(row_to_json).collect();
    let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
    let mut reactions = reactions_for(pool, &ids).await?;
    let root_ids: Vec<String> = messages
        .iter()
        .filter(|m| m.thread_root_id.is_none())
        .map(|m| m.id.clone())
        .collect();
    let reply_counts = reply_counts_for(pool, channel_id, &root_ids).await?;
    let mut files = crate::files_api::files_for(pool, &ids).await?;
    for m in &mut messages {
        m.reactions = reactions.remove(&m.id).unwrap_or_default();
        m.thread_reply_count = reply_counts.get(&m.id).copied().unwrap_or(0);
        m.files = files.remove(&m.id).unwrap_or_default();
    }
    Ok(messages)
}

/// GET /channels/{id}/export?format=json|markdown — the channel's full
/// history as a downloadable file (see module docs for cap/audit/headers).
pub async fn export_channel(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Path(channel_id): Path<Uuid>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let user_id = user_from_token(&state, &token)?;
    ensure_member(&state.pool, channel_id, user_id).await?;

    let format = match q.format.as_deref().unwrap_or("json") {
        "json" => "json",
        "markdown" => "markdown",
        other => {
            return Err(ApiError::bad_request(format!(
                "format must be 'json' or 'markdown' (got '{other}')"
            )))
        }
    };

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE channel_id = $1")
        .bind(channel_id)
        .fetch_one(&state.pool)
        .await?;
    if count > MAX_EXPORT_MESSAGES {
        // Deliberate plain 413 (comment at MAX_EXPORT_MESSAGES): no silent
        // truncation, no pagination in v1.
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "channel has {count} messages; the export cap is {MAX_EXPORT_MESSAGES} (larger exports need pagination)"
            ),
        ));
    }

    let (name, team_name): (String, Option<String>) = sqlx::query_as(
        "SELECT c.name, t.name
             FROM channels c
             LEFT JOIN teams t ON t.id = c.team_id
             WHERE c.id = $1",
    )
    .bind(channel_id)
    .fetch_one(&state.pool)
    .await?;

    let messages = fetch_full_history(&state.pool, channel_id).await?;
    let exported_at = Utc::now();

    // Author display names for the Markdown rows (one query per page, not
    // per row — batched over the distinct senders).
    let messages_for_rows: Vec<ExportRow> = if format == "markdown" {
        let distinct: Vec<Uuid> = {
            let mut v: Vec<Uuid> = messages.iter().map(|m| m.user_id).collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let names: Vec<(Uuid, String)> = if distinct.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as("SELECT id, display_name FROM users WHERE id = ANY($1)")
                .bind(&distinct)
                .fetch_all(&state.pool)
                .await?
        };
        let name_by_id: std::collections::HashMap<Uuid, String> = names.into_iter().collect();
        messages
            .iter()
            .map(|m| ExportRow {
                author: name_by_id
                    .get(&m.user_id)
                    .cloned()
                    .unwrap_or_else(|| "Unknown".into()),
                body: m.body.clone(),
                created_at: m.created_at,
                attachments: m.files.iter().map(|f| f.name.clone()).collect(),
                reactions: m
                    .reactions
                    .iter()
                    .map(|r| (r.emoji.clone(), r.count))
                    .collect(),
                thread_replies: m.thread_reply_count,
            })
            .collect()
    } else {
        Vec::new()
    };

    let (body, content_type) = match format {
        "json" => {
            let envelope = build_json_envelope(
                ChannelInfo {
                    id: channel_id,
                    name: name.clone(),
                    team_name: team_name.clone(),
                },
                exported_at,
                &messages,
            );
            (
                serde_json::to_string(&envelope)
                    .map_err(|_| ApiError::internal("cannot serialize export"))?,
                "application/json; charset=utf-8",
            )
        }
        _ => (
            build_markdown(&name, team_name.as_deref(), exported_at, &messages_for_rows),
            "text/markdown; charset=utf-8",
        ),
    };

    // Audit AFTER the body built (a failed build = no export happened).
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await?;
    audit::record_best_effort(
        &state.pool,
        &AuditEvent {
            actor_id: Some(user_id),
            source: ActorSource::User,
            actor_email: Some(email),
            action: AuditAction::CHANNEL_EXPORTED,
            target_type: Some("channel"),
            target_id: Some(channel_id.to_string()),
            meta: serde_json::json!({ "channel_id": channel_id, "format": format, "count": count }),
        },
    )
    .await;

    // Content-Disposition is a download: the browser saves the file instead
    // of rendering it (a .md rendered inline would lose its filename).
    let filename = format!("{}.{}", channel_slug(&name), format);
    // Tuple response (headers, streaming body) — the same shape as the file
    // download; the body is the fully-built document split into 128 KiB
    // frames on the wire (see module docs for the in-RAM bound).
    let bytes = body.into_bytes();
    let content_length = bytes.len();
    let body = axum::body::Body::from_stream(BytesChunkStream::new(bytes));
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
            (header::CONTENT_LENGTH, content_length.to_string()),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        // NaiveDateTime::parse_from_str + and_utc(): the stable parse path
        // in this chrono version (DateTime::parse_from_str mis-parses).
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
            .expect("valid ts")
            .and_utc()
    }

    fn row(author: &str, body: &str, ts: &str) -> ExportRow {
        ExportRow {
            author: author.into(),
            body: body.into(),
            created_at: at(ts),
            attachments: Vec::new(),
            reactions: Vec::new(),
            thread_replies: 0,
        }
    }

    #[test]
    fn markdown_header_only_for_empty_channel() {
        let md = build_markdown("general", Some("Acme"), at("2026-12-08 12:00:00"), &[]);
        assert_eq!(md, "# Acme: #general — exported 2026-12-08\n\n");
    }

    #[test]
    fn markdown_header_omits_team_for_company_channel() {
        let md = build_markdown("general", None, at("2026-12-08 12:00:00"), &[]);
        assert_eq!(md, "# #general — exported 2026-12-08\n\n");
    }

    #[test]
    fn markdown_plain_body() {
        let md = build_markdown(
            "eng",
            Some("Core"),
            at("2026-12-08 12:00:00"),
            &[row("Ada", "ship it", "2026-12-08 09:15:00")],
        );
        let expected = "\
# Core: #eng — exported 2026-12-08

> **Ada** — 2026-12-08 09:15 UTC
> ship it
";
        assert_eq!(md, expected);
    }

    #[test]
    fn markdown_multiline_body_keeps_lines() {
        let md = build_markdown(
            "eng",
            None,
            at("2026-12-08 12:00:00"),
            &[row("Ada", "line one\nline two", "2026-12-08 09:15:00")],
        );
        assert!(md.contains("> line one\n> line two\n"));
    }

    #[test]
    fn markdown_empty_body_is_italic_placeholder() {
        // A file-only message: no body text, attachments still listed.
        let mut r = row("Ada", "", "2026-12-08 09:15:00");
        r.attachments = vec!["photo.png".into()];
        let md = build_markdown("eng", None, at("2026-12-08 12:00:00"), &[r]);
        assert!(md.contains("> _no text_\n> attachments: photo.png\n"));
    }

    #[test]
    fn markdown_escapes_specials_in_display_name() {
        let md = build_markdown(
            "eng",
            None,
            at("2026-12-08 12:00:00"),
            &[row("**Admin** #fake > note", "hi", "2026-12-08 09:15:00")],
        );
        // Every special char is backslash-escaped so the name cannot
        // reformat the bold/heading/quote structure of the export:
        // **Admin** #fake > note -> \*\*Admin\*\* \#fake \> note
        assert!(md.contains("\\*\\*Admin\\*\\* \\#fake \\> note"));
    }

    #[test]
    fn markdown_omits_blank_sub_lines() {
        let md = build_markdown(
            "eng",
            None,
            at("2026-12-08 12:00:00"),
            &[row("Ada", "hi", "2026-12-08 09:15:00")],
        );
        assert!(!md.contains("> attachments:"));
        assert!(!md.contains("> reactions:"));
        assert!(!md.contains("> thread:"));
    }

    #[test]
    fn markdown_attachments_reactions_thread_lines() {
        let mut r = row("Ada", "hi", "2026-12-08 09:15:00");
        r.attachments = vec!["a.txt".into(), "b.png".into()];
        r.reactions = vec![("👍".into(), 2), ("👀".into(), 1)];
        r.thread_replies = 3;
        let md = build_markdown("eng", Some("Core"), at("2026-12-08 12:00:00"), &[r]);
        assert!(md.contains("> attachments: a.txt, b.png\n"));
        assert!(md.contains("> reactions: 👍 x2, 👀 x1\n"));
        assert!(md.contains("> thread: 3 replies\n"));
    }

    #[test]
    fn slug_collapses_and_trims() {
        assert_eq!(channel_slug("general"), "general");
        assert_eq!(channel_slug("My Channel!! (2)"), "my-channel-2");
        assert_eq!(channel_slug("  --odd--  "), "odd");
        assert_eq!(channel_slug("///"), "channel");
        // Capped at 80 chars, re-trimmed after the cap.
        let long = "a".repeat(90);
        assert_eq!(channel_slug(&long), "a".repeat(80));
    }

    #[test]
    fn json_envelope_shape() {
        let m = MessageJson {
            id: "01DECKTESTMSG0000000000".into(),
            channel_id: Uuid::new_v4(),
            seq: 1,
            thread_root_id: None,
            thread_reply_count: 0,
            user_id: Uuid::new_v4(),
            body: "hi".into(),
            files: Vec::new(),
            reactions: Vec::new(),
            created_at: Utc::now(),
        };
        let v = build_json_envelope(
            ChannelInfo {
                id: m.channel_id,
                name: "general".into(),
                team_name: None,
            },
            at("2026-12-08 12:00:00"),
            &[m],
        );
        assert_eq!(v["channel"]["name"], "general");
        assert_eq!(v["channel"]["team_name"], serde_json::Value::Null);
        assert_eq!(v["message_count"], 1);
        assert_eq!(v["messages"][0]["id"], "01DECKTESTMSG0000000000");
        assert!(v["exported_at"].is_string());
    }
}
