//! Single-node in-memory fan-out hub: per-channel broadcast + seq ring
//! buffer + per-channel presence (distinct connected users).
//!
//! Deliberate simplification (PLAN §3): single node, at-most-once delivery —
//! the Postgres commit + per-channel seq is the truth. Multi-node later =
//! stateless WS nodes + Redis/NATS pub/sub; the ring buffer stays local (a
//! replay convenience for in-flight reconnects).
//!
//! Ephemeral events (typing / presence / reaction) are a separate lane from
//! the seq path: they carry `seq = 0`, are broadcast to live subscribers
//! only, and are NEVER appended to the ring — resuming clients must never
//! be re-delivered a "someone is typing" event, and the ring's contiguous
//! seq-range invariant would break if seq-0 envelopes were interleaved.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Default ring-buffer capacity: last 1000 envelopes per channel.
pub const RING_CAPACITY: usize = 1000;

/// A realtime envelope: `{type, channel_id, seq, ts_ms, body}`.
///
/// `seq` is the durable per-channel sequence for seq-bearing events
/// (`message`); ephemeral events (`typing`, `presence`, `reaction`) always
/// carry `seq = 0` and never touch the ring (see `Hub::publish_ephemeral`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    pub r#type: String,
    pub channel_id: Uuid,
    pub seq: i64,
    pub ts_ms: i64,
    pub body: serde_json::Value,
}

/// Fixed-capacity seq-keyed ring buffer of envelopes.
///
/// Appends arrive in seq order (they come from `next_channel_seq`), so the
/// buffer always holds a contiguous seq range; `replay_after` can therefore
/// answer gap coverage from the oldest retained seq alone.
#[derive(Debug)]
pub struct RingBuffer {
    buf: VecDeque<Envelope>,
    cap: usize,
}

impl RingBuffer {
    pub fn new() -> Self {
        Self::with_capacity(RING_CAPACITY)
    }

    pub fn with_capacity(cap: usize) -> Self {
        assert!(cap > 0, "ring capacity must be positive");
        Self {
            buf: VecDeque::with_capacity(cap),
            cap,
        }
    }

    /// Append an envelope, evicting the oldest one beyond capacity.
    pub fn append(&mut self, env: Envelope) {
        self.buf.push_back(env);
        if self.buf.len() > self.cap {
            self.buf.pop_front();
        }
    }

    /// Envelopes with seq > `last_seq`, in order.
    ///
    /// `Some(vec)` when the ring covers the gap (possibly empty: the client
    /// is caught up, or the channel has no history yet). `None` when the
    /// oldest retained seq is beyond `last_seq + 1` — the gap was evicted
    /// and the caller must answer `{gap}` (client REST-fetches).
    pub fn replay_after(&self, last_seq: i64) -> Option<Vec<Envelope>> {
        match self.buf.front().map(|e| e.seq) {
            None => Some(Vec::new()),
            Some(front) if front > last_seq + 1 => None,
            Some(_) => Some(
                self.buf
                    .iter()
                    .filter(|e| e.seq > last_seq)
                    .cloned()
                    .collect(),
            ),
        }
    }
}

#[derive(Debug)]
struct ChannelHub {
    tx: tokio::sync::broadcast::Sender<Envelope>,
    ring: RingBuffer,
    /// Presence: user_id -> number of live connections on this channel.
    /// A user is "online" in the channel while this entry is non-zero;
    /// transitions (0<->N) drive the ephemeral presence broadcasts.
    online: HashMap<Uuid, u32>,
}

fn fresh_channel() -> ChannelHub {
    // Capacity 1024: lagged broadcast receivers skip missed envelopes by
    // design (they resume via the ring/REST), so there is NO backpressure
    // into the publisher — a slow fan-out can never block a DB commit.
    let (tx, _) = tokio::sync::broadcast::channel(1024);
    ChannelHub {
        tx,
        ring: RingBuffer::new(),
        online: HashMap::new(),
    }
}

