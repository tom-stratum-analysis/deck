//! In-memory access-token sessions.
//!
//! Deliberate simplification: access tokens live in process memory only and
//! are LOST ON RESTART BY DESIGN — refresh tokens (Postgres, see `auth`)
//! survive a restart and are the re-entry path. Multi-node later = stateless
//! WS + pub/sub, with sessions in a shared store (e.g. Redis) or opaque
//! tokens verified against Postgres.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Access-token lifetime: 24 hours.
pub const ACCESS_TOKEN_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Default)]
struct Inner {
    /// token -> (user, expiry)
    tokens: HashMap<String, (Uuid, Instant)>,
}

/// The session map. Shared via Arc; one std Mutex with tiny critical
/// sections (a handful of hash lookups).
#[derive(Debug, Default)]
pub struct Sessions(Mutex<Inner>);

impl Sessions {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Issue a fresh access token for `user_id`: 32 random bytes, hex
    /// (64 chars), with the 24 h TTL. Issues are rare (login/register), so
    /// each one doubles as a lazy sweep of expired tokens.
    pub fn issue(&self, user_id: Uuid) -> String {
        let bytes: [u8; 32] = rand::random();
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        self.evict_expired();
        self.insert(&token, user_id, Instant::now() + ACCESS_TOKEN_TTL);
        token
    }

    /// Insert a token with an explicit expiry.
    fn insert(&self, token: &str, user_id: Uuid, expires: Instant) {
        let mut g = self.lock();
        g.tokens.insert(token.to_string(), (user_id, expires));
    }

    /// Resolve a token to its user; unknown or expired tokens return None.
    /// Expired tokens are evicted on the way.
    pub fn lookup(&self, token: &str) -> Option<Uuid> {
        let mut g = self.lock();
        let (user, expires) = g.tokens.get(token)?;
        if *expires <= Instant::now() {
            drop_token(&mut g, token);
            None
        } else {
            Some(*user)
        }
    }

    /// Revoke one token. True if it was present.
    pub fn revoke(&self, token: &str) -> bool {
        let mut g = self.lock();
        drop_token(&mut g, token).is_some()
    }

    /// Revoke EVERY access token of `user_id` (deactivation, password
    /// change — C6). Returns how many tokens were removed.
    pub fn revoke_user(&self, user_id: Uuid) -> usize {
        let mut g = self.lock();
        let dead: Vec<String> = g
            .tokens
            .iter()
            .filter(|(_, entry)| entry.0 == user_id)
            .map(|(t, _)| t.clone())
            .collect();
        for t in &dead {
            g.tokens.remove(t);
        }
        dead.len()
    }

    /// Drop all expired tokens; returns how many were removed.
    pub fn evict_expired(&self) -> usize {
        let mut g = self.lock();
        let now = Instant::now();
        let dead: Vec<String> = g
            .tokens
            .iter()
            .filter(|(_, entry)| entry.1 <= now)
            .map(|(t, _)| t.clone())
            .collect();
        for t in &dead {
            g.tokens.remove(t);
        }
        dead.len()
    }
}

/// Remove one token; returns its user.
fn drop_token(g: &mut Inner, token: &str) -> Option<Uuid> {
    g.tokens.remove(token).map(|(user, _)| user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_and_lookup_roundtrip() {
        let s = Sessions::new();
        let u = Uuid::new_v4();
        let t = s.issue(u);
        assert_eq!(t.len(), 64, "32 random bytes hex");
        assert_eq!(s.lookup(&t), Some(u));
        assert_ne!(s.issue(u), t, "tokens are random");
        assert_eq!(s.lookup("garbage"), None);
    }

    #[test]
    fn expired_token_is_not_resolved() {
        let s = Sessions::new();
        let u = Uuid::new_v4();
        s.insert("expired", u, Instant::now() - Duration::from_secs(1));
        assert_eq!(s.lookup("expired"), None);
        s.insert("alive", u, Instant::now() + ACCESS_TOKEN_TTL);
        assert_eq!(s.lookup("alive"), Some(u));
    }

    #[test]
    fn evict_expired_removes_only_dead_tokens() {
        let s = Sessions::new();
        let u = Uuid::new_v4();
        s.insert("a", u, Instant::now() + Duration::from_secs(10));
        s.insert("b", u, Instant::now() - Duration::from_secs(10));
        assert_eq!(s.evict_expired(), 1);
        assert_eq!(s.lookup("a"), Some(u));
        assert_eq!(s.lookup("b"), None);
        assert_eq!(s.evict_expired(), 0, "second pass finds nothing");
    }

    #[test]
    fn revoke_removes_token() {
        let s = Sessions::new();
        let u = Uuid::new_v4();
        let t = s.issue(u);
        assert!(s.revoke(&t));
        assert_eq!(s.lookup(&t), None);
        assert!(!s.revoke(&t), "second revoke is a no-op");
    }

    #[test]
    fn revoke_user_drops_only_that_users_tokens() {
        let s = Sessions::new();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let a1 = s.issue(alice);
        let a2 = s.issue(alice);
        let b1 = s.issue(bob);
        assert_eq!(s.revoke_user(alice), 2, "both of alice's tokens");
        assert_eq!(s.lookup(&a1), None);
        assert_eq!(s.lookup(&a2), None);
        assert_eq!(s.lookup(&b1), Some(bob), "other users are untouched");
        assert_eq!(s.revoke_user(alice), 0, "second pass is a no-op");
    }
}
