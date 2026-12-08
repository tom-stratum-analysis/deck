//! C12b: read-only analytics for the admin console.
//!
//! Deliberately NOT audited: the audit log exists to track *mutations*
//! (C7b); these endpoints only read, so logging every dashboard load would
//! drown the change trail in noise — same policy as push-subscription reads
//! (see push.rs). The routes are still admin-gated (see app.rs).
//!
//! All SQL is a static literal (the established sqlx-0.9 convention:
//! runtime-checked, but never built with format!), with time windows passed
//! as parameters.

use std::collections::BTreeMap;

use axum::extract::{Query, State};
use axum::Json;
use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::admin::admin_user;
use crate::app::{ApiError, AppState};
use crate::bearer::Bearer;

/// The activity windows the web's segmented control offers.
pub const ACTIVITY_DAYS: [i64; 3] = [14, 30, 90];

/// The exact error text for a rejected `days` value — stable wording, the
/// web and the gateway test match it.
pub const DAYS_ERROR: &str = "days must be 14, 30 or 90";

/// One day of the activity series (wire shape).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ActivityPoint {
    /// UTC calendar date, `YYYY-MM-DD`. No time part: the web labels it
    /// straight, so no local-timezone round-trip can shift the day.
    pub date: String,
    /// Messages posted on that UTC day.
    pub messages: i64,
    /// Distinct users who posted on that UTC day.
    pub users: i64,
}

/// Pure `days` validation: `None`/blank -> default 30; exactly "14"/"30"/"90"
/// -> that window; anything else -> `DAYS_ERROR`.
pub fn validate_days(raw: Option<&str>) -> Result<i64, &'static str> {
    let raw = raw.map(str::trim).filter(|s| !s.is_empty());
    match raw {
        None => Ok(30),
        Some("14") => Ok(14),
        Some("30") => Ok(30),
        Some("90") => Ok(90),
        Some(_) => Err(DAYS_ERROR),
    }
}

/// First UTC calendar day of a `days`-long window ending on `now`'s UTC day.
/// The window holds exactly `days` dates: `today-(days-1)` .. `today`
/// inclusive — matching the series contract (length == days, ascending).
/// `now` is injected (the handler passes `Utc::now()`), so the tested path
/// has no wall-clock dependence.
pub fn window_start(now: DateTime<Utc>, days: i64) -> NaiveDate {
    now.date_naive() - TimeDelta::days(days - 1)
}

/// Fill the `days` consecutive UTC days starting at `start` from a sparse
/// day -> (messages, users) map, zeroing missing days (weekends, quiet
/// mornings); ascending, exactly `days` entries, days outside the window
/// dropped.
///
/// Zero-fill lives Rust-side rather than as a SQL generate_series join: the
/// SQL does one plain `created_at` range scan + GROUP BY (served by
/// idx_messages_created_at, migration 0015), the fill is pure and
/// unit-testable without a database, and the fixed-length response shape is
/// guaranteed by construction instead of by join semantics.
pub fn zero_fill_series(
    start: NaiveDate,
    days: i64,
    sparse: &BTreeMap<NaiveDate, (i64, i64)>,
) -> Vec<ActivityPoint> {
    (0..days)
        .map(|i| {
            let day = start + TimeDelta::days(i);
            let (messages, users) = sparse.get(&day).copied().unwrap_or((0, 0));
            ActivityPoint {
                date: day.format("%Y-%m-%d").to_string(),
                messages,
                users,
            }
        })
        .collect()
}

/// UTC midnight as an explicit timestamptz. Binding a bare DATE would let
/// Postgres cast it through the *session* timezone (unknown on a shared
/// server), so every window bound is fixed at UTC midnight.
fn utc_midnight(day: NaiveDate) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(day.and_time(NaiveTime::MIN), Utc)
}