/// The hub: one entry per channel that has ever been published to or joined.
#[derive(Debug, Default)]
pub struct Hub(Mutex<HashMap<Uuid, ChannelHub>>);

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, ChannelHub>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record an envelope in the channel's ring and broadcast it. Publishing
    /// to a channel with no subscribers is a no-op on the wire (the ring
    /// still keeps it for later resumes).
    pub fn publish(&self, channel_id: Uuid, env: Envelope) {
        let mut g = self.lock();
        let ch = g.entry(channel_id).or_insert_with(fresh_channel);
        ch.ring.append(env.clone());
        let _ = ch.tx.send(env);
    }

    /// Broadcast an EPHEMERAL envelope (typing / presence / reaction) to the
    /// channel's live subscribers WITHOUT touching the ring. Ephemerals
    /// carry `seq = 0` by convention; appending them to the ring would both
    /// re-deliver stale state on resume and break the contiguous seq-range
    /// invariant `replay_after` relies on.
    pub fn publish_ephemeral(&self, channel_id: Uuid, env: Envelope) {
        let mut g = self.lock();
        let ch = g.entry(channel_id).or_insert_with(fresh_channel);
        let _ = ch.tx.send(env);
    }

    /// Record that `user_id` gained a live connection on `channel_id`.
    /// Returns `true` on the offline -> online transition (first
    /// connection), so callers broadcast a presence event exactly then.
    pub fn user_joined(&self, channel_id: Uuid, user_id: Uuid) -> bool {
        let mut g = self.lock();
        let ch = g.entry(channel_id).or_insert_with(fresh_channel);
        let slot = ch.online.entry(user_id).or_insert(0);
        let first = *slot == 0;
        *slot += 1;
        first
    }

    /// Record that one connection of `user_id` on `channel_id` went away.
    /// Returns `true` on the online -> offline transition (last
    /// connection); unknown user/channel is a no-op (false).
    pub fn user_left(&self, channel_id: Uuid, user_id: Uuid) -> bool {
        let mut g = self.lock();
        let Some(ch) = g.get_mut(&channel_id) else {
            return false;
        };
        let Some(slot) = ch.online.get_mut(&user_id) else {
            return false;
        };
        *slot = slot.saturating_sub(1);
        if *slot == 0 {
            ch.online.remove(&user_id);
            true
        } else {
            false
        }
    }

    /// Distinct users currently connected on `channel_id` (presence dot
    /// count; never persisted).
    pub fn online_count(&self, channel_id: Uuid) -> usize {
        let g = self.lock();
        g.get(&channel_id).map(|ch| ch.online.len()).unwrap_or(0)
    }

    /// Roster of distinct users currently connected on `channel_id`.
    /// Served in `join_ok` so a freshly joined client can render the
    /// presence avatars immediately (transition events only carry deltas).
    pub fn online_users(&self, channel_id: Uuid) -> Vec<Uuid> {
        let g = self.lock();
        let mut users: Vec<Uuid> = g
            .get(&channel_id)
            .map(|ch| ch.online.keys().copied().collect())
            .unwrap_or_default();
        users.sort();
        users
    }

    /// Subscribe to a channel's live envelopes (created on demand).
    pub fn subscribe(&self, channel_id: Uuid) -> tokio::sync::broadcast::Receiver<Envelope> {
        let mut g = self.lock();
        let ch = g.entry(channel_id).or_insert_with(fresh_channel);
        ch.tx.subscribe()
    }

    /// Ring replay for a resume request: `Ok` = replay list (possibly
    /// empty), `Err` = gap (ring does not cover `last_seq + 1`).
    pub fn replay(&self, channel_id: Uuid, last_seq: i64) -> Result<Vec<Envelope>, ()> {
        let g = self.lock();
        match g.get(&channel_id) {
            None => Ok(Vec::new()), // never had traffic: nothing to replay
            Some(ch) => ch.ring.replay_after(last_seq).ok_or(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(channel: Uuid, seq: i64) -> Envelope {
        Envelope {
            r#type: "message".into(),
            channel_id: channel,
            seq,
            ts_ms: seq,
            body: serde_json::json!(seq),
        }
    }

    #[test]
    fn ring_replays_covered_range_in_order() {
        let mut r = RingBuffer::with_capacity(10);
        let ch = Uuid::new_v4();
        for s in 1..=5 {
            r.append(env(ch, s));
        }
        let got = r.replay_after(2).expect("covered");
        let seqs: Vec<i64> = got.iter().map(|e| e.seq).collect();
        assert_eq!(
            seqs,
            vec![3, 4, 5],
            "replay is ordered, excludes <= last_seq"
        );
        // Caught up: covered, zero frames.
        assert!(r.replay_after(5).expect("caught up").is_empty());
    }

    #[test]
    fn ring_evicts_beyond_capacity_and_reports_gap() {
        let mut r = RingBuffer::with_capacity(3);
        let ch = Uuid::new_v4();
        for s in 1..=5 {
            r.append(env(ch, s));
        }
        // seqs 1-2 were evicted: resuming from seq 1 or 0 hits a gap...
        assert!(
            r.replay_after(1).is_none(),
            "seq 2 was needed but evicted: gap"
        );
        assert!(r.replay_after(0).is_none(), "history existed: gap");
        // ...but seq 2 is exactly the oldest retained: fully covered.
        let got = r.replay_after(2).expect("covered");
        assert_eq!(got.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    }

    #[test]
    fn empty_ring_covers_any_resume() {
        let r = RingBuffer::with_capacity(3);
        // Empty ring <=> channel has no history yet.
        assert!(r.replay_after(0).expect("empty").is_empty());
        assert!(r.replay_after(99).expect("empty").is_empty());
    }

    #[tokio::test]
    async fn hub_publish_reaches_subscribers_and_ring() {
        let hub = Hub::new();
        let ch = Uuid::new_v4();
        let mut rx = hub.subscribe(ch);
        // Production invariant: a fresh node's rings fill contiguously from
        // seq 1, so replay from 0 is always covered until eviction.
        hub.publish(ch, env(ch, 1));
        hub.publish(ch, env(ch, 2));
        let got = rx.recv().await.expect("subscriber receives the envelope");
        assert_eq!(got.seq, 1);
        let replay = hub.replay(ch, 0).expect("ring covers from seq 1");
        assert_eq!(replay.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[tokio::test]
    async fn publish_before_subscribe_is_kept_in_ring() {
        let hub = Hub::new();
        let ch = Uuid::new_v4();
        hub.publish(ch, env(ch, 1)); // no subscribers yet
        let replay = hub.replay(ch, 0).expect("covered");
        assert_eq!(replay.len(), 1);
        // A channel that never had traffic replays empty (not a gap).
        assert!(hub.replay(Uuid::new_v4(), 0).expect("fresh").is_empty());
    }

    #[test]
    fn envelope_serde_shape_matches_protocol() {
        let ch = Uuid::new_v4();
        let e = env(ch, 3);
        let v = serde_json::to_value(&e).expect("serialize");
        assert_eq!(v["type"], "message");
        assert_eq!(v["channel_id"], ch.to_string());
        assert_eq!(v["seq"], 3);
        assert_eq!(v["ts_ms"], 3);
        let back: Envelope = serde_json::from_value(v).expect("deserialize");
        assert_eq!(back, e);
    }

    #[tokio::test]
    async fn ephemeral_broadcast_reaches_subscribers_but_never_the_ring() {
        let hub = Hub::new();
        let ch = Uuid::new_v4();
        let mut rx = hub.subscribe(ch);
        hub.publish(ch, env(ch, 1));
        let typing = Envelope {
            r#type: "typing".into(),
            channel_id: ch,
            seq: 0, // ephemerals carry no seq
            ts_ms: 0,
            body: serde_json::json!({ "on": true }),
        };
        hub.publish_ephemeral(ch, typing.clone());
        hub.publish(ch, env(ch, 2));
        // The subscriber sees the ephemeral interleaved on the wire...
        assert_eq!(rx.recv().await.unwrap().seq, 1);
        assert_eq!(
            rx.recv().await.unwrap(),
            typing,
            "ephemeral is broadcast to live subscribers"
        );
        assert_eq!(rx.recv().await.unwrap().seq, 2);
        // ...but the ring only ever holds seq-bearing events: resume replay
        // stays contiguous and never re-delivers typing/presence/reaction.
        let replay = hub.replay(ch, 0).expect("covered");
        assert_eq!(
            replay.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2],
            "ephemerals are absent from the ring"
        );
    }

    #[test]
    fn presence_counts_distinct_users_per_connection() {
        let hub = Hub::new();
        let ch = Uuid::new_v4();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();

        assert!(hub.user_joined(ch, alice), "first connection goes online");
        assert!(
            !hub.user_joined(ch, alice),
            "second connection: already online"
        );
        assert!(hub.user_joined(ch, bob));
        assert_eq!(hub.online_count(ch), 2);

        // One of alice's connections drops: still online.
        assert!(!hub.user_left(ch, alice));
        assert_eq!(hub.online_count(ch), 2);
        // Last connection drops: offline transition.
        assert!(hub.user_left(ch, alice), "last connection goes offline");
        assert_eq!(hub.online_count(ch), 1);
        // Leaving twice / leaving a stranger is a no-op (saturating).
        assert!(!hub.user_left(ch, alice));
        assert!(!hub.user_left(ch, Uuid::new_v4()));
        assert!(
            !hub.user_left(Uuid::new_v4(), bob),
            "unknown channel: no-op"
        );
    }
}
