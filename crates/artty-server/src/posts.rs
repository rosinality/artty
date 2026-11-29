//! Posts: messages for the feed from outside agents' turns (`artty feed
//! post`): a source's (a cluster monitor, a mail watcher), or an agent's own
//! from its pane, to say something between turns, or that the user's needed.
//!
//! Kept, the newest so many, beside threads' entries (their `seq`s from the
//! same sequence, so the feed reads both by one cursor), and on disk with
//! the server's other records. One from a pane that needs the user is in
//! the queue (as that pane waiting) until the pane's seen.

use std::collections::VecDeque;

use artty_core::control::{AskFrom, Post};
use artty_core::layout::PaneId;

/// Posts kept, at most (the oldest go first).
const MOST: usize = 500;
/// A post's text, at most (in characters; the rest is cut).
pub const LONGEST: usize = 4000;
/// A source's name, at most (in characters).
const NAME: usize = 40;

#[derive(Default)]
pub struct Posts {
    /// Oldest first.
    list: VecDeque<Post>,
    /// Posts from panes that still need the user, by `seq`.
    open: Vec<u64>,
    /// Changed since last kept.
    changed: bool,
}

/// As kept on disk: posts from panes by their panes' threads' keys (a pane
/// reopened after a restart has another id).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedPosts {
    pub posts: Vec<(Option<u64>, Post)>,
    #[serde(default)]
    pub open: Vec<u64>,
}

/// `source` as a name to post by: trimmed, short, and only letters, digits
/// and `-_.` (it's shown after `@`).
pub fn source_name(source: &str) -> Result<String, String> {
    let name = source.trim().trim_start_matches('@');
    if name.is_empty() {
        return Err("--source: empty".into());
    }
    if name.chars().count() > NAME {
        return Err(format!("--source: {NAME} characters at most"));
    }
    if !name.chars().all(|c| c.is_alphanumeric() || "-_.".contains(c)) {
        return Err(format!("--source: letters, digits, - _ and . only (not {name:?})"));
    }
    Ok(name.to_owned())
}

/// `text` as a post's: no terminal controls (it's printed in terminals),
/// lines and tabs kept; at most [`LONGEST`] characters.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(LONGEST * 4));
    for (i, c) in text.trim_end().chars().enumerate() {
        if i == LONGEST {
            out.push('…');
            break;
        }
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => {},
            c if c.is_control() => out.push('�'),
            c => out.push(c),
        }
    }
    out
}

impl Posts {
    /// Add one; it.
    pub fn add(
        &mut self,
        source: Option<String>,
        from: Option<AskFrom>,
        text: String,
        needs_you: bool,
    ) -> Post {
        let post = Post {
            seq: crate::queue::next_id(),
            at_ms: crate::queue::now_ms(),
            source,
            pane: from.as_ref().map(|f| f.pane),
            tab: from.as_ref().map(|f| f.title.clone()),
            agent: from.and_then(|f| f.agent),
            text,
            needs_you,
        };
        if needs_you && post.pane.is_some() {
            self.open.push(post.seq);
        }
        self.list.push_back(post.clone());
        if self.list.len() > MOST
            && let Some(old) = self.list.pop_front()
        {
            self.open.retain(|&seq| seq != old.seq);
        }
        self.changed = true;
        post
    }

    /// The newest's `seq` (0: none).
    pub fn newest(&self) -> u64 {
        self.list.back().map_or(0, |p| p.seq)
    }

    /// Those after `after`, oldest first.
    pub fn since(&self, after: u64) -> Vec<Post> {
        let newer = self.list.iter().rev().take_while(|p| p.seq > after);
        let mut found: Vec<Post> = newer.cloned().collect();
        found.reverse();
        found
    }

    /// Those posted at `since_ms` or later, oldest first.
    pub fn since_ms(&self, since_ms: u64) -> Vec<Post> {
        self.list.iter().filter(|p| p.at_ms >= since_ms).cloned().collect()
    }

    /// Posts from panes that need the user, oldest first.
    pub fn open(&self) -> impl Iterator<Item = &Post> {
        self.list.iter().filter(|p| self.open.contains(&p.seq))
    }