/// GET /admin/analytics/overview — headline numbers for the dashboard.
///
/// One statement covers all five message/user windows: one scan of messages
/// instead of five, and every window comes from the same snapshot (no drift
/// between e.g. `messages_7d` and `active_users_7d` if a message lands
/// mid-request). The remaining counters are single-row counts on small
/// tables; separate statements keep each one greppable.
pub async fn overview(
    State(state): State<AppState>,
    Bearer(token): Bearer,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    let today = Utc::now().date_naive();
    let start_7d = today - TimeDelta::days(6);
    let start_30d = today - TimeDelta::days(29);

    // user_id, not author_id: the messages schema (migration 0004) stores
    // the poster as user_id. No deleted_at filter: soft-delete exists in the
    // schema but no code path sets it yet (grep: no writer), so counting
    // every row matches what users actually see.
    let (messages_today, messages_7d, messages_30d, active_users_7d, active_users_30d): (
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE created_at >= $1) AS messages_today,
                    count(*) FILTER (WHERE created_at >= $2) AS messages_7d,
                    count(*) FILTER (WHERE created_at >= $3) AS messages_30d,
                    count(DISTINCT user_id) FILTER (WHERE created_at >= $2) AS active_users_7d,
                    count(DISTINCT user_id) FILTER (WHERE created_at >= $3) AS active_users_30d
             FROM messages",
    )
    .bind(utc_midnight(today))
    .bind(utc_midnight(start_7d))
    .bind(utc_midnight(start_30d))
    .fetch_one(&state.pool)
    .await?;

    let channels_total: i64 = sqlx::query_scalar("SELECT count(*) FROM channels")
        .fetch_one(&state.pool)
        .await?;
    let channels_active_30d: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT channel_id) FROM messages WHERE created_at >= $1",
    )
    .bind(utc_midnight(start_30d))
    .fetch_one(&state.pool)
    .await?;
    // new_users_30d excludes bots (is_bot); bots_total counts them.
    let (new_users_30d, bots_total): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE is_bot = false AND created_at >= $1) AS new_users_30d,
                count(*) FILTER (WHERE is_bot = true) AS bots_total
         FROM users",
    )
    .bind(utc_midnight(start_30d))
    .fetch_one(&state.pool)
    .await?;
    // Non-terminal request statuses per requests.rs (STATUSES minus
    // done/declined — the same predicate the digest's backlog uses).
    let requests_open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM requests WHERE status IN ('pending', 'accepted', 'in_progress')",
    )
    .fetch_one(&state.pool)
    .await?;
    let top: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT channel_id, count(*) AS message_count
         FROM messages
         WHERE created_at >= $1
         GROUP BY channel_id
         ORDER BY message_count DESC, channel_id
         LIMIT 10",
    )
    .bind(utc_midnight(start_30d))
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(serde_json::json!({
        "messages_today": messages_today,
        "messages_7d": messages_7d,
        "messages_30d": messages_30d,
        "active_users_7d": active_users_7d,
        "active_users_30d": active_users_30d,
        "channels_total": channels_total,
        "channels_active_30d": channels_active_30d,
        "new_users_30d": new_users_30d,
        "bots_total": bots_total,
        "requests_open": requests_open,
        "top_channels_30d": top
            .into_iter()
            .map(|(channel_id, message_count)| {
                serde_json::json!({ "channel_id": channel_id, "message_count": message_count })
            })
            .collect::<Vec<_>>(),
    })))
}

/// `?days=` query params for the activity endpoint.
#[derive(Deserialize)]
pub struct ActivityParams {
    /// "14" | "30" | "90" (absent -> 30; anything else 400s).
    #[serde(default)]
    days: Option<String>,
}

