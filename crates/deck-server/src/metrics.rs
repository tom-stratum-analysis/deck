//! Tiny hand-rolled metrics in Prometheus text format (no prometheus crate).
//! Counters are monotonic u64s; gauges are rendered at request time.

use std::sync::atomic::{AtomicU64, Ordering};

/// Process-lifetime + active-connection metrics.
#[derive(Debug, Default)]
pub struct Metrics {
    /// Active WebSocket connections (gauge, incremented by the WS layer).
    pub ws_connections: AtomicU64,
    /// Messages published to the hub (lifetime counter).
    pub messages_published_total: AtomicU64,
    /// Resume requests answered with `{gap}` (lifetime counter).
    pub resume_gaps_total: AtomicU64,
}

impl Metrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Render the Prometheus text exposition format.
    /// `connections_active` is the live Postgres pool size (gauge).
    pub fn render(&self, connections_active: u64) -> String {
        let mut s = String::new();
        s.push_str("# HELP deck_connections_active Active Postgres pool connections\n");
        s.push_str("# TYPE deck_connections_active gauge\n");
        s.push_str(&format!("deck_connections_active {connections_active}\n"));
        s.push_str("# HELP deck_ws_connections Active WebSocket connections\n");
        s.push_str("# TYPE deck_ws_connections gauge\n");
        s.push_str(&format!(
            "deck_ws_connections {}\n",
            self.ws_connections.load(Ordering::SeqCst)
        ));
        s.push_str("# HELP deck_messages_published_total Messages published to the hub\n");
        s.push_str("# TYPE deck_messages_published_total counter\n");
        s.push_str(&format!(
            "deck_messages_published_total {}\n",
            self.messages_published_total.load(Ordering::SeqCst)
        ));
        s.push_str(
            "# HELP deck_resume_gaps_total Resume requests that fell outside the ring buffer\n",
        );
        s.push_str("# TYPE deck_resume_gaps_total counter\n");
        s.push_str(&format!(
            "deck_resume_gaps_total {}\n",
            self.resume_gaps_total.load(Ordering::SeqCst)
        ));
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_is_prometheus_text() {
        let m = Metrics::new();
        m.ws_connections.fetch_add(2, Ordering::SeqCst);
        m.messages_published_total.fetch_add(5, Ordering::SeqCst);
        m.resume_gaps_total.fetch_add(1, Ordering::SeqCst);
        let out = m.render(7);
        assert!(out.contains("deck_connections_active 7"));
        assert!(out.contains("# TYPE deck_connections_active gauge"));
        assert!(out.contains("deck_ws_connections 2"));
        assert!(out.contains("# TYPE deck_ws_connections gauge"));
        assert!(out.contains("deck_messages_published_total 5"));
        assert!(out.contains("# TYPE deck_messages_published_total counter"));
        assert!(out.contains("deck_resume_gaps_total 1"));
        assert!(out.contains("# TYPE deck_resume_gaps_total counter"));
    }
}
