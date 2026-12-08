//! Pure mention parsing for notification routing (C6).
//!
//! Rules (deliberately ASCII-only; non-ASCII display names simply never
//! match — a known simplification, the token charset below is fixed):
//! - A mention candidate is `@token` where the `@` sits at the start of the
//!   body or right after whitespace (this word-start rule is what excludes
//!   email addresses like `tom@x.com` from ever matching), and `token` is
//!   the maximal run of `[A-Za-z0-9_.-]` characters (it stops at the first
//!   other character, including whitespace and punctuation).
//! - `@here` targets every member with kind `here`; `@channel` and `@all`
//!   target every member with kind `all` (both match case-insensitively).
//! - Any other token matches a member's display name case-insensitively,
//!   EXACTLY, with kind `mention`.
//!
//! One target per user: a user hit through several tokens appears once,
//! with the strongest kind they received (precedence: mention > here > all).

use std::collections::HashMap;
use uuid::Uuid;

/// The kind of a notification trigger, as stored on the `notifications` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionKind {
    Mention,
    Here,
    All,
}

impl MentionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MentionKind::Mention => "mention",
            MentionKind::Here => "here",
            MentionKind::All => "all",
        }
    }

    /// Lower rank = stronger trigger; used for the one-target-per-user dedupe.
    fn rank(self) -> u8 {
        match self {
            MentionKind::Mention => 0,
            MentionKind::Here => 1,
            MentionKind::All => 2,
        }
    }

    fn from_rank(rank: u8) -> Self {
        match rank {
            0 => MentionKind::Mention,
            1 => MentionKind::Here,
            _ => MentionKind::All,
        }
    }
}

/// One user targeted by the body, with the strongest trigger kind that hit them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub user_id: Uuid,
    pub kind: MentionKind,
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-'
}

