//! A conversation pane (an agent run by its server through its ACP adapter)
//! shown as its conversation, in place of its terminal: the agent's
//! messages as markdown, its tools' use, its permission requests answered
//! there with their options, and a box to write to it (Enter sends,
//! Shift-Enter a new line, Esc stops the turn). ⇧⌘V, or the pane header's
//! button, shows its terminal instead, and back.
//!
//! What's shown is the server's (`extension::CONVERSATIONS`, kept in
//! `Shared::conversations`), so a pane of any server shows it, beside
//! terminals in tabs, splits and workspaces as any pane. What's done goes
//! to the server (`app_state::conversation_input`), which does it as if
//! typed in the pane's terminal.
//!
//! Text comes through the window's input handler (so input methods work);
//! keys that edit, send or stop come through `conversation_key`.
//!
//! Here: what the views keep (drafts, what's opened, scrolling), and input.
//! `items`: the conversation's items, each as it's shown. `question`: the
//! agent's questions, answered in place. `composer`: the box, the lists
//! opened over it, the settings under it. `words`: how things are put in
//! words (a row's title, a path, a command's output).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use artty_core::conversation::{Input, State};

pub(super) use super::compose::Draft;
use super::*;

mod composer;
mod draft;
mod items;
mod question;
mod scrollbar;
mod select;
mod words;

use composer::command_matches;
use question::Form;
use words::next_mode;

thread_local! {
    /// The conversation's text size over its default (13.5 points), as
    /// last drawn.
    static SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.) };
}

/// A text size in a conversation: `points` at its default size, scaled to
/// `conversation-font-size`.
pub(super) fn fs(points: f32) -> Pixels {
    px(points * SCALE.with(std::cell::Cell::get))
}

/// Agents' messages parsed as markdown, by pane and item: the length they
/// were parsed at, and what they made.
type Parsed = HashMap<(PaneId, String), (usize, Rc<crate::markdown::Doc>)>;

/// The window's conversation views.
#[derive(Default)]
pub(super) struct Conversations {
    /// Panes showing their terminal, though they have a conversation.
    terminal: HashSet<PaneId>,
    /// What's being written in each.
    drafts: HashMap<PaneId, Draft>,
    /// The agent's questions being answered: by pane and request.
    forms: HashMap<(PaneId, u64), Form>,
    /// A question's field being typed in, by pane: its request and field.
    typing_into: HashMap<PaneId, (u64, String)>,
    /// A setting's list of values open, by pane: the setting's id.
    menu: HashMap<PaneId, String>,
    /// Files to go with the next message, by pane: their paths where the
    /// pane is.
    attachments: HashMap<PaneId, Vec<String>>,
    /// An earlier message of the user's being edited in the box, by pane:
    /// the fork point before it, and its item (sent, it replaces that
    /// message and everything after it).
    editing: HashMap<PaneId, (String, String)>,
    /// New sessions' tabs being set up (`State::Draft`), by pane.
    setups: HashMap<PaneId, draft::Setup>,
    /// Tool calls opened or closed by a click (an edit starts open, the
    /// rest closed), by pane and item.
    toggled: HashSet<(PaneId, String)>,
    /// Each conversation's items as a list that draws only what's in view
    /// (a long conversation's thousands of lines, laid out every frame,
    /// cost a frame hundreds of milliseconds and the app hundreds of
    /// megabytes). At its end, it follows what comes; scrolled up, it stays.
    lists: HashMap<PaneId, ItemsList>,
    /// Agents' messages parsed as markdown: by pane and item, with the
    /// length they were parsed at.
    parsed: std::cell::RefCell<Parsed>,
    /// The fonts its lists were measured in: size, family, monospaced.
    font: Option<(f32, SharedString, SharedString)>,
    /// Going through your sent messages in the box, by pane: how far back
    /// (1, the last), and what was being written before.
    history: HashMap<PaneId, (usize, Draft)>,
    /// A conversation's scrollbar being dragged: its pane, and how far
    /// below the thumb's top it's held.
    scroll_drag: Option<(PaneId, f32)>,
    /// Text selected in a message (one at a time), by pane.
    text_sel: Option<(PaneId, super::agents_view::TextSel)>,
    /// Messages as last drawn (for what's under the pointer), by pane and
    /// item.
    pieces: std::cell::RefCell<HashMap<(PaneId, String), crate::markdown::Pieces>>,
}

