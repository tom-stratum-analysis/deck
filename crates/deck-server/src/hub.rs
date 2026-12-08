//! Single-node in-memory fan-out hub: per-channel broadcast + seq ring
//! buffer.
//!
//! Deliberate simplification (PLAN §3): single node, at-most-once delivery —
//! the Postgres commit + per-channel seq is the truth. Multi-node later =
//! stateless WS nodes + Redis/NATS pub/sub; the ring buffer stays local (a
//! replay convenience for in-flight reconnects).

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Default ring-buffer capacity: last 1000 envelopes per channel.
pub const RING_CAPACITY: usize = 1000;

/// A realtime envelope: `{type, channel_id, seq, ts_ms, body}`.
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
}

fn fresh_channel() -> ChannelHub {
    // Capacity 1024: lagged broadcast receivers skip missed envelopes by
    // design (they resume via the ring/REST), so there is NO backpressure
    // into the publisher — a slow fan-out can never block a DB commit.
    let (tx, _) = tokio::sync::broadcast::channel(1024);
    ChannelHub {
        tx,
        ring: RingBuffer::new(),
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
}
