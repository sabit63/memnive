//! Only the dispatcher publishes completed renders. A suspended search takes
//! a fresh snapshot when it resumes, after any intervening turns.
use memnive_core::InputId;
use std::{
    cell::RefCell,
    collections::{HashSet, VecDeque},
};
use uuid::Uuid;

const MAX_SESSIONS: usize = 256;
pub(super) const MAX_QUOTES: usize = 4096;

#[derive(Default)]
pub(in crate::worker::dispatcher) struct Sessions(RefCell<VecDeque<Entry>>);

#[derive(PartialEq)]
struct Key {
    persona: String,
    work_boundary: bool,
    generation: Option<Uuid>,
    // The SDK session already incorporates the relay registration.
    session: String,
}

struct Entry {
    request: Request,
    delivered: Delivery,
}

pub(super) struct Request {
    key: Key,
    turn: String,
    pub before: History,
    pub existing_only: bool,
}

impl Request {
    pub(super) fn work_boundary(&self) -> bool {
        self.key.work_boundary
    }
}

// Full records have no digest. A long record may supply several distinct excerpts.
type QuoteKey = (InputId, Option<[u8; 32]>);

#[derive(Default)]
pub(super) struct Delivery {
    pub full: bool,
    /// All earlier messages considered on a full render, including omitted quotes.
    pub earlier_candidates: Option<HashSet<InputId>>,
    pub notes: [u8; 32],
    pub direction: Option<[u8; 32]>,
    pub quoted: HashSet<QuoteKey>,
}

#[derive(Clone, Default)]
pub(super) struct History {
    /// Earlier candidates from the last full render, independent of slim turns.
    pub earlier_baseline: Option<HashSet<InputId>>,
    /// None means this turn needs the full persona, including unchanged notes.
    pub notes: Option<[u8; 32]>,
    /// Only active guidance has a digest. Once removed, slim turns stay quiet.
    pub direction: Option<[u8; 32]>,
    pub quoted: HashSet<QuoteKey>,
    since_full: u32,
}

impl History {
    pub fn full(&self) -> bool {
        self.notes.is_none()
    }

    fn reset_for_full(&mut self) {
        *self = Self {
            earlier_baseline: self.earlier_baseline.take(),
            direction: self.direction,
            ..Self::default()
        };
    }
}

impl Sessions {
    #[cfg(test)]
    pub(in crate::worker::dispatcher) fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub(super) fn start(
        &self,
        persona: &str,
        generation: Option<Uuid>,
        session: &str,
        turn: &str,
        interval: Option<u32>,
        work_boundary: bool,
    ) -> Request {
        let key = Key {
            persona: persona.into(),
            work_boundary,
            generation,
            session: session.into(),
        };
        let entries = self.0.borrow();
        let before = entries
            .iter()
            .find(|e| e.request.key == key)
            .map_or_default(|entry| entry.history(turn, interval));
        Request {
            key,
            turn: turn.into(),
            before,
            existing_only: false,
        }
    }

    pub(super) fn record(&self, mut request: Request, delivered: Delivery) {
        let mut entries = self.0.borrow_mut();
        let previous_len = entries.len();
        // A different persona has replaced the previous one in the host's history.
        entries.retain(|e| e.request.key.session != request.key.session);
        if request.existing_only && entries.len() == previous_len {
            return;
        }
        if delivered.full {
            // Evict if the candidate set was too large to snapshot safely.
            if delivered.earlier_candidates.is_none() {
                return;
            }
            // The SDK can force a full turn even before the scheduled refresh.
            request.before.reset_for_full();
        }
        // Treat an oversized history like an evicted session. The next turn
        // then gets a safe full refresh instead of a partial set of quotes.
        if request.before.quoted.len() + delivered.quoted.len() > MAX_QUOTES {
            return;
        }
        if entries.len() == MAX_SESSIONS {
            entries.pop_front();
        }
        entries.push_back(Entry { request, delivered });
    }
}

impl Entry {
    fn history(&self, turn: &str, interval: Option<u32>) -> History {
        // Replay the latest request against its original baseline. Never cache
        // rendered text: notes, forgotten records and permissions may change.
        if self.request.turn == turn {
            return self.request.before.clone();
        }
        let mut history = if self.delivered.full {
            History {
                earlier_baseline: self.delivered.earlier_candidates.clone(),
                ..History::default()
            }
        } else {
            self.request.before.clone()
        };
        history.quoted.extend(&self.delivered.quoted);
        history.notes = Some(self.delivered.notes);
        history.direction = self.delivered.direction;
        history.since_full = history.since_full.saturating_add(1);
        if interval.is_some_and(|n| n > 0 && history.since_full >= n) {
            history.reset_for_full();
        }
        history
    }
}

