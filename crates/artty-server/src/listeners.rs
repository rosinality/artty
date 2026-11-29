//! Sources' listeners: a program (a mail or chat watcher) that listens for
//! messages to its source (`artty feed listen --source slack`), sent from
//! the feed by `@slack`. While it listens, the source is its own: only it
//! posts as the source (with the token it was given).
//!
//! A listener long-polls (`Listen`, with its token), a few seconds at a
//! time (the server can't tell one that's gone while it waits). It's taken
//! to be there for [`LEASE`] after it last asked (or while it waits); after
//! that the source is free for another (until one comes, it's still the
//! last one's), and messages to it are refused (nobody's there to take
//! them). One that comes after another gets what that one didn't have
//! (asked for what came after: one gone as it was given some may have had
//! them, and they come again). Nothing
//! here outlives the server: a listener listens again after a restart.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use artty_core::control::{AskFrom, SourceMessage};

/// How long a listener waits for messages at most each time it asks.
pub const POLL: Duration = Duration::from_secs(5);
/// How long a listener is taken to be there after it last asked (more than
/// a wait, and the moment till it asks again).
pub const LEASE: Duration = Duration::from_secs(10);
/// Messages kept for a listener, at most (it's had the older ones).
const KEPT: usize = 200;

struct Claim {
    token: String,
    last: Instant,
    inbox: VecDeque<SourceMessage>,
    /// The last message a listener had (it asked for those after it).
    delivered: u64,
    /// The tab the listener runs in, if one of artty's.
    by: Option<AskFrom>,
}

#[derive(Default)]
pub struct Listeners {
    claims: HashMap<String, Claim>,
}

