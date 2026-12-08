//! Bundled email digest (C6): one plain-text mail per user per hour,
//! listing that user's unread notifications since the last digest.
//!
//! Deliberate simplifications (single node, per PLAN §6):
//! - The job is ONE tokio task with a fixed 3600 s interval, first run 60 s
//!   after boot (not aligned to the wall clock).
//! - Delivery is best effort: an SMTP failure is logged and the user's
//!   window still advances, so a stuck relay cannot re-send the same
//!   backlog forever.
//! - "Since the last digest" is tracked by `user_settings.last_digest_sent_at`
//!   (migration 0008); users with no row start at the Unix epoch.

use std::time::Duration;

use chrono::{DateTime, Utc};
use lettre::message::header::ContentType;
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::AsyncSmtpTransport;
use lettre::{Address, AsyncTransport, Tokio1Executor};
use sqlx::PgPool;

/// Build the plain-text digest. Pure and unit-tested.
///
/// `items` are `(channel_name, preview, created_at)` in send order. Returns
/// `(subject, body_text)`.
pub fn build_digest(
    display_name: &str,
    items: &[(String, String, DateTime<Utc>)],
) -> (String, String) {
    let n = items.len();
    let plural = if n == 1 { "" } else { "s" };
    let subject = format!("{n} new notification{plural} on Deck");
    let mut body = format!("Hi {display_name},\n\n");
    body.push_str(&format!(
        "You have {n} new notification{plural} since the last digest.\n\n"
    ));
    for (channel, preview, when) in items {
        body.push_str(&format!(
            "- {channel} - {preview} ({})\n",
            when.format("%Y-%m-%d %H:%M UTC")
        ));
    }
    body.push_str("\n- Deck\n");
    (subject, body)
}

/// Derive a default From address from the SMTP URL's userinfo
/// (`smtp://user:pass@host:port` -> `user@host`). Falls back to
/// `deck@localhost` when the URL has no usable user part. Pure and
/// unit-tested.
pub fn default_from(smtp_url: &str) -> String {
    let after_scheme = smtp_url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(smtp_url);
    let authority = after_scheme.split('/').next().unwrap_or("");
    if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
        // user = part before the first ':' (the password follows it);
        // host = part before the first ':' (drops the port).
        let user = userinfo.split(':').next().unwrap_or(userinfo);
        let host = hostport.split(':').next().unwrap_or(hostport);
        if !user.is_empty() && !host.is_empty() {
            return format!("{user}@{host}");
        }
    }
    "deck@localhost".to_string()
}

fn build_mail(from: &str, to: &str, subject: &str, body: &str) -> Result<Message, String> {
    let Ok(from_addr) = from.parse::<Address>() else {
        return Err(format!("invalid DECK_SMTP_FROM: {from}"));
    };
    let Ok(to_addr) = to.parse::<Address>() else {
        return Err(format!("invalid recipient address: {to}"));
    };
    Message::builder()
        .from(Mailbox::new(None, from_addr))
        .to(Mailbox::new(None, to_addr))
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body.to_string())
        .map_err(|e| e.to_string())
}

/// Spawn the hourly digest job. Called from `main` when `DECK_SMTP_URL`
/// is set; first run 60 s after boot, then every 3600 s.
pub fn spawn(pool: PgPool, smtp_url: String, smtp_from: String) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            run_digest(&pool, &smtp_url, &smtp_from).await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
}

