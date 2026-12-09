//! Shared helpers for the DB-gated integration tests (`gateway.rs` and
//! `db.rs`).
//!
//! Hermetic per-test databases: every test creates its own
//! `deck_it_<uuid>` database, works exclusively against it, and drops it
//! when it finishes. Leftover `deck_it_*` databases (crashed runs,
//! panicked tests) are swept once per test process at the first
//! `fresh_test_db()` call, so re-running the suite against a persistent
//! test Postgres is idempotent — and no test ever observes another
//! test's global state (company settings, seeded users, row counts).
//!
//! The env var is parsed by hand (scheme://[user:pass@]host:port/db) so
//! no dependency is needed to build URLs.

use std::sync::atomic::{AtomicBool, Ordering};

/// Split a postgres URL into (URL-without-database, database-name).
pub fn split_db_url(url: &str) -> (String, String) {
    let (scheme, rest) = url
        .split_once("://")
        .expect("postgres URL must carry a scheme");
    let (authority, db) = rest
        .rsplit_once('/')
        .expect("postgres URL must name a database");
    (format!("{scheme}://{authority}"), db.to_string())
}

/// Build the URL for `db` from the same scheme/credentials/host as `url`.
pub fn url_for_db(url: &str, db: &str) -> String {
    let (base, _) = split_db_url(url);
    format!("{base}/{db}")
}

/// True exactly once per test process: sweep leftover `deck_it_*`
/// databases (crashed runs, panicked tests) before creating a fresh one.
/// Each DROP runs on its own autocommit connection; WITH (FORCE) severs
/// any still-live connections. Failures are tolerated — a dropped
/// leftover is a bonus, not a requirement (the fresh name is a UUID).
static SWEEPED: AtomicBool = AtomicBool::new(false);

pub async fn sweep_leftovers(env_url: &str) {
    if SWEEPED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return; // another test in this process already swept (or is sweeping)
    }
    let Ok(pool) = sqlx::postgres::PgPool::connect(env_url).await else {
        return;
    };
    let Ok(names) = sqlx::query_scalar::<_, String>(
        r"SELECT datname FROM pg_database WHERE datname LIKE 'deck\_it\_%'",
    )
    .fetch_all(&pool)
    .await
    else {
        return;
    };
    for name in names {
        // `name` came from pg_database and matches deck_it_<hex>; still,
        // keep the identifier quote-safe.
        // Audited: `name` came from pg_database and matched deck\_it\_%.
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {name} WITH (FORCE)",
        )))
        .execute(&pool)
        .await;
    }
}

/// Create a fresh `deck_it_<uuid>` database and return its URL.
///
/// Sweeps leftovers once per process first (see [sweep_leftovers]).
/// The caller is responsible for dropping the database when done — see
/// [drop_test_db]; a panic before the drop is covered by the next run's
/// sweep.
pub async fn fresh_test_db() -> Result<String, String> {
    let env_url = std::env::var("DECK_TEST_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
        .ok_or("DECK_TEST_PG_URL not set")?;
    sweep_leftovers(&env_url).await;
    let db = format!("deck_it_{}", uuid::Uuid::new_v4().simple());
    let pool = sqlx::postgres::PgPool::connect(&env_url)
        .await
        .map_err(|e| format!("connect {env_url}: {e}"))?;
    // CREATE DATABASE cannot run inside a transaction; sqlx's autocommit
    // mode wraps each execute in its own implicit transaction, so this is
    // a standalone statement.
    // Audited: `db` is deck_it_<32 hex chars> built from a fresh UUID.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}")))
        .execute(&pool)
        .await
        .map_err(|e| format!("create {db}: {e}"))?;
    Ok(url_for_db(&env_url, &db))
}

/// Drop the database at `test_url` (best-effort).
///
/// Connects to the database named in DECK_TEST_PG_URL (a *different*
/// database — you cannot drop a database while connected to it).
/// WITH (FORCE) severs the test server's / test pool's still-open
/// connections to the dropped database.
pub async fn drop_test_db(test_url: &str) {
    let Some(env_url) = std::env::var("DECK_TEST_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        return;
    };
    let (base, env_db) = split_db_url(&env_url);
    let Some(db) = test_url.rsplit_once('/').map(|(_, d)| d) else {
        return;
    };
    let admin_url = format!("{base}/{env_db}");
    let Ok(pool) = sqlx::postgres::PgPool::connect(&admin_url).await else {
        return;
    };
    // Audited: `db` is the tail of a URL we built (deck_it_<hex>).
    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {db} WITH (FORCE)",
    )))
    .execute(&pool)
    .await;
}