/// A token no one can guess.
fn new_token() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if read.is_err() {
        // (Never, short of a broken system: still unlikely to be guessed.)
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let nanos = now.map_or(0, |d| d.as_nanos());
        bytes = (nanos ^ u128::from(std::process::id()) << 64).to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Listeners {
    /// Someone listens for `source` (`waiting`: one is waiting for it now)?
    pub fn live(&self, source: &str, now: Instant, waiting: bool) -> bool {
        self.claims.get(source).is_some_and(|c| waiting || now - c.last < LEASE)
    }

    /// A `Listen` for `source`, with `token` if it has one: its token (a
    /// new one, the source taken, if none was given; `by`: the tab it's
    /// from).
    pub fn listen(
        &mut self,
        source: &str,
        token: Option<&str>,
        by: Option<AskFrom>,
        now: Instant,
        waiting: bool,
    ) -> Result<String, String> {
        let live = self.live(source, now, waiting);
        match (self.claims.get_mut(source), token) {
            (Some(claim), Some(token)) if claim.token == token => {
                claim.last = now;
                Ok(claim.token.clone())
            },
            (Some(_), _) if live => Err(format!("another program listens for @{source}")),
            (_, Some(_)) => Err(format!(
                "not listening for @{source} now (gone too long): listen again, without a token"
            )),
            (_, None) => {
                // (What the last one didn't get, kept for this one.)
                let (inbox, delivered) = match self.claims.remove(source) {
                    Some(old) => (old.inbox, old.delivered),
                    None => (VecDeque::new(), 0),
                };
                let token = new_token();
                let claim = Claim { token: token.clone(), last: now, inbox, delivered, by };
                self.claims.insert(source.to_owned(), claim);
                Ok(token)
            },
        }
    }

    /// Where a listener of `source` goes on from: the last message given.
    pub fn delivered(&self, source: &str) -> u64 {
        self.claims.get(source).map_or(0, |c| c.delivered)
    }

    /// `source`'s listener had the messages up to `last` (it asks for
    /// those after).
    pub fn given(&mut self, source: &str, last: u64) {
        if let Some(claim) = self.claims.get_mut(source) {
            claim.delivered = claim.delivered.max(last);
        }
    }

    /// May a post be made as `source`, with `token`? While someone listens
    /// for it, only by them.
    pub fn may_post(
        &self,
        source: &str,
        token: Option<&str>,
        now: Instant,
        waiting: bool,
    ) -> Result<(), String> {
        match self.claims.get(source) {
            Some(claim) if self.live(source, now, waiting) && token != Some(&claim.token) => {
                Err(format!("a program listens for @{source}: only it posts as it (its token)"))
            },
            _ => Ok(()),
        }
    }

    /// A message for `source`'s listener: its id.
    pub fn send(
        &mut self,
        source: &str,
        text: String,
        from: Option<AskFrom>,
        now: Instant,
        waiting: bool,
    ) -> Result<u64, String> {
        if !self.live(source, now, waiting) {
            return Err(format!("nothing listens for @{source} now"));
        }
        let claim = self.claims.get_mut(source).expect("live");
        let id = crate::queue::next_id();
        claim.inbox.push_back(SourceMessage { id, at_ms: crate::queue::now_ms(), text, from });
        if claim.inbox.len() > KEPT {
            claim.inbox.pop_front();
        }
        Ok(id)
    }

    /// Messages for `source` after `after`, oldest first.
    pub fn since(&self, source: &str, after: u64) -> Vec<SourceMessage> {
        let Some(claim) = self.claims.get(source) else { return Vec::new() };
        claim.inbox.iter().filter(|m| m.id > after).cloned().collect()
    }

    /// The sources listened for now (`waiting`: whether one's listener is
    /// waiting), with the tab each listener runs in.
    pub fn listening(
        &self,
        now: Instant,
        waiting: impl Fn(&str) -> bool,
    ) -> Vec<(String, Option<AskFrom>)> {
        let mut names: Vec<(String, Option<AskFrom>)> = self
            .claims
            .iter()
            .filter(|(s, _)| self.live(s, now, waiting(s)))
            .map(|(s, c)| (s.clone(), c.by.clone()))
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_is_its_listeners() {
        let mut listeners = Listeners::default();
        let now = Instant::now();
        let token = listeners.listen("slack", None, None, now, false).unwrap();
        assert_eq!(token.len(), 32);
        // Taken: not by another, nor posted as but by it.
        assert!(listeners.listen("slack", None, None, now, false).is_err());
        assert!(listeners.listen("slack", Some("guess"), None, now, false).is_err());
        assert!(listeners.may_post("slack", None, now, false).is_err());
        assert!(listeners.may_post("slack", Some(&token), now, false).is_ok());
        assert!(listeners.may_post("gpu", None, now, false).is_ok());
        assert_eq!(listeners.listen("slack", Some(&token), None, now, false), Ok(token.clone()));

        let id = listeners.send("slack", "hi".into(), None, now, false).unwrap();
        assert_eq!(listeners.since("slack", 0).len(), 1);
        assert!(listeners.since("slack", id).is_empty());
        listeners.given("slack", id);
        assert_eq!(listeners.delivered("slack"), id);
        assert!(listeners.send("gmail", "hi".into(), None, now, false).is_err());
        let late = listeners.send("slack", "not given".into(), None, now, false).unwrap();
        assert_eq!(listeners.listening(now, |_| false), [("slack".to_owned(), None)]);

        // Gone a while (not waiting): free for another; messages refused.
        let later = now + LEASE + Duration::from_secs(1);
        assert!(listeners.live("slack", later, true), "still waiting");
        assert!(listeners.send("slack", "hi".into(), None, later, false).is_err());
        assert!(listeners.may_post("slack", None, later, false).is_ok());
        // Its listener back, no one else having come: still its.
        assert_eq!(listeners.listen("slack", Some(&token), None, later, false), Ok(token.clone()));
        // Another, once it's gone: the old token's no good then.
        let gone = later + LEASE + Duration::from_secs(1);
        let again = listeners.listen("slack", None, None, gone, false).unwrap();
        assert_ne!(again, token);
        assert!(listeners.listen("slack", Some(&token), None, gone, false).is_err());
        // What the one gone didn't get, the next does.
        let after = listeners.delivered("slack");
        let next: Vec<u64> = listeners.since("slack", after).iter().map(|m| m.id).collect();
        assert_eq!(next, [late]);
    }
}
