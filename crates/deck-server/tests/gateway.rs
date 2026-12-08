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

/// A running `deck serve` child process, killed on drop.
struct Server {
    port: u16,
    child: Child,
}

impl Server {
    /// Spawn the built `deck` binary against the test database and wait for
    /// /healthz.
    async fn spawn(pg_url: &str) -> Result<Self, String> {
        // Grab a free port: bind :0, read it back, release.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("cannot bind ephemeral port: {e}"))?
            .local_addr()
            .map_err(|e| format!("no local addr: {e}"))?
            .port();

        // The test binary lives in target/debug/deps/; the bin is target/debug/deck.
        let bin = std::env::current_exe()
            .map_err(|e| format!("current_exe: {e}"))?
            .parent()
            .and_then(|p| p.parent())
            .ok_or("cannot resolve binary dir")?
            .join(format!("deck{}", std::env::consts::EXE_SUFFIX));
        if !bin.is_file() {
            return Err(format!("binary not found at {}", bin.display()));
        }

        let mut child = Command::new(&bin)
            .arg("serve")
            .env("DECK_POSTGRES_URL", pg_url)
            .env("DECK_HOST", "127.0.0.1")
            .env("DECK_PORT", port.to_string())
            .env("DECK_ENV_FILE", "nonexistent-deck-test-env")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn deck: {e}"))?;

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
                // Drain a little stderr for the failure message.
                let _ = status;
                return Err(format!(
                    "deck exited before becoming healthy (status: {status:?}); see stderr"
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = child.kill();
        Err(format!("deck did not pass /healthz within 10 s at {base}"))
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
async fn ws_connect(base: &str, access_token: Option<&str>) -> Result<Ws, String> {
    let url = match access_token {
        Some(t) => format!("{base}/ws?access_token={t}"),
        None => format!("{base}/ws"),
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

/// Full round-trip: register -> channel -> WS join -> POST (seq envelope) ->
/// resume replay on a fresh connection -> REST listing.
#[tokio::test]
async fn gateway_roundtrip() {
    let Some(pg) = test_pg_url() else {
        skip_note();
        return;
    };
    let server = match Server::spawn(&pg).await {
        Ok(s) => s,
        Err(e) => panic!("test server failed: {e}"),
    };
    let base = format!("http://127.0.0.1:{}", server.port);
    let client = reqwest::Client::new();

    // --- register (bootstrap) -------------------------------------------------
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

    // --- channels: create + duplicate ----------------------------------------
    let ch_name = format!("it-{}", Uuid::new_v4());
    let r = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": ch_name, "topic": Some("integration") }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "channel created");
    let ch: serde_json::Value = r.json().await.unwrap();
    let channel_id = ch["channel"]["id"].as_str().unwrap().to_string();

    let dup = client
        .post(format!("{base}/channels"))
        .bearer_auth(&access)
        .json(&serde_json::json!({ "name": ch_name }))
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
    assert_eq!(ws_recv_json(&mut ws).await.unwrap()["type"], "join_ok");

    // Malformed JSON -> error frame, connection continues.
    ws.send(tokio_tungstenite::tungstenite::Message::text(
        "not json at all",
    ))
    .await
    .unwrap();
    let errf = ws_recv_json(&mut ws).await.unwrap();
    assert_eq!(errf["type"], "error");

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

    let env1 = ws_recv_json(&mut ws).await.unwrap();
    assert_eq!(env1["type"], "message");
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
    assert_eq!(msgs.len(), 1, "since=1 returns only seq>1");
    assert_eq!(msgs[0]["seq"], 2);
    assert_eq!(g["next_before"], serde_json::Value::Null);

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
}

/// Auth flows: login, refresh rotation with family replay detection,
/// duplicate registration, bearer edge cases.
#[tokio::test]
async fn auth_refresh_flows() {
    let Some(pg) = test_pg_url() else {
        skip_note();
        return;
    };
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
}

/// User directory: GET /users lists the registered user when authenticated
/// (the web shell resolves message authors against it) and 401s otherwise.
#[tokio::test]
async fn users_directory() {
    let Some(pg) = test_pg_url() else {
        skip_note();
        return;
    };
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
}