/// A conversation's list: its rows (the items, then its state's mark)
/// as they were last measured, and when.
/// (From its top: a short one starts there, not at the bottom.)
struct ItemsList {
    state: gpui::ListState,
    ids: Vec<String>,
    seen: u64,
    width: Pixels,
    /// Following its end; left when it's scrolled up from there.
    pinned: bool,
    /// Scrolled since it was last drawn (by the wheel, or a page).
    scrolled: Rc<std::cell::Cell<bool>>,
}

impl ItemsList {
    fn new(ids: Vec<String>, seen: u64, width: Pixels) -> Self {
        // (Measured beyond what's in view by more than a page: a page up
        // counts rows not yet measured as nothing.)
        let state = gpui::ListState::new(ids.len() + 1, gpui::ListAlignment::Top, px(1500.));
        let scrolled = Rc::new(std::cell::Cell::new(false));
        let noted = scrolled.clone();
        state.set_scroll_handler(move |_, _, _| noted.set(true));
        let list = ItemsList { state, ids, seen, width, pinned: true, scrolled };
        list.follow();
        list
    }

    /// Whether it was at its end as last drawn.
    fn drawn_at_end(&self) -> bool {
        let max = self.state.max_offset_for_scrollbar().height;
        -self.state.scroll_px_offset_for_scrollbar().y >= max - px(4.)
    }

    fn follow(&self) {
        let end = self.state.item_count();
        self.state.scroll_to(gpui::ListOffset { item_ix: end, offset_in_item: px(0.) });
    }

    /// To its end, to follow what comes.
    fn go_to_end(&mut self) {
        self.pinned = true;
        self.follow();
    }

    /// To `item`'s top, left there.
    fn go_to_item(&mut self, item: usize) {
        self.pinned = false;
        self.state.scroll_to(gpui::ListOffset { item_ix: item, offset_in_item: px(0.) });
    }

    /// `rows` measured again (opened or closed), the view kept where it
    /// is.
    fn measure_again(&mut self, rows: std::ops::Range<usize>) {
        let top = self.state.logical_scroll_top();
        let n = rows.len();
        self.state.splice(rows, n);
        if self.pinned {
            self.follow();
        } else {
            self.state.scroll_to(top);
        }
    }

    /// Up to date with `shown`: what changed measured again (what's in
    /// view is each frame anyway), what came added.
    fn sync(
        &mut self,
        shown: &artty_core::conversation::Shown,
        touched: Option<&crate::app_state::Touched>,
        now: u64,
        width: Pixels,
    ) {
        // Scrolled: following its end again if it's there, else left.
        if self.scrolled.take() {
            self.pinned = self.drawn_at_end();
        }
        let ids: Vec<String> = shown.items.iter().map(|(id, _)| id.clone()).collect();
        let whole = touched.is_some_and(|t| t.whole > self.seen);
        let added = ids.len() >= self.ids.len() && ids[..self.ids.len()] == self.ids[..];
        if whole || !added || width != self.width {
            // All of it measured again, where it was left (at its end,
            // there still).
            let top = (!self.pinned).then(|| self.state.logical_scroll_top());
            self.state.reset(ids.len() + 1);
            if let Some(top) = top {
                self.state.scroll_to(top);
            }
        } else {
            // (Measuring a row again puts the view at its top, if it's the
            // row the view starts in: where it was kept instead.)
            let top = self.state.logical_scroll_top();
            if let Some(touched) = touched {
                let changed: HashSet<&str> = touched
                    .items
                    .iter()
                    .filter(|&(_, &at)| at > self.seen)
                    .map(|(id, _)| id.as_str())
                    .collect();
                if !changed.is_empty() {
                    for (at, id) in self.ids.iter().enumerate() {
                        if changed.contains(id.as_str()) {
                            self.state.splice(at..at + 1, 1);
                        }
                    }
                }
            }
            // The new, and the mark after them.
            let old = self.ids.len();
            self.state.splice(old..old + 1, ids.len() - old + 1);
            if !self.pinned {
                self.state.scroll_to(top);
            }
        }
        self.ids = ids;
        self.seen = now;
        self.width = width;
        if self.pinned {
            self.follow();
        }
    }
}

