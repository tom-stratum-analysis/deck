//! C2 gateway integration tests: full round-trip against the real `deck`
//! binary (REST + WebSocket + seq/resume), gated on DECK_TEST_PG_URL exactly
//! like db.rs. CI provides Postgres + the env var; locally these skip with a
//! visible note.
//!
//! Each test spawns its own server on an ephemeral port and uses unique
//! emails/channels, so the tests are safe to run in parallel against one
//! shared test database.

use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use uuid::Uuid;

// Shared per-test-database helpers (fresh_test_db / drop_test_db /
// sweep_leftovers) — also included by db.rs.
#[path = "it_common.rs"]
mod it_common;

fn test_pg_url() -> Option<String> {
    std::env::var("DECK_TEST_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
}

/// Print the skip note before the harness starts capturing per-test output
/// (a note inside a test would be invisible on a green run).
#[ctor::ctor]
fn print_skip_note() {
    if test_pg_url().is_none() {
        eprintln!("note: DECK_TEST_PG_URL not set — skipping gateway integration tests");
    }
}

fn skip_note() {
    eprintln!("note: DECK_TEST_PG_URL not set — skipping gateway integration tests");
}

/// Last ~30 lines of a captured server-stderr buffer (failure
/// diagnostics for spawn failures).
fn stderr_tail(buf: &[u8]) -> String {
    let s = String::from_utf8_lossy(buf);
    let lines: Vec<&str> = s.lines().collect();
    let skip = lines.len().saturating_sub(30);
    lines
        .iter()
        .skip(skip)
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

/// A running `deck serve` child process, killed on drop.
struct Server {
    port: u16,
    child: Child,
}

impl Server {
    /// Spawn the built `deck` binary against the test database and wait for
    /// /healthz.
    async fn spawn(pg_url: &str) -> Result<Self, String> {
        Self::spawn_with_env(pg_url, &[]).await
    }

    /// Like [Self::spawn] with extra environment overrides (C5: a per-test
    /// files dir and a small upload cap).
    async fn spawn_with_env(pg_url: &str, extra_env: &[(&str, &str)]) -> Result<Self, String> {
        // Grab a free port: bind :0, read it back, release.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("cannot bind ephemeral port: {e}"))?
            .local_addr()
            .map_err(|e| format!("no local addr: {e}"))?
            .port();

        // Resolve the built `deck` binary. CARGO_BIN_EXE_deck is set by cargo
        // for integration tests of the package owning the `deck` bin and is
        // robust across cargo target-directory layouts; fall back to the
        // classic target/debug/deck location derived from the test exe.
        let bin = match std::env::var("CARGO_BIN_EXE_deck") {
            Ok(p) => std::path::PathBuf::from(p),
            Err(_) => std::env::current_exe()
                .map_err(|e| format!("current_exe: {e}"))?
                .parent()
                .and_then(|p| p.parent())
                .ok_or("cannot resolve binary dir")?
                .join(format!("deck{}", std::env::consts::EXE_SUFFIX)),
        };
        if !bin.is_file() {
            return Err(format!("binary not found at {}", bin.display()));
        }

        let mut command = Command::new(&bin);
        command
            .arg("serve")
            .env("DECK_POSTGRES_URL", pg_url)
            .env("DECK_HOST", "127.0.0.1")
            .env("DECK_PORT", port.to_string())
            .env("DECK_ENV_FILE", "nonexistent-deck-test-env")
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            command.env(k, v);
        }
        let mut child = command.spawn().map_err(|e| format!("spawn deck: {e}"))?;

        // Drain stderr continuously into a capped buffer: when the server
        // fails to become healthy, the tail of this log lands in the error,
        // so CI failures are self-explanatory (previously stderr was
        // discarded and 'deck exited before becoming healthy' carried zero
        // information).
        let stderr_pipe = child.stderr.take().expect("stderr is piped");
        let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stderr_task = {
            let buf = std::sync::Arc::clone(&stderr_buf);
            // ChildStderr is a std reader, not an async one: block a
            // runtime worker thread on it (the pipe only blocks while the
            // child is alive and writing; we drain continuously).
            tokio::task::spawn_blocking(move || {
                use std::io::Read;
                let mut stream = stderr_pipe;
                let mut chunk = [0u8; 4096];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut g = buf.lock().unwrap();
                            let room = 200 * 1024usize.saturating_sub(g.len());
                            let take = n.min(room);
                            if take > 0 {
                                g.extend_from_slice(&chunk[..take]);
                            }
                        }
                    }
                }
            })
        };

        let base = format!("http://127.0.0.1:{port}");
        let client = reqwest::Client::new();
        for _ in 0..100 {
            match client.get(format!("{base}/healthz")).send().await {
                Ok(r) if r.status().is_success() => {
                    return Ok(Self { port, child });
                }
                _ => {}
            }
            if let Ok(Some(status)) = child.try_wait() {
                stderr_task.abort();
                let tail = stderr_tail(&stderr_buf.lock().unwrap());
                return Err(format!(
                    "deck exited before becoming healthy (status: {status:?})\n\
                     --- server stderr (last 30 lines) ---\n{tail}"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = child.kill();
        // The kill closes the write end of the pipe; the drain task ends
        // and flushes its last bytes.
        let _ = stderr_task.await;
        let tail = stderr_tail(&stderr_buf.lock().unwrap());
        Err(format!(
            "deck did not pass /healthz within 10 s at {base}\n\
             --- server stderr (last 30 lines) ---\n{tail}"
        ))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// Open the WS endpoint (optionally with an access token).
///
/// `base` is an http(s) URL; the endpoint itself is a WebSocket, so the
/// scheme is converted (http→ws, https→wss) — connect_async rejects
/// http-scheme URLs outright.
async fn ws_connect(base: &str, access_token: Option<&str>) -> Result<Ws, String> {
    let ws_base = base
        .strip_prefix("https://")
        .map(|rest| format!("wss://{rest}"))
        .or_else(|| {
            base.strip_prefix("http://")
                .map(|rest| format!("ws://{rest}"))
        })
        .unwrap_or_else(|| base.to_string());
    let url = match access_token {
        Some(t) => format!("{ws_base}/ws?access_token={t}"),
        None => format!("{ws_base}/ws"),
    };
    let (ws, _resp) = connect_async(&url)
        .await
        .map_err(|e| format!("ws connect: {e}"))?;
    Ok(ws)
}

async fn ws_send(ws: &mut Ws, value: &serde_json::Value) -> Result<(), String> {
    ws.send(tokio_tungstenite::tungstenite::Message::text(
        value.to_string(),
    ))
    .await
    .map_err(|e| format!("ws send: {e}"))
}

/// Read the next TEXT frame and parse it as JSON (skipping protocol frames).
async fn ws_recv_json(ws: &mut Ws) -> Result<serde_json::Value, String> {
    loop {
        let frame = ws
            .next()
            .await
            .ok_or("ws stream closed")?
            .map_err(|e| format!("ws frame: {e}"))?;
        if let tokio_tungstenite::tungstenite::Message::Text(t) = frame {
            return serde_json::from_str(t.as_str()).map_err(|e| format!("bad json: {e}"));
        }
    }
}

/// Read frames until the `join_ok` for `channel_id` arrives, skipping the
/// ephemeral frames that may interleave: a join's OWN presence event is
/// broadcast to everyone (including the joiner, per the WS protocol docs)
/// and is routed through the hub, so a previous join's presence can land
/// before this join's join_ok. The protocol never promises join_ok is the
/// immediate next frame — only that it arrives.
async fn ws_recv_join_ok(ws: &mut Ws, channel_id: &str) -> Result<serde_json::Value, String> {
    for _ in 0..16 {
        let v = ws_recv_json(ws).await?;
        if v.get("type").and_then(|t| t.as_str()) == Some("join_ok") {
            assert_eq!(
                v.get("channel_id").and_then(|c| c.as_str()),
                Some(channel_id),
                "join_ok must name the joined channel"
            );
            return Ok(v);
        }
        // presence / typing / other ephemerals are not the ack we want.
    }
    Err("no join_ok frame within 16 reads".to_string())
}

/// Read frames until a frame whose `type` equals `want_type` arrives,
/// skipping the ephemerals that may interleave (the same reason
/// `ws_recv_join_ok` drains: an earlier join's presence can still be in
/// the hub outbox when this frame is sent).
async fn ws_recv_type(ws: &mut Ws, want_type: &str) -> Result<serde_json::Value, String> {
    for _ in 0..16 {
        let v = ws_recv_json(ws).await?;
        if v.get("type").and_then(|t| t.as_str()) == Some(want_type) {
            return Ok(v);
        }
    }
    Err(format!("no {want_type} frame within 16 reads"))
}

async fn register(
    client: &reqwest::Client,
    base: &str,
    email: &str,
    password: &str,
) -> Result<(String, String, serde_json::Value), String> {
    let resp = client
        .post(format!("{base}/auth/register"))
        .json(&serde_json::json!({
            "email": email,
            "password": password,
            "display_name": "It User"
        }))
        .send()
        .await
        .map_err(|e| format!("register: {e}"))?;
    let status = resp.status();
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("register body: {e}"))?;
    if !status.is_success() {
        return Err(format!("register failed: {status} {v}"));
    }
    Ok((
        v["access_token"].as_str().unwrap().to_string(),
        v["refresh_token"].as_str().unwrap().to_string(),
        v["user"].clone(),
    ))
}

/// C6 variant of [register] with a custom display name (mention routing
/// matches the exact display name).
async fn register_as(
    client: &reqwest::Client,
    base: &str,
    email: &str,
    password: &str,
    display_name: &str,
) -> Result<(String, String, serde_json::Value), String> {
    let resp = client
        .post(format!("{base}/auth/register"))
        .json(&serde_json::json!({
            "email": email,
            "password": password,
            "display_name": display_name,
        }))
        .send()
        .await
        .map_err(|e| format!("register: {e}"))?;
    let status = resp.status();
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("register body: {e}"))?;
    if !status.is_success() {
        return Err(format!("register failed: {status} {v}"));
    }
    Ok((
        v["access_token"].as_str().unwrap().to_string(),
        v["refresh_token"].as_str().unwrap().to_string(),
        v["user"].clone(),
    ))
}

/// Read frames until one of `types` arrives, skipping interleaved
/// message/presence/typing frames.
async fn ws_recv_typed(ws: &mut Ws, types: &[&str]) -> Result<serde_json::Value, String> {
    for _ in 0..60 {
        let v = ws_recv_json(ws).await?;
        if types.contains(&v["type"].as_str().unwrap_or_default()) {
            return Ok(v);
        }
    }
    Err(format!("wanted one of {types:?} within 60 frames"))
}

/// Read up to `n` JSON frames, stopping early if the socket closes; each
/// read is bounded by `window` so a quiet socket cannot hang the test.
async fn ws_read_many(ws: &mut Ws, n: usize, window: Duration) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for _ in 0..n {
        let frame = match tokio::time::timeout(window, ws.next()).await {
            Ok(Some(Ok(f))) => f,
            _ => break,
        };
        if let tokio_tungstenite::tungstenite::Message::Text(t) = frame {
            if let Ok(v) = serde_json::from_str(t.as_str()) {
                out.push(v);
            }
        }
    }
    out
}

/// Full round-trip: register -> channel -> WS join -> POST (seq envelope) ->
/// resume replay on a fresh connection -> REST listing.
#[tokio::test]
async fn gateway_roundtrip() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    // Admin bootstrap: the duplicate-channel check below needs a REAL team
    // (UNIQUE(team_id, name) only bites inside a team — core channels have
    // team_id NULL and NULLs are distinct in that index, so two core
    // channels may share a name by design).
    let admin_email = format!("rt-admin-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // --- register (bootstrap) -------------------------------------------------
    let (admin_access, _, admin_user) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("bootstrap admin registers");
    let admin_id = admin_user["id"].as_str().unwrap().to_string();
    let email = format!("it-{}@example.com", Uuid::new_v4());
    let (access, _refresh, user) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register succeeds");
    assert_eq!(user["email"], email, "register echoes the user");

    // --- GET /me + bearer failures -------------------------------------------
    let me = client
        .get(format!("{base}/me"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
    assert_eq!(
        me.json::<serde_json::Value>().await.unwrap()["email"],
        email
    );

    let bad = client
        .get(format!("{base}/me"))
        .header("Authorization", "Token abc")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401, "malformed scheme rejected clearly");
    let none = client.get(format!("{base}/me")).send().await.unwrap();
    assert_eq!(none.status(), 401, "missing header rejected");

    // --- channels: create + duplicate (inside a real team) --------------------
    let team_name = format!("it-team-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": team_name, "member_ids": [admin_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "team created");
    let team_id = r.json::<serde_json::Value>().await.unwrap()["team"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let ch_name = format!("it-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({
            "name": ch_name,
            "topic": Some("integration"),
            "team_id": team_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "channel created");
    let ch: serde_json::Value = r.json().await.unwrap();
    let channel_id = ch["channel"]["id"].as_str().unwrap().to_string();

    let dup = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": ch_name, "team_id": team_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409, "duplicate (team_id, name) is a conflict");

    // The registered user must already be a member of the seeded 'general'.
    let list: serde_json::Value = client
        .get(format!("{base}/channels"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let channels = list["channels"].as_array().unwrap();
    let names: Vec<&str> = channels
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"general"),
        "auto-joined seeded channel, got {names:?}"
    );
    let general_id = channels.iter().find(|c| c["name"] == "general").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // --- WebSocket: join, receive seq envelopes ------------------------------
    let mut ws = ws_connect(&base, Some(&access)).await.expect("ws connects");
    ws_send(
        &mut ws,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    let ack = ws_recv_json(&mut ws).await.unwrap();
    assert_eq!(ack["type"], "join_ok");
    assert_eq!(ack["channel_id"], channel_id);

    // Join the company-wide channel too (join_ok, no messages sent there).
    ws_send(
        &mut ws,
        &serde_json::json!({ "type": "join", "channel_id": general_id }),
    )
    .await
    .unwrap();
    // The first join's own presence event (broadcast to everyone, including
    // the joiner) can be in flight via the hub: drain until this join's ack.
    ws_recv_join_ok(&mut ws, &general_id)
        .await
        .expect("second join acked");

    // Malformed JSON -> error frame, connection continues. The previous
    // join's presence event can still be in flight (hub outbox), so drain
    // until the actual error frame rather than assuming it is next.
    ws.send(tokio_tungstenite::tungstenite::Message::text(
        "not json at all",
    ))
    .await
    .unwrap();
    ws_recv_type(&mut ws, "error")
        .await
        .expect("error frame after malformed");

    // --- POST message 1: INSERT-then-broadcast --------------------------------
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "hello deck" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "first message accepted");
    let m1: serde_json::Value = r.json().await.unwrap();
    assert_eq!(m1["message"]["seq"], 1, "first message gets seq 1");
    let m1_id = m1["message"]["id"].as_str().unwrap().to_string();

    // The join's own presence event can still be in the hub outbox, so
    // drain until the actual message envelope (same race as the error
    // frame above).
    let env1 = ws_recv_type(&mut ws, "message")
        .await
        .expect("message envelope for seq 1");
    assert_eq!(env1["channel_id"], channel_id);
    assert_eq!(env1["seq"], 1, "envelope carries the durable seq");
    assert!(env1["ts_ms"].as_i64().unwrap() > 0);
    assert_eq!(
        env1["body"]["body"], "hello deck",
        "envelope body is the message json"
    );
    assert_eq!(env1["body"]["id"], m1_id);

    // --- POST message 2 (thread reply) ----------------------------------------
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "a reply", "thread_root_id": m1_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let m2: serde_json::Value = r.json().await.unwrap();
    assert_eq!(m2["message"]["seq"], 2);
    assert_eq!(m2["message"]["thread_root_id"], m1_id);

    let env2 = ws_recv_json(&mut ws).await.unwrap();
    assert_eq!(env2["seq"], 2);
    assert_eq!(env2["body"]["thread_root_id"], m1_id);

    // Empty body and oversized body are rejected.
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400);
    let big = "x".repeat(40_001);
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": big }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "over 40000 chars rejected");

    // Non-member posting to a channel they do not join: register a second
    // user and try to post into channel 1's channel.
    let email2 = format!("it-{}@example.com", Uuid::new_v4());
    let (access2, _, _) = register(&client, &base, &email2, "correct-horse-9")
        .await
        .unwrap();
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access2)
        .json(&serde_json::json!({ "body": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 403, "non-members cannot post");

    // --- REST listing (resume shape) ------------------------------------------
    // C4: the main list EXCLUDES thread replies — seq 2 is a reply to seq 1,
    // so since=1 returns nothing; since=0 returns the single top-level
    // message. (Replies are served by the thread-pane endpoint; the WS
    // replay section below still sees both messages, as designed.)
    let g: serde_json::Value = client
        .get(format!(
            "{base}/channels/{channel_id}/messages?since=1&limit=100"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msgs = g["messages"].as_array().unwrap();
    assert!(
        msgs.is_empty(),
        "main list excludes thread replies, got {g}"
    );
    assert_eq!(g["next_before"], serde_json::Value::Null);

    let g0: serde_json::Value = client
        .get(format!(
            "{base}/channels/{channel_id}/messages?since=0&limit=100"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msgs0 = g0["messages"].as_array().unwrap();
    assert_eq!(msgs0.len(), 1, "since=0 returns the top-level message only");
    assert_eq!(msgs0[0]["seq"], 1);
    assert_eq!(
        msgs0[0]["thread_reply_count"], 1,
        "root carries its reply count"
    );

    // --- resume protocol on a FRESH connection --------------------------------
    let mut ws2 = ws_connect(&base, Some(&access)).await.expect("second ws");
    ws_send(
        &mut ws2,
        &serde_json::json!({ "type": "resume", "channels": [
            { "channel_id": channel_id, "last_seq": 0 }
        ]}),
    )
    .await
    .unwrap();
    let r1 = ws_recv_json(&mut ws2).await.unwrap();
    assert_eq!(r1["type"], "replay");
    assert_eq!(r1["seq"], 1, "replay is in order, from the oldest retained");
    let r2 = ws_recv_json(&mut ws2).await.unwrap();
    assert_eq!(r2["type"], "replay");
    assert_eq!(r2["seq"], 2);
    let done = ws_recv_json(&mut ws2).await.unwrap();
    assert_eq!(done["type"], "replay_done");
    assert_eq!(done["channel_id"], channel_id);

    // Resume already caught up: straight to replay_done, zero frames.
    ws_send(
        &mut ws2,
        &serde_json::json!({ "type": "resume", "channels": [
            { "channel_id": channel_id, "last_seq": 2 }
        ]}),
    )
    .await
    .unwrap();
    let done2 = ws_recv_json(&mut ws2).await.unwrap();
    assert_eq!(
        done2["type"], "replay_done",
        "caught-up resume has no replay frames"
    );

    // --- leave ----------------------------------------------------------------
    ws_send(
        &mut ws,
        &serde_json::json!({ "type": "leave", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws).await.unwrap()["type"], "leave_ok");

    // --- unauthenticated WS: closed with 4401 ---------------------------------
    let mut anon = ws_connect(&base, None)
        .await
        .expect("anon ws connects at TCP level");
    loop {
        let frame = anon.next().await.expect("frame").expect("ws frame");
        if let tokio_tungstenite::tungstenite::Message::Close(frame) = frame {
            let Some(cf) = frame else {
                panic!("expected close frame with code")
            };
            assert_eq!(u16::from(cf.code), 4401, "unauthenticated closes with 4401");
            break;
        }
    }

    // --- logout revokes the access token --------------------------------------
    let r = client
        .post(format!("{base}/auth/logout"))
        .json(&serde_json::json!({ "access_token": access }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "logout ok");
    let dead = client
        .get(format!("{base}/me"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(dead.status(), 401, "revoked access token is rejected");
    it_common::drop_test_db(&pg).await;
}

/// Auth flows: login, refresh rotation with family replay detection,
/// duplicate registration, bearer edge cases.
#[tokio::test]
async fn auth_refresh_flows() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let email = format!("it-{}@example.com", Uuid::new_v4());
    let password = "s3cret-password-9";
    let (_access, r1, _) = register(&client, &base, &email, password).await.unwrap();

    // Duplicate email -> 409.
    let dup = client
        .post(format!("{base}/auth/register"))
        .json(&serde_json::json!({
            "email": email, "password": password, "display_name": "Again"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409, "duplicate email conflicts");

    // Weak password -> 400.
    let weak = client
        .post(format!("{base}/auth/register"))
        .json(&serde_json::json!({
            "email": format!("it-{}@example.com", Uuid::new_v4()),
            "password": "short", "display_name": "W"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(weak.status(), 400, "short password rejected");

    // Login: wrong password and unknown email fail identically.
    let unknown_email = format!("it-{}@example.com", Uuid::new_v4());
    for wrong in ["nope-nope-1234", unknown_email.as_str()] {
        let l = client
            .post(format!("{base}/auth/login"))
            .json(&serde_json::json!({ "email": wrong, "password": password }))
            .send()
            .await
            .unwrap();
        assert_eq!(l.status(), 401, "bad credentials rejected");
    }
    let l = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": email, "password": password }))
        .send()
        .await
        .unwrap();
    assert_eq!(l.status(), 200, "login succeeds");
    let l: serde_json::Value = l.json().await.unwrap();
    let access_l = l["access_token"].as_str().unwrap().to_string();
    assert_eq!(l["user"]["email"], email);
    let me = client
        .get(format!("{base}/me"))
        .bearer_auth(&access_l)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200, "login's access token works");

    // Refresh rotation: R1 -> R2 (R1 is now single-use-dead).
    let r = client
        .post(format!("{base}/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": r1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "first rotation succeeds");
    let r: serde_json::Value = r.json().await.unwrap();
    let r2 = r["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(r1, r2, "rotation issues a new token");

    // Replay: presenting the already-rotated R1 revokes the WHOLE family.
    let replay = client
        .post(format!("{base}/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": r1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 401, "replayed refresh token rejected");
    let family = client
        .post(format!("{base}/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": r2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        family.status(),
        401,
        "family replay detection revokes the rotated token too"
    );

    // Logout with a refresh token revokes it.
    let (_access3, r3, _) = register(
        &client,
        &base,
        &format!("it-{}@example.com", Uuid::new_v4()),
        password,
    )
    .await
    .unwrap();
    let r = client
        .post(format!("{base}/auth/logout"))
        .json(&serde_json::json!({ "refresh_token": r3 }))
        .send()
        .await
        .unwrap();
    assert!(r.status().is_success(), "logout ok");
    let dead = client
        .post(format!("{base}/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": r3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(dead.status(), 401, "logged-out refresh token rejected");

    // /metrics is served in Prometheus text format.
    let m = client.get(format!("{base}/metrics")).send().await.unwrap();
    assert_eq!(m.status(), 200);
    let text = m.text().await.unwrap();
    assert!(
        text.contains("deck_ws_connections"),
        "metrics lists ws gauge: {text}"
    );
    assert!(text.contains("deck_messages_published_total"));
    assert!(text.contains("deck_resume_gaps_total"));
    assert!(text.contains("deck_connections_active"));
    it_common::drop_test_db(&pg).await;
}

/// C4: threads, reactions, read markers, channel-list unread fields.
/// One server, sequential flows (each step asserts on the state the previous
/// step created).
#[tokio::test]
async fn c4_threads_reactions_read_markers() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // --- setup: user, channel, joined WS --------------------------------------
    let email = format!("c4-{}@example.com", Uuid::new_v4());
    let (access, _, _) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register succeeds");
    let ch_name = format!("c4-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": ch_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut ws = ws_connect(&base, Some(&access)).await.expect("ws connects");
    ws_send(
        &mut ws,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws).await.unwrap()["type"], "join_ok");

    /// Read frames until one of `types` arrives (ephemeral presence/typing
    /// frames are interleaved and must be skipped, not asserted as "next").
    async fn ws_recv_typed(ws: &mut Ws, types: &[&str]) -> Result<serde_json::Value, String> {
        for _ in 0..50 {
            let v = ws_recv_json(ws).await?;
            if types.contains(&v["type"].as_str().unwrap()) {
                return Ok(v);
            }
        }
        Err("wanted one of {types:?} within 50 frames".into())
    }

    // --- thread flow -----------------------------------------------------------
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "thread root" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let m = r.json::<serde_json::Value>().await.unwrap()["message"].clone();
    let root_id = m["id"].as_str().unwrap().to_string();
    assert_eq!(m["seq"], 1);

    // Reply into the thread (real channel seq, but tagged thread_root_id).
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "first reply", "thread_root_id": root_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "reply accepted");
    let reply = r.json::<serde_json::Value>().await.unwrap()["message"].clone();
    let reply_id = reply["id"].as_str().unwrap().to_string();
    assert_eq!(reply["seq"], 2);
    assert_eq!(reply["thread_root_id"], root_id);

    // WS: root envelope (seq 1), then reply envelope carrying thread_root_id.
    let env = ws_recv_typed(&mut ws, &["message"]).await.unwrap();
    assert_eq!(env["seq"], 1);
    assert_eq!(env["body"]["id"], root_id);
    let env = ws_recv_typed(&mut ws, &["message"]).await.unwrap();
    assert_eq!(env["seq"], 2, "replies consume real channel seq");
    assert_eq!(
        env["body"]["thread_root_id"], root_id,
        "reply envelope carries thread_root_id so clients route it to the pane"
    );

    // Main list EXCLUDES the reply; the root carries its reply count.
    let g: serde_json::Value = client
        .get(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let msgs = g["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1, "replies never appear in the main list");
    assert_eq!(msgs[0]["id"], root_id);
    assert_eq!(msgs[0]["thread_reply_count"], 1);

    // Replies endpoint returns the reply (root itself not included).
    let g: serde_json::Value = client
        .get(format!(
            "{base}/channels/{channel_id}/messages/{root_id}/replies"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let reps = g["messages"].as_array().unwrap();
    assert_eq!(reps.len(), 1);
    assert_eq!(reps[0]["id"], reply_id);
    assert_eq!(reps[0]["thread_root_id"], root_id);
    assert_eq!(g["next_since"], serde_json::Value::Null);

    // Forward paging: since=2 returns nothing new.
    let g: serde_json::Value = client
        .get(format!(
            "{base}/channels/{channel_id}/messages/{root_id}/replies?since=2"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(g["messages"].as_array().unwrap().is_empty());

    // Unknown thread in this channel -> 404.
    let e = client
        .get(format!(
            "{base}/channels/{channel_id}/messages/{reply_id}/replies"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 404, "replies of a reply 404 (flat threads)");

    // Reply to a root that is not in this channel -> 404.
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({
            "body": "orphan reply",
            "thread_root_id": Uuid::new_v4().to_string()
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 404, "unknown thread root rejected");

    // Reply inside a reply (two levels deep) -> 400.
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "nested", "thread_root_id": reply_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "threads are one level deep");

    // --- reactions -------------------------------------------------------------
    // Toggle ON.
    let r = client
        .post(format!("{base}/messages/{root_id}/reactions"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "emoji": "thumbsup" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = r.json::<serde_json::Value>().await.unwrap();
    assert_eq!(v["changed"], true);
    assert_eq!(v["count"], 1);

    // Ephemeral WS reaction event: seq 0 (never enters the ring), full body.
    let ev = ws_recv_typed(&mut ws, &["reaction"]).await.unwrap();
    assert_eq!(ev["seq"], 0, "reaction events are ephemeral (no seq)");
    assert_eq!(ev["channel_id"], channel_id);
    assert_eq!(ev["body"]["message_id"], root_id);
    assert_eq!(ev["body"]["emoji"], "thumbsup");
    assert_eq!(ev["body"]["changed"], true);
    assert_eq!(ev["body"]["count"], 1);
    assert!(ev["body"]["user_id"].as_str().unwrap().len() == 36);

    // Toggle OFF (POST again).
    let r = client
        .post(format!("{base}/messages/{root_id}/reactions"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "emoji": "thumbsup" }))
        .send()
        .await
        .unwrap();
    let v = r.json::<serde_json::Value>().await.unwrap();
    assert_eq!(v["changed"], true);
    assert_eq!(v["count"], 0);
    let ev = ws_recv_typed(&mut ws, &["reaction"]).await.unwrap();
    assert_eq!(ev["body"]["count"], 0);

    // DELETE without an existing reaction -> changed:false, no error.
    let r = client
        .delete(format!("{base}/messages/{root_id}/reactions"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "emoji": "thumbsup" }))
        .send()
        .await
        .unwrap();
    let v = r.json::<serde_json::Value>().await.unwrap();
    assert_eq!(v["changed"], false);
    assert_eq!(v["count"], 0);

    // Validation: empty emoji -> 400; over 64 chars -> 400.
    for bad in [String::new(), "x".repeat(65)] {
        let e = client
            .post(format!("{base}/messages/{root_id}/reactions"))
            .bearer_auth(&access)
            .json(&serde_json::json!({ "emoji": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(e.status(), 400, "invalid emoji rejected");
    }

    // 50 distinct reactions are allowed; the 51st distinct one -> 409.
    for i in 0..50 {
        let r = client
            .post(format!("{base}/messages/{root_id}/reactions"))
            .bearer_auth(&access)
            .json(&serde_json::json!({ "emoji": format!("e{i:02}") }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success(), "reaction {i} accepted");
    }
    let e = client
        .post(format!("{base}/messages/{root_id}/reactions"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "emoji": "overflow" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 409, "51st distinct reaction conflicts");

    // The reaction list on the root reflects the 50 kept reactions.
    let g: serde_json::Value = client
        .get(format!(
            "{base}/channels/{channel_id}/messages?since=0&limit=10"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let root = g["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == root_id)
        .unwrap();
    assert_eq!(root["reactions"].as_array().unwrap().len(), 50);

    // --- read markers -----------------------------------------------------------
    // No read yet: the channel list shows the full unread state.
    let g: serde_json::Value = client
        .get(format!("{base}/channels"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ch = g["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == channel_id)
        .unwrap()
        .clone();
    assert_eq!(ch["last_message_seq"], 2);
    assert_eq!(ch["last_read_seq"], 0);
    assert_eq!(ch["unread_count"], 2);
    assert_eq!(
        ch["thread_reply_count"], 1,
        "thread replies among unread messages are counted"
    );

    // Advance the watermark.
    let r = client
        .post(format!("{base}/channels/{channel_id}/read"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "last_read_seq": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["last_read_seq"],
        2
    );

    // Monotonic: a LOWER seq is accepted by the endpoint but never moves the
    // watermark backwards.
    let r = client
        .post(format!("{base}/channels/{channel_id}/read"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "last_read_seq": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "stale read is accepted, not an error");
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["last_read_seq"],
        2,
        "watermark did not move backwards"
    );

    // Negative seq -> 400.
    let e = client
        .post(format!("{base}/channels/{channel_id}/read"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "last_read_seq": -1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400);

    // Now fully read: unread_count drops to 0.
    let g: serde_json::Value = client
        .get(format!("{base}/channels"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ch = g["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == channel_id)
        .unwrap();
    assert_eq!(ch["last_read_seq"], 2);
    assert_eq!(ch["unread_count"], 0);
    assert_eq!(ch["thread_reply_count"], 0);

    // Non-member cannot read-mark (second user, not in this channel).
    let email2 = format!("c4-{}@example.com", Uuid::new_v4());
    let (access2, _, _) = register(&client, &base, &email2, "correct-horse-9")
        .await
        .unwrap();
    let e = client
        .post(format!("{base}/channels/{channel_id}/read"))
        .bearer_auth(&access2)
        .json(&serde_json::json!({ "last_read_seq": 2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 403, "non-members cannot set read markers");
    it_common::drop_test_db(&pg).await;
}

/// User directory: GET /users lists the registered user when authenticated
/// (the web shell resolves message authors against it) and 401s otherwise.
#[tokio::test]
async fn users_directory() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let email = format!("dir-{}@example.com", Uuid::new_v4());
    let (access, _, user) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register succeeds");
    let my_id = user["id"].as_str().unwrap().to_string();

    let unauth = client.get(format!("{base}/users")).send().await.unwrap();
    assert_eq!(unauth.status(), 401, "directory requires auth");

    let v: serde_json::Value = client
        .get(format!("{base}/users"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let users = v["users"].as_array().unwrap();
    let mine = users
        .iter()
        .find(|u| u["id"].as_str() == Some(my_id.as_str()))
        .expect("directory contains the requesting user");
    assert_eq!(
        mine["display_name"], "It User",
        "directory carries display names"
    );
    it_common::drop_test_db(&pg).await;
}

/// C5: file attachments — sha256 dedup, message attachment linkage,
/// streaming download (both credential paths), and the size cap.
#[tokio::test]
async fn c5_files_upload_dedup_and_messages() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");

    // Per-test content dir under the OS temp dir (unique, cleaned up at the
    // end): the server derives the on-disk layout from sha256 beneath it.
    let files_dir = std::env::temp_dir().join(format!("deck-c5-{}", Uuid::new_v4()));
    let dir_str = files_dir.to_str().expect("temp dir is utf-8").to_string();
    let server = match Server::spawn_with_env(
        &pg,
        &[
            ("DECK_FILES_DIR", dir_str.as_str()),
            ("DECK_MAX_UPLOAD_MB", "1"),
        ],
    )
    .await
    {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();
    // Pool for the size-cap override (see the cap section below).
    let pool = sqlx::PgPool::connect(&pg).await.expect("pool for settings");

    let email = format!("c5-{}@example.com", Uuid::new_v4());
    let (access, _, _) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register succeeds");
    let ch_name = format!("c5-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": ch_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Upload helper: builds a multipart/form-data body by hand (the server
    // reads part name + bytes, so no mime/feature guessing) and POSTs it.
    let upload = |data: Vec<u8>, name: Option<String>, ctype: Option<String>| {
        let (boundary, base, client, access) = (
            "deck-test-boundary",
            base.clone(),
            client.clone(),
            access.clone(),
        );
        async move {
            let mut parts: Vec<(&str, Option<&str>, Vec<u8>)> = vec![("file", None, data)];
            let name_bytes = name.map(|n| n.into_bytes());
            let ctype_bytes = ctype.map(|c| c.into_bytes());
            if let Some(n) = &name_bytes {
                parts.push(("name", None, n.clone()));
            }
            if let Some(c) = &ctype_bytes {
                parts.push(("content_type", None, c.clone()));
            }
            let mut buf = Vec::new();
            for (pname, ptype, pdata) in &parts {
                buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
                buf.extend_from_slice(
                    format!("Content-Disposition: form-data; name=\"{pname}\"\r\n").as_bytes(),
                );
                if let Some(ct) = ptype {
                    buf.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
                }
                buf.extend_from_slice(b"\r\n");
                buf.extend_from_slice(pdata);
                buf.extend_from_slice(b"\r\n");
            }
            buf.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            client
                .post(format!("{base}/files"))
                .bearer_auth(&access)
                .header(
                    "Content-Type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(buf)
                .send()
                .await
                .expect("upload request completes")
        }
    };

    // --- upload + dedup ---------------------------------------------------------
    let payload: Vec<u8> = (0..1024u32).map(|i| (i % 251) as u8).collect();

    let r = upload(
        payload.clone(),
        Some("../../evil.pdf".to_string()),
        Some("IMAGE/PDF".to_string()),
    )
    .await;
    assert_eq!(r.status(), 201, "first upload creates the file");
    let f1 = r.json::<serde_json::Value>().await.unwrap()["file"].clone();
    let file_id = f1["id"].as_str().unwrap().to_string();
    assert_eq!(f1["name"], "evil.pdf", "traversal parts are stripped");
    assert_eq!(f1["content_type"], "image/pdf", "normalized to lowercase");
    assert_eq!(f1["size"], 1024);
    assert_eq!(f1["url"], format!("/files/{file_id}"));

    // Same bytes again: dedup hit (200, same id) — content written once.
    let r = upload(payload.clone(), None, None).await;
    assert_eq!(r.status(), 200, "identical content is a dedup hit");
    let f2 = r.json::<serde_json::Value>().await.unwrap()["file"].clone();
    assert_eq!(f2["id"], file_id, "dedup returns the existing row");
    assert_eq!(
        count_files_under(&files_dir),
        1,
        "one content object on disk"
    );

    // --- message with attachments -------------------------------------------------
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "with attachment", "file_ids": [file_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "message with a valid file_id is accepted");
    let m = r.json::<serde_json::Value>().await.unwrap()["message"].clone();
    let files = m["files"].as_array().expect("message json carries files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["id"], file_id);
    assert_eq!(files[0]["url"], format!("/files/{file_id}"));
    assert_eq!(files[0]["name"], "evil.pdf");
    assert_eq!(files[0]["size"], 1024);
    assert_eq!(files[0]["content_type"], "image/pdf");

    // A plain message still serializes an empty files array.
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "plain" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    assert!(
        r.json::<serde_json::Value>().await.unwrap()["message"]["files"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Unknown file_id -> 404 (checked in the message transaction).
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "ghost", "file_ids": [Uuid::new_v4().to_string()] }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 404, "unknown file_id rejected");

    // More than 10 attachments -> 400.
    let many: Vec<String> = (0..11).map(|_| Uuid::new_v4().to_string()).collect();
    let e = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "body": "too many", "file_ids": many }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "11 attachments rejected");

    // --- download ------------------------------------------------------------------
    let r = client
        .get(format!("{base}/files/{file_id}"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/pdf"),
        "content type round-trips"
    );
    assert_eq!(
        r.headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok()),
        Some("1024"),
    );
    assert!(
        r.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .contains("private"),
        "private cache (session-scoped content)"
    );
    let bytes = r.bytes().await.unwrap().to_vec();
    assert_eq!(bytes, payload, "served bytes identical to the upload");

    // The <img> path: session credential as a query parameter (the same
    // credential the WS endpoint accepts) — <img> cannot set headers.
    let r = client
        .get(format!("{base}/files/{file_id}?access_token={access}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "query-param credential accepted for media");

    // No credentials at all -> 401; unknown id -> 404.
    let r = client
        .get(format!("{base}/files/{file_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "download requires a session credential");
    let r = client
        .get(format!("{base}/files/{}", Uuid::new_v4()))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "missing file 404s");

    // --- size cap --------------------------------------------------------------------
    // Cap is 1 MiB on this server: one byte over is rejected mid-stream, with
    // no partial row (insert happens only after a full stream) and no stray
    // content object or temp file on disk.
    //
    // The cap is the company-settings row (the C6 runtime override); the
    // env value is only the fallback for when the row is missing — and the
    // migration always seeds the row. So the test sets it through the row.
    sqlx::query("UPDATE company_settings SET max_upload_mb = 1 WHERE id = 1")
        .execute(&pool)
        .await
        .expect("cap row set");
    let over: Vec<u8> = vec![7u8; 1024 * 1024 + 1];
    let r = upload(over, None, None).await;
    assert_eq!(r.status(), 413, "oversized upload rejected");
    assert_eq!(
        count_files_under(&files_dir),
        1,
        "413 leaves the disk layout untouched"
    );

    drop(server);
    // Clean up the per-test content dir.
    let _ = std::fs::remove_dir_all(&files_dir);
    it_common::drop_test_db(&pg).await;
}

// ── C6: notifications + admin console ──────────────────────────────────────

/// C6: an @mention lands exactly one notifications row + one user-lane WS
/// event for the mentioned member; the sender's socket and inbox stay clean.
#[tokio::test]
async fn c6_mention_notification_targets_only() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (access_a, _, user_a) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "AliceIt",
    )
    .await
    .expect("A registers");
    assert_eq!(user_a["display_name"], "AliceIt");
    let (access_b, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "BobIt",
    )
    .await
    .expect("B registers");

    let ch_name = format!("c6-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "name": ch_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "channel created");
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let j = client
        .post(format!("{base}/channels/{channel_id}/join"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap();
    assert_eq!(j.status(), 204, "B joins the channel");

    let mut ws_a = ws_connect(&base, Some(&access_a)).await.expect("A ws");
    ws_send(
        &mut ws_a,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws_a).await.unwrap()["type"], "join_ok");
    let mut ws_b = ws_connect(&base, Some(&access_b)).await.expect("B ws");
    ws_send(
        &mut ws_b,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws_b).await.unwrap()["type"], "join_ok");

    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "body": "@BobIt heads up" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let message_id = r.json::<serde_json::Value>().await.unwrap()["message"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // B's socket: the user-lane notification (the channel message envelope
    // arrives first and is skipped).
    let n = ws_recv_typed(&mut ws_b, &["notification"])
        .await
        .expect("B receives a user-lane notification");
    assert_eq!(n["body"]["kind"], "mention");
    assert_eq!(n["body"]["message_id"], message_id);
    assert_eq!(n["body"]["channel_id"], channel_id);
    assert_eq!(n["body"]["sender_display_name"], "AliceIt");
    assert_eq!(n["body"]["preview"], "@BobIt heads up");
    assert_eq!(n["seq"], 0, "user-lane events are ephemeral (no seq)");

    // A's socket: the message envelope yes, a notification no.
    let frames_a = ws_read_many(&mut ws_a, 5, Duration::from_secs(1)).await;
    assert!(
        frames_a.iter().any(|f| f["type"] == "message"),
        "A still receives the channel message: {frames_a:?}"
    );
    assert!(
        !frames_a.iter().any(|f| f["type"] == "notification"),
        "the sender must not notify itself: {frames_a:?}"
    );

    // Inboxes: B has one unread mention row (with the channel name), A zero.
    let inbox_b: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox_b["unread_total"], 1, "B has one unread: {inbox_b}");
    assert_eq!(inbox_b["items"][0]["kind"], "mention");
    assert_eq!(inbox_b["items"][0]["channel_name"], ch_name);
    assert_eq!(inbox_b["items"][0]["message_id"], message_id);
    assert_eq!(inbox_b["items"][0]["preview"], "@BobIt heads up");
    let notification_id = inbox_b["items"][0]["id"].as_u64().unwrap();

    let inbox_a: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox_a["unread_total"], 0, "A has nothing: {inbox_a}");

    // Mark-by-ids -> unread_total drops and read_at is set.
    let m = client
        .post(format!("{base}/me/notifications/read"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({ "ids": [notification_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(m.status(), 204);
    let inbox_b2: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox_b2["unread_total"], 0, "mark read clears the count");
    assert!(
        inbox_b2["items"][0]["read_at"].is_string(),
        "read_at is set: {inbox_b2}"
    );
    it_common::drop_test_db(&pg).await;
}

/// C6: @channel reaches every member EXCEPT DND users (manual override) and
/// members whose per-channel level is 'never'.
#[tokio::test]
async fn c6_all_mention_dnd_and_level_gates() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (access_a, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "AliceIt",
    )
    .await
    .expect("A registers");
    let (access_b, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "BobIt",
    )
    .await
    .expect("B registers");
    let (access_c, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "CarolIt",
    )
    .await
    .expect("C registers");

    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "name": format!("c6-{}", Uuid::new_v4()) }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for tok in [&access_b, &access_c] {
        let j = client
            .post(format!("{base}/channels/{channel_id}/join"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(j.status(), 204, "member joins");
    }

    // B: manual DND for the next hour (epoch ms). C: channel level 'never'.
    let dnd_until = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_millis() as i64
        + 3_600_000;
    let r = client
        .put(format!("{base}/me/settings"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({
            "dnd_override_until": dnd_until,
            "dnd_daily_start": null,
            "dnd_daily_end": null,
            "email_digest": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "B sets a manual DND override");
    let r = client
        .put(format!("{base}/channels/{channel_id}/notify"))
        .bearer_auth(&access_c)
        .json(&serde_json::json!({ "level": "never" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "C sets level never");
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["level"],
        "never"
    );

    let mut ws_b = ws_connect(&base, Some(&access_b)).await.expect("B ws");
    ws_send(
        &mut ws_b,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws_b).await.unwrap()["type"], "join_ok");
    let mut ws_c = ws_connect(&base, Some(&access_c)).await.expect("C ws");
    ws_send(
        &mut ws_c,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws_c).await.unwrap()["type"], "join_ok");

    // @channel with B in DND and C at 'never': nobody is notified.
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "body": "@channel hello all" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let frames_b = ws_read_many(&mut ws_b, 5, Duration::from_secs(1)).await;
    assert!(
        !frames_b.iter().any(|f| f["type"] == "notification"),
        "DND silences everything: {frames_b:?}"
    );
    let frames_c = ws_read_many(&mut ws_c, 5, Duration::from_secs(1)).await;
    assert!(
        !frames_c.iter().any(|f| f["type"] == "notification"),
        "level 'never' suppresses: {frames_c:?}"
    );
    for (tok, who) in [(&access_b, "B"), (&access_c, "C")] {
        let inbox: serde_json::Value = client
            .get(format!("{base}/me/notifications"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(inbox["unread_total"], 0, "{who} inbox stays empty: {inbox}");
    }

    // C switches back to 'always': @channel reaches C, still not B (DND).
    let r = client
        .put(format!("{base}/channels/{channel_id}/notify"))
        .bearer_auth(&access_c)
        .json(&serde_json::json!({ "level": "always" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "body": "@channel round two" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let n = ws_recv_typed(&mut ws_c, &["notification"])
        .await
        .expect("C is notified at level 'always'");
    assert_eq!(n["body"]["kind"], "all");
    let frames_b2 = ws_read_many(&mut ws_b, 5, Duration::from_secs(1)).await;
    assert!(
        !frames_b2.iter().any(|f| f["type"] == "notification"),
        "DND still silences B: {frames_b2:?}"
    );
    let inbox_c: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_c)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        inbox_c["unread_total"], 1,
        "C has the @channel row: {inbox_c}"
    );
    it_common::drop_test_db(&pg).await;
}

/// C6: settings validation (HH:MM), @here routing, and mark-all-read.
#[tokio::test]
async fn c6_settings_validation_and_mark_all_read() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (access_a, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "AliceIt",
    )
    .await
    .expect("A registers");
    let (access_b, _, _) = register_as(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "BobIt",
    )
    .await
    .expect("B registers");

    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "name": format!("c6-{}", Uuid::new_v4()) }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let j = client
        .post(format!("{base}/channels/{channel_id}/join"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap();
    assert_eq!(j.status(), 204);

    // Validation: out-of-range HH:MM -> 400, in-range -> echoed back.
    let bad = client
        .put(format!("{base}/me/settings"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({
            "dnd_daily_start": "25:00",
            "dnd_daily_end": null,
            "dnd_override_until": null,
            "email_digest": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400, "out-of-range HH:MM rejected");
    let ok = client
        .put(format!("{base}/me/settings"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({
            "dnd_daily_start": "22:30",
            "dnd_daily_end": "06:30",
            "dnd_override_until": null,
            "email_digest": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200, "valid window accepted");
    let s: serde_json::Value = ok.json().await.unwrap();
    assert_eq!(s["dnd_daily_start"], "22:30");
    assert_eq!(s["dnd_daily_end"], "06:30");
    let g: serde_json::Value = client
        .get(format!("{base}/me/settings"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["dnd_daily_start"], "22:30");
    assert_eq!(g["dnd_daily_end"], "06:30");
    assert_eq!(g["email_digest"], true, "digest defaults on");
    // Clear the window again so the @here below cannot land inside a DND
    // hour (CI server time is arbitrary).
    let r = client
        .put(format!("{base}/me/settings"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({
            "dnd_daily_start": null,
            "dnd_daily_end": null,
            "dnd_override_until": null,
            "email_digest": null
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // @here: B is the only other member and gets a 'here' row.
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&access_a)
        .json(&serde_json::json!({ "body": "@here check this" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let inbox_b: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox_b["unread_total"], 1, "B has the @here row: {inbox_b}");
    assert_eq!(inbox_b["items"][0]["kind"], "here");

    // Mark all read -> the count drops and read_at is set.
    let m = client
        .post(format!("{base}/me/notifications/read"))
        .bearer_auth(&access_b)
        .json(&serde_json::json!({ "all": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(m.status(), 204);
    let inbox_b2: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&access_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbox_b2["unread_total"], 0);
    assert!(
        inbox_b2["items"][0]["read_at"].is_string(),
        "read_at is set: {inbox_b2}"
    );
    it_common::drop_test_db(&pg).await;
}

/// C6: the admin console — bootstrap role, endpoint gating, invite +
/// temp-password flow with forced change, team creation, and the
/// last-active-admin guard.
#[tokio::test]
async fn c6_admin_console_flows() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let admin_email = format!("c6-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (admin_access, _, admin_user) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("bootstrap admin registers");
    assert_eq!(
        admin_user["role"], "admin",
        "DECK_ADMIN_EMAIL registers as admin"
    );
    let (member_access, _, member_user) = register(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
    )
    .await
    .expect("member registers");
    assert_eq!(member_user["role"], "member");
    let admin_id = admin_user["id"].as_str().unwrap().to_string();
    let member_id = member_user["id"].as_str().unwrap().to_string();

    // Gating: non-admins get 403 on /admin.
    let r = client
        .get(format!("{base}/admin/users"))
        .bearer_auth(&member_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "members cannot touch /admin");

    // User search.
    let r = client
        .get(format!("{base}/admin/users?q=it"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let list: serde_json::Value = r.json().await.unwrap();
    let users = list["users"].as_array().unwrap();
    assert!(
        users.iter().any(|u| u["id"] == member_id),
        "search finds the member: {list}"
    );

    // Registration gate: closed -> 403, reopened -> works.
    let r = client
        .put(format!("{base}/admin/settings"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "registration_open": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["registration_open"],
        false
    );
    let r = client
        .post(format!("{base}/auth/register"))
        .json(&serde_json::json!({
            "email": format!("c6-{}@example.com", Uuid::new_v4()),
            "password": "correct-horse-9",
            "display_name": "Gated"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "closed registration rejects signups");
    let r = client
        .put(format!("{base}/admin/settings"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "registration_open": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // Upload cap range validation.
    let r = client
        .put(format!("{base}/admin/settings"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "max_upload_mb": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "max_upload_mb below 1 rejected");

    // Invite -> temp password -> forced change -> old refresh dies.
    let invite_email = format!("c6-{}@example.com", Uuid::new_v4());
    let r = client
        .post(format!("{base}/admin/users"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "email": invite_email, "display_name": "Invited It" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "invite ok");
    let inv: serde_json::Value = r.json().await.unwrap();
    let temp_password = inv["temp_password"].as_str().unwrap().to_string();
    assert_eq!(
        temp_password.chars().count(),
        16,
        "temp password is 16 chars"
    );
    assert_eq!(inv["user"]["must_change_password"], true);
    assert_eq!(inv["user"]["email"], invite_email);
    let r = client
        .post(format!("{base}/admin/users"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "email": invite_email, "display_name": "Again" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "existing email conflicts");

    let l = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": invite_email, "password": temp_password }))
        .send()
        .await
        .unwrap();
    assert_eq!(l.status(), 200, "the temp password logs in");
    let l: serde_json::Value = l.json().await.unwrap();
    let inv_access = l["access_token"].as_str().unwrap().to_string();
    let inv_refresh = l["refresh_token"].as_str().unwrap().to_string();
    assert_eq!(
        l["user"]["must_change_password"], true,
        "forced change pending"
    );

    let r = client
        .post(format!("{base}/me/password"))
        .bearer_auth(&inv_access)
        .json(&serde_json::json!({
            "current_password": temp_password,
            "new_password": "correct-horse-9"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "password change ok");
    let r: serde_json::Value = r.json().await.unwrap();
    let inv_access2 = r["access_token"].as_str().unwrap().to_string();
    assert_eq!(r["user"]["must_change_password"], false, "flag cleared");

    let r = client
        .post(format!("{base}/me/password"))
        .bearer_auth(&inv_access2)
        .json(&serde_json::json!({
            "current_password": "definitely-wrong-9",
            "new_password": "correct-horse-9"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "wrong current password rejected");

    let r = client
        .post(format!("{base}/auth/refresh"))
        .json(&serde_json::json!({ "refresh_token": inv_refresh }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        401,
        "old refresh token rejected after password change"
    );

    let me = client
        .get(format!("{base}/me"))
        .bearer_auth(&inv_access2)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200, "the new access token works");
    assert_eq!(
        me.json::<serde_json::Value>().await.unwrap()["must_change_password"],
        false
    );

    // Teams: create, subset rule, duplicate name, unknown id, list.
    let team_name = format!("c6-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({
            "name": team_name,
            "member_ids": [admin_id, member_id],
            "admin_ids": [member_id]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "team created");
    let t: serde_json::Value = r.json().await.unwrap();
    assert_eq!(t["team"]["member_count"], 2);
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({
            "name": team_name,
            "member_ids": [admin_id],
            "admin_ids": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "duplicate team name conflicts");
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({
            "name": format!("c6-{}", Uuid::new_v4()),
            "member_ids": [admin_id],
            "admin_ids": [member_id]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "admin_ids must be a subset of member_ids");
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({
            "name": format!("c6-{}", Uuid::new_v4()),
            "member_ids": [Uuid::new_v4()],
            "admin_ids": []
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "unknown member id is a 404");
    let r = client
        .get(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let teams: serde_json::Value = r.json().await.unwrap();
    assert!(teams["teams"]
        .as_array()
        .unwrap()
        .iter()
        .any(|x| x["name"] == team_name));

    // Roles: the last active admin cannot be demoted; once a second admin
    // exists, both directions work.
    let r = client
        .post(format!("{base}/admin/users/{admin_id}/role"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "demoting the last active admin is blocked");
    let r = client
        .post(format!("{base}/admin/users/{member_id}/role"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "promote ok");
    // The unknown-role check must run while the caller is still an admin:
    // after the self-demotion below the caller is a member, and the admin
    // gate rejects the request with 403 before the role value is ever
    // validated (verified: a member caller gets 400 for a valid role too).
    let r = client
        .post(format!("{base}/admin/users/{member_id}/role"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "role": "owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown role rejected");
    let r = client
        .post(format!("{base}/admin/users/{admin_id}/role"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "demote ok once another admin exists");
    it_common::drop_test_db(&pg).await;
}

/// C6: deactivation kills logins, revokes the access token, and force-closes
/// live WS connections with 4403; enabling restores logins; the last active
/// admin cannot be deactivated.
#[tokio::test]
async fn c6_deactivate_revokes_and_closes_ws() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let admin_email = format!("c6-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (admin_access, _, admin_user) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("admin registers");
    let admin_id = admin_user["id"].as_str().unwrap().to_string();
    let (x_access, _, x_user) = register(
        &client,
        &base,
        &format!("c6-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
    )
    .await
    .expect("X registers");
    let x_id = x_user["id"].as_str().unwrap().to_string();
    let x_email = x_user["email"].as_str().unwrap().to_string();

    // X lives in a channel with a live WS connection.
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": format!("c6-{}", Uuid::new_v4()) }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let channel_id = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let j = client
        .post(format!("{base}/channels/{channel_id}/join"))
        .bearer_auth(&x_access)
        .send()
        .await
        .unwrap();
    assert_eq!(j.status(), 204, "X joins the channel");

    let mut ws_x = ws_connect(&base, Some(&x_access)).await.expect("X ws");
    ws_send(
        &mut ws_x,
        &serde_json::json!({ "type": "join", "channel_id": channel_id }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws_x).await.unwrap()["type"], "join_ok");

    let r = client
        .post(format!("{base}/admin/users/{x_id}/deactivate"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204, "deactivate ok");

    // The live WS is force-closed with 4403.
    let close_code = loop {
        let Some(Ok(frame)) = ws_x.next().await else {
            panic!("X ws ended without a Close frame");
        };
        if let tokio_tungstenite::tungstenite::Message::Close(f) = frame {
            break f.map(|c| u16::from(c.code));
        }
    };
    assert_eq!(
        close_code,
        Some(4403),
        "deactivated accounts are closed with 4403"
    );

    // Login and the access token are dead.
    let l = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": x_email, "password": "correct-horse-9" }))
        .send()
        .await
        .unwrap();
    assert_eq!(l.status(), 401, "disabled accounts cannot log in");
    let me = client
        .get(format!("{base}/me"))
        .bearer_auth(&x_access)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 401, "the access token is revoked");

    // Re-enable: logins work again.
    let r = client
        .post(format!("{base}/admin/users/{x_id}/enable"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204, "enable ok");
    let l = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": x_email, "password": "correct-horse-9" }))
        .send()
        .await
        .unwrap();
    assert_eq!(l.status(), 200, "enabled accounts can log in again");

    // The last active admin cannot be deactivated.
    let r = client
        .post(format!("{base}/admin/users/{admin_id}/deactivate"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "cannot deactivate the last active admin");
    it_common::drop_test_db(&pg).await;
}

/// C7a: with every SSO provider OFF (no DECK_OIDC_*/DECK_LDAP_*/DECK_SCIM_TOKEN
/// env), the SSO routes 404 (feature probing stays opaque) and
/// /auth/sso/methods reports only password.
#[tokio::test]
async fn c7a_sso_off_routes_and_methods() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // The methods probe: password always on, SSO providers off.
    let r = client
        .get(format!("{base}/auth/sso/methods"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["password"], true, "password login is always available");
    assert_eq!(v["oidc"], false, "OIDC off (no DECK_OIDC_ISSUER)");
    assert_eq!(v["ldap"], false, "LDAP off (no DECK_LDAP_URL)");

    // SSO routes 404 — not 403/500 — when the provider is disabled.
    let r = client
        .get(format!("{base}/auth/oidc/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "oidc/start is 404 with SSO off");
    let r = client
        .get(format!("{base}/auth/oidc/callback?code=x&state=y"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "oidc/callback is 404 with SSO off");
    let r = client
        .post(format!("{base}/auth/ldap/login"))
        .json(&serde_json::json!({ "user": "u", "password": "p" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "ldap/login is 404 with LDAP off");

    // SCIM off: the whole /scim tree 404s.
    let r = client
        .get(format!("{base}/scim/v2/Users"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "scim tree 404s without DECK_SCIM_TOKEN");
    it_common::drop_test_db(&pg).await;
}

/// C7a: the SCIM v2 Users lifecycle — create/list/get/dup-409/PATCH-
/// deactivate/DELETE (deactivate, never hard-delete) — plus the SSO methods
/// matrix with OIDC configured and the callback's unknown-state 400 (which
/// is checked BEFORE any provider contact, so a fake issuer is safe).
#[tokio::test]
async fn c7a_scim_lifecycle_and_oidc_guards() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    // SCIM on with a test-only token; OIDC "configured" with a well-formed
    // but unreachable issuer (validates startup; no request in this test
    // actually reaches the provider). LDAP stays off.
    let scim_token = "scim-test-token-00000000-0000-0000-0000-000000000000";
    let server = match Server::spawn_with_env(
        &pg,
        &[
            ("DECK_SCIM_TOKEN", scim_token),
            ("DECK_OIDC_ISSUER", "https://auth.example.com"),
            ("DECK_OIDC_CLIENT_ID", "deck-test-client"),
            ("DECK_OIDC_CLIENT_SECRET", "deck-test-secret"),
            (
                "DECK_OIDC_REDIRECT_URI",
                "https://deck.example.com/auth/oidc/callback",
            ),
        ],
    )
    .await
    {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();
    // Direct DB handle for row-level assertions (sso_provider, core
    // membership, disabled_at).
    let pool = sqlx::PgPool::connect(&pg)
        .await
        .expect("test pg url connects");

    // Methods matrix: oidc now on, ldap still off.
    let r = client
        .get(format!("{base}/auth/sso/methods"))
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["password"], true);
    assert_eq!(v["oidc"], true, "OIDC on when DECK_OIDC_ISSUER is set");
    assert_eq!(v["ldap"], false);

    // Unknown OIDC state -> 400 BEFORE any provider contact (no network).
    let r = client
        .get(format!("{base}/auth/oidc/callback?code=x&state=not-issued"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown/expired state is a 400");

    // SCIM auth: missing token and wrong token are 401s with the SCIM
    // error body (not the Deck API error shape).
    for (headers, label) in [
        (Vec::new(), "missing token"),
        (vec![("authorization", "Bearer wrong-token")], "wrong token"),
    ] {
        let r = client
            .get(format!("{base}/scim/v2/Users"))
            .headers(
                headers
                    .iter()
                    .fold(reqwest::header::HeaderMap::new(), |mut h, (k, v)| {
                        h.insert(
                            reqwest::header::HeaderName::from_static(k),
                            v.parse().unwrap(),
                        );
                        h
                    }),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 401, "{label} -> 401");
        let v: serde_json::Value = r.json().await.unwrap();
        assert_eq!(
            v["schemas"][0].as_str().unwrap(),
            "urn:ietf:params:scim:api:messages:2.0:Error",
            "{label}: SCIM error shape"
        );
        assert_eq!(v["status"].as_str().unwrap(), "401");
    }

    let scim = |req: reqwest::RequestBuilder| async move {
        req.header("Authorization", format!("Bearer {scim_token}"))
            .send()
            .await
            .unwrap()
    };

    // CREATE: 201 + Location + SCIM user body.
    let email = format!("c7a-scim-{}@example.com", Uuid::new_v4());
    let r = scim(
        client
            .post(format!("{base}/scim/v2/Users"))
            .json(&serde_json::json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:1.0:User"],
                "userName": email,
                "name": { "givenName": "Cathy", "familyName": "Provision" },
                "displayName": "Cathy Provision",
                "active": true
            })),
    )
    .await;
    assert_eq!(r.status(), 201, "scim create 201");
    let location = r
        .headers()
        .get("Location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let user: serde_json::Value = r.json().await.unwrap();
    let id = user["id"].as_str().unwrap().to_string();
    assert_eq!(
        location.as_deref(),
        Some(format!("/scim/v2/Users/{id}").as_str()),
        "Location header points at the new user"
    );
    assert_eq!(user["userName"].as_str().unwrap(), email.as_str());
    assert_eq!(user["active"], true);
    assert_eq!(user["meta"]["resourceType"].as_str().unwrap(), "User");
    assert_eq!(user["deckRole"].as_str().unwrap(), "member", "default role");

    // Row level: sso_provider='scim', a Deck-generated subject, and the
    // user is a member of the company-wide 'general' channel (the existing
    // core-membership helper).
    let (provider, subject): (String, Option<String>) = sqlx::query_as(
        "SELECT sso_provider, sso_subject FROM users WHERE lower(email) = lower($1)",
    )
    .bind(&email)
    .fetch_one(&pool)
    .await
    .expect("scim row exists");
    assert_eq!(provider, "scim");
    assert!(subject.is_some(), "sso_subject is a Deck-generated uuid");
    let membership: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_members cm
         JOIN channels c ON c.id = cm.channel_id
         WHERE c.team_id IS NULL AND c.name = 'general'
           AND cm.user_id = (SELECT id FROM users WHERE lower(email) = lower($1))",
    )
    .bind(&email)
    .fetch_one(&pool)
    .await
    .expect("membership count");
    assert_eq!(membership, 1, "core membership in 'general'");

    // LIST: the new user appears; totalResults >= 1.
    let r = scim(client.get(format!("{base}/scim/v2/Users"))).await;
    assert_eq!(r.status(), 200);
    let list: serde_json::Value = r.json().await.unwrap();
    assert_eq!(
        list["schemas"][0].as_str().unwrap(),
        "urn:ietf:params:scim:schemas:core:1.0:ListResponse"
    );
    assert!(list["totalResults"].as_u64().unwrap() >= 1);
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["id"] == id),
        "created user is in the list"
    );

    // GET by id.
    let r = scim(client.get(format!("{base}/scim/v2/Users/{id}"))).await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["userName"],
        email
    );

    // DUPLICATE email -> 409 SCIM uniquenessViolation.
    let r = scim(
        client
            .post(format!("{base}/scim/v2/Users"))
            .json(&serde_json::json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:1.0:User"],
                "userName": email,
                "displayName": "Duplicate"
            })),
    )
    .await;
    assert_eq!(r.status(), 409, "dup email is 409");
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["scimType"].as_str().unwrap(), "uniquenessViolation");

    // PATCH active=false -> deactivate (disabled_at + login 401).
    let r = scim(
        client
            .patch(format!("{base}/scim/v2/Users/{id}"))
            .json(&serde_json::json!({
                "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
                "ops": [{ "op": "replace", "path": "active", "value": false }]
            })),
    )
    .await;
    assert_eq!(r.status(), 200, "patch active=false");
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["active"], false);
    let l = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": email, "password": "whatever-99" }))
        .send()
        .await
        .unwrap();
    assert_eq!(l.status(), 401, "deactivated account cannot log in");
    let disabled: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT disabled_at FROM users WHERE lower(email) = lower($1)")
            .bind(&email)
            .fetch_one(&pool)
            .await
            .expect("row");
    assert!(disabled.is_some(), "disabled_at is stamped");

    // DELETE -> 204 and the row STAYS (deactivated; never hard-deleted).
    let r = scim(client.delete(format!("{base}/scim/v2/Users/{id}"))).await;
    assert_eq!(r.status(), 204, "scim delete 204");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE lower(email) = lower($1)")
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("row count");
    assert_eq!(rows, 1, "SCIM DELETE must not hard-delete the row");
    let r = scim(client.get(format!("{base}/scim/v2/Users/{id}"))).await;
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["active"], false, "still deactivated after DELETE");

    // Sanity: PATCH active=true re-enables (the SCIM enable path).
    let r = scim(
        client
            .patch(format!("{base}/scim/v2/Users/{id}"))
            .json(&serde_json::json!({
                "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"],
                "ops": [{ "op": "replace", "path": "active", "value": true }]
            })),
    )
    .await;
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["active"], true, "re-enabled");
    it_common::drop_test_db(&pg).await;
}

/// Count rows of a single message by id (C7b retention assertions).
async fn message_count(pool: &sqlx::PgPool, msg_id: &str) -> i64 {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE id = $1")
        .bind(msg_id)
        .fetch_one(pool)
        .await
        .expect("message count");
    n
}

/// Count regular files under `dir` recursively (including .tmp).
fn count_files_under(dir: &std::path::Path) -> u64 {
    let mut n = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            if e.path().is_dir() {
                stack.push(e.path());
            } else {
                n += 1;
            }
        }
    }
    n
}

/// Minimal RFC4180 row parser for the C7b export test. The export output
/// is produced by this very server (and the test data's meta contains no
/// newlines), so a single-line, well-formed row is guaranteed — this is a
/// round-trip check of csv_field, not a general CSV parser.
fn parse_csv_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    quoted = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            quoted = true;
        } else if c == ',' {
            cells.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    cells.push(cur);
    cells
}

/// C7b: audit log + retention.
///
/// Audit: register / login / login_failed (both flavors — unknown email
/// leaves actor_id NULL with the attempted email, wrong password carries
/// the known actor) / invite write points; GET /admin/audit action filter
/// + keyset pagination (cursor + non-overlapping pages); CSV export header,
/// row count, and RFC4180 quoting of a meta value containing a comma.
/// Retention: a 1-day policy + three backdated messages purges exactly the
/// old one (reaction + attachment link cascade, file blob preserved) and
/// writes retention.purged; NULL policy is a no-op (keep-forever default).
#[tokio::test]
async fn c7b_audit_log_and_retention() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    // The audit flows below (invite, settings, audit list/export) require a
    // real admin — bootstrap the admin via DECK_ADMIN_EMAIL.
    let admin_email = format!("c7b-admin-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();
    // Direct DB handle for row-level assertions (audit_events, messages,
    // reactions, files, company_settings).
    let pool = sqlx::PgPool::connect(&pg)
        .await
        .expect("test pg url connects");

    // ── audit write points ─────────────────────────────────────────────
    let (access, _refresh, admin_user) =
        register(&client, &base, &admin_email, "c7b-admin-pass-01")
            .await
            .expect("admin register");
    let admin_id: Uuid = admin_user["id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .expect("admin id is a uuid");

    // Wrong password on the (existing) account -> login_failed with the
    // known actor.
    let r = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": admin_email, "password": "wrong-c7b-pass-01" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // Unknown email -> login_failed with actor_id NULL and the attempted
    // email recorded.
    let phantom_email = format!("c7b-phantom-{}@example.com", Uuid::new_v4());
    let r = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": phantom_email, "password": "wrong-c7b-pass-01" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // Correct login -> auth.login.
    let r = client
        .post(format!("{base}/auth/login"))
        .json(&serde_json::json!({ "email": admin_email, "password": "c7b-admin-pass-01" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "admin login 200");

    // All three auth write points landed (the failed-unknown row carries
    // the attempted email with actor_id NULL).
    let (n_register, n_login, n_failed_known, n_failed_unknown): (i64, i64, i64, i64) =
        sqlx::query_as(
            "SELECT
               (SELECT count(*) FROM audit_events WHERE action='auth.register' AND actor_id=$1),
               (SELECT count(*) FROM audit_events WHERE action='auth.login' AND actor_id=$1),
               (SELECT count(*) FROM audit_events WHERE action='auth.login_failed' AND actor_id=$1),
               (SELECT count(*) FROM audit_events WHERE action='auth.login_failed'
                  AND actor_email=$2 AND actor_id IS NULL)",
        )
        .bind(admin_id)
        .bind(&phantom_email)
        .fetch_one(&pool)
        .await
        .expect("auth audit counts");
    assert!(n_register >= 1, "auth.register row exists");
    assert!(n_login >= 1, "auth.login row exists");
    assert!(
        n_failed_known >= 1,
        "wrong-password login_failed row exists"
    );
    assert!(
        n_failed_unknown >= 1,
        "unknown-email login_failed row exists with actor_id NULL"
    );

    // Invite -> admin.user_invited with target + meta {email, role}.
    let member_email = format!("c7b-member-{}@example.com", Uuid::new_v4());
    let r = client
        .post(format!("{base}/admin/users"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "email": member_email, "display_name": "C7b Member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "invite 200");
    let v: serde_json::Value = r.json().await.unwrap();
    let invited_id: Uuid = v["user"]["id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .expect("invited id is a uuid");
    let (meta, ttype, tid): (serde_json::Value, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT meta, target_type, target_id FROM audit_events
             WHERE action='admin.user_invited' AND actor_id=$1 AND target_id=$2
             ORDER BY id DESC LIMIT 1",
    )
    .bind(admin_id)
    .bind(invited_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("invite audit row");
    assert_eq!(ttype.as_deref(), Some("user"));
    assert_eq!(tid.as_deref(), Some(invited_id.to_string().as_str()));
    assert_eq!(
        meta["email"], member_email,
        "meta carries the invited email"
    );
    assert_eq!(meta["role"].as_str(), Some("member"));

    // Non-admin access is 403.
    let outsider_email = format!("c7b-outside-{}@example.com", Uuid::new_v4());
    let (outsider_access, _, _) = register(&client, &base, &outsider_email, "c7b-outside-pass-01")
        .await
        .expect("outsider register");
    let r = client
        .get(format!("{base}/admin/audit"))
        .bearer_auth(&outsider_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "non-admin audit access is 403");

    // ── list: filters + keyset pagination ─────────────────────────────
    // This admin has exactly four rows so far (register, wrong-password
    // login_failed, login, user_invited) — the unknown-email failure has a
    // NULL actor and stays out of actor-scoped queries.
    let r = client
        .get(format!("{base}/admin/audit?actor_id={admin_id}&limit=50"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    let items: Vec<&serde_json::Value> =
        v["items"].as_array().expect("items array").iter().collect();
    assert_eq!(items.len(), 4, "four audit rows for this admin");
    for action in [
        "auth.register",
        "auth.login",
        "auth.login_failed",
        "admin.user_invited",
    ] {
        assert!(
            items.iter().any(|e| e["action"] == action),
            "{action} present"
        );
    }
    // id DESC order, and no cursor for a short page.
    for w in items.windows(2) {
        assert!(
            w[0]["id"].as_i64().unwrap() > w[1]["id"].as_i64().unwrap(),
            "rows ordered by id DESC"
        );
    }
    assert!(v["next_before_id"].is_null(), "short page -> no cursor");

    // Action filter (combined with the actor scope).
    let r = client
        .get(format!(
            "{base}/admin/audit?action=auth.login&actor_id={admin_id}&limit=50"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    let filtered: Vec<&serde_json::Value> =
        v["items"].as_array().expect("items array").iter().collect();
    assert!(!filtered.is_empty(), "action filter matches rows");
    for it in &filtered {
        assert_eq!(it["action"].as_str(), Some("auth.login"));
        assert_eq!(it["actor_id"].as_str(), Some(admin_id.to_string().as_str()));
    }

    // Keyset pagination: two pages of 2 must not overlap and must cover
    // all four rows.
    let r = client
        .get(format!("{base}/admin/audit?actor_id={admin_id}&limit=2"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    let page1: Vec<i64> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(page1.len(), 2);
    let cursor: i64 = v["next_before_id"].as_i64().expect("full page -> cursor");
    assert_eq!(cursor, *page1.last().unwrap(), "cursor = last item id");
    let r = client
        .get(format!(
            "{base}/admin/audit?actor_id={admin_id}&limit=2&before_id={cursor}"
        ))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    let page2: Vec<i64> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_i64().unwrap())
        .collect();
    assert_eq!(page2.len(), 2);
    assert!(v["next_before_id"].is_null(), "final page -> no cursor");
    for a in &page1 {
        assert!(!page2.contains(a), "pages do not overlap");
        assert!(a > page2.first().unwrap(), "page 2 is strictly older");
    }

    // ── CSV export ─────────────────────────────────────────────────────
    // A settings change touching two fields gives meta `{"fields":[...]}`
    // with a comma — exercising the RFC4180 quoting path. registration_open
    // is left alone so parallel tests can register freely; both touched
    // fields are restored afterwards.
    let orig_mb: i32 =
        sqlx::query_scalar("SELECT max_upload_mb FROM company_settings WHERE id = 1")
            .fetch_one(&pool)
            .await
            .expect("settings row");
    let r = client
        .put(format!("{base}/admin/settings"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "max_upload_mb": 42, "retention_days": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "settings PUT 200");

    let n_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE actor_id = $1")
        .bind(admin_id)
        .fetch_one(&pool)
        .await
        .expect("export row count");
    let r = client
        .get(format!("{base}/admin/audit/export?actor_id={admin_id}"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let ct = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .expect("content-type")
        .to_str()
        .unwrap();
    assert!(ct.starts_with("text/csv"), "csv content type, got {ct}");
    let csv: String = r.text().await.unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("id,created_at,actor_source,actor_email,action,target_type,target_id,meta"),
        "exact header line"
    );
    assert_eq!(
        lines.len(),
        n_rows as usize + 1,
        "header + one row per audit event"
    );
    // The settings row's meta contains a comma (and quote chars), so the
    // RAW line must carry it RFC4180-quoted: wrapped in quotes with inner
    // quotes doubled. `parse_csv_row` has already stripped that escaping
    // from `cells`, so the quoting is checked against the raw line.
    let settings_line = lines
        .iter()
        .find(|l| l.contains("admin.settings_changed"))
        .expect("settings row in export");
    let cells = parse_csv_row(settings_line);
    assert_eq!(cells.len(), 8, "8 columns on the settings row");
    let meta_cell = &cells[7];
    let raw_quoted = format!("\"{}\"", meta_cell.replace('"', "\"\""));
    assert!(
        settings_line.contains(&raw_quoted),
        "comma-bearing meta must be quoted in the raw line, got: {settings_line}"
    );
    let meta_val: serde_json::Value =
        serde_json::from_str(meta_cell).expect("meta cell is compact JSON");
    let fields: Vec<&str> = meta_val["fields"]
        .as_array()
        .expect("fields array")
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(fields.contains(&"max_upload_mb"));
    assert!(fields.contains(&"retention_days"));

    // ── retention sweep ────────────────────────────────────────────────
    // A private channel of our own: other tests' 'general' traffic (and
    // vice versa) is untouched.
    let channel_id: Uuid = sqlx::query_scalar(
        "INSERT INTO channels (name, is_private) VALUES ($1, true) RETURNING id",
    )
    .bind(format!("c7b-retention-{}", Uuid::new_v4().as_simple()))
    .fetch_one(&pool)
    .await
    .expect("retention channel");
    // Three backdated messages (now-2d / now-1h / now) with distinct seqs.
    // Timestamps are computed in Rust — SQL expressions cannot ride in a
    // bound parameter.
    let old_id = Uuid::new_v4().simple().to_string();
    let mid_id = Uuid::new_v4().simple().to_string();
    let new_id = Uuid::new_v4().simple().to_string();
    let now = chrono::Utc::now();
    for (id, seq, ts) in [
        (&old_id, 1i64, now - chrono::TimeDelta::days(2)),
        (&mid_id, 2i64, now - chrono::TimeDelta::hours(1)),
        (&new_id, 3i64, now),
    ] {
        sqlx::query(
            "INSERT INTO messages (id, channel_id, seq, user_id, body, created_at)
             VALUES ($1, $2, $3, $4, 'c7b retention probe', $5)",
        )
        .bind(id)
        .bind(channel_id)
        .bind(seq)
        .bind(admin_id)
        .bind(ts)
        .execute(&pool)
        .await
        .expect("probe message insert");
    }
    // A reaction on the old message (must cascade) and an attached file
    // blob (must survive — the dedup store is preserved).
    sqlx::query("INSERT INTO reactions (message_id, emoji, user_id) VALUES ($1, '👍', $2)")
        .bind(&old_id)
        .bind(admin_id)
        .execute(&pool)
        .await
        .expect("reaction insert");
    let file_id: Uuid = sqlx::query_scalar(
        "INSERT INTO files (sha256, size, content_type, uploaded_by, name)
         VALUES ($1, 10, 'text/plain', $2, 'c7b-probe.txt') RETURNING id",
    )
    .bind(format!("c7bprobe{}", Uuid::new_v4().simple()))
    .bind(admin_id)
    .fetch_one(&pool)
    .await
    .expect("file insert");
    sqlx::query("INSERT INTO message_files (message_id, file_id, position) VALUES ($1, $2, 0)")
        .bind(&old_id)
        .bind(file_id)
        .execute(&pool)
        .await
        .expect("attachment link insert");

    // 1-day policy (set above): exactly the 2-day-old message goes.
    let purged = deck_server::retention::retention_sweep(&pool).await;
    assert_eq!(purged, Some(1), "sweep purges exactly the old message");

    assert_eq!(message_count(&pool, &old_id).await, 0, "old message purged");
    assert_eq!(
        message_count(&pool, &mid_id).await,
        1,
        "1h-old message kept"
    );
    assert_eq!(message_count(&pool, &new_id).await, 1, "fresh message kept");
    let (n_reactions, n_links, n_blobs): (i64, i64, i64) = sqlx::query_as(
        "SELECT
           (SELECT count(*) FROM reactions WHERE message_id = $1),
           (SELECT count(*) FROM message_files WHERE message_id = $1),
           (SELECT count(*) FROM files WHERE id = $2)",
    )
    .bind(&old_id)
    .bind(file_id)
    .fetch_one(&pool)
    .await
    .expect("cascade counts");
    assert_eq!(n_reactions, 0, "reaction on the purged message cascaded");
    assert_eq!(n_links, 0, "attachment link cascaded");
    assert_eq!(n_blobs, 1, "file blob is preserved (dedup store)");

    // retention.purged audit row (system actor, count + policy in meta).
    let (purge_meta, purge_src): (serde_json::Value, String) = sqlx::query_as(
        "SELECT meta, actor_source FROM audit_events
             WHERE action='retention.purged' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("retention.purged row");
    assert_eq!(purge_src, "system");
    assert_eq!(purge_meta["count"], 1);
    assert_eq!(purge_meta["retention_days"], 1);

    // Restore the shared settings row, then confirm NULL = no-op.
    sqlx::query(
        "UPDATE company_settings SET retention_days = NULL, max_upload_mb = $1 WHERE id = 1",
    )
    .bind(orig_mb)
    .execute(&pool)
    .await
    .expect("settings restore");
    assert_eq!(
        deck_server::retention::retention_sweep(&pool).await,
        None,
        "NULL policy (keep-forever default) is a no-op"
    );
    it_common::drop_test_db(&pg).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// C8a: feature/bug request queue
// ─────────────────────────────────────────────────────────────────────────────

/// C8a: feature/bug request queue — create + validation, seed-channel
/// membership (register auto-join and the migration backfill), upvote
/// toggling, the per-user open-request cap, admin triage (transitions,
/// terminal states, assignees), audit rows, requester notifications
/// (bell row + live WS user-lane frame), and the digest section.
#[tokio::test]
async fn c8a_request_queue() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let pool = sqlx::PgPool::connect(&pg)
        .await
        .expect("direct pool for row assertions");
    let admin_email = format!("c8a-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // Bootstrap admin + two members. Registration auto-joins both seed
    // channels (#general and #feature-requests).
    let (admin_access, _, admin_user) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("bootstrap admin registers");
    assert_eq!(
        admin_user["role"], "admin",
        "DECK_ADMIN_EMAIL registers as admin"
    );
    let admin_id: Uuid = admin_user["id"].as_str().unwrap().parse().unwrap();
    let (a_access, _, a_user) = register_as(
        &client,
        &base,
        &format!("c8a-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "It A",
    )
    .await
    .expect("A registers");
    let a_id: Uuid = a_user["id"].as_str().unwrap().parse().unwrap();
    let (b_access, _, b_user) = register_as(
        &client,
        &base,
        &format!("c8a-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "It B",
    )
    .await
    .expect("B registers");
    let b_id: Uuid = b_user["id"].as_str().unwrap().parse().unwrap();

    // ── seed channel: register-time auto-join ───────────────────────────────
    let fr_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM channels WHERE name = 'feature-requests' AND team_id IS NULL",
    )
    .fetch_one(&pool)
    .await
    .expect("the seed channel exists after migrate");
    for (uid, who) in [(admin_id, "admin"), (a_id, "A"), (b_id, "B")] {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM channel_members WHERE channel_id = $1 AND user_id = $2",
        )
        .bind(fr_id)
        .bind(uid)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 1, "{who} auto-joined #feature-requests on registration");
    }

    // ── migration backfill: pre-existing 'general' members ──────────────────
    // Simulate a pre-C8a user (direct SQL insert, 'general' member only),
    // then run the 0011 backfill statement verbatim — the same one the
    // migrate path ran at startup for databases created before this chunk —
    // and assert it granted #feature-requests.
    let legacy_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash)
         VALUES ($1, $2, 'Legacy It', 'not-a-real-hash-never-logged-in')
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(legacy_id)
    .bind(format!("c8a-legacy-{}@example.com", legacy_id.as_simple()))
    .execute(&pool)
    .await
    .expect("legacy user insert");
    sqlx::query(
        "INSERT INTO channel_members (channel_id, user_id)
         SELECT gc.id, $1 FROM channels gc
         WHERE gc.name = 'general' AND gc.team_id IS NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(legacy_id)
    .execute(&pool)
    .await
    .expect("legacy general membership");
    // The 0011 backfill, re-run here (NOT EXISTS makes it idempotent).
    sqlx::query(
        "INSERT INTO channel_members (channel_id, user_id)
         SELECT fr.id, g.user_id
         FROM channels fr
         CROSS JOIN (
           SELECT cm.user_id
           FROM channel_members cm
           JOIN channels gc ON gc.id = cm.channel_id
           WHERE gc.name = 'general'
         ) g
         WHERE fr.name = 'feature-requests'
           AND fr.team_id IS NULL
           AND NOT EXISTS (
             SELECT 1 FROM channel_members x
             WHERE x.channel_id = fr.id AND x.user_id = g.user_id)",
    )
    .execute(&pool)
    .await
    .expect("backfill re-run");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_members WHERE channel_id = $1 AND user_id = $2",
    )
    .bind(fr_id)
    .bind(legacy_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        n, 1,
        "the backfill gave the legacy general member #feature-requests"
    );

    // ── create + validation ─────────────────────────────────────────────────
    let r = client
        .post(format!("{base}/requests"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({
            "title": "Dark mode",
            "body": "The UI is very bright.",
            "kind": "feature"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "a member can file a request");
    let created: serde_json::Value = r.json().await.unwrap();
    let req_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["status"], "pending");
    assert_eq!(created["vote_count"], 0);
    assert_eq!(created["viewer_voted"], false, "the creator has not voted");

    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM requests WHERE id = $1")
        .bind(&req_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1, "the row exists");

    // Audit: request.created with the requester as actor.
    let (actor_id, actor_source): (Option<Uuid>, String) = sqlx::query_as(
        "SELECT actor_id, actor_source FROM audit_events
         WHERE action = 'request.created' AND target_id = $1",
    )
    .bind(&req_id)
    .fetch_one(&pool)
    .await
    .expect("audit request.created row");
    assert_eq!(actor_id, Some(a_id));
    assert_eq!(actor_source, "user");

    // Validation: unknown kind -> 400; 201-char title -> 400.
    let r = client
        .post(format!("{base}/requests"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({ "title": "x", "kind": "epic" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown kind rejected");
    let r = client
        .post(format!("{base}/requests"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({ "title": "t".repeat(201) }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "201-char title rejected");

    // ── visible backlog: list + detail (any member) ─────────────────────────
    let r = client
        .get(format!("{base}/requests"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "members can read the backlog");
    let page: serde_json::Value = r.json().await.unwrap();
    let items = page["items"].as_array().unwrap();
    let mine = items
        .iter()
        .find(|it| it["id"] == req_id)
        .expect("the list contains the new request");
    assert_eq!(mine["vote_count"], 0);
    assert_eq!(mine["viewer_voted"], false, "B has not voted yet");

    // Kind filter.
    let r = client
        .get(format!("{base}/requests?kind=bug"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let page: serde_json::Value = r.json().await.unwrap();
    assert!(
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|it| it["kind"] == "bug"),
        "kind filter only returns bugs"
    );

    // Unknown id -> 404.
    let r = client
        .get(format!("{base}/requests/00000000000000000000000000"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "unknown request id 404s");

    // ── upvotes: toggle ──────────────────────────────────────────────────────
    let r = client
        .patch(format!("{base}/requests/{req_id}/vote"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["voted"], true, "first PATCH casts the vote");
    assert_eq!(v["vote_count"], 1);

    let r = client
        .get(format!("{base}/requests/{req_id}"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let one: serde_json::Value = r.json().await.unwrap();
    assert_eq!(one["viewer_voted"], true, "B's own vote is visible to B");
    assert_eq!(one["vote_count"], 1);

    // Toggle off, then on again (one vote stays for the digest below).
    let r = client
        .patch(format!("{base}/requests/{req_id}/vote"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["voted"], false, "second PATCH retracts the vote");
    assert_eq!(v["vote_count"], 0);
    let r = client
        .patch(format!("{base}/requests/{req_id}/vote"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["vote_count"], 1, "third PATCH re-casts it");

    // Voting an unknown request 404s.
    let r = client
        .patch(format!("{base}/requests/00000000000000000000000000/vote"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "voting an unknown request 404s");

    // ── per-user open-request cap ────────────────────────────────────────────
    // A has one open request; file four more (five total), then the sixth
    // must be a 409.
    let mut a_open = vec![req_id.clone()];
    for i in 2..=5 {
        let r = client
            .post(format!("{base}/requests"))
            .bearer_auth(&a_access)
            .json(&serde_json::json!({ "title": format!("A open request {i}") }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 201, "open request {i}/5 accepted");
        let v: serde_json::Value = r.json().await.unwrap();
        a_open.push(v["id"].as_str().unwrap().to_string());
    }
    let r = client
        .post(format!("{base}/requests"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({ "title": "one too many" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "the sixth open request is rejected");
    let err: serde_json::Value = r.json().await.unwrap();
    assert!(
        err["error"].as_str().unwrap().contains("5 open requests"),
        "the error names the cap: {err}"
    );

    // ── admin triage ─────────────────────────────────────────────────────────
    // Members cannot triage.
    let r = client
        .patch(format!("{base}/requests/{req_id}"))
        .bearer_auth(&b_access)
        .json(&serde_json::json!({ "status": "accepted" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "members cannot triage");

    let r = client
        .get(format!("{base}/requests/{req_id}"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let before: serde_json::Value = r.json().await.unwrap();
    // now() is microsecond-resolution transaction start; give the clock room
    // to advance between the two reads.
    tokio::time::sleep(Duration::from_millis(10)).await;

    // Admin: pending -> accepted, with B assigned.
    let r = client
        .patch(format!("{base}/requests/{req_id}"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "status": "accepted", "assignee_id": b_id.to_string() }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let acc: serde_json::Value = r.json().await.unwrap();
    assert_eq!(acc["status"], "accepted");
    assert_eq!(acc["assignee_id"], b_id.to_string());
    assert_eq!(
        acc["assignee_name"], "It B",
        "assignee name is joined for the card"
    );
    assert_ne!(
        acc["updated_at"], before["updated_at"],
        "updated_at advances on triage"
    );

    // Audit: request.triaged with the admin as actor and from/to in meta.
    let (actor_id, meta): (Option<Uuid>, serde_json::Value) = sqlx::query_as(
        "SELECT actor_id, meta FROM audit_events
         WHERE action = 'request.triaged' AND target_id = $1
         ORDER BY id DESC LIMIT 1",
    )
    .bind(&req_id)
    .fetch_one(&pool)
    .await
    .expect("audit request.triaged row");
    assert_eq!(actor_id, Some(admin_id), "the admin actor is recorded");
    assert_eq!(meta["from"], "pending");
    assert_eq!(meta["to"], "accepted");

    // The requester got a bell row for the create AND the triage.
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notifications
         WHERE user_id = $1 AND kind = 'request_update'",
    )
    .bind(a_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        n >= 2,
        "create + triage each notify the requester (got {n})"
    );

    // The bell rows link to the card (the web jumps to the board from it):
    // the newest request_update row points at this request.
    let (notif_request_id,): (Option<String>,) = sqlx::query_as(
        "SELECT request_id FROM notifications
         WHERE user_id = $1 AND kind = 'request_update'
         ORDER BY id DESC LIMIT 1",
    )
    .bind(a_id)
    .fetch_one(&pool)
    .await
    .expect("newest bell row exists");
    assert_eq!(
        notif_request_id,
        Some(req_id.clone()),
        "the newest bell row links to the updated card"
    );

    // ── terminal states ──────────────────────────────────────────────────────
    // accepted -> done stamps closed_at and stores the reason.
    let r = client
        .patch(format!("{base}/requests/{req_id}"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "status": "done", "close_reason": "shipped" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let done: serde_json::Value = r.json().await.unwrap();
    assert_eq!(done["status"], "done");
    assert!(
        done["closed_at"].is_string(),
        "closed_at is stamped on done"
    );
    assert_eq!(done["close_reason"], "shipped");

    // Leaving a terminal state is impossible.
    let r = client
        .patch(format!("{base}/requests/{req_id}"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "status": "accepted" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 409, "done is terminal");
    let err: serde_json::Value = r.json().await.unwrap();
    assert!(
        err["error"].as_str().unwrap().contains("terminal"),
        "the 409 explains why: {err}"
    );

    // ── live WS event (user lane) ────────────────────────────────────────────
    // A connects, the admin moves one of A's other open requests, and A
    // receives the request_update frame — the same event as the bell row
    // (the frame carries the notification id).
    let mut a_ws = ws_connect(&base, Some(&a_access)).await.expect("A's ws");
    let target = a_open[1].clone(); // one of A's other pending requests
    let r = client
        .patch(format!("{base}/requests/{target}"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "status": "in_progress" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let frame = ws_recv_typed(&mut a_ws, &["request_update"])
        .await
        .expect("A receives the live request_update frame");
    assert_eq!(frame["body"]["id"], target);
    assert_eq!(frame["body"]["status"], "in_progress");
    assert_eq!(frame["body"]["requester_id"], a_id.to_string());
    assert!(
        frame["body"]["notification_id"].is_i64(),
        "the frame carries the bell row id"
    );

    // ── digest section (pure fn, called directly) ────────────────────────────
    let now = chrono::Utc::now();
    let (subject, body) = deck_server::digest::build_digest(
        "It A",
        &[],
        &[
            deck_server::digest::DigestRequest {
                kind: "feature".into(),
                votes: 1,
                title: "Dark mode".into(),
                body: "The UI is very bright.".into(),
                created_at: now,
            },
            deck_server::digest::DigestRequest {
                kind: "bug".into(),
                votes: 3,
                title: "Crash on export".into(),
                body: String::new(),
                created_at: now,
            },
        ],
    );
    assert_eq!(subject, "0 new notifications on Deck");
    assert!(body.contains("Feature requests (top open by upvotes):"));
    let idx_bug = body.find("Crash on export").expect("bug listed");
    let idx_dark = body.find("Dark mode").expect("feature listed");
    assert!(idx_bug < idx_dark, "higher-voted request ranks first");
    assert!(body.contains("- [3] Crash on export (#bug)"));
    assert!(body.contains("- [1] Dark mode — The UI is very bright. (#feature)"));
    it_common::drop_test_db(&pg).await;
}

/// C8b: channel export (JSON/Markdown, member-gated, 50k cap) + channel
/// pins (admin-managed, audited) + per-user bookmarks / saved items
/// (private, unaudited). Fresh channel per run (uuid name) so message
/// counts are exact; 'general' is shared, so bookmark assertions there
/// scope to the message ids created in THIS run.
#[tokio::test]
async fn c8b_export_pins_bookmarks() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let pool = sqlx::PgPool::connect(&pg)
        .await
        .expect("direct pool for row assertions");
    let admin_email = format!("c8b-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (admin_access, _, admin_user) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("bootstrap admin registers");
    assert_eq!(admin_user["role"], "admin");
    let admin_id: Uuid = admin_user["id"].as_str().unwrap().parse().unwrap();
    let (a_access, _, a_user) = register_as(
        &client,
        &base,
        &format!("c8b-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "It A",
    )
    .await
    .expect("A registers");
    let a_id: Uuid = a_user["id"].as_str().unwrap().parse().unwrap();
    let (b_access, _, b_user) = register_as(
        &client,
        &base,
        &format!("c8b-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "It B",
    )
    .await
    .expect("B registers");
    let _b_id: Uuid = b_user["id"].as_str().unwrap().parse().unwrap();

    // ── fresh channel: admin creates, A joins, B does NOT join ──────────
    let ch_name = format!("c8b-{}", Uuid::new_v4().as_simple());
    let r = client
        .post(format!("{base}/admin/channels"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": ch_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "admin creates the channel");
    let ch: serde_json::Value = r.json().await.unwrap();
    let channel_id: Uuid = ch["channel"]["id"].as_str().unwrap().parse().unwrap();

    let r = client
        .post(format!("{base}/channels/{channel_id}/join"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204, "A joins the channel");

    let body_text = "C8b export probe";
    let r = client
        .post(format!("{base}/channels/{channel_id}/messages"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({ "body": body_text }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "A posts the only message");
    let msg: serde_json::Value = r.json().await.unwrap();
    // POST /messages wraps the created message in {"message": ...}.
    let message_id = msg["message"]["id"].as_str().unwrap().to_string();

    // ── export: non-member 403 (ensure_member convention) ───────────────
    let r = client
        .get(format!("{base}/channels/{channel_id}/export?format=json"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "a non-member cannot export");

    // Unknown channel -> 404 (the other half of the convention).
    let r = client
        .get(format!(
            "{base}/channels/00000000-0000-0000-0000-000000000000/export"
        ))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "unknown channel 404s");

    // Bad format -> 400.
    let r = client
        .get(format!("{base}/channels/{channel_id}/export?format=csv"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "unknown format rejected");

    // ── export: JSON ─────────────────────────────────────────────────────
    let r = client
        .get(format!("{base}/channels/{channel_id}/export?format=json"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "a member can export");
    let ct = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        ct.starts_with("application/json"),
        "json content-type: {ct}"
    );
    let cd = r
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        cd.contains("attachment") && cd.contains(&format!("filename=\"{ch_name}.json\"")),
        "download filename: {cd}"
    );
    let doc: serde_json::Value = r.json().await.unwrap();
    assert_eq!(doc["channel"]["name"], ch_name);
    assert!(
        doc["channel"]["team_name"].is_null(),
        "company channel has no team"
    );
    assert_eq!(doc["message_count"], 1, "the fresh channel has exactly one");
    assert_eq!(doc["messages"][0]["id"], message_id);
    assert_eq!(doc["messages"][0]["body"], body_text);
    assert_eq!(doc["messages"][0]["user_id"], a_id.to_string());
    assert!(doc["exported_at"].is_string());

    // Audit: channel.exported with the exporter as actor + format/count meta.
    let (actor_id, meta): (Option<Uuid>, serde_json::Value) = sqlx::query_as(
        "SELECT actor_id, meta FROM audit_events
         WHERE action = 'channel.exported' AND target_id = $1
         ORDER BY id DESC LIMIT 1",
    )
    .bind(channel_id.to_string())
    .fetch_one(&pool)
    .await
    .expect("audit channel.exported row");
    assert_eq!(actor_id, Some(a_id), "the exporter is the actor");
    assert_eq!(meta["format"], "json");
    assert_eq!(meta["count"], 1);

    // ── export: Markdown ─────────────────────────────────────────────────
    let r = client
        .get(format!(
            "{base}/channels/{channel_id}/export?format=markdown"
        ))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "a member can export markdown");
    let ct = r
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("text/markdown"), "md content-type: {ct}");
    let md = r.text().await.unwrap();
    // Company channel: no team prefix in the header.
    assert!(
        md.starts_with(&format!("# #{ch_name} — exported ")),
        "md header: {md:?}"
    );
    assert!(md.contains("It A"), "md carries the author name");
    assert!(
        md.contains(&format!("> {body_text}")),
        "md carries the body line"
    );
    // A plain message has no attachments/reactions/thread sub-lines.
    assert!(!md.contains("> attachments:"));
    assert!(!md.contains("> reactions:"));
    assert!(!md.contains("> thread:"));

    // ── pins: admin write, member read, audited ─────────────────────────
    // Non-admin pin -> 403.
    let r = client
        .post(format!("{base}/channels/{channel_id}/pins/{message_id}"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403, "a non-admin cannot pin");

    // Message not in the channel -> 404 (use a message from 'general').
    let general_id: Uuid =
        sqlx::query_scalar("SELECT id FROM channels WHERE name = 'general' AND team_id IS NULL")
            .fetch_one(&pool)
            .await
            .expect("general exists");
    let r = client
        .post(format!("{base}/channels/{general_id}/messages"))
        .bearer_auth(&b_access)
        .json(&serde_json::json!({ "body": "c8b general message" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "B posts in general");
    let gmsg: serde_json::Value = r.json().await.unwrap();
    let general_msg_id = gmsg["message"]["id"].as_str().unwrap().to_string();
    let r = client
        .post(format!(
            "{base}/channels/{channel_id}/pins/{general_msg_id}"
        ))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "pinning a foreign message 404s");

    // Bogus message id -> 404 as well.
    let r = client
        .post(format!(
            "{base}/channels/{channel_id}/pins/01J5NOTAREALMESSAGEID0000000"
        ))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "bogus message id 404s");

    // Admin pin -> 201 with the pin body.
    let r = client
        .post(format!("{base}/channels/{channel_id}/pins/{message_id}"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "admin pins");
    let pin: serde_json::Value = r.json().await.unwrap();
    assert_eq!(pin["message_id"], message_id);
    assert_eq!(pin["created_by"], admin_id.to_string());

    // Re-pin -> 200 idempotent, same body.
    let r = client
        .post(format!("{base}/channels/{channel_id}/pins/{message_id}"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "re-pin is idempotent 200");
    let pin2: serde_json::Value = r.json().await.unwrap();
    assert_eq!(pin2["message_id"], pin["message_id"]);
    assert_eq!(pin2["created_by"], pin["created_by"]);

    // Member read: A lists the pin; the list carries no message body.
    let r = client
        .get(format!("{base}/channels/{channel_id}/pins"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "members can read the pin list");
    let v: serde_json::Value = r.json().await.unwrap();
    assert_eq!(v["pins"].as_array().unwrap().len(), 1);
    assert_eq!(v["pins"][0]["message_id"], message_id);
    assert!(
        v["pins"][0].get("body").is_none(),
        "the pin list deliberately carries no bodies"
    );

    // Audit: message.pinned with the admin as actor (exactly one row — the
    // idempotent re-pin appends no second transition row).
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events
         WHERE action = 'message.pinned' AND target_id = $1",
    )
    .bind(&message_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 1, "exactly one pinned audit row (re-pin is a no-op)");
    let (actor_id,): (Option<Uuid>,) = sqlx::query_as(
        "SELECT actor_id FROM audit_events
         WHERE action = 'message.pinned' AND target_id = $1",
    )
    .bind(&message_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(actor_id, Some(admin_id));

    // Unpin -> 204; list empty; unpin again -> 404.
    let r = client
        .delete(format!("{base}/channels/{channel_id}/pins/{message_id}"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204, "admin unpins");
    let r = client
        .get(format!("{base}/channels/{channel_id}/pins"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    let v: serde_json::Value = r.json().await.unwrap();
    assert!(
        v["pins"].as_array().unwrap().is_empty(),
        "unpin empties the list"
    );
    let r = client
        .delete(format!("{base}/channels/{channel_id}/pins/{message_id}"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "unpinning an unpinned message 404s");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events
         WHERE action = 'message.unpinned' AND target_id = $1",
    )
    .bind(&message_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 1, "the unpin audit row exists");

    // ── bookmarks: per-user, private, idempotent ─────────────────────────
    // Non-member bookmark -> 403 (B is not in the fresh channel).
    let r = client
        .post(format!("{base}/me/bookmarks"))
        .bearer_auth(&b_access)
        .json(&serde_json::json!({
            "channel_id": channel_id,
            "message_id": message_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        403,
        "a non-member cannot bookmark in the channel"
    );

    // A bookmarks the message (201) then again (200 idempotent).
    let r = client
        .post(format!("{base}/me/bookmarks"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({
            "channel_id": channel_id,
            "message_id": message_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "A saves the message");
    let r = client
        .post(format!("{base}/me/bookmarks"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({
            "channel_id": channel_id,
            "message_id": message_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "re-save is idempotent 200");

    // A's saved list: exactly the one item, with channel + message-lite.
    let r = client
        .get(format!("{base}/me/saved?limit=50"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let page: serde_json::Value = r.json().await.unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "A has exactly one saved item");
    assert_eq!(items[0]["channel"]["name"], ch_name);
    assert_eq!(items[0]["message"]["id"], message_id);
    assert_eq!(items[0]["message"]["body"], body_text);
    assert_eq!(items[0]["message"]["author"], "It A");
    assert!(items[0]["saved_at"].is_string());
    assert!(page["next_before"].is_null(), "a short page has no cursor");

    // B bookmarks the general message: isolation — B's list has only B's.
    let r = client
        .post(format!("{base}/me/bookmarks"))
        .bearer_auth(&b_access)
        .json(&serde_json::json!({
            "channel_id": general_id,
            "message_id": general_msg_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "B saves the general message");
    let r = client
        .get(format!("{base}/me/saved"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let page: serde_json::Value = r.json().await.unwrap();
    let b_items = page["items"].as_array().unwrap();
    assert_eq!(b_items.len(), 1, "B sees only B's saved item");
    assert_eq!(b_items[0]["channel"]["name"], "general");
    assert_eq!(b_items[0]["message"]["id"], general_msg_id);

    // A's list is untouched by B's save (per-user isolation).
    let r = client
        .get(format!("{base}/me/saved"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    let page: serde_json::Value = r.json().await.unwrap();
    assert_eq!(
        page["items"].as_array().unwrap().len(),
        1,
        "A still has one"
    );

    // Bogus message in channel -> 404.
    let r = client
        .post(format!("{base}/me/bookmarks"))
        .bearer_auth(&a_access)
        .json(&serde_json::json!({
            "channel_id": channel_id,
            "message_id": "01J5NOTAREALMESSAGEID0000000"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "bookmarking a foreign message 404s");

    // B unbookmarks -> 204 -> B's list empty; again -> 404.
    let r = client
        .delete(format!(
            "{base}/me/bookmarks?channel_id={general_id}&message_id={general_msg_id}"
        ))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204, "B removes the bookmark");
    let r = client
        .get(format!("{base}/me/saved"))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    let page: serde_json::Value = r.json().await.unwrap();
    assert!(
        page["items"].as_array().unwrap().is_empty(),
        "B's list is empty"
    );
    let r = client
        .delete(format!(
            "{base}/me/bookmarks?channel_id={general_id}&message_id={general_msg_id}"
        ))
        .bearer_auth(&b_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "removing a missing bookmark 404s");

    // Bookmarks are private: no audit rows were written for the saves —
    // the invariant is that the target_type 'bookmark' never appears.
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE target_type = 'bookmark'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(n, 0, "bookmarks write no audit rows");

    // ── export after pin/unpin/bookmark churn: no coupling ──────────────
    let r = client
        .get(format!("{base}/channels/{channel_id}/export?format=json"))
        .bearer_auth(&a_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "export still works after churn");
    let doc: serde_json::Value = r.json().await.unwrap();
    assert_eq!(
        doc["message_count"], 1,
        "history is unchanged by pins/bookmarks"
    );
    it_common::drop_test_db(&pg).await;
}

// ─────────────────────────────────────────────────────────────────────────────
// C9: bot API — identity, incoming webhook, /remind
// ─────────────────────────────────────────────────────────────────────────────

/// C9: the full bot API pass. An admin creates a bot identity (a `users`
/// row flagged `is_bot` with a placeholder `.local` email and a one-time
/// `deckbot_` webhook token); the webhook posts as the bot into a channel
/// the bot is NOT a member of (the send-path membership bypass) and
/// broadcasts a plain message envelope with no notification rows; `/remind`
/// schedules without posting a channel message; the exported sweep posts the
/// due reminder AS THE USER and drops the one whose author left the channel;
/// revocation kills the token.
#[tokio::test]
async fn c9_bot_api_and_reminders() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let pool = sqlx::PgPool::connect(&pg)
        .await
        .expect("direct pool for row assertions");
    let admin_email = format!("c9-{}@example.com", Uuid::new_v4());
    let server = match Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)]).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // --- identities: bootstrap admin + a regular human -----------------------
    let (admin_access, _, _) = register(&client, &base, &admin_email, "correct-horse-9")
        .await
        .expect("bootstrap admin registers");
    // Single-word display name so the bot mention text below WOULD have
    // matched the mention router had a bot post been routed through it.
    let (human_access, _, human_user) = register_as(
        &client,
        &base,
        &format!("c9-{}@example.com", Uuid::new_v4()),
        "correct-horse-9",
        "ItC9User",
    )
    .await
    .expect("human registers");
    let human_id = human_user["id"].as_str().unwrap().to_string();
    let human_uuid = Uuid::parse_str(&human_id).expect("human id is a uuid");
    // Registration auto-joins the seeded company-wide 'general'.
    let general_id: Uuid =
        sqlx::query_scalar("SELECT id FROM channels WHERE team_id IS NULL AND name = 'general'")
            .fetch_one(&pool)
            .await
            .expect("seeded general channel");

    // --- bot creation (admin-gated) ------------------------------------------
    let no = client
        .post(format!("{base}/admin/bots"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "name": "sneaky" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no.status(), 403, "members cannot create bots");
    let no = client
        .get(format!("{base}/admin/bots"))
        .bearer_auth(&human_access)
        .send()
        .await
        .unwrap();
    assert_eq!(no.status(), 403, "members cannot list bots");

    let r = client
        .post(format!("{base}/admin/bots"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": "ci-test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "bot created");
    let created: serde_json::Value = r.json().await.unwrap();
    let bot_token_id = created["bot"]["id"].as_str().unwrap().to_string();
    let bot_user_id = created["bot"]["bot_user_id"].as_str().unwrap().to_string();
    let bot_user_uuid = Uuid::parse_str(&bot_user_id).expect("bot user id is a uuid");
    let token = created["token"].as_str().unwrap().to_string();
    assert!(
        token.starts_with("deckbot_") && token.len() == "deckbot_".len() + 64,
        "one-time token: deckbot_ + 64 hex chars, got len {}",
        token.len()
    );

    // The bot user row: is_bot, the reserved-TLD placeholder email (never a
    // real mailbox), and a core membership row — all from that one admin call.
    let (is_bot, email): (bool, String) =
        sqlx::query_as("SELECT is_bot, email FROM users WHERE id = $1")
            .bind(bot_user_uuid)
            .fetch_one(&pool)
            .await
            .expect("bot user row");
    assert!(is_bot, "bot user is flagged is_bot");
    assert_eq!(
        email, "bot-ci-test@bots.local",
        "placeholder email derived from the bot name"
    );
    let core: i64 = sqlx::query_scalar("SELECT count(*) FROM core_membership WHERE user_id = $1")
        .bind(bot_user_uuid)
        .fetch_one(&pool)
        .await
        .expect("core membership count");
    assert_eq!(core, 1, "bot user carries core membership");

    // Same name twice -> same placeholder email -> 409, not a 500.
    let dup = client
        .post(format!("{base}/admin/bots"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": "ci-test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), 409, "duplicate bot name conflicts");

    // --- incoming webhook ------------------------------------------------------
    let mut ws = ws_connect(&base, Some(&human_access))
        .await
        .expect("ws connects");
    ws_send(
        &mut ws,
        &serde_json::json!({ "type": "join", "channel_id": general_id.to_string() }),
    )
    .await
    .unwrap();
    assert_eq!(ws_recv_json(&mut ws).await.unwrap()["type"], "join_ok");

    // 'general' BY NAME: the bot has no channel_members row there, so a 201
    // proves the send-path membership bypass for bots.
    let r = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "channel": "general", "text": "build #42 passed" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "webhook post accepted");
    let post: serde_json::Value = r.json().await.unwrap();
    assert_eq!(post["channel_id"], general_id.to_string());
    let bot_msg_id = post["message_id"].as_str().unwrap().to_string();

    // The row is attributed to the bot user — no human session is involved.
    let (sender, body): (Uuid, String) =
        sqlx::query_as("SELECT user_id, body FROM messages WHERE id = $1")
            .bind(&bot_msg_id)
            .fetch_one(&pool)
            .await
            .expect("bot message row");
    assert_eq!(sender, bot_user_uuid, "posted AS the bot user");
    assert_eq!(body, "build #42 passed");

    // WS: a plain 'message' envelope (no new WS kind for bot posts).
    let env = ws_recv_typed(&mut ws, &["message"])
        .await
        .expect("bot post broadcast");
    assert_eq!(env["channel_id"], general_id.to_string());
    assert_eq!(env["body"]["id"], bot_msg_id);
    assert_eq!(env["body"]["user_id"], bot_user_id);
    assert_eq!(env["body"]["body"], "build #42 passed");

    // A bot mention does NOT notify: a CI bot notifying every build would
    // spam every member's inbox.
    let r = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&token)
        .json(
            &serde_json::json!({ "channel": general_id.to_string(), "text": "@ItC9User heads up" }),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "posting by channel id also works");
    let env = ws_recv_typed(&mut ws, &["message"])
        .await
        .expect("second bot post");
    assert_eq!(env["body"]["body"], "@ItC9User heads up");
    let inbox: serde_json::Value = client
        .get(format!("{base}/me/notifications"))
        .bearer_auth(&human_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        inbox["unread_total"], 0,
        "bot posts create no notification rows: {inbox}"
    );

    // Humans post exactly as before.
    let r = client
        .post(format!("{base}/channels/{general_id}/messages"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "body": "human says hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "human posting unaffected");
    let env = ws_recv_typed(&mut ws, &["message"])
        .await
        .expect("human post envelope");
    assert_eq!(env["body"]["body"], "human says hi");
    assert_eq!(env["body"]["user_id"], human_id);

    // Webhook failures: unknown channel 404, empty text 400, a human bearer
    // token 401 (prefix check, fast path), an unknown deckbot_ token 401
    // (hashed lookup miss).
    let e = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "channel": format!("nope-{}", Uuid::new_v4().as_simple()),
            "text": "hi"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 404, "unknown channel 404s");
    let e = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "channel": "general", "text": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "empty text 400s");
    let e = client
        .post(format!("{base}/bot/messages"))
        .header("Authorization", format!("Bearer {human_access}"))
        .json(&serde_json::json!({ "channel": "general", "text": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        e.status(),
        401,
        "a human bearer token is not a bot credential"
    );
    // Obviously-fake fixture token (never a realistic-looking one): passes
    // the deckbot_ prefix check, fails the hashed lookup.
    let fake = format!("deckbot_test{}", "f".repeat(62));
    let e = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&fake)
        .json(&serde_json::json!({ "channel": "general", "text": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 401, "unknown bot token 401s");

    // --- /remind ------------------------------------------------------------------
    let r = client
        .post(format!("{base}/channels/{general_id}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "/remind 15m ship it" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "/remind accepted");
    let rem: serde_json::Value = r.json().await.unwrap();
    assert_eq!(rem["ok"], true);
    assert_eq!(rem["text"], "ship it");
    let due: chrono::DateTime<chrono::Utc> = rem["due_at"]
        .as_str()
        .unwrap()
        .parse()
        .expect("due_at is RFC 3339");
    let delta = (due - chrono::Utc::now()).num_seconds();
    assert!(
        (895..=905).contains(&delta),
        "due_at ~ now + 15m, got {delta}s"
    );

    // Scheduling posts NO channel message (the web shows an ephemeral line
    // above the composer instead).
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE channel_id = $1 AND body = 'ship it'",
    )
    .bind(general_id)
    .fetch_one(&pool)
    .await
    .expect("no message on schedule");
    assert_eq!(n, 0, "no channel message when a reminder is set");
    let rem_id: String = sqlx::query_scalar(
        "SELECT id FROM reminders
         WHERE channel_id = $1 AND user_id = $2 AND text = 'ship it'
           AND posted_message_id IS NULL",
    )
    .bind(general_id)
    .bind(human_uuid)
    .fetch_one(&pool)
    .await
    .expect("reminder row exists, unposted");

    // Command failures: unknown command, bad usage, plain text.
    let e = client
        .post(format!("{base}/channels/{general_id}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "/deploy now" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "unknown command 400s");
    assert!(
        e.text().await.unwrap().contains("unknown command 'deploy'"),
        "the 400 names the offending command"
    );
    let e = client
        .post(format!("{base}/channels/{general_id}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "/remind 15m" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "missing reminder text 400s");
    assert!(
        e.text().await.unwrap().contains("usage: /remind"),
        "the 400 carries the usage line"
    );
    let e = client
        .post(format!("{base}/channels/{general_id}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "hello there" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 400, "plain text on the command route 400s");

    // Non-members cannot run commands (403 — same convention as posting).
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({ "name": format!("c9-{}", Uuid::new_v4()) }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "admin creates a second channel");
    let other_ch = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let e = client
        .post(format!("{base}/channels/{other_ch}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "/remind 5m nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 403, "non-members cannot run commands");

    // Drop-on-leave fixture: the human schedules in a team channel of
    // theirs, then leaves it — the due reminder must be dropped, not
    // posted. (The fixture MUST be a team channel: company-wide channels
    // cannot be left — leave is 409 for them, Slack-style.)
    let r = client
        .post(format!("{base}/admin/teams"))
        .bearer_auth(&admin_access)
        .json(&serde_json::json!({
            "name": format!("c9-team-{}", Uuid::new_v4()),
            "member_ids": [human_uuid]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "drop-fixture team created");
    let team_id = r.json::<serde_json::Value>().await.unwrap()["team"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({
            "name": format!("c9-{}", Uuid::new_v4()),
            "team_id": team_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let drop_ch: Uuid = r.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("channel id is a uuid");
    let r = client
        .post(format!("{base}/channels/{drop_ch}/commands"))
        .bearer_auth(&human_access)
        .json(&serde_json::json!({ "command": "/remind 5m drop check" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "remind in the creator's own channel");
    let drop_rem_id: String = sqlx::query_scalar(
        "SELECT id FROM reminders
         WHERE channel_id = $1 AND user_id = $2 AND text = 'drop check'
           AND posted_message_id IS NULL",
    )
    .bind(drop_ch)
    .bind(human_uuid)
    .fetch_one(&pool)
    .await
    .expect("drop-channel reminder row");
    let l = client
        .post(format!("{base}/channels/{drop_ch}/leave"))
        .bearer_auth(&human_access)
        .send()
        .await
        .unwrap();
    assert!(l.status().is_success(), "human leaves the channel");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM channel_members WHERE channel_id = $1 AND user_id = $2",
    )
    .bind(drop_ch)
    .bind(human_uuid)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(n, 0, "membership row gone");

    // --- sweep -----------------------------------------------------------------------
    // Make BOTH reminders due at once, then call the exported sweep directly.
    // (The spawned server runs the same sweep itself — first tick 10 s after
    // boot, then every 30 s — but its pool/hub are out of reach here; both
    // are the identical code path with the identical end state.)
    let updated: u64 = sqlx::query(
        "UPDATE reminders SET due_at = now() - interval '1 second' WHERE id IN ($1, $2)",
    )
    .bind(&rem_id)
    .bind(&drop_rem_id)
    .execute(&pool)
    .await
    .expect("backdate both reminders")
    .rows_affected();
    assert_eq!(updated, 2, "both reminders backdated");

    let hub = deck_server::hub::Hub::new();
    let posted = deck_server::bots::reminder_sweep(&pool, &hub).await;
    assert!(
        posted <= 1,
        "only the member reminder is postable, sweep reported {posted}"
    );
    // Wait for the terminal states: the general reminder stamped with a
    // message, the left-channel reminder deleted. (If one of the server's own
    // sweep ticks landed between the backdate and this call, it took both
    // rows — poll briefly so the test never races its own subject.)
    for _ in 0..50 {
        let stamped: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM reminders
             WHERE id = $1 AND posted_message_id IS NOT NULL",
        )
        .bind(&rem_id)
        .fetch_one(&pool)
        .await
        .expect("stamp check");
        let open: i64 = sqlx::query_scalar("SELECT count(*) FROM reminders WHERE id = $1")
            .bind(&drop_rem_id)
            .fetch_one(&pool)
            .await
            .expect("drop check");
        if stamped == 1 && open == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (msg_user, msg_channel, posted_msg, body2): (Uuid, Uuid, String, String) = sqlx::query_as(
        "SELECT r.user_id, r.channel_id, r.posted_message_id, m.body
             FROM reminders r JOIN messages m ON m.id = r.posted_message_id
             WHERE r.id = $1",
    )
    .bind(&rem_id)
    .fetch_one(&pool)
    .await
    .expect("the reminder was posted with a message row");
    assert_eq!(msg_user, human_uuid, "the reminder posts AS THE USER");
    assert_eq!(msg_channel, general_id, "into the channel it was set in");
    assert_eq!(body2, "ship it");
    if posted == 1 {
        // The direct sweep did the work: it posted exactly the one postable
        // reminder and deleted the other in the same transaction.
    } else {
        // posted == 0: the server's own tick won the millisecond race — the
        // join above still proves a sweep pass posted it (same code path).
    }
    assert!(
        !posted_msg.is_empty(),
        "the reminder row is stamped with the message id"
    );
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM reminders WHERE id = $1")
        .bind(&drop_rem_id)
        .fetch_one(&pool)
        .await
        .expect("drop check after sweep");
    assert_eq!(open, 0, "left-channel reminder dropped, not posted");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE body = 'drop check'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 0, "no message posted into a channel the user left");

    // --- admin list + revoke --------------------------------------------------------------
    let r = client
        .get(format!("{base}/admin/bots"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let list: serde_json::Value = r.json().await.unwrap();
    let bots = list["bots"].as_array().expect("bot list");
    let mine = bots
        .iter()
        .find(|b| b["id"] == bot_token_id)
        .expect("the created bot is listed");
    assert_eq!(mine["name"], "ci-test");
    assert_eq!(mine["bot_user"]["id"], bot_user_id);
    assert!(mine["bot_user"]["display_name"].is_string());
    assert!(mine["created_at"].is_string());
    assert!(mine["revoked_at"].is_null(), "active token: no revoked_at");
    // NO token material (plaintext or hash) ever leaves the list endpoint.
    for b in bots {
        assert!(
            b.get("token").is_none() && b.get("token_hash").is_none(),
            "token material in the list: {b}"
        );
    }

    let r = client
        .post(format!("{base}/admin/bots/{bot_token_id}/revoke"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "revoke ok");
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["revoked"],
        true,
        "first revoke is the real transition"
    );
    // Idempotent: re-revoking is a 200 no-op (a UI retry is safe) and does
    // not write a second audit row.
    let r = client
        .post(format!("{base}/admin/bots/{bot_token_id}/revoke"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "re-revoke is a 200 no-op");
    assert_eq!(
        r.json::<serde_json::Value>().await.unwrap()["revoked"],
        false,
        "no second transition"
    );
    // Unknown id -> 404.
    let e = client
        .post(format!("{base}/admin/bots/{}/revoke", Uuid::new_v4()))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 404, "unknown bot id 404s");

    // Revoked: the token is dead, and the list shows revoked_at.
    let e = client
        .post(format!("{base}/bot/messages"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "channel": "general", "text": "ghost" }))
        .send()
        .await
        .unwrap();
    assert_eq!(e.status(), 401, "revoked token is rejected");
    let list: serde_json::Value = client
        .get(format!("{base}/admin/bots"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mine = list["bots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["id"] == bot_token_id)
        .unwrap();
    assert!(mine["revoked_at"].is_string(), "revoked_at set: {mine}");
    it_common::drop_test_db(&pg).await;
}

// ── C10a: Web Push (VAPID) ─────────────────────────────────────────────────

/// C10a: generate a VAPID keypair IN-PROCESS (jwt-simple's ES256 = P-256,
/// the same crypto `web-push` signs with; jwt-simple is a regular
/// dependency of deck-server, so the test uses the real boot path's
/// parser). The private key is encoded exactly the way `deck vapid-gen`
/// prints it — base64url WITHOUT padding of the raw 32-byte scalar — and
/// the public key is the 65-byte uncompressed point, base64url.
///
/// The key is random per run and lives only in this test process —
/// nothing is written to disk or committed (public-repo rule: never
/// commit a real private key).
fn gen_vapid() -> (String, String) {
    use base64::Engine;
    use jwt_simple::prelude::{ECDSAP256PublicKeyLike, ES256KeyPair};

    let b64 = base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new().with_encode_padding(false),
    );
    let pair = ES256KeyPair::generate();
    let private = b64.encode(pair.to_bytes());
    let public = b64.encode(pair.public_key().public_key().to_bytes_uncompressed());
    (private, public)
}

/// Count a user's push_subscriptions rows straight from Postgres (the
/// server's upsert/delete behaviour is asserted against the DB, not just
/// the HTTP status).
async fn sub_count(pg: &str, user_id: &str) -> i64 {
    let pool = sqlx::postgres::PgPool::connect(pg)
        .await
        .expect("test: direct pool for row counts");
    // push_subscriptions.user_id is a UUID column — bind a parsed Uuid,
    // not a &str (postgres has no uuid = text operator).
    let uid = Uuid::parse_str(user_id).expect("user id is a uuid");
    sqlx::query_scalar("SELECT count(*)::int8 FROM push_subscriptions WHERE user_id = $1")
        .bind(uid)
        .fetch_one(&pool)
        .await
        .expect("test: count query")
}

/// Full subscription lifecycle with push ENABLED: public-key match,
/// 201-upsert, idempotent duplicate, https-only validation, 204 delete,
/// idempotent second delete, per-user isolation.
///
/// NOTE: end-to-end delivery to a REAL push service (Firefox/Mozilla or
/// Google's wpush endpoints) is NOT exercised in CI — it needs a live
/// push service and a real browser subscription. What IS covered here:
/// the REST contract + row management; the error classifier and payload
/// builder are unit-tested in `push.rs`.
#[tokio::test]
async fn push_subscription_lifecycle() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let (vapid_private, vapid_public) = gen_vapid();
    // example.com is the public-repo-safe placeholder domain.
    let extra_env = vec![
        ("DECK_VAPID_PRIVATE_KEY", vapid_private.as_str()),
        ("DECK_VAPID_SUBJECT", "mailto:push@example.com"),
    ];
    let server = match Server::spawn_with_env(&pg, &extra_env).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (access, _refresh, user) = register(
        &client,
        &base,
        // Unique per run (tests share one database) + example.com keeps
        // the file public-repo clean.
        &format!("push-{}@example.com", Uuid::new_v4()),
        "password1234",
    )
    .await
    .unwrap();
    let user_id = user["id"].as_str().unwrap().to_string();

    // 1. GET /me/vapid-public-key matches the in-process-generated key.
    let pk: serde_json::Value = client
        .get(format!("{base}/me/vapid-public-key"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        pk["public_key"].as_str().unwrap(),
        vapid_public,
        "served key must be the derived public key"
    );

    // 2. PUT a subscription -> 201 + one row.
    let endpoint = "https://push.example.com/wpush/v2/test-1";
    let sub_body = serde_json::json!({
        "endpoint": endpoint,
        "keys": {
            "p256dh": "BMbCWXx3M51zmDwp2tnVhRjLpZgGZueU3rT_9UvO",
            "auth": "aW50ZWdycmF0aW9uLXRlc3Q="
        }
    });
    let resp = client
        .put(format!("{base}/me/push-subscription"))
        .bearer_auth(&access)
        .header("User-Agent", "deck-push-it")
        .json(&sub_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "first PUT is 201");
    assert_eq!(sub_count(&pg, &user_id).await, 1);

    // 3. Duplicate PUT -> 201 again, STILL one row (upsert-on-rotate).
    let resp = client
        .put(format!("{base}/me/push-subscription"))
        .bearer_auth(&access)
        .json(&sub_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "re-PUT is 201");
    assert_eq!(
        sub_count(&pg, &user_id).await,
        1,
        "upsert: no duplicate row"
    );

    // 4. http:// endpoint -> 400 (Web Push endpoints are always https).
    let bad = serde_json::json!({
        "endpoint": "http://push.example.com/wpush/v2/test-2",
        "keys": { "p256dh": "BMbCWXx3M51zmDwp2tnVhRjLpZgGZueU3rT_9UvO", "auth": "aW50ZWdycmF0aW9uLXRlc3Q=" }
    });
    let resp = client
        .put(format!("{base}/me/push-subscription"))
        .bearer_auth(&access)
        .json(&bad)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400, "http endpoint rejected");
    assert_eq!(sub_count(&pg, &user_id).await, 1, "rejected row not stored");

    // 5. DELETE -> 204 + row gone.
    let resp = client
        .delete(format!("{base}/me/push-subscription?endpoint={endpoint}"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 204, "DELETE of a present row is 204");
    assert_eq!(sub_count(&pg, &user_id).await, 0);

    // 6. Second DELETE -> 200 (documented idempotent no-op: the browser
    //    unsubscribe races the server-side 404/410 deletion, so the
    //    client must treat "already gone" as success).
    let resp = client
        .delete(format!("{base}/me/push-subscription?endpoint={endpoint}"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "second DELETE is the documented 200 no-op"
    );

    // 7. A second user is unaffected by user one's delete.
    let (access2, _r2, user2) = register(&client, &base, "push-two@example.com", "password1234")
        .await
        .unwrap();
    let endpoint2 = "https://push.example.com/wpush/v2/test-2";
    let sub_body2 = serde_json::json!({
        "endpoint": endpoint2,
        "keys": { "p256dh": "BMbCWXx3M51zmDwp2tnVhRjLpZgGZueU3rT_9UvO", "auth": "aW50ZWdycmF0aW9uLXRlc3Q=" }
    });
    let resp = client
        .put(format!("{base}/me/push-subscription"))
        .bearer_auth(&access2)
        .json(&sub_body2)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    // User 1's DELETE must not have touched user 2's row — and user 2
    // deleting their OWN row leaves user 2 at zero.
    let user2_id = user2["id"].as_str().unwrap().to_string();
    assert_eq!(sub_count(&pg, &user2_id).await, 1);
    let resp = client
        .delete(format!("{base}/me/push-subscription?endpoint={endpoint}"))
        .bearer_auth(&access) // user 1 deleting AGAIN (already gone)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(sub_count(&pg, &user2_id).await, 1, "other users unaffected");
    it_common::drop_test_db(&pg).await;
}

/// Disabled mode: with NO VAPID key configured, all three push endpoints
/// return 503 {error:'push disabled'} (the UI uses this to hide the
/// opt-in) and nothing is stored.
#[tokio::test]
async fn push_disabled_mode() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let (access, _refresh, user) = register(&client, &base, "push-off@example.com", "password1234")
        .await
        .unwrap();

    for (method, url, label) in [
        (
            reqwest::Method::GET,
            format!("{base}/me/vapid-public-key"),
            "GET /me/vapid-public-key",
        ),
        (
            reqwest::Method::DELETE,
            format!("{base}/me/push-subscription?endpoint=https://push.example.com/x"),
            "DELETE /me/push-subscription",
        ),
    ] {
        let resp = client
            .request(method, url)
            .bearer_auth(&access)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 503, "{label} is 503 when push is disabled");
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(v["error"].as_str().unwrap(), "push disabled");
    }
    // PUT too (it needs a body, so it can't share the loop).
    let resp = client
        .put(format!("{base}/me/push-subscription"))
        .bearer_auth(&access)
        .json(&serde_json::json!({
            "endpoint": "https://push.example.com/x",
            "keys": { "p256dh": "BMbCWXx3M51zmDwp2tnVhRjLpZgGZueU3rT_9UvO", "auth": "aW50ZWdycmF0aW9uLXRlc3Q=" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 503, "PUT is 503 when push is disabled");
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["error"].as_str().unwrap(), "push disabled");
    assert_eq!(
        sub_count(&pg, user["id"].as_str().unwrap()).await,
        0,
        "disabled mode stores nothing"
    );
    it_common::drop_test_db(&pg).await;
}

/// C11: voice huddles.
///
/// The JWT itself is verified OFFLINE by the unit tests (build + decode
/// against the crate's verifier). These gated tests cover the ENDPOINTS
/// against the real binary: the disabled gate (the default test config
/// leaves LiveKit unconfigured) and the enabled path with FAKE
/// credentials — token issuance signs HS256 locally and never contacts a
/// LiveKit server, so no test reaches the network beyond the test server
/// itself.
///
/// Obviously-fake LiveKit fixture credentials (key: 10 alphanumeric,
/// secret: 20+ — the shape LiveKit keys have; nothing real).
const LIVEKIT_TEST_KEY: &str = "FAKEKEY000";
const LIVEKIT_TEST_SECRET: &str = "fakesecret0000000000000000000";

/// Decode a JWT payload WITHOUT verifying the signature (the signature
/// itself is unit-tested offline against the crate's TokenVerifier; here
/// we only inspect the claims).
fn jwt_payload(token: &str) -> serde_json::Value {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let part = token
        .split('.')
        .nth(1)
        .expect("a JWT has a payload segment");
    let bytes = URL_SAFE_NO_PAD
        .decode(part.as_bytes())
        .expect("the payload is base64url");
    serde_json::from_slice(&bytes).expect("the payload is JSON")
}

#[tokio::test]
async fn huddle_disabled_mode() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg_url = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let server = Server::spawn(&pg_url)
        .await
        .expect("spawn deck (voice unconfigured by default)");
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();
    let email = format!("c11-{}@example.com", Uuid::new_v4());
    let (access, _, _) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register");

    // Status: readable by any authenticated user; disabled, no URL exposed.
    let resp = client
        .get(format!("{base}/huddle/status"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        200,
        "status is 200 for an authenticated user"
    );
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["enabled"], false, "voice disabled when unconfigured");
    assert!(v["livekit_url"].is_null(), "no URL exposed when disabled");

    // Unauthenticated -> 401 (same convention as the other bearer routes).
    let resp = client
        .get(format!("{base}/huddle/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Channel (the creator is a member) + the token endpoint -> 503.
    let channel_name = format!("c11-{}-disabled", Uuid::new_v4());
    let resp = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": channel_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    // create_channel wraps its response in {"channel": ...}.
    let channel_id = resp.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let resp = client
        .post(format!("{base}/channels/{channel_id}/huddle/token"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        503,
        "the token endpoint 503s when voice is disabled"
    );
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["error"].as_str().unwrap(), "voice disabled");
    it_common::drop_test_db(&pg_url).await;
}

#[tokio::test]
async fn huddle_token_enabled() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg_url = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    // A second server with FAKE LiveKit credentials — no LiveKit server is
    // needed: token issuance signs HS256 locally.
    let server = Server::spawn_with_env(
        &pg_url,
        &[
            ("DECK_LIVEKIT_URL", "http://127.0.0.1:7880"),
            ("DECK_LIVEKIT_API_KEY", LIVEKIT_TEST_KEY),
            ("DECK_LIVEKIT_API_SECRET", LIVEKIT_TEST_SECRET),
        ],
    )
    .await
    .expect("spawn deck with fake LiveKit config");
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    let email = format!("c11-{}@example.com", Uuid::new_v4());
    let (access, _, user) = register(&client, &base, &email, "correct-horse-9")
        .await
        .expect("register");
    let user_id = user["id"].as_str().unwrap().to_string();

    // Status: enabled, with the ws-form URL derived from the http config.
    let resp = client
        .get(format!("{base}/huddle/status"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["enabled"], true, "voice enabled when configured");
    assert_eq!(v["livekit_url"].as_str(), Some("ws://127.0.0.1:7880"));

    // A member mints a token: the room is `huddle_` + channel id, the URL
    // is the ws form, and the claims decode to the expected values.
    let channel_name = format!("c11-{}-enabled", Uuid::new_v4());
    let resp = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": channel_name }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    // create_channel wraps its response in {"channel": ...}.
    let channel_id = resp.json::<serde_json::Value>().await.unwrap()["channel"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let expected_room = format!("huddle_{channel_id}");
    let resp = client
        .post(format!("{base}/channels/{channel_id}/huddle/token"))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "a member mints a huddle token");
    let v: serde_json::Value = resp.json().await.unwrap();
    let token = v["token"].as_str().expect("token").to_string();
    assert_eq!(v["room"].as_str(), Some(expected_room.as_str()));
    assert_eq!(v["livekit_url"].as_str(), Some("ws://127.0.0.1:7880"));
    let payload = jwt_payload(&token);
    assert_eq!(
        payload["sub"].as_str(),
        Some(user_id.as_str()),
        "identity is the Deck user id"
    );
    assert_eq!(
        payload["name"].as_str(),
        Some("It User"),
        "name is the display name"
    );
    assert_eq!(
        payload["iss"].as_str(),
        Some(LIVEKIT_TEST_KEY),
        "issuer is the API key"
    );
    assert_eq!(
        payload["video"]["room"].as_str(),
        Some(expected_room.as_str())
    );
    assert_eq!(payload["video"]["roomJoin"], true);
    assert_eq!(payload["video"]["canPublish"], true);
    assert_eq!(payload["video"]["canSubscribe"], true);
    assert_eq!(payload["video"]["canPublishData"], true);
    assert!(
        payload["video"].get("roomCreate").is_none(),
        "no room create grant"
    );

    // A non-member is gated like every other channel endpoint (403).
    let email2 = format!("c11-{}-other@example.com", Uuid::new_v4());
    let (access2, _, _) = register(&client, &base, &email2, "correct-horse-9")
        .await
        .expect("register a second user");
    let resp = client
        .post(format!("{base}/channels/{channel_id}/huddle/token"))
        .bearer_auth(&access2)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403, "non-members cannot mint huddle tokens");

    // A non-existent channel 404s (the ensure_member convention).
    let resp = client
        .post(format!("{base}/channels/{}/huddle/token", Uuid::new_v4()))
        .bearer_auth(&access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
    it_common::drop_test_db(&pg_url).await;
}

// ── C12b: analytics (admin, read-only) ───────────────────────────────────

/// Snapshot of the global analytics windows straight from the DB.
///
/// The shared test DB accumulates traffic from *parallel* gateway tests, so
/// the endpoints are asserted as exact deltas over this baseline, and the
/// caller re-captures it in a retry loop if a concurrent insert lands
/// between the baseline read and the endpoint read (global exact equality
/// on a shared DB would be flaky by construction).
struct AnalyticsBaseline {
    messages_today: i64,
    messages_7d: i64,
    messages_30d: i64,
    active_users_7d: i64,
    active_users_30d: i64,
    channels_total: i64,
    channels_active_30d: i64,
    new_users_30d: i64,
    bots_total: i64,
    requests_open: i64,
    top_channels: Vec<(String, i64)>,
}

/// UTC midnight of a given date — same window bound the endpoints use
/// (see analytics.rs). Explicit return type: sqlx's generic `bind` leaves
/// the chrono timezone param ambiguous otherwise (E0283).
fn midnight_utc(d: chrono::NaiveDate) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_naive_utc_and_offset(d.and_time(chrono::NaiveTime::MIN), chrono::Utc)
}

async fn analytics_baseline(pool: &sqlx::PgPool) -> AnalyticsBaseline {
    let now = chrono::Utc::now();
    let today = now.date_naive();
    let m0 = midnight_utc(today);
    let m6 = midnight_utc(today - chrono::TimeDelta::days(6));
    let m29 = midnight_utc(today - chrono::TimeDelta::days(29));

    let messages_today: i64 =
        sqlx::query_scalar("SELECT count(*) FROM messages WHERE created_at >= $1")
            .bind(m0)
            .fetch_one(pool)
            .await
            .expect("baseline messages_today");
    let messages_7d: i64 =
        sqlx::query_scalar("SELECT count(*) FROM messages WHERE created_at >= $1")
            .bind(m6)
            .fetch_one(pool)
            .await
            .expect("baseline messages_7d");
    let messages_30d: i64 =
        sqlx::query_scalar("SELECT count(*) FROM messages WHERE created_at >= $1")
            .bind(m29)
            .fetch_one(pool)
            .await
            .expect("baseline messages_30d");
    let active_users_7d: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT user_id) FROM messages WHERE created_at >= $1")
            .bind(m6)
            .fetch_one(pool)
            .await
            .expect("baseline active_users_7d");
    let active_users_30d: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT user_id) FROM messages WHERE created_at >= $1")
            .bind(m29)
            .fetch_one(pool)
            .await
            .expect("baseline active_users_30d");
    let channels_total: i64 = sqlx::query_scalar("SELECT count(*) FROM channels")
        .fetch_one(pool)
        .await
        .expect("baseline channels_total");
    let channels_active_30d: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT channel_id) FROM messages WHERE created_at >= $1",
    )
    .bind(m29)
    .fetch_one(pool)
    .await
    .expect("baseline channels_active_30d");
    let new_users_30d: i64 =
        sqlx::query_scalar("SELECT count(*) FROM users WHERE is_bot = false AND created_at >= $1")
            .bind(m29)
            .fetch_one(pool)
            .await
            .expect("baseline new_users_30d");
    let bots_total: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE is_bot = true")
        .fetch_one(pool)
        .await
        .expect("baseline bots_total");
    let requests_open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM requests WHERE status IN ('pending', 'accepted', 'in_progress')",
    )
    .fetch_one(pool)
    .await
    .expect("baseline requests_open");
    // Same query + ORDER BY (incl. the channel_id tie-break) as the endpoint,
    // so the expected list is comparable entry-for-entry.
    let top_channels: Vec<(String, i64)> = sqlx::query_as(
        "SELECT channel_id::text, count(*) AS n
         FROM messages
         WHERE created_at >= $1
         GROUP BY channel_id
         ORDER BY n DESC, channel_id
         LIMIT 10",
    )
    .bind(m29)
    .fetch_all(pool)
    .await
    .expect("baseline top_channels");

    AnalyticsBaseline {
        messages_today,
        messages_7d,
        messages_30d,
        active_users_7d,
        active_users_30d,
        channels_total,
        channels_active_30d,
        new_users_30d,
        bots_total,
        requests_open,
        top_channels,
    }
}

/// C12b: the admin analytics endpoints are admin-only and return exact
/// counts. Offline-safe: no LiveKit/SMTP/network — just the API + test DB.
#[tokio::test]
async fn c12b_analytics_admin_only_and_exact() {
    let Some(_pg_env) = test_pg_url() else {
        skip_note();
        return;
    };
    let pg = it_common::fresh_test_db()
        .await
        .expect("fresh per-test database");
    let admin_email = format!("c12b-admin-{}@example.com", Uuid::new_v4());
    let server = Server::spawn_with_env(&pg, &[("DECK_ADMIN_EMAIL", &admin_email)])
        .await
        .expect("server boots");
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();
    let pool = sqlx::PgPool::connect(&pg).await.expect("pool for seeding");

    // Baseline BEFORE any fixture (users/channels/messages): the overview
    // asserts exact deltas over this, and the activity assert compares the
    // series sum against the pre-seed window sum + the 6 seeded messages.
    // A post-seed baseline already includes the seeded rows, which would
    // break every delta on every retry.
    let pre = analytics_baseline(&pool).await;
    let pre_start = chrono::Utc::now().date_naive() - chrono::TimeDelta::days(29);
    let pre_window_sum: i64 =
        sqlx::query_scalar("SELECT count(*) FROM messages WHERE created_at >= $1")
            .bind(midnight_utc(pre_start))
            .fetch_one(&pool)
            .await
            .expect("pre-seed window sum");

    // Bootstrap admin + one plain member (fresh accounts, so they are new to
    // the 30d new-user / active-user sets).
    let (admin_access, _, _) = register(&client, &base, &admin_email, "c12b-admin-pass-1")
        .await
        .expect("admin registers");
    let member_email = format!("c12b-member-{}@example.com", Uuid::new_v4());
    let (member_access, _, _) = register(&client, &base, &member_email, "c12b-member-pass-1")
        .await
        .expect("member registers");

    let admin_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = lower($1)")
        .bind(&admin_email)
        .fetch_one(&pool)
        .await
        .expect("admin id");
    let member_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = lower($1)")
        .bind(&member_email)
        .fetch_one(&pool)
        .await
        .expect("member id");

    // A private channel owned by this test — isolated from parallel traffic.
    let channel_id: Uuid = sqlx::query_scalar(
        "INSERT INTO channels (name, is_private) VALUES ($1, true) RETURNING id",
    )
    .bind(format!("c12b-analytics-{}", Uuid::new_v4().as_simple()))
    .fetch_one(&pool)
    .await
    .expect("channel created");

    // Seed 6 messages from the two users across 3 days:
    //   today: 3 (admin, admin, member) · yesterday: 1 (member) · 2 days ago: 2
    let now = chrono::Utc::now();
    let prefix = format!("c12b-{}", Uuid::new_v4().as_simple());
    let plan: [(i64, &str); 6] = [
        (0, "admin"),
        (0, "admin"),
        (0, "member"),
        (1, "member"),
        (2, "admin"),
        (2, "member"),
    ];
    for (i, (back_days, who)) in plan.iter().enumerate() {
        let user_id = if *who == "admin" {
            &admin_id
        } else {
            &member_id
        };
        sqlx::query(
            "INSERT INTO messages (id, channel_id, seq, user_id, body, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(format!("{prefix}-{}", i))
        .bind(channel_id)
        .bind(i as i64 + 1)
        .bind(user_id)
        .bind("c12b analytics seed")
        .bind(now - chrono::TimeDelta::days(*back_days))
        .execute(&pool)
        .await
        .expect("seed message");
    }

    // Overview: exact deltas over the PRE-FIXTURE baseline (captured before
    // this test's registers/channel/seed). The retry absorbs a UTC-midnight
    // crossing between the baseline read and the endpoint read.
    let mut overview_ok = false;
    for _ in 0..5 {
        let b = &pre;
        let resp = client
            .get(format!("{base}/admin/analytics/overview"))
            .bearer_auth(&admin_access)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "overview is admin-readable");
        let v: serde_json::Value = resp.json().await.unwrap();
        overview_ok = v["messages_today"].as_i64() == Some(b.messages_today + 3)
            && v["messages_7d"].as_i64() == Some(b.messages_7d + 6)
            && v["messages_30d"].as_i64() == Some(b.messages_30d + 6)
            && v["active_users_7d"].as_i64() == Some(b.active_users_7d + 2)
            && v["active_users_30d"].as_i64() == Some(b.active_users_30d + 2)
            && v["channels_total"].as_i64() == Some(b.channels_total + 1)
            && v["channels_active_30d"].as_i64() == Some(b.channels_active_30d + 1)
            && v["new_users_30d"].as_i64() == Some(b.new_users_30d + 2)
            && v["bots_total"].as_i64() == Some(b.bots_total)
            && v["requests_open"].as_i64() == Some(b.requests_open);
        if overview_ok {
            break;
        }
    }
    assert!(
        overview_ok,
        "overview counts match the DB baseline + the 6 seeded messages exactly"
    );

    // top_channels_30d: entry-for-entry equal to the top-10 the DB holds at
    // that instant (same query/ORDER BY), and our channel — which only we
    // write to, so its 30d count is race-free — carries exactly 6.
    let m29 = midnight_utc(chrono::Utc::now().date_naive() - chrono::TimeDelta::days(29));
    let my_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE channel_id = $1 AND created_at >= $2",
    )
    .bind(channel_id)
    .bind(m29)
    .fetch_one(&pool)
    .await
    .expect("my channel count");
    assert_eq!(
        my_count, 6,
        "the seeded channel holds exactly 6 messages in 30d"
    );
    let mut top_ok = false;
    for _ in 0..5 {
        let b = analytics_baseline(&pool).await;
        let resp = client
            .get(format!("{base}/admin/analytics/overview"))
            .bearer_auth(&admin_access)
            .send()
            .await
            .unwrap();
        let v: serde_json::Value = resp.json().await.unwrap();
        let got = v["top_channels_30d"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(got.len() <= 10, "top_channels_30d is capped at 10");
        top_ok = got.len() == b.top_channels.len()
            && got.iter().enumerate().all(|(i, item)| {
                item["channel_id"].as_str() == Some(b.top_channels[i].0.as_str())
                    && item["message_count"].as_i64() == Some(b.top_channels[i].1)
            });
        if top_ok {
            break;
        }
    }
    assert!(
        top_ok,
        "top_channels_30d matches the DB top-10 exactly (descending, id tie-break)"
    );

    // Activity days=30: 30 ascending UTC days, today included, zero-filled
    // sum == the PRE-SEED 30d sum + the 6 seeded messages (same window
    // bounds; the sum is captured before seeding because a post-seed count
    // already includes them).
    let mut act_ok = false;
    for _ in 0..5 {
        let now = chrono::Utc::now();
        let start = now.date_naive() - chrono::TimeDelta::days(29);
        let resp = client
            .get(format!("{base}/admin/analytics/activity?days=30"))
            .bearer_auth(&admin_access)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(v["days"].as_i64(), Some(30));
        let series = v["series"].as_array().cloned().unwrap_or_default();
        let start_s = start.format("%Y-%m-%d").to_string();
        let today_s = now.date_naive().format("%Y-%m-%d").to_string();
        // Short-circuit && keeps the first()/last() unwraps safe.
        act_ok = series.len() == 30
            && series.first().unwrap()["date"].as_str() == Some(start_s.as_str())
            && series.last().unwrap()["date"].as_str() == Some(today_s.as_str())
            && series
                .windows(2)
                .all(|w| w[0]["date"].as_str() < w[1]["date"].as_str())
            && series
                .iter()
                .map(|p| p["messages"].as_i64().unwrap_or(-1))
                .sum::<i64>()
                == pre_window_sum + 6;
        if act_ok {
            break;
        }
    }
    assert!(
        act_ok,
        "activity days=30: length 30, date[0] == today-29, ascending, zero-filled sum exact"
    );

    // The default window is 30 too.
    let resp = client
        .get(format!("{base}/admin/analytics/activity"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "absent days defaults to 30");
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["days"].as_i64(), Some(30));

    // Anything outside 14/30/90 is a 400 with the exact error text.
    let resp = client
        .get(format!("{base}/admin/analytics/activity?days=99"))
        .bearer_auth(&admin_access)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["error"].as_str(), Some("days must be 14, 30 or 90"));

    // The admin guard: a non-admin is a 403; no token is a 401.
    let resp = client
        .get(format!("{base}/admin/analytics/overview"))
        .bearer_auth(&member_access)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        403,
        "a non-admin is rejected by the admin guard"
    );
    let resp = client
        .get(format!("{base}/admin/analytics/activity"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        401,
        "no token is rejected before the role check"
    );
    it_common::drop_test_db(&pg).await;
}
