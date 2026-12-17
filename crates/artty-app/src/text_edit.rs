//! Editing a draft as macOS text fields do: what's selected (⇧ with a
//! move, ⌘A), moving by words (⌥) and lines (⌘, and ↑↓ between lines),
//! deleting by words (⌥⌫, ⌥⌦) and to a line's ends (⌘⌫, ^K), Emacs's ^A
//! and ^E, and undoing (⌘Z, ⇧⌘Z), a run of typing at a time.

use std::ops::Range;

use gpui::Modifiers;

use super::compose::Draft;

/// What an edit was, so a run of the same kind is undone as one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edit {
    Typing,
    Deleting,
    Other,
}

/// How many edits back can be undone.
const UNDOS: usize = 200;

/// A word's character (as macOS has it, roughly: letters, digits, `_`).
fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Draft {
    /// What it was before an edit of `kind`, kept to undo (a run of typing,
    /// or of deleting, kept once); what was undone can't be redone after.
    pub(super) fn checkpoint(&mut self, kind: Edit) {
        if (kind == Edit::Other || self.last_edit != Some(kind))
            && self.undo.last().is_none_or(|(text, _)| *text != self.text)
        {
            self.undo.push((self.text.clone(), self.cursor));
            if self.undo.len() > UNDOS {
                self.undo.remove(0);
            }
        }
        self.last_edit = Some(kind);
        self.redo.clear();
    }

    /// What it was before its last edit (`redo`: after the last undone).
    pub(super) fn undo(&mut self, redo: bool) -> bool {
        let (from, to) =
            if redo { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        let Some((text, cursor)) = from.pop() else { return false };
        to.push((std::mem::replace(&mut self.text, text), self.cursor));
        self.cursor = cursor.min(self.text.len());
        self.anchor = None;
        self.last_edit = None;
        true
    }

    /// What's selected, if anything.
    pub(super) fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor.filter(|&a| a != self.cursor)?;
        Some(anchor.min(self.cursor)..anchor.max(self.cursor))
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    /// What's selected, deleted; false if nothing was.
    pub(super) fn delete_selection(&mut self) -> bool {
        let Some(range) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = None;
        true
    }

    /// The cursor to `at`; `extend`: what's selected grows (or shrinks) to
    /// it, else nothing is.
    fn move_to(&mut self, at: usize, extend: bool) {
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = at;
    }

    fn char_before(&self, at: usize) -> usize {
        self.text[..at].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn char_after(&self, at: usize) -> usize {
        self.text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
    }

    /// The start of the word before `at` (what isn't a word skipped first).
    pub(super) fn word_before(&self, at: usize) -> usize {
        let before: Vec<(usize, char)> = self.text[..at].char_indices().collect();
        let mut i = before.len();
        while i > 0 && !word(before[i - 1].1) {
            i -= 1;
        }
        while i > 0 && word(before[i - 1].1) {
            i -= 1;
        }
        before.get(i).map_or(at, |(at, _)| *at).min(at)
    }

    /// The end of the word after `at` (what isn't a word skipped first).
    pub(super) fn word_after(&self, at: usize) -> usize {
        let mut chars = self.text[at..].char_indices().peekable();
        while chars.next_if(|(_, c)| !word(*c)).is_some() {}
        while chars.next_if(|(_, c)| word(*c)).is_some() {}
        chars.peek().map_or(self.text.len(), |(i, _)| at + i)
    }

    fn line_start_of(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end_of(&self, at: usize) -> usize {
        self.text[at..].find('\n').map_or(self.text.len(), |i| at + i)
    }

    /// Where the line above (or below) puts the cursor, as many characters
    /// in as it is; None on the first (or last) line.
    pub(super) fn vertical(&self, up: bool) -> Option<usize> {
        let start = self.line_start_of(self.cursor);
        let column = self.text[start..self.cursor].chars().count();
        let (from, to) = if up {
            let end = start.checked_sub(1)?;
            (self.line_start_of(end), end)
        } else {
            let end = self.line_end_of(self.cursor);
            if end == self.text.len() {
                return None;
            }
            (end + 1, self.line_end_of(end + 1))
        };
        Some(self.text[from..to].char_indices().nth(column).map_or(to, |(i, _)| from + i))
    }

    /// Delete from the cursor to `at` (either side), or what's selected.
    fn delete_to(&mut self, at: usize) {
        self.checkpoint(Edit::Other);
        if self.delete_selection() {
            return;
        }
        let range = at.min(self.cursor)..at.max(self.cursor);
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
    }

    /// A key that moves, selects, deletes or undoes; false if it's none of
    /// those (↑ on the first line, ↓ on the last: the caller's).
    pub(super) fn edit_key(&mut self, key: &str, m: Modifiers) -> bool {
        let extend = m.shift;
        let cmd = m.platform;
        match key {
            "a" if cmd => {
                self.anchor = Some(0);
                self.cursor = self.text.len();
            },
            "z" if cmd => {
                self.undo(m.shift);
            },
            "left" | "right" if cmd => {
                let at = if key == "left" {
                    self.line_start_of(self.cursor)
                } else {
                    self.line_end_of(self.cursor)
                };
                self.move_to(at, extend);
            },
            "left" | "right" if m.alt => {
                let at = if key == "left" {
                    self.word_before(self.cursor)
                } else {
                    self.word_after(self.cursor)
                };
                self.move_to(at, extend);
            },
            // (Moved without ⇧ from what's selected: to its side.)
            "left" | "right" if !extend && self.selection().is_some() => {
                let range = self.selection().unwrap_or_default();
                let at = if key == "left" { range.start } else { range.end };
                self.move_to(at, false);
            },
            "left" => self.move_to(self.char_before(self.cursor), extend),
            "right" => self.move_to(self.char_after(self.cursor), extend),
            "up" | "down" if cmd && extend => {
                let at = if key == "up" { 0 } else { self.text.len() };
                self.move_to(at, true);
            },
            "up" | "down" if !cmd && !m.alt => {
                let up = key == "up";
                match self.vertical(up) {
                    Some(at) => self.move_to(at, extend),
                    // (Selecting: to its start or end.)
                    None if extend => self.move_to(if up { 0 } else { self.text.len() }, true),
                    None => return false,
                }
            },
            "home" => self.move_to(self.line_start_of(self.cursor), extend),
            "end" => self.move_to(self.line_end_of(self.cursor), extend),
            "a" if m.control => self.move_to(self.line_start_of(self.cursor), false),
            "e" if m.control => self.move_to(self.line_end_of(self.cursor), false),
            "k" if m.control => {
                let end = self.line_end_of(self.cursor);
                // (At a line's end: the line break.)
                let end = if end == self.cursor { self.char_after(end) } else { end };
                self.anchor = None;
                self.delete_to(end);
            },
            "backspace" if cmd => self.delete_line_start(),
            "backspace" if m.alt => {
                let at = self.word_before(self.cursor);
                self.delete_to(at);
            },
            "backspace" => self.backspace(),
            "delete" if m.alt => {
                let at = self.word_after(self.cursor);
                self.delete_to(at);
            },
            "delete" => {
                self.checkpoint(Edit::Deleting);
                if !self.delete_selection() {
                    let at = self.char_after(self.cursor);
                    self.text.replace_range(self.cursor..at, "");
                }
            },
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(text: &str, cursor: usize) -> Draft {
        Draft { text: text.into(), cursor, ..Draft::default() }
    }

    fn key(d: &mut Draft, key: &str, mods: &str) -> bool {
        let m = Modifiers {
            shift: mods.contains('s'),
            alt: mods.contains('a'),
            platform: mods.contains('c'),
            control: mods.contains('k'),
            ..Modifiers::default()
        };
        d.edit_key(key, m)
    }

    #[test]
    fn selecting_and_typing_over_it() {
        let mut d = draft("abc def", 7);
        key(&mut d, "left", "s");
        key(&mut d, "left", "s");
        assert_eq!(d.selected(), Some("ef"));
        d.insert("X");
        assert_eq!((d.text.as_str(), d.cursor), ("abc dX", 6));
        key(&mut d, "a", "c");
        assert_eq!(d.selected(), Some("abc dX"));
        // ← from what's selected: to its start, nothing selected.
        key(&mut d, "left", "");
        assert_eq!((d.cursor, d.selected()), (0, None));
    }

    #[test]
    fn by_words() {
        let mut d = draft("one two.three  four", 19);
        key(&mut d, "left", "a");
        assert_eq!(d.cursor, 15);
        key(&mut d, "left", "a");
        assert_eq!(d.cursor, 8);
        key(&mut d, "left", "as");
        assert_eq!(d.selected(), Some("two."));
        key(&mut d, "right", "a");
        assert_eq!(d.cursor, 7);
        key(&mut d, "backspace", "a");
        assert_eq!(d.text, "one .three  four");
        key(&mut d, "delete", "a");
        assert_eq!(d.text, "one   four");
    }

    #[test]
    fn by_lines() {
        let mut d = draft("first line\nab\nthird", 8);
        // Down to a shorter line: its end; then on, its column kept.
        key(&mut d, "down", "");
        assert_eq!(d.cursor, 13);
        assert!(key(&mut d, "down", ""));
        assert_eq!(&d.text[d.line_start()..d.cursor], "th");
        // The last line: not the box's (history's).
        assert!(!key(&mut d, "down", ""));
        key(&mut d, "up", "sc");
        assert_eq!(d.selection(), Some(0..16));
        // ^K: to the line's end; at its end, the line break.
        let mut d = draft("ab\ncd", 1);
        key(&mut d, "k", "k");
        assert_eq!(d.text, "a\ncd");
        key(&mut d, "k", "k");
        assert_eq!(d.text, "acd");
        key(&mut d, "e", "k");
        assert_eq!(d.cursor, 3);
    }

    #[test]
    fn undoing_a_run_at_a_time() {
        let mut d = Draft::default();
        for c in ["h", "i", " ", "y", "o"] {
            d.insert(c);
        }
        d.backspace();
        assert_eq!(d.text, "hi y");
        key(&mut d, "z", "c");
        assert_eq!(d.text, "hi yo");
        key(&mut d, "z", "c");
        assert_eq!(d.text, "hi ");
        key(&mut d, "z", "c");
        assert_eq!(d.text, "hi");
        key(&mut d, "z", "c");
        assert_eq!(d.text, "");
        key(&mut d, "z", "cs");
        assert_eq!(d.text, "hi");
    }
}