/// GET /admin/analytics/activity?days=30 — daily message/user counts over
/// the UTC window ending today, zero-filled, ascending.
pub async fn activity(
    State(state): State<AppState>,
    Bearer(token): Bearer,
    Query(params): Query<ActivityParams>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let (_admin_id, _admin_email) = admin_user(&state, &token).await?;
    let days = validate_days(params.days.as_deref()).map_err(ApiError::bad_request)?;
    let start = window_start(Utc::now(), days);

    // One created_at range scan + GROUP BY (idx_messages_created_at,
    // migration 0015); the zero-fill happens Rust-side (see zero_fill_series).
    let rows: Vec<(NaiveDate, i64, i64)> = sqlx::query_as(
        "SELECT (created_at AT TIME ZONE 'UTC')::date AS day,
                count(*) AS messages,
                count(DISTINCT user_id) AS users
         FROM messages
         WHERE created_at >= $1
         GROUP BY 1",
    )
    .bind(utc_midnight(start))
    .fetch_all(&state.pool)
    .await?;
    let sparse: BTreeMap<NaiveDate, (i64, i64)> =
        rows.into_iter().map(|(d, m, u)| (d, (m, u))).collect();
    let series = zero_fill_series(start, days, &sparse);

    Ok(Json(serde_json::json!({ "days": days, "series": series })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixed instant on a fixed UTC date — the tested path never touches the
    /// wall clock.
    fn at(date: NaiveDate, hour: u32, minute: u32) -> DateTime<Utc> {
        let naive = date
            .and_hms_opt(hour, minute, 0)
            .expect("test time is valid");
        DateTime::from_naive_utc_and_offset(naive, Utc)
    }

    #[test]
    fn validate_days_accepts_the_three_windows_and_defaults_to_30() {
        assert_eq!(validate_days(None), Ok(30));
        assert_eq!(validate_days(Some("")), Ok(30), "blank is the default");
        assert_eq!(validate_days(Some("14")), Ok(14));
        assert_eq!(validate_days(Some("30")), Ok(30));
        assert_eq!(validate_days(Some("90")), Ok(90));
    }

    #[test]
    fn validate_days_rejects_everything_else() {
        for bad in ["0", "1", "31", "91", "100", "-1", "030", "x", "14x", "1.5"] {
            assert_eq!(
                validate_days(Some(bad)),
                Err(DAYS_ERROR),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn window_start_is_the_day_before_today_minus_days_minus_one() {
        // Fixed reference date 2026-12-08 (verified arithmetic: today-(days-1)).
        let day = NaiveDate::from_ymd_opt(2026, 12, 8).expect("valid date");
        // The time-of-day must not matter — the window is calendar-day based.
        for now in [at(day, 0, 1), at(day, 15, 4)] {
            assert_eq!(window_start(now, 14), day - TimeDelta::days(13));
            assert_eq!(
                window_start(now, 30),
                NaiveDate::from_ymd_opt(2026, 11, 9).expect("valid date"),
                "days=30 -> 2026-11-09"
            );
            // days=90: the window is EXACTLY 90 calendar days ending
            // 2026-12-08, so it starts 2026-09-10. (A 2026-09-09 start would
            // be a 91-day window — the series contract "length == days,
            // date[0] == today-(days-1)" wins over the draft example.)
            assert_eq!(
                window_start(now, 90),
                NaiveDate::from_ymd_opt(2026, 9, 10).expect("valid date"),
                "days=90 -> 2026-09-10"
            );
        }
    }

    #[test]
    fn zero_fill_produces_an_ascending_fixed_length_series() {
        // Window 2026-12-06 (Sun) .. 2026-12-08 (Tue): the Monday is a gap,
        // today (Tue) has data, and the sparse map also carries a day OUTSIDE
        // the window (2026-12-09) that the fill must drop.
        let start = NaiveDate::from_ymd_opt(2026, 12, 6).expect("valid date");
        let mut sparse = BTreeMap::new();
        sparse.insert(
            NaiveDate::from_ymd_opt(2026, 12, 6).expect("valid date"),
            (5, 2),
        );
        sparse.insert(
            NaiveDate::from_ymd_opt(2026, 12, 8).expect("valid date"),
            (3, 1),
        );
        sparse.insert(
            NaiveDate::from_ymd_opt(2026, 12, 9).expect("valid date"),
            (9, 9),
        );
        let series = zero_fill_series(start, 3, &sparse);

        assert_eq!(series.len(), 3, "length is exactly `days`");
        assert_eq!(series[0].date, "2026-12-06");
        assert_eq!(series[1].date, "2026-12-07", "ascending");
        assert_eq!(series[2].date, "2026-12-08");
        assert_eq!(series[1].messages, 0, "gap days zero-fill");
        assert_eq!(series[1].users, 0);
        assert_eq!(series[2].messages, 3, "today is included");
        assert_eq!(series[2].users, 1);
    }

    #[test]
    fn zero_fill_is_all_zero_when_the_sparse_map_is_empty() {
        let start = NaiveDate::from_ymd_opt(2026, 11, 9).expect("valid date");
        let series = zero_fill_series(start, 30, &BTreeMap::new());
        assert_eq!(series.len(), 30);
        assert!(
            series.iter().all(|p| p.messages == 0 && p.users == 0),
            "an empty table still yields the full window"
        );
        assert_eq!(series.first().expect("non-empty").date, "2026-11-09");
        assert_eq!(
            series.last().expect("non-empty").date,
            "2026-12-08",
            "the window ends on today (2026-11-09 + 29 days)"
        );
    }
}