/// Parse the mention targets in `body` against the channel's member list
/// (`(user_id, display_name)` pairs). The result is deduplicated per user
/// (strongest kind wins) and sorted by user id for determinism.
pub fn parse_mention_targets(body: &str, members: &[(Uuid, String)]) -> Vec<Target> {
    let bytes = body.as_bytes();
    // user_id -> rank of the strongest kind seen so far.
    let mut best: HashMap<Uuid, u8> = HashMap::new();

    let record = |best: &mut HashMap<Uuid, u8>, id: Uuid, kind: MentionKind| {
        let rank = kind.rank();
        match best.get(&id) {
            None => {
                best.insert(id, rank);
            }
            Some(&current) if current > rank => {
                best.insert(id, rank);
            }
            Some(_) => {}
        }
    };

    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }
        // Word-start rule: `@` must open the body or follow whitespace.
        // `tom@x.com` has `m` before the `@`, so email addresses can never
        // start a mention token.
        if i > 0 && !bytes[i - 1].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && is_token_char(bytes[end]) {
            end += 1;
        }
        let token = &body[start..end];
        if !token.is_empty() {
            if token.eq_ignore_ascii_case("here") {
                for (id, _) in members {
                    record(&mut best, *id, MentionKind::Here);
                }
            } else if token.eq_ignore_ascii_case("channel") || token.eq_ignore_ascii_case("all") {
                for (id, _) in members {
                    record(&mut best, *id, MentionKind::All);
                }
            } else {
                for (id, name) in members {
                    if name.eq_ignore_ascii_case(token) {
                        record(&mut best, *id, MentionKind::Mention);
                    }
                }
            }
        }
        i = end;
    }

    let mut targets: Vec<Target> = best
        .into_iter()
        .map(|(id, rank)| Target {
            user_id: id,
            kind: MentionKind::from_rank(rank),
        })
        .collect();
    targets.sort_by_key(|a| a.user_id);
    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(n: u8) -> Uuid {
        Uuid::from_u128(u128::from(n))
    }

    fn members() -> Vec<(Uuid, String)> {
        vec![
            (u(1), "Alice".into()),
            (u(2), "bob.smith".into()),
            (u(3), "Chen".into()),
        ]
    }

    fn ids(targets: &[Target]) -> Vec<Uuid> {
        targets.iter().map(|t| t.user_id).collect()
    }

    #[test]
    fn exact_and_case_insensitive_match() {
        let m = members();
        let t = parse_mention_targets("ping @Alice", &m);
        assert_eq!(ids(&t), vec![u(1)]);
        assert_eq!(t[0].kind, MentionKind::Mention);
        assert_eq!(
            parse_mention_targets("@aLiCe up?", &m),
            vec![Target {
                user_id: u(1),
                kind: MentionKind::Mention
            }]
        );
        // Tokens with dots are part of the name charset.
        assert_eq!(ids(&parse_mention_targets("@bob.smith", &m)), vec![u(2)]);
    }

    #[test]
    fn word_start_only_no_match_mid_token() {
        let m = members();
        assert!(
            parse_mention_targets("x@Alice", &m).is_empty(),
            "`@` mid-token (email-like) is never a mention start"
        );
        assert!(
            parse_mention_targets("(@Alice)", &m).is_empty(),
            "punctuation before `@` blocks the token"
        );
        assert_eq!(ids(&parse_mention_targets("hi @Chen, ok?", &m)), vec![u(3)]);
    }

    #[test]
    fn here_targets_all_members_as_here() {
        let m = members();
        let t = parse_mention_targets("heads up @here", &m);
        assert_eq!(ids(&t), vec![u(1), u(2), u(3)]);
        assert!(t.iter().all(|t| t.kind == MentionKind::Here));
    }

    #[test]
    fn channel_and_all_alias_target_all_members_as_all() {
        let m = members();
        for token in ["@channel", "@Channel", "@all", "@ALL"] {
            let t = parse_mention_targets(&format!("fyi {token}"), &m);
            assert_eq!(ids(&t), vec![u(1), u(2), u(3)], "token {token}");
            assert!(
                t.iter().all(|t| t.kind == MentionKind::All),
                "token {token} yields kind all"
            );
        }
    }

    #[test]
    fn multiple_distinct_mentions() {
        let m = members();
        let t = parse_mention_targets("@Alice @Chen, please", &m);
        assert_eq!(ids(&t), vec![u(1), u(3)]);
        assert!(t.iter().all(|t| t.kind == MentionKind::Mention));
    }

    #[test]
    fn one_user_twice_plus_channel_collapse_to_single_mention_row() {
        let m = members();
        // Alice is named twice explicitly AND covered by @channel: she gets
        // ONE target, and it is the strongest kind she received (mention).
        let t = parse_mention_targets("@Alice hi @Alice, @channel please read", &m);
        let alice: Vec<&Target> = t.iter().filter(|t| t.user_id == u(1)).collect();
        assert_eq!(alice.len(), 1, "one row per user");
        assert_eq!(alice[0].kind, MentionKind::Mention);
        // The other members are reached only through @channel.
        assert_eq!(ids(&t), vec![u(1), u(2), u(3)]);
        let chen: Vec<&Target> = t.iter().filter(|t| t.user_id == u(3)).collect();
        assert_eq!(chen[0].kind, MentionKind::All);
    }

    #[test]
    fn here_upgrades_over_all_but_not_over_mention() {
        let m = members();
        // @here + @all for everyone: strongest = here.
        let t = parse_mention_targets("@here @all", &m);
        assert!(t.iter().all(|t| t.kind == MentionKind::Here));
    }

    #[test]
    fn email_address_in_body_yields_zero_targets() {
        let m = members();
        assert!(
            parse_mention_targets("mail alice@example.com about the invoice", &m).is_empty(),
            "email addresses are excluded by the word-start rule"
        );
        assert!(
            parse_mention_targets("reply to bob.smith@x.io thanks", &m).is_empty(),
            "token charset stops at `@`, so the local part is just prose"
        );
    }

    #[test]
    fn token_stops_at_punctuation_after_match() {
        let m = members();
        // `!` is outside the charset: the token is `Alice`, which matches.
        assert_eq!(ids(&parse_mention_targets("hey @Alice!", &m)), vec![u(1)]);
        // A longer token is an exact-match failure (no substring matching).
        assert!(parse_mention_targets("@AliceWang", &m).is_empty());
    }

    #[test]
    fn empty_body_and_empty_member_list() {
        assert!(parse_mention_targets("", &members()).is_empty());
        assert!(parse_mention_targets("@here", &[]).is_empty());
    }
}