#[test]
fn history_expires_on_eviction_and_persona_recreation() {
    let sessions = Sessions::default();
    let start = |id: usize, turn| sessions.start("mira", None, &id.to_string(), turn, None, false);
    for id in 0..MAX_SESSIONS {
        sessions.record(start(id, "1"), Delivery::default());
    }
    sessions.record(start(0, "2"), Delivery::default());
    // A failed attempt does not promote session 1.
    assert!(!start(1, "2").before.full());
    sessions.record(start(MAX_SESSIONS, "1"), Delivery::default());
    assert!(start(1, "2").before.full());
    assert!(!start(0, "3").before.full());
    assert!(
        sessions
            .start("mira", Some(Uuid::new_v4()), "0", "3", None, false)
            .before
            .full()
    );
}

#[test]
fn switching_back_to_a_persona_requires_full_context() {
    let sessions = Sessions::default();
    let start = |persona, turn| sessions.start(persona, None, "chat", turn, None, false);
    sessions.record(start("a", "1"), Delivery::default());
    assert!(!start("a", "2").before.full());
    let other = start("b", "2");
    assert!(other.before.full());
    sessions.record(other, Delivery::default());
    assert!(start("a", "3").before.full());
}

#[test]
fn work_boundary_toggle_refreshes_even_on_a_same_turn_retry() {
    let sessions = Sessions::default();
    let start = |turn, enabled| sessions.start("mira", None, "chat", turn, None, enabled);
    let full = || Delivery {
        full: true,
        earlier_candidates: Some(HashSet::new()),
        ..Delivery::default()
    };
    sessions.record(start("first", false), full());
    for (turn, enabled) in [("second", true), ("third", false)] {
        let slim = start(turn, !enabled);
        assert!(!slim.before.full());
        sessions.record(slim, Delivery::default());

        let changed = start(turn, enabled);
        assert!(changed.before.full());
        sessions.record(changed, full());
        let retry = start(turn, enabled);
        assert!(retry.before.full());
        sessions.record(retry, full());
        assert_eq!(sessions.len(), 1);
    }
    assert!(!start("fourth", false).before.full());
}

#[test]
fn periodic_refresh_starts_a_new_quote_history() {
    let sessions = Sessions::default();
    let start = |turn| sessions.start("a", None, "chat", turn, Some(2), false);
    let quote = (InputId::from_bytes([1; 16]), Some([2; 32]));
    sessions.record(
        start("1"),
        Delivery {
            full: true,
            earlier_candidates: Some(HashSet::from([quote.0])),
            quoted: HashSet::from([quote]),
            ..Delivery::default()
        },
    );
    let second = start("2");
    assert!(second.before.quoted.contains(&quote));
    sessions.record(second, Delivery::default());
    let third = start("3");
    assert!(third.before.full());
    assert!(third.before.quoted.is_empty());
    let baseline = Some(HashSet::from([quote.0]));
    assert_eq!(third.before.earlier_baseline, baseline);
    sessions.record(
        third,
        Delivery {
            full: true,
            earlier_candidates: Some(HashSet::new()),
            ..Delivery::default()
        },
    );
    assert_eq!(start("3").before.earlier_baseline, baseline);
    let fourth = start("4").before;
    assert!(fourth.quoted.is_empty());
    assert_eq!(fourth.earlier_baseline, Some(HashSet::new()));
}

#[test]
fn full_only_sessions_do_not_displace_incremental_history() {
    let sessions = Sessions::default();
    let start = |id: &str, turn| sessions.start("mira", None, id, turn, None, false);
    let full = |id| {
        let mut request = start(id, "2");
        request.existing_only = true;
        sessions.record(
            request,
            Delivery {
                full: true,
                earlier_candidates: Some(HashSet::new()),
                notes: [1; 32],
                ..Delivery::default()
            },
        );
    };
    sessions.record(start("tracked", "1"), Delivery::default());
    full("untracked");
    assert_eq!(sessions.len(), 1);
    full("tracked");
    assert_eq!(start("tracked", "3").before.notes, Some([1; 32]));
}
