//! Postgres integration tests.
//!
//! Gated on DECK_TEST_PG_URL: when the variable is unset the tests print a
//! visible skip note and pass, so `cargo test` stays green on machines
//! without a database. CI provides a Postgres service container and sets the
//! variable (see .github/workflows/ci.yml).
//!
//! Hermetic: every test works against its own freshly created
//! `deck_it_<uuid>` database (see it_common) and drops it when done.
//!
//! Note: these tests mirror the two-statement transaction of
//! db::create_user_with_core_membership instead of calling the helper
//! directly; the schema invariants they assert are the same ones the helper
//! relies on.

#[path = "it_common.rs"]
mod it_common;

use sqlx::{migrate, PgPool};
use uuid::Uuid;

/// Print the skip note before the harness starts capturing per-test output
/// (a note inside a test would be invisible on a green run).
#[ctor::ctor]
fn print_skip_note() {
    if std::env::var("DECK_TEST_PG_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .is_none()
    {
        eprintln!(
            "deck-server db tests: SKIPPED — set DECK_TEST_PG_URL to run them (CI provides a Postgres service)"
        );
    }
}

/// Connect a pool to a fresh per-test database (no other test can share or
/// contaminate its state), or skip with a visible note. Returns the pool
/// and the database URL (the caller drops the database at test end).
async fn connect() -> Option<(PgPool, String)> {
    let Ok(url) = it_common::fresh_test_db().await else {
        eprintln!(
            "SKIPPED: DECK_TEST_PG_URL not set — db integration tests need a Postgres instance"
        );
        return None;
    };
    match PgPool::connect(&url).await {
        Ok(pool) => Some((pool, url)),
        Err(e) => {
            eprintln!("SKIPPED: cannot connect to test database: {e}");
            None
        }
    }
}

/// Run migrations; idempotent (tracked in _sqlx_migrations).
async fn migrated(pool: &PgPool) {
    migrate!().run(pool).await.expect("migrations apply");
}

/// Insert a user + core membership in one transaction — mirrors
/// db::create_user_with_core_membership. Returns the user id.
async fn create_user_with_core_membership(pool: &PgPool, email: &str) -> Uuid {
    let mut tx = pool.begin().await.expect("begin tx");
    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash)
         VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(email)
    .bind("Integration Tester")
    .bind("test-hash-not-argon2")
    .fetch_one(&mut *tx)
    .await
    .expect("insert user");
    sqlx::query("INSERT INTO core_membership (user_id) VALUES ($1)")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .expect("insert core membership");
    tx.commit().await.expect("commit tx");
    user_id
}

#[tokio::test]
async fn migrations_run_and_core_membership_is_immutable() {
    let Some((pool, db_url)) = connect().await else {
        return;
    };
    migrated(&pool).await;

    let email = format!("test-{}@deck.test", Uuid::new_v4());
    let user_id = create_user_with_core_membership(&pool, &email).await;

    // The core_membership row exists for the new user.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM core_membership WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .expect("count core_membership");
    assert_eq!(rows, 1, "core membership row exists");

    // DELETE is blocked by the immutability trigger.
    let del = sqlx::query("DELETE FROM core_membership WHERE user_id = $1")
        .bind(user_id)
        .execute(&pool)
        .await;
    let err = del.expect_err("DELETE must fail");
    assert!(
        err.to_string().contains("core membership is immutable"),
        "unexpected delete error: {err}"
    );

    // UPDATE is blocked too.
    let up = sqlx::query(
        "UPDATE core_membership
         SET joined_at = now() - interval '1 day'
         WHERE user_id = $1",
    )
    .bind(user_id)
    .execute(&pool)
    .await;
    let err = up.expect_err("UPDATE must fail");
    assert!(
        err.to_string().contains("core membership is immutable"),
        "unexpected update error: {err}"
    );

    pool.close().await;
    it_common::drop_test_db(&db_url).await;
}