impl WindowView {
    /// Whether `pane`'s terminal is asked for, though it has a conversation.
    pub(super) fn conversations_terminal(&self, pane: PaneId) -> bool {
        self.conversations.terminal.contains(&pane)
    }

    /// Whether `pane` shows its conversation (it has one, and its terminal
    /// isn't asked for).
    pub(super) fn shows_conversation(&self, pane: PaneId, cx: &App) -> bool {
        !self.conversations.terminal.contains(&pane)
            && cx.global::<Shared>().conversations.contains_key(&pane)
    }

    /// The focused pane, if it shows its conversation and what's typed is
    /// its (nothing over it takes the keys).
    pub(super) fn conversation_typing(&self, cx: &App) -> Option<PaneId> {
        let pane = self.focused_id()?;
        (self.shows_conversation(pane, cx)
            && !self.showing_view()
            && !self.panel_typing()
            && !self.asking()
            && self.palette.is_none()
            && self.search_all.is_none()
            && self.picker.is_none()
            && self.renaming.is_none()
            && self.search.is_none())
        .then_some(pane)
    }

    /// The conversation's font (`conversation-font-family`), else the
    /// system's.
    pub(super) fn conversation_font(&self) -> SharedString {
        match self.config.conversation_font_family.trim() {
            "" => ".SystemUIFont".into(),
            family => SharedString::from(family.to_owned()),
        }
    }

    /// The conversation's monospaced font, for code, commands and output
    /// (`conversation-mono-font-family`), else the terminal's.
    pub(super) fn conversation_mono(&self) -> SharedString {
        match self.config.conversation_mono_font_family.trim() {
            "" => self.metrics.font.family.clone(),
            family => SharedString::from(family.to_owned()),
        }
    }

    /// Space left and right of a conversation's messages (`conversation-padding`).
    pub(super) fn conversation_padding(&self) -> Pixels {
        px(self.config.conversation_padding.min(240) as f32)
    }

    /// Whether a conversation this window shows is at work (its turn's
    /// time counting up).
    pub(crate) fn conversation_at_work(&self, cx: &App) -> bool {
        use artty_core::conversation::State;
        let shared = cx.global::<Shared>();
        self.tabs.iter().flat_map(|t| t.root.panes()).any(|pane| {
            !self.conversations.terminal.contains(&pane)
                && shared.conversations.get(&pane).is_some_and(|shown| {
                    matches!(shown.state, Some(State::Running | State::NeedsYou))
                })
        })
    }

    /// ⇧⌘V: the focused pane's terminal, or its conversation again.
    pub(super) fn toggle_conversation(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.focused_id() {
            self.toggle_conversation_of(pane, cx);
        }
    }

    /// `pane`'s terminal, or its conversation again.
    pub(super) fn toggle_conversation_of(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        if !self.conversations.terminal.remove(&pane) {
            if !cx.global::<Shared>().conversations.contains_key(&pane) {
                return;
            }
            self.conversations.terminal.insert(pane);
        }
        // Its screens needed (shown as its terminal), or not, from now.
        let terminal = self.conversations.terminal.contains(&pane);
        let shared = cx.global_mut::<Shared>();
        if terminal {
            shared.terminal_shown.insert(pane);
        } else {
            shared.terminal_shown.remove(&pane);
        }
        crate::app_state::screens_unneeded(crate::ids::server_of(pane), cx);
        cx.notify();
    }

    pub(super) fn conversation_text(&mut self, pane: PaneId, text: &str, cx: &mut Context<Self>) {
        match self.field_draft(pane) {
            Some(draft) => draft.insert(text),
            None => self.conversations.drafts.entry(pane).or_default().insert(text),
        }
        cx.notify();
    }

