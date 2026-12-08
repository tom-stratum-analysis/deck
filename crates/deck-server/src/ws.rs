//! WebSocket gateway: one tokio task per connection, seq envelopes,
//! join/leave/resume, app-level pings, per-connection inbound rate limit,
//! and the C4 ephemeral events (typing, presence).
//!
//! Client auth: `?access_token=` query param. The token IS the session
//! credential (in-memory session map, see `sessions`) — no other plaintext
//! credentials ride in the URL. Invalid/missing token: the connection is
//! closed with 4401 (unauthenticated); any frame received on an
//! unauthenticated connection is closed the same way.
//!
//! Frame protocol (JSON):
//!   client -> server: {type:"join",channel_id} / {type:"leave",channel_id}
//!                     {type:"resume",channels:[{channel_id,last_seq}]}
//!                     {type:"typing",channel_id,on}          (C4, ephemeral)
//!   server -> client: {type:"join_ok",channel_id,online:[user_ids]}
//!                     {type:"leave_ok",channel_id}
//!                     {type:"message",channel_id,seq,ts_ms,body:<message json>}
//!                     {type:"replay",channel_id,seq,ts_ms,body}  (resume)
//!                     {type:"replay_done",channel_id}
//!                     {type:"gap",channel_id,last_seq}           (REST-fetch)
//!                     {type:"typing",channel_id,ts_ms,body:{user_id,on}}
//!                     {type:"presence",channel_id,ts_ms,
//!                       body:{user_id,online,online_count}}
//!                     {type:"notification",channel_id,ts_ms,
//!                       body:{notification_id,kind,message_id,
//!                             channel_id,preview,sender_display_name}}  (C6)
//!                     {type:"rate_limited"}  {type:"error",message}
//!
//! Ephemeral events (typing/presence; reactions arrive from the REST layer)
//! carry `seq = 0`, are never persisted, and never enter the hub's ring:
//! the seq path (message/replay/gap/resume) is untouched by them. Typing is
//! broadcast to the channel but each connection's forwarder drops copies
//! destined for its own user (you already know you are typing); presence is
//! broadcast to everyone, including the joiner/leaver.
//!
//! C6 user lane: every connection also subscribes to its user's lane
//! (hub::subscribe_user) at auth time, so `notification` events reach the
//! user on every live connection regardless of joined channels. Deactivated
//! accounts get their connections force-closed with 4403 (hub::remove_user
//! signals each connection's stop switch).
//!
//! Close codes: 4401 unauthenticated (bad/missing token), 4403 account
//! deactivated while connected.
//!
//! Pings: tungstenite answers protocol pings automatically (client pings are
//! tolerated). App level: the server pings every 25 s and closes after 2
//! missed pong windows (~50 s of silence).

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::Response;
use chrono::Utc;
use futures_util::StreamExt;
use governor::{DefaultDirectRateLimiter, Quota};
use serde::Deserialize;
use uuid::Uuid;

use crate::app::AppState;
use crate::hub::Envelope;

/// App-level ping interval (25 s).
const PING_INTERVAL: Duration = Duration::from_secs(25);
/// Close after this many missed pong windows.
const PONG_GRACE: u32 = 2;
/// Outbound buffer per connection (bounded: a stalled client backpressures
/// its own forwarders, never the hub or the DB commit).
const OUTBOUND_BUFFER: usize = 256;
/// Inbound frame rate limit: 20/s, burst 100.
const FRAME_RATE_PER_SEC: u32 = 20;
const FRAME_BURST: u32 = 100;
/// Close code: unauthenticated.
const CLOSE_UNAUTHENTICATED: u16 = 4401;
/// Close code: account deactivated while connected (C6).
const CLOSE_ACCOUNT_DISABLED: u16 = 4403;

#[derive(Deserialize)]
pub struct WsParams {
    pub access_token: Option<String>,
}

/// What to do with the connection after processing one inbound frame.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Continue,
    Drop,
}

/// Upgrade the HTTP request to a WebSocket and start the per-connection task.
pub async fn ws_upgrade(
    State(state): State<AppState>,
    Query(params): Query<WsParams>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| handle_socket(state, socket, params))
}