#[tokio::test]
async fn next_channel_seq_is_safe_under_concurrency() {
    let Some((pool, db_url)) = connect().await else {
        return;
    };
    migrated(&pool).await;

    let channel: Uuid = sqlx::query_scalar("INSERT INTO channels (name) VALUES ($1) RETURNING id")
        .bind(format!("seqtest-{}", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .expect("insert channel");

    // Concurrent callers must get distinct, gap-free seqs starting at 1.
    const N: usize = 16;
    let mut handles = Vec::new();
    for _ in 0..N {
        handles.push(tokio::spawn({
            let pool = pool.clone(); // PgPool is a cheap shared handle
            async move {
                sqlx::query_scalar::<_, i64>("SELECT next_channel_seq($1)")
                    .bind(channel)
                    .fetch_one(&pool)
                    .await
                    .expect("next_channel_seq")
            }
        }));
    }
    let mut seqs = Vec::new();
    for h in handles {
        seqs.push(h.await.expect("join"));
    }
    seqs.sort_unstable();
    let expected: Vec<i64> = (1..=N as i64).collect();
    assert_eq!(seqs, expected, "no gaps or duplicates under concurrency");

    pool.close().await;
    it_common::drop_test_db(&db_url).await;
}

#[tokio::test]
async fn messages_use_channel_seqs_and_fts_matches() {
    let Some((pool, db_url)) = connect().await else {
        return;
    };
    migrated(&pool).await;

    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users (email, display_name, password_hash)
         VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(format!("fts-{}@deck.test", Uuid::new_v4()))
    .bind("FTS Tester")
    .bind("test-hash-not-argon2")
    .fetch_one(&pool)
    .await
    .expect("insert user");

    let channel: Uuid = sqlx::query_scalar("INSERT INTO channels (name) VALUES ($1) RETURNING id")
        .bind(format!("fts-{}", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .expect("insert channel");

    // Per-run random prefix (ULID-safe Crockford chars) so re-runs against a
    // persistent test database never collide — same pattern the sibling tests
    // use for emails and channel names.
    let run: String = Uuid::new_v4().simple().to_string().to_uppercase();

    // Two messages with seqs from next_channel_seq (as C2 will do).
    for (i, body) in [
        "The quick brown fox jumps over the lazy dog.",
        "A kitten learns to use the channel full-text index.",
    ]
    .iter()
    .enumerate()
    {
        let seq: i64 = sqlx::query_scalar("SELECT next_channel_seq($1)")
            .bind(channel)
            .fetch_one(&pool)
            .await
            .expect("next_channel_seq");
        // 26-char ULID-shaped id; production ids are 26-char ULIDs.
        let id = format!("01{}{}", &run[..23], i);
        sqlx::query(
            "INSERT INTO messages (id, channel_id, seq, user_id, body)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&id)
        .bind(channel)
        .bind(seq)
        .bind(user)
        .bind(body)
        .execute(&pool)
        .await
        .expect("insert message");
    }

    // FTS: 'kitten' matches exactly one message; 'elephant' matches none.
    let hits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages
         WHERE channel_id = $1 AND body_ts @@ to_tsquery('english', 'kitten')",
    )
    .bind(channel)
    .fetch_one(&pool)
    .await
    .expect("fts count");
    assert_eq!(hits, 1, "kitten matches one message");
    let misses: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages
         WHERE channel_id = $1 AND body_ts @@ to_tsquery('english', 'elephant')",
    )
    .bind(channel)
    .fetch_one(&pool)
    .await
    .expect("fts count");
    assert_eq!(misses, 0, "elephant matches nothing");

    // (channel_id, seq) uniqueness is enforced by the schema.
    let dup = sqlx::query(
        "INSERT INTO messages (id, channel_id, seq, user_id, body)
         VALUES ($1, $2, $3, $4, 'x')",
    )
    .bind(format!("01DUP{}", &run[..20]))
    .bind(channel)
    .bind(1i64)
    .bind(user)
    .execute(&pool)
    .await;
    assert!(dup.is_err(), "duplicate (channel_id, seq) must be rejected");

    pool.close().await;
    it_common::drop_test_db(&db_url).await;
}