    /// The pane was seen (or closed): its posts don't need the user now.
    pub fn read_pane(&mut self, pane: PaneId) {
        let before = self.open.len();
        let list = &self.list;
        self.open
            .retain(|seq| list.iter().find(|p| p.seq == *seq).and_then(|p| p.pane) != Some(pane));
        self.changed |= self.open.len() != before;
    }

    /// The pane closed: its posts stay, without it.
    pub fn pane_closed(&mut self, pane: PaneId) {
        self.read_pane(pane);
        for post in self.list.iter_mut().filter(|p| p.pane == Some(pane)) {
            post.pane = None;
            self.changed = true;
        }
    }

    /// What to keep on disk, if anything changed since (`key`: a pane's
    /// thread's key, if it still has one).
    pub fn saved(&mut self, mut key: impl FnMut(PaneId) -> Option<u64>) -> Option<SavedPosts> {
        if !std::mem::take(&mut self.changed) {
            return None;
        }
        let posts = self.list.iter().map(|p| (p.pane.and_then(&mut key), p.clone())).collect();
        Some(SavedPosts { posts, open: self.open.clone() })
    }

    /// Take back what an earlier server kept (`pane_of`: where each thread
    /// is now; a post whose pane didn't come back keeps its tab's title).
    pub fn restore(&mut self, saved: SavedPosts, pane_of: impl Fn(u64) -> Option<PaneId>) {
        for (key, mut post) in saved.posts {
            crate::queue::seen_id(post.seq);
            post.pane = key.and_then(&pane_of);
            if post.pane.is_some() && saved.open.contains(&post.seq) {
                self.open.push(post.seq);
            }
            self.list.push_back(post);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(pane: PaneId) -> Option<AskFrom> {
        Some(AskFrom { pane, title: "trainer".into(), agent: Some("claude".into()) })
    }

    #[test]
    fn sources_named() {
        assert_eq!(source_name(" @gpu "), Ok("gpu".into()));
        assert_eq!(source_name("gpu-queue.a100"), Ok("gpu-queue.a100".into()));
        assert!(source_name("").is_err());
        assert!(source_name("two words").is_err());
        assert!(source_name("\x1b[31m").is_err());
        assert!(source_name(&"x".repeat(41)).is_err());
    }

    #[test]
    fn posts_cleaned() {
        assert_eq!(clean("a\x1b[2Jb\r\nc\td\x07\n\n"), "a�[2Jb\nc\td�");
        let long = clean(&"가".repeat(LONGEST + 10));
        assert_eq!(long.chars().count(), LONGEST + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_panes_post_needs_the_user_till_its_seen() {
        let mut posts = Posts::default();
        let gpu = posts.add(Some("gpu".into()), None, "node-3 down".into(), true);
        let mine = posts.add(None, from(7), "look at the loss".into(), true);
        let other = posts.add(None, from(8), "fine".into(), false);
        // A source's has no pane to open: not in the queue.
        assert_eq!(posts.open().map(|p| p.seq).collect::<Vec<_>>(), [mine.seq]);
        assert_eq!(posts.since(gpu.seq).len(), 2);
        assert_eq!(posts.newest(), other.seq);
        posts.read_pane(8);
        assert_eq!(posts.open().count(), 1);
        posts.read_pane(7);
        assert_eq!(posts.open().count(), 0);
    }

    #[test]
    fn kept_and_taken_back() {
        let mut posts = Posts::default();
        posts.add(Some("gpu".into()), None, "queue empty".into(), false);
        let mine = posts.add(None, from(7), "look".into(), true);
        posts.add(None, from(9), "gone".into(), true);
        let saved = posts.saved(|pane| Some(pane * 100)).unwrap();
        assert!(posts.saved(|_| None).is_none(), "nothing changed since");
        let mut again = Posts::default();
        // Pane 7's thread came back as pane 12; pane 9's didn't.
        again.restore(saved, |key| (key == 700).then_some(12));
        let list = again.since(0);
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].pane, Some(12));
        assert_eq!((list[2].pane, list[2].tab.as_deref()), (None, Some("trainer")));
        assert_eq!(again.open().map(|p| p.seq).collect::<Vec<_>>(), [mine.seq]);
    }
}