/// The per-connection task (one task per connection, no split streams).
async fn handle_socket(state: AppState, mut socket: WebSocket, params: WsParams) {
    let ws_connections = &state.metrics.ws_connections;
    ws_connections.fetch_add(1, Ordering::SeqCst);
    // Decrement exactly once when this connection ends, whatever the path.
    struct ConnGuard<'a>(&'a std::sync::atomic::AtomicU64);
    impl Drop for ConnGuard<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let _guard = ConnGuard(ws_connections);

    // Auth: session-map lookup. Missing/invalid token -> close 4401 before
    // any frame is processed, so no unauthenticated frame is ever seen in
    // the loop. The user is resolved once: typing/presence frames are
    // per-user, not per-connection.
    let user_id = params
        .access_token
        .as_deref()
        .and_then(|t| state.sessions.lookup(t));
    let Some(user_id) = user_id else {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: CLOSE_UNAUTHENTICATED,
                reason: "unauthenticated".into(),
            })))
            .await;
        return;
    };

    // C6: user-scoped lane — notification events reach this connection
    // regardless of which channels are joined (see hub::subscribe_user).
    let mut user_rx = state.hub.subscribe_user(user_id);
    // Stop switch consumed by hub::remove_user on deactivation: the main
    // loop receives one signal and closes with 4403.
    let conn_id = Uuid::new_v4();
    let (user_stop_tx, mut user_stop_rx) = tokio::sync::mpsc::channel::<()>(1);
    state
        .hub
        .register_user_connection(user_id, conn_id, user_stop_tx);

    let limiter = DefaultDirectRateLimiter::direct(
        Quota::per_second(NonZeroU32::new(FRAME_RATE_PER_SEC).expect("non-zero"))
            .allow_burst(NonZeroU32::new(FRAME_BURST).expect("non-zero")),
    );
    // Bounded outbound queue: channel forwarders hand envelopes here; the
    // main loop (below) is the single writer to the socket.
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Envelope>(OUTBOUND_BUFFER);
    // Joined channels: channel -> forwarder stop-switch (watch sender).
    // Dropping the sender (leave/connection end) stops the forwarder task.
    let mut channels: HashMap<Uuid, tokio::sync::watch::Sender<bool>> = HashMap::new();
    let mut last_peer_frame = Instant::now();
    let mut ping_timer = tokio::time::interval(PING_INTERVAL);
    ping_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Set when the 4403 deactivation close was sent, so the teardown below
    // does not send a second close frame on the same socket.
    let mut closed_disabled = false;

    loop {
        tokio::select! {
            frame = socket.next() => {
                let Some(Ok(frame)) = frame else {
                    break; // closed or protocol/io error
                };
                match frame {
                    Message::Close(_) => break,
                    // Any frame from the peer means it is alive (including
                    // the pongs to our app pings).
                    Message::Pong(_) | Message::Ping(_) => {
                        last_peer_frame = Instant::now();
                    }
                    Message::Text(t) => {
                        last_peer_frame = Instant::now();
                        if process_frame(
                            t.as_str(),
                            &state,
                            user_id,
                            &mut channels,
                            &out_tx,
                            &limiter,
                            &mut socket,
                        )
                        .await
                        == Outcome::Drop
                        {
                            break;
                        }
                    }
                    Message::Binary(b) => {
                        last_peer_frame = Instant::now();
                        let text = String::from_utf8_lossy(&b);
                        if process_frame(
                            &text,
                            &state,
                            user_id,
                            &mut channels,
                            &out_tx,
                            &limiter,
                            &mut socket,
                        )
                        .await
                        == Outcome::Drop
                        {
                            break;
                        }
                    }
                }
            }
            env = out_rx.recv() => {
                let Some(env) = env else {
                    break;
                };
                let Ok(json) = serde_json::to_string(&env) else {
                    continue;
                };
                if socket.send(Message::Text(json.into())).await.is_err() {
                    break;
                }
            }
            _ = ping_timer.tick() => {
                // App-level liveness: close after 2 missed pong windows.
                if Instant::now().duration_since(last_peer_frame) >= PING_INTERVAL * PONG_GRACE {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
                // Empty-payload ping (tokio-tungstenite ping semantics).
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            env = user_rx.recv() => {
                // C6 user lane: user-scoped ephemerals (notifications).
                match env {
                    Ok(env) => {
                        if out_tx.send(env).await.is_err() {
                            break; // main loop is gone
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        continue; // the REST inbox is the truth
                    }
                    Err(_) => {} // lane closed: no-op
                }
            }
            _ = user_stop_rx.recv() => {
                // C6: account deactivated — force-close with 4403.
                let _ = socket.send(Message::Close(Some(CloseFrame {
                    code: CLOSE_ACCOUNT_DISABLED,
                    reason: "account disabled".into(),
                })))
                .await;
                closed_disabled = true;
                break;
            }
        }
    }

    // Leave every joined channel BEFORE dropping: forwarders end when
    // `channels` falls out of scope, but other members watching the channel
    // still owe a presence-offline event for this user's last connection.
    for cid in channels.keys() {
        if state.hub.user_left(*cid, user_id) {
            broadcast_presence(&state, *cid, user_id, false);
        }
    }
    // Normal teardown path: forget the user-lane connection.
    state.hub.unregister_user_connection(user_id, conn_id);

    if !closed_disabled {
        let _ = socket.send(Message::Close(None)).await;
    }
    // `channels` dropped here: forwarder tasks end.
}

/// Add `cid` to the connection's channel set and start forwarding its hub
/// broadcasts into the bounded outbound queue. The map value is a watch
/// sender that stops the forwarder when dropped (leave / connection end).
/// `user_id` lets the forwarder drop ephemeral typing echoes addressed to
/// its own user.
fn join_channel(
    state: &AppState,
    user_id: Uuid,
    cid: Uuid,
    channels: &mut HashMap<Uuid, tokio::sync::watch::Sender<bool>>,
    out_tx: &tokio::sync::mpsc::Sender<Envelope>,
) {
    if channels.contains_key(&cid) {
        return;
    }
    let rx = state.hub.subscribe(cid);
    let (alive_tx, alive_rx) = tokio::sync::watch::channel(true);
    let out_tx = out_tx.clone();
    let self_id = user_id.to_string();
    // One forwarder task per joined channel. Backpressure: a stalled client
    // blocks this forwarder (its broadcast receiver lags and SKIPS missed
    // envelopes by design — the client resumes via ring/REST), never the
    // hub or a DB commit.
    tokio::spawn(async move {
        let mut rx = rx;
        let mut alive = alive_rx;
        loop {
            tokio::select! {
                res = rx.recv() => match res {
                    Ok(env) => {
                        // Ephemeral typing events never echo back to their
                        // sender (Slack behavior: you see OTHERS typing).
                        if env.r#type == "typing"
                            && env
                                .body
                                .get("user_id")
                                .and_then(|v| v.as_str())
                                == Some(self_id.as_str())
                        {
                            continue;
                        }
                        if out_tx.send(env).await.is_err() {
                            break; // main loop is gone
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        continue; // skipped envelopes are recovered by resume
                    }
                    Err(_) => break, // sender gone
                },
                _ = alive.changed() => break, // leave or connection end
            }
        }
    });
    channels.insert(cid, alive_tx);
}

/// Ephemeral presence event for a join/leave transition (seq-less, never
/// persisted, never replayed). `online_count` = distinct users currently
/// connected on the channel, taken AFTER the transition was applied.
fn broadcast_presence(state: &AppState, cid: Uuid, user_id: Uuid, online: bool) {
    state.hub.publish_ephemeral(
        cid,
        Envelope {
            r#type: "presence".into(),
            channel_id: cid,
            seq: 0, // ephemeral: no seq
            ts_ms: Utc::now().timestamp_millis(),
            body: serde_json::json!({
                "user_id": user_id,
                "online": online,
                "online_count": state.hub.online_count(cid),
            }),
        },
    );
}

/// Send a JSON control frame; `Drop` if the socket write failed.
async fn send_json(socket: &mut WebSocket, value: &serde_json::Value) -> Outcome {
    match serde_json::to_string(value) {
        Ok(s) => match socket.send(Message::Text(s.into())).await {
            Ok(()) => Outcome::Continue,
            Err(_) => Outcome::Drop,
        },
        Err(_) => Outcome::Drop,
    }
}

/// Process one inbound JSON frame.
async fn process_frame(
    raw: &str,
    state: &AppState,
    user_id: Uuid,
    channels: &mut HashMap<Uuid, tokio::sync::watch::Sender<bool>>,
    out_tx: &tokio::sync::mpsc::Sender<Envelope>,
    limiter: &DefaultDirectRateLimiter,
    socket: &mut WebSocket,
) -> Outcome {
    // Rate limit first: on exceed send a notice and drop the frame.
    if limiter.check().is_err() {
        return send_json(socket, &serde_json::json!({ "type": "rate_limited" })).await;
    }
    // Malformed JSON -> error frame, keep the connection.
    let value: serde_json::Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            return send_json(
                socket,
                &serde_json::json!({ "type": "error", "message": format!("malformed JSON: {e}") }),
            )
            .await;
        }
    };
    let ty = value.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match ty {
        "join" => {
            let Some(cid) = channel_id_of(&value) else {
                return send_json(
                    socket,
                    &serde_json::json!({ "type": "error", "message": "join requires channel_id (uuid)" }),
                )
                .await;
            };
            // Presence transition BEFORE subscribing, so the presence event
            // (published after the join_ok below) is visible to everyone,
            // this connection included. A re-join of an already-joined
            // channel is a no-op (join_channel below does nothing), so the
            // presence count must not increment either — it is decremented
            // exactly once per joined channel at teardown.
            let became_online = if channels.contains_key(&cid) {
                false
            } else {
                state.hub.user_joined(cid, user_id)
            };
            join_channel(state, user_id, cid, channels, out_tx);
            // join_ok carries the current presence roster so the freshly
            // joined client can render avatars immediately; transitions
            // after this arrive as ephemeral presence events.
            let o = send_json(
                socket,
                &serde_json::json!({
                    "type": "join_ok",
                    "channel_id": cid,
                    "online": state.hub.online_users(cid),
                }),
            )
            .await;
            if o == Outcome::Drop {
                return o;
            }
            if became_online {
                broadcast_presence(state, cid, user_id, true);
            }
            o
        }
        "leave" => {
            let Some(cid) = channel_id_of(&value) else {
                return send_json(
                    socket,
                    &serde_json::json!({ "type": "error", "message": "leave requires channel_id (uuid)" }),
                )
                .await;
            };
            if channels.remove(&cid).is_some() {
                let o = send_json(
                    socket,
                    &serde_json::json!({ "type": "leave_ok", "channel_id": cid }),
                )
                .await;
                if o == Outcome::Drop {
                    return o;
                }
                if state.hub.user_left(cid, user_id) {
                    broadcast_presence(state, cid, user_id, false);
                }
                o
            } else {
                send_json(
                    socket,
                    &serde_json::json!({ "type": "error", "message": "not joined to that channel" }),
                )
                .await
            }
        }
        "typing" => {
            // Ephemeral: no persistence, no seq. Deliberately NOT rate
            // limited beyond the per-connection governor above; the client
            // throttles its own sends (1.5 s).
            let Some(cid) = channel_id_of(&value) else {
                return send_json(
                    socket,
                    &serde_json::json!({ "type": "error", "message": "typing requires channel_id (uuid)" }),
                )
                .await;
            };
            if !channels.contains_key(&cid) {
                return send_json(
                    socket,
                    &serde_json::json!({ "type": "error", "message": "not joined to that channel" }),
                )
                .await;
            }
            let on = value.get("on").and_then(|o| o.as_bool()).unwrap_or(true);
            // Broadcast to the channel; each forwarder drops the copy for
            // its own user, so OTHER members only (Slack behavior).
            state.hub.publish_ephemeral(
                cid,
                Envelope {
                    r#type: "typing".into(),
                    channel_id: cid,
                    seq: 0, // ephemeral: no seq
                    ts_ms: Utc::now().timestamp_millis(),
                    body: serde_json::json!({ "user_id": user_id, "on": on }),
                },
            );
            Outcome::Continue
        }
        "resume" => {
            let items = value
                .get("channels")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default();
            let mut presence: Vec<(Uuid, bool)> = Vec::new();
            for item in items {
                let Some(cid) = item
                    .get("channel_id")
                    .and_then(|c| c.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                else {
                    let o = send_json(
                        socket,
                        &serde_json::json!({ "type": "error", "message": "resume channels need channel_id (uuid)" }),
                    )
                    .await;
                    if o == Outcome::Drop {
                        return o;
                    }
                    continue;
                };
                let last_seq = item
                    .get("last_seq")
                    .and_then(|s| s.as_i64())
                    .unwrap_or(0)
                    .max(0);
                // Resume implies interest: join if not already. Track
                // presence transitions so the events go out AFTER the
                // replay frames (they are direct socket writes and would
                // otherwise interleave ahead of them).
                if !channels.contains_key(&cid) {
                    presence.push((cid, state.hub.user_joined(cid, user_id)));
                }
                join_channel(state, user_id, cid, channels, out_tx);
                match state.hub.replay(cid, last_seq) {
                    Ok(envs) => {
                        for env in envs {
                            let o = send_json(
                                socket,
                                &serde_json::json!({
                                    "type": "replay",
                                    "channel_id": env.channel_id,
                                    "seq": env.seq,
                                    "ts_ms": env.ts_ms,
                                    "body": env.body,
                                }),
                            )
                            .await;
                            if o == Outcome::Drop {
                                return o;
                            }
                        }
                        let o = send_json(
                            socket,
                            &serde_json::json!({ "type": "replay_done", "channel_id": cid }),
                        )
                        .await;
                        if o == Outcome::Drop {
                            return o;
                        }
                    }
                    Err(()) => {
                        // The ring does not cover the gap: the client must
                        // REST-fetch GET /channels/:id/messages?since=last_seq.
                        state
                            .metrics
                            .resume_gaps_total
                            .fetch_add(1, Ordering::SeqCst);
                        let o = send_json(
                            socket,
                            &serde_json::json!({ "type": "gap", "channel_id": cid, "last_seq": last_seq }),
                        )
                        .await;
                        if o == Outcome::Drop {
                            return o;
                        }
                    }
                }
            }
            // Presence for freshly-resumed channels goes out AFTER the
            // replay/gap frames so resume clients see state changes last.
            for (cid, became_online) in presence {
                if became_online {
                    broadcast_presence(state, cid, user_id, true);
                }
            }
            Outcome::Continue
        }
        "" => {
            send_json(
                socket,
                &serde_json::json!({ "type": "error", "message": "frame is missing 'type'" }),
            )
            .await
        }
        // Unknown type: ignore.
        _ => Outcome::Continue,
    }
}

/// `channel_id` field of a join/leave frame, parsed.
fn channel_id_of(value: &serde_json::Value) -> Option<Uuid> {
    value
        .get("channel_id")
        .and_then(|c| c.as_str())
        .and_then(|s| Uuid::parse_str(s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_limiter() -> DefaultDirectRateLimiter {
        DefaultDirectRateLimiter::direct(
            Quota::per_second(NonZeroU32::new(FRAME_RATE_PER_SEC).expect("non-zero"))
                .allow_burst(NonZeroU32::new(FRAME_BURST).expect("non-zero")),
        )
    }

    #[test]
    fn rate_limit_allows_burst_then_denies() {
        let limiter = test_limiter();
        // The full burst (100) is allowed immediately...
        for _ in 0..FRAME_BURST {
            assert!(limiter.check().is_ok(), "within burst");
        }
        // ...the next frame is denied until tokens refill (20/s).
        assert!(limiter.check().is_err(), "over burst is rate limited");
    }
}