    /// What's selected in `pane`'s box (or the question's field being
    /// typed in), if it's being typed in.
    pub(crate) fn conversation_box_selection(&mut self, pane: PaneId, cx: &App) -> Option<String> {
        if self.conversation_typing(cx) != Some(pane) {
            return None;
        }
        let draft = match self.field_draft(pane) {
            Some(field) => field,
            None => self.conversations.drafts.get_mut(&pane)?,
        };
        draft.selected().map(str::to_owned)
    }

    /// The question's field being typed in, in `pane`, if one is.
    pub(super) fn field_draft(&mut self, pane: PaneId) -> Option<&mut Draft> {
        let (request, key) = self.conversations.typing_into.get(&pane)?.clone();
        let form = self.conversations.forms.get_mut(&(pane, request))?;
        Some(form.texts.entry(key).or_default())
    }

    /// Keys that edit, send or stop; false: not one.
    pub(super) fn conversation_key(
        &mut self,
        pane: PaneId,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.marked_text.is_some() {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        // A question's field: editing it, Enter or Esc to leave it.
        if let Some(field) = self.field_draft(pane) {
            match event.keystroke.key.as_str() {
                "enter" if modifiers.shift || modifiers.alt => field.insert("\n"),
                "enter" | "escape" | "tab" => {
                    // (A draft's folder typed: set, on Enter.)
                    let folder = self.conversations.typing_into.get(&pane)
                        == Some(&(draft::DRAFT_FORM, "folder".to_owned()));
                    self.conversations.typing_into.remove(&pane);
                    if folder && event.keystroke.key == "enter" {
                        self.set_typed_folder(pane);
                    }
                },
                // ⌘X: what's selected, cut.
                "x" if modifiers.platform => {
                    if let Some(cut) = field.selected().map(str::to_owned) {
                        field.checkpoint(super::text_edit::Edit::Other);
                        field.delete_selection();
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(cut));
                    }
                },
                key => {
                    if !field.edit_key(key, modifiers) {
                        return false;
                    }
                },
            }
            cx.notify();
            return true;
        }
        // Moving through it (the box keeps its own keys): ⌘↑ and ⌘↓ to your
        // message before or after, Page Up and Page Down a page.
        match event.keystroke.key.as_str() {
            "up" if modifiers.platform && !modifiers.shift => {
                return self.jump_to_message(pane, false, cx);
            },
            "down" if modifiers.platform && !modifiers.shift => {
                return self.jump_to_message(pane, true, cx);
            },
            "pageup" => return self.page(pane, false, cx),
            "pagedown" => return self.page(pane, true, cx),
            _ => {},
        }
        let draft = self.conversations.drafts.entry(pane).or_default();
        match event.keystroke.key.as_str() {
            // Nothing written: the last message waiting for the turn's end,
            // taken back to change.
            "up" if draft.text.is_empty()
                && !modifiers.modified()
                && !self.conversations.history.contains_key(&pane)
                && cx
                    .global::<Shared>()
                    .conversations
                    .get(&pane)
                    .is_some_and(|shown| !shown.queued.is_empty()) =>
            {
                let waiting = cx
                    .global::<Shared>()
                    .conversations
                    .get(&pane)
                    .and_then(|shown| shown.queued.last().cloned());
                if let Some(waiting) = waiting {
                    self.take_back_queued(pane, &waiting, cx);
                }
                return true;
            },
            // ↑ on its first line, ↓ on its last: your messages before (or
            // after) in this conversation, what was being written last.
            key @ ("up" | "down")
                if !modifiers.modified() && draft.vertical(key == "up").is_none() =>
            {
                return self.history_step(pane, key == "up", cx);
            },
            // ⌘X: what's selected, cut.
            "x" if modifiers.platform => {
                if let Some(cut) = draft.selected().map(str::to_owned) {
                    draft.checkpoint(super::text_edit::Edit::Other);
                    draft.delete_selection();
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(cut));
                }
            },
            "enter" if modifiers.shift || modifiers.alt => draft.insert("\n"),
            "enter" if !modifiers.platform => {
                let attached =
                    self.conversations.attachments.get(&pane).is_some_and(|a| !a.is_empty());
                let is_draft = cx
                    .global::<Shared>()
                    .conversations
                    .get(&pane)
                    .is_some_and(|s| s.state == Some(artty_core::conversation::State::Draft));
                // (A draft starts with nothing written too: an agent in its
                // terminal UI takes no message.)
                self.conversations.history.remove(&pane);
                let draft = self.conversations.drafts.entry(pane).or_default();
                if draft.text.trim().is_empty() && !attached && !is_draft {
                    *draft = Default::default();
                } else {
                    let text = std::mem::take(&mut draft.text);
                    draft.cursor = 0;
                    let files = self.conversations.attachments.remove(&pane).unwrap_or_default();
                    // A new session's tab: started with it.
                    let draft =
                        cx.global::<Shared>().conversations.get(&pane).is_some_and(|s| {
                            s.state == Some(artty_core::conversation::State::Draft)
                        });
                    if draft {
                        if !self.begin_draft(pane, text.clone(), files.clone(), cx) {
                            // (Not yet startable: what was written stays.)
                            let draft = self.conversations.drafts.entry(pane).or_default();
                            draft.insert(&text);
                            self.conversations.attachments.insert(pane, files);
                        }
                        cx.notify();
                        return true;
                    }
                    // (An earlier message edited: in its place.)
                    let input = match self.conversations.editing.remove(&pane) {
                        Some((cursor, _)) => Input::EditFrom { cursor, text, files },
                        None => Input::Send { text, files },
                    };
                    crate::app_state::conversation_input(pane, input, cx);
                    // (Sent: to its end, to follow what comes.)
                    if let Some(list) = self.conversations.lists.get_mut(&pane) {
                        list.go_to_end();
                    }
                }
            },
            // A list open: closed first (a setting's; a command's, the
            // draft's `/` taken back). Else, the agent stopped.
            // An edit left: the message as it was, the box empty.
            "escape" if self.conversations.editing.contains_key(&pane) => {
                self.conversations.editing.remove(&pane);
                self.conversations.attachments.remove(&pane);
                *draft = Default::default();
            },
            "escape" => {
                if self.conversations.menu.remove(&pane).is_none() {
                    let commands = cx
                        .global::<Shared>()
                        .conversations
                        .get(&pane)
                        .map(|shown| shown.commands.clone())
                        .unwrap_or_default();
                    let draft = self.conversations.drafts.entry(pane).or_default();
                    if command_matches(&draft.text, &commands).is_empty() {
                        self.stop_conversation(pane, cx);
                    } else {
                        *draft = Default::default();
                    }
                }
            },
            // ⇧Tab: its mode, the next (as in Claude Code).
            "tab" if modifiers.shift => {
                let next = cx
                    .global::<Shared>()
                    .conversations
                    .get(&pane)
                    .and_then(|shown| next_mode(&shown.options));
                let Some((id, value)) = next else { return false };
                crate::app_state::conversation_input(pane, Input::SetOption { id, value }, cx);
            },
            // A command being typed: completed (its first match).
            "tab" => {
                let commands = cx
                    .global::<Shared>()
                    .conversations
                    .get(&pane)
                    .map(|shown| shown.commands.clone())
                    .unwrap_or_default();
                let draft = self.conversations.drafts.entry(pane).or_default();
                let Some(first) = command_matches(&draft.text, &commands).into_iter().next() else {
                    return false;
                };
                draft.checkpoint(super::text_edit::Edit::Other);
                draft.anchor = None;
                draft.text = format!("/{} ", first.name);
                draft.cursor = draft.text.len();
            },
            key => {
                if !draft.edit_key(key, modifiers) {
                    return false;
                }
            },
        }
        cx.notify();
        true
    }

    /// Your messages in `pane`'s conversation, oldest first (one sent twice
    /// running, once).
    fn sent_messages(&self, pane: PaneId, cx: &App) -> Vec<String> {
        let Some(shown) = cx.global::<Shared>().conversations.get(&pane) else {
            return Vec::new();
        };
        let mut sent: Vec<String> = Vec::new();
        for (_, item) in &shown.items {
            if let artty_core::conversation::Item::User { text, from: None } = item {
                let text = without_files(text);
                if !text.trim().is_empty() && sent.last() != Some(&text) {
                    sent.push(text);
                }
            }
        }
        sent
    }

    /// The box to the message sent before (`back`) or after the one it
    /// shows; after the last, what was being written before.
    fn history_step(&mut self, pane: PaneId, back: bool, cx: &mut Context<Self>) -> bool {
        let sent = self.sent_messages(pane, cx);
        let draft = self.conversations.drafts.entry(pane).or_default();
        let going = self.conversations.history.remove(&pane);
        if let Some(going) = history_to(&sent, going, draft, back) {
            self.conversations.history.insert(pane, going);
        }
        cx.notify();
        true
    }

    /// To your message before the one at the top (`next`: after it); past
    /// the last, to the end (following it again).
    fn jump_to_message(&mut self, pane: PaneId, next: bool, cx: &mut Context<Self>) -> bool {
        let Some(shown) = cx.global::<Shared>().conversations.get(&pane) else { return false };
        let Some(list) = self.conversations.lists.get_mut(&pane) else { return false };
        let mine: Vec<usize> = shown
            .items
            .iter()
            .enumerate()
            .filter(|(_, (_, item))| matches!(item, artty_core::conversation::Item::User { .. }))
            .map(|(at, _)| at)
            .collect();
        let gpui::ListOffset { item_ix: top, offset_in_item: into } =
            list.state.logical_scroll_top();
        let target = if next {
            mine.iter().copied().find(|&at| at > top)
        } else {
            // (One part scrolled past counts as before.)
            mine.iter().copied().rev().find(|&at| at < top || at == top && into > px(1.))
        };
        match target {
            Some(at) => list.go_to_item(at),
            None if next => list.go_to_end(),
            None => list.go_to_item(0),
        }
        cx.notify();
        true
    }

    /// A page up or down (`down`).
    fn page(&mut self, pane: PaneId, down: bool, cx: &mut Context<Self>) -> bool {
        let Some(list) = self.conversations.lists.get(&pane) else { return false };
        let page = list.state.viewport_bounds().size.height * 0.85;
        list.state.scroll_by(if down { page } else { -page });
        // (Down to its end: following it again.)
        list.scrolled.set(true);
        cx.notify();
        true
    }

    pub(super) fn stop_conversation(&mut self, pane: PaneId, cx: &mut App) {
        let shown = cx.global::<Shared>().conversations.get(&pane);
        if matches!(shown.and_then(|s| s.state.as_ref()), Some(State::Running | State::NeedsYou)) {
            crate::app_state::conversation_input(pane, Input::Cancel { item: None }, cx);
        }
    }

    /// Each pane showing its conversation, drawn over its place.
    pub(super) fn conversation_views(
        &mut self,
        origin: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let typing = self.conversation_typing(cx);
        // Its font as set; changed, every row's measured again.
        let size = self.config.conversation_font_size.clamp(9., 24.);
        SCALE.with(|scale| scale.set(size / 13.5));
        let font = (size, self.conversation_font(), self.conversation_mono());
        if self.conversations.font.as_ref() != Some(&font) {
            self.conversations.font = Some(font);
            self.conversations.lists.clear();
        }
        let shared = cx.global::<Shared>();
        self.conversations.lists.retain(|pane, _| shared.conversations.contains_key(pane));
        let rects: Vec<(PaneId, Rect)> = self
            .pane_rects
            .iter()
            .copied()
            .filter(|&(id, _)| self.shows_conversation(id, cx))
            .collect();
        rects
            .into_iter()
            .filter_map(|(id, r)| {
                let shared = cx.global::<Shared>();
                let shown = shared.conversations.get(&id)?.clone();
                // A new session's tab: what its machine has, asked once; a
                // first message it couldn't start with, back in the box.
                if shown.state == Some(artty_core::conversation::State::Draft) {
                    self.draft_setup(id, cx);
                    if let Some((text, files)) = cx.global_mut::<Shared>().not_started.remove(&id) {
                        let draft = self.conversations.drafts.entry(id).or_default();
                        if draft.text.is_empty() {
                            draft.insert(&text);
                        }
                        self.conversations.attachments.entry(id).or_default().extend(files);
                    }
                }
                let shared = cx.global::<Shared>();
                let (touched, now) = (shared.touched.get(&id), shared.conversation_changes);
                // (What its rows are laid out in: its padding changed, they're
                // measured again as for a new width.)
                let width = px(r.width) - self.conversation_padding() * 2.;
                let list = match self.conversations.lists.get_mut(&id) {
                    Some(list) => {
                        list.sync(&shown, touched, now, width);
                        list
                    },
                    None => {
                        let ids = shown.items.iter().map(|(id, _)| id.clone()).collect();
                        self.conversations
                            .lists
                            .entry(id)
                            .or_insert(ItemsList::new(ids, now, width))
                    },
                };
                let list = list.state.clone();
                Some(
                    div()
                        .id(("conversation", id as usize))
                        .absolute()
                        .left(px(r.x) - origin.x)
                        .top(px(r.y) - origin.y)
                        .w(px(r.width))
                        .h(px(r.height))
                        .flex()
                        .flex_col()
                        .text_size(fs(13.5))
                        .font_family(self.conversation_font())
                        .text_color(ui(0xffffffe0))
                        // Its own: not the terminal's selection, nor its
                        // scrolling.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.focus_pane(id, cx);
                                // (Outside a message: what was selected isn't.)
                                this.unselect(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .child(self.conversation_items(id, &shown, list, cx))
                        // (Its own parts inset 10 already.)
                        .child(
                            div()
                                .px((self.conversation_padding() - px(10.)).max(px(0.)))
                                .child(self.conversation_box(id, &shown, typing == Some(id), cx)),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// Files attached to a conversation's next message.
    pub(super) fn attach(
        &mut self,
        pane: PaneId,
        paths: &[std::path::PathBuf],
        cx: &mut Context<Self>,
    ) {
        let attached = self.conversations.attachments.entry(pane).or_default();
        for path in paths {
            let path = path.to_string_lossy().into_owned();
            if !attached.contains(&path) {
                attached.push(path);
            }
        }
        cx.notify();
    }

    /// A message waiting for the turn's end, taken back into the box (after
    /// what's written there), its files attached again.
    pub(super) fn take_back_queued(
        &mut self,
        pane: PaneId,
        queued: &artty_core::conversation::Queued,
        cx: &mut Context<Self>,
    ) {
        crate::app_state::conversation_input(pane, Input::Unqueue { id: queued.id }, cx);
        let draft = self.conversations.drafts.entry(pane).or_default();
        if !draft.text.is_empty() {
            draft.cursor = draft.text.len();
            draft.insert("\n");
        }
        draft.insert(&queued.text);
        if !queued.files.is_empty() {
            let attached = self.conversations.attachments.entry(pane).or_default();
            attached.extend(
                queued.files.iter().filter(|f| !attached.contains(f)).cloned().collect::<Vec<_>>(),
            );
        }
        cx.notify();
    }

    /// A pasted image: saved as a file, then attached as one.
    pub(super) fn paste_image(
        &mut self,
        pane: PaneId,
        image: &gpui::Image,
        cx: &mut Context<Self>,
    ) {
        let extension = match image.format {
            gpui::ImageFormat::Png => "png",
            gpui::ImageFormat::Jpeg => "jpg",
            gpui::ImageFormat::Webp => "webp",
            gpui::ImageFormat::Gif => "gif",
            _ => {
                self.show_toast("Only PNG, JPEG, WebP and GIF images can be attached.", cx);
                return;
            },
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = std::env::temp_dir().join(format!("artty-pasted-{stamp}.{extension}"));
        if let Err(err) = std::fs::write(&path, &image.bytes) {
            self.show_toast(format!("Couldn't keep the image: {err}"), cx);
            return;
        }
        self.deliver_paths(pane, vec![path], cx);
    }

    /// Edit the user's message `item` (before which fork point `cursor` is):
    /// in the box, to send in its place.
    pub(super) fn edit_message(
        &mut self,
        pane: PaneId,
        item: &str,
        cursor: String,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        self.conversations.editing.insert(pane, (cursor, item.to_owned()));
        let draft = self.conversations.drafts.entry(pane).or_default();
        *draft = Default::default();
        draft.insert(&without_files(text));
        self.focus_pane(pane, cx);
        cx.notify();
    }

    /// The message of the user's being edited in `pane`, if one is.
    pub(super) fn editing(&self, pane: PaneId) -> Option<&str> {
        self.conversations.editing.get(&pane).map(|(_, item)| item.as_str())
    }
}

/// A message as it was written: the files' names shown after it left off.
/// `draft` to the message in `sent` (oldest first) before (`back`) or after
/// the one `going` says it shows (how far back, what was being written
/// before); after the last, what was being written. What going through
/// `sent` is now, if it still is.
fn history_to(
    sent: &[String],
    going: Option<(usize, Draft)>,
    draft: &mut Draft,
    back: bool,
) -> Option<(usize, Draft)> {
    let (at, kept) = going.unwrap_or_else(|| (0, draft.clone()));
    let to = if back { at + 1 } else { at.saturating_sub(1) };
    // (Nothing further that way: as it is.)
    if to > sent.len() || (!back && at == 0) {
        return (at > 0).then_some((at, kept));
    }
    if to == 0 {
        *draft = kept;
        return None;
    }
    let text = &sent[sent.len() - to];
    draft.checkpoint(super::text_edit::Edit::Other);
    draft.anchor = None;
    draft.text = text.clone();
    draft.cursor = text.len();
    Some((to, kept))
}

fn without_files(text: &str) -> String {
    text.lines().filter(|line| !line.starts_with("📎 ")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use artty_core::conversation::{Item, Shown};

    #[test]
    fn going_through_what_was_sent() {
        let sent = vec!["one".to_owned(), "two".to_owned()];
        let mut draft = Draft::default();
        draft.insert("half written");
        // Back: the last sent, then the one before; no further.
        let going = history_to(&sent, None, &mut draft, true);
        assert_eq!(draft.text, "two");
        let going = history_to(&sent, going, &mut draft, true);
        assert_eq!(draft.text, "one");
        let going = history_to(&sent, going, &mut draft, true);
        assert_eq!((draft.text.as_str(), going.as_ref().map(|g| g.0)), ("one", Some(2)));
        // Forward: past the last, what was being written.
        let going = history_to(&sent, going, &mut draft, false);
        assert_eq!(draft.text, "two");
        let going = history_to(&sent, going, &mut draft, false);
        assert_eq!((draft.text.as_str(), going), ("half written", None));
        // Forward with nothing gone back to: as it is.
        assert_eq!(history_to(&sent, None, &mut draft, false), None);
        assert_eq!(draft.text, "half written");
    }

    #[test]
    fn scrolled_up_stays_where_it_is_as_rows_change() {
        let mut shown = Shown::default();
        for id in ["a", "b", "c"] {
            shown.items.push((id.into(), Item::Agent { text: id.into() }));
        }
        let ids = shown.items.iter().map(|(id, _)| id.clone()).collect();
        let mut list = ItemsList::new(ids, 0, px(500.));
        // Scrolled up into "b", which is still being written.
        list.go_to_item(1);
        list.state.scroll_to(gpui::ListOffset { item_ix: 1, offset_in_item: px(50.) });
        let mut touched = crate::app_state::Touched::default();
        touched.items.insert("b".into(), 1);
        // And more comes.
        shown.items.push(("d".into(), Item::Agent { text: "d".into() }));
        list.sync(&shown, Some(&touched), 1, px(500.));
        let top = list.state.logical_scroll_top();
        assert_eq!((top.item_ix, top.offset_in_item), (1, px(50.)));
        assert_eq!(list.state.item_count(), 5);
    }
}