/// One digest pass: for each digest-enabled, non-disabled user with unread
/// notifications after their `last_digest_sent_at` cursor, send ONE mail and
/// advance the cursor.
async fn run_digest(pool: &PgPool, smtp_url: &str, smtp_from: &str) {
    let recipients: Vec<(String, String, Option<DateTime<Utc>>)> = match sqlx::query_as(
        "SELECT u.email, u.display_name, s.last_digest_sent_at
         FROM users u
         LEFT JOIN user_settings s ON s.user_id = u.id
         WHERE u.disabled_at IS NULL AND COALESCE(s.email_digest, true)",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("digest: cannot list recipients: {e}");
            return;
        }
    };
    if recipients.is_empty() {
        return;
    }
    let transport = match AsyncSmtpTransport::<Tokio1Executor>::from_url(smtp_url) {
        Ok(b) => b.build::<Tokio1Executor>(),
        Err(e) => {
            eprintln!("digest: cannot build SMTP transport: {e}");
            return;
        }
    };
    for (email, display_name, last_sent) in recipients {
        let since = last_sent.unwrap_or_else(|| {
            DateTime::from_timestamp(0, 0).expect("the unix epoch is representable")
        });
        let items: Vec<(String, String, DateTime<Utc>)> = match sqlx::query_as(
            "SELECT c.name, m.body, n.created_at
             FROM notifications n
             JOIN messages m ON m.id = n.message_id
             JOIN channels c ON c.id = n.channel_id
             WHERE n.user_id = (SELECT id FROM users WHERE lower(email) = lower($1))
               AND n.read_at IS NULL
               AND n.created_at > $2
             ORDER BY n.created_at ASC, n.id ASC
             LIMIT 100",
        )
        .bind(&email)
        .bind(since)
        .fetch_all(pool)
        .await
        {
            Ok(rows) => rows,
            Err(e) => {
                eprintln!("digest: cannot read notifications for {email}: {e}");
                continue;
            }
        };
        if items.is_empty() {
            continue; // nothing to say — no empty mail, no cursor move
        }
        let (subject, body) = build_digest(&display_name, &items);
        let mail = match build_mail(smtp_from, &email, &subject, &body) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("digest: cannot build mail for {email}: {e}");
                continue;
            }
        };
        if let Err(e) = transport.send(mail).await {
            eprintln!("digest: SMTP send to {email} failed: {e}");
        }
        // Best effort: advance the window even on send failure (see module
        // docs) — the digest is a convenience, not a delivery guarantee.
        if let Err(e) = sqlx::query(
            "INSERT INTO user_settings (user_id, last_digest_sent_at, updated_at)
             VALUES ((SELECT id FROM users WHERE lower(email) = lower($1)), now(), now())
             ON CONFLICT (user_id) DO UPDATE SET last_digest_sent_at = now(), updated_at = now()",
        )
        .bind(&email)
        .execute(pool)
        .await
        {
            eprintln!("digest: cannot advance cursor for {email}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(h: u32, min: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, h, min, 0)
            .single()
            .expect("fixed instant")
    }

    #[test]
    fn digest_subject_and_body_shape() {
        let items = vec![
            ("general".to_string(), "hello team".to_string(), at(14, 0)),
            ("random".to_string(), "lunch?".to_string(), at(15, 5)),
        ];
        let (subject, body) = build_digest("Alice", &items);
        assert_eq!(subject, "2 new notifications on Deck");
        assert!(body.starts_with("Hi Alice,\n"));
        assert!(body.contains("You have 2 new notifications since the last digest."));
        assert!(
            body.contains("- general - hello team (2026-12-08 14:00 UTC)"),
            "item line format 'channel - preview (time)', got: {body}"
        );
        assert!(body.contains("- random - lunch? (2026-12-08 15:05 UTC)"));
        assert!(body.trim_end().ends_with("- Deck"));
    }

    #[test]
    fn digest_singular_subject() {
        let items = vec![("general".to_string(), "hi".to_string(), at(9, 30))];
        let (subject, _) = build_digest("Bob", &items);
        assert_eq!(subject, "1 new notification on Deck");
    }

    #[test]
    fn digest_zero_items_still_well_formed() {
        let (subject, body) = build_digest("Chen", &[]);
        assert_eq!(subject, "0 new notifications on Deck");
        assert!(body.contains("You have 0 new notifications"));
    }

    #[test]
    fn default_from_uses_url_userinfo() {
        // User part wins; the password is never leaked into the address.
        assert_eq!(
            default_from("smtp://relay:secret@127.0.0.1:1025"),
            "relay@127.0.0.1"
        );
        assert_eq!(
            default_from("smtps://mailer@smtp.example.com:465"),
            "mailer@smtp.example.com"
        );
        // No userinfo -> the local fallback.
        assert_eq!(default_from("smtp://127.0.0.1:1025"), "deck@localhost");
        // Garbage in, fallback out (never panic).
        assert_eq!(default_from(""), "deck@localhost");
        assert_eq!(default_from("smtp://@127.0.0.1"), "deck@localhost");
    }
}
