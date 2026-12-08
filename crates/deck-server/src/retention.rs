//! C7b: message retention.
//!
//! The company setting `company_settings.retention_days` controls how long
//! messages are kept. NULL (the default) = keep forever. When set to N days,
//! a daily sweep deletes messages older than N days:
//!
//! - Reactions, message_files, and notification rows CASCADE away with their
//!   messages (FKs, migrations 0004/0007/0008).
//! - FILE BLOBS ARE NOT DELETED: the `files` table is the
//!   content-addressed dedup store (a blob may back other messages, or not
//!   yet any). Blob garbage collection is out of scope for v1.
//! - Each sweep that purges anything writes an immutable `retention.purged`
//!   audit row (actor 'system') — the audit trail of the purge.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;

use crate::audit::{self, ActorSource, AuditAction, AuditEvent};

/// One delete batch keeps each transaction small: the messages table is the
/// hot path, so a sweep never holds a lock on more than one batch at a time
/// (`FOR UPDATE SKIP LOCKED`).
const BATCH_SIZE: i64 = 10_000;

/// Cutoff for a retention of `days` days (pure — unit-tested).
pub fn retention_cutoff(days: i32, now: DateTime<Utc>) -> DateTime<Utc> {
    now - TimeDelta::days(i64::from(days))
}

/// Run one retention sweep.
///
/// Returns `None` when the company keeps messages forever (retention_days is
/// NULL — the default) or the settings row cannot be read; `Some(n)` is the
/// number of messages purged (0 when the policy is set but nothing is old).
pub async fn retention_sweep(pool: &PgPool) -> Option<usize> {
    // `?` on the Option early-returns None: no settings row or NULL
    // retention_days = keep forever (the default).
    let days: i32 = sqlx::query_scalar("SELECT retention_days FROM company_settings WHERE id = 1")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()?;
    let cutoff = retention_cutoff(days, Utc::now());
    let mut total: usize = 0;
    loop {
        // The CTE locks at most one batch (SKIP LOCKED), so a sweep never
        // blocks message writes for more than a single batch delete.
        let batch: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(
            "WITH del AS (
                     SELECT id FROM messages
                     WHERE created_at < $1
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED
                 )
                 DELETE FROM messages m
                 WHERE m.id IN (SELECT id FROM del)
                 RETURNING m.id",
        )
        .bind(cutoff)
        .bind(BATCH_SIZE)
        .fetch_all(pool)
        .await;
        match batch {
            Ok(rows) if rows.is_empty() => break,
            Ok(rows) => total += rows.len(),
            Err(e) => {
                // Mid-sweep failure: keep what was purged, stop, log. The
                // next daily run resumes from where this one stopped.
                eprintln!("retention: sweep stopped early: {e}");
                break;
            }
        }
    }
    if total > 0 {
        println!("retention: purged {total} messages older than {days} days");
        // Best-effort: the purge already happened; a failed audit row here
        // must not (and cannot) un-delete the messages.
        audit::record_best_effort(
            pool,
            &AuditEvent {
                actor_id: None,
                source: ActorSource::System,
                actor_email: None,
                action: AuditAction::RETENTION_PURGED,
                target_type: None,
                target_id: None,
                meta: serde_json::json!({
                    "count": total,
                    "retention_days": days
                }),
            },
        )
        .await;
    }
    Some(total)
}

/// Spawn the daily sweep task: first run 5 min after boot, then every 24 h.
/// The task owns its own pool clone and never blocks the server.
pub fn spawn(pool: PgPool) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        loop {
            let _ = retention_sweep(&pool).await;
            tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_cutoff_arithmetic() {
        // Fixed instant (not the wall clock): the cutoff is exactly `days`
        // days earlier, UTC, regardless of local timezones.
        let now = DateTime::parse_from_rfc3339("2026-01-15T12:00:00Z")
            .expect("fixed test instant")
            .with_timezone(&Utc);
        assert_eq!(retention_cutoff(1, now), now - TimeDelta::days(1));
        assert_eq!(
            retention_cutoff(1, now),
            DateTime::parse_from_rfc3339("2026-01-14T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert_eq!(retention_cutoff(365, now), now - TimeDelta::days(365));
    }

    #[test]
    fn retention_cutoff_leap_year() {
        // 2024 is a leap year. Chrono subtracts an exact 365*24h duration,
        // so a date whose look-back window crosses 2024-02-29 lands ONE
        // calendar day LATER than the previous year's same month-day:
        // 2024-03-01 minus 365 days = 2023-03-02 (not 2023-03-01).
        let leap = DateTime::parse_from_rfc3339("2024-03-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            retention_cutoff(365, leap),
            DateTime::parse_from_rfc3339("2023-03-02T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        // A window that stops before the leap day spans a plain year:
        // 2024-02-28 minus 365 days = 2023-02-28.
        let pre_leap = DateTime::parse_from_rfc3339("2024-02-28T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            retention_cutoff(365, pre_leap),
            DateTime::parse_from_rfc3339("2023-02-28T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
    }
}
