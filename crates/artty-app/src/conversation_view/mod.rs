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
mod items;
mod question;
mod words;

use composer::command_matches;
use question::Form;
use words::next_mode;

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
    /// Tool calls opened or closed by a click (an edit starts open, the
    /// rest closed), by pane and item.
    toggled: HashSet<(PaneId, String)>,
    scrolls: HashMap<PaneId, gpui::ScrollHandle>,
    /// Conversations scrolled up from their ends, to read: left where they
    /// are as more comes (the others follow it, at their ends).
    left_end: HashSet<PaneId>,
    /// Agents' messages parsed as markdown: by pane and item, with the
    /// length they were parsed at.
    parsed: std::cell::RefCell<Parsed>,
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
        cx.notify();
    }

    pub(super) fn conversation_text(&mut self, pane: PaneId, text: &str, cx: &mut Context<Self>) {
        match self.field_draft(pane) {
            Some(draft) => draft.insert(text),
            None => self.conversations.drafts.entry(pane).or_default().insert(text),
        }
        cx.notify();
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
                    self.conversations.typing_into.remove(&pane);
                },
                "backspace" if modifiers.platform => field.delete_line_start(),
                "backspace" => field.backspace(),
                "left" if modifiers.platform => field.cursor = field.line_start(),
                "right" if modifiers.platform => field.cursor = field.line_end(),
                "left" => field.left(),
                "right" => field.right(),
                _ => return false,
            }
            cx.notify();
            return true;
        }
        // Moving through it (the box keeps its own keys): ⌘↑ and ⌘↓ to your
        // message before or after, Page Up and Page Down a page.
        match event.keystroke.key.as_str() {
            "up" if modifiers.platform => return self.jump_to_message(pane, false, cx),
            "down" if modifiers.platform => return self.jump_to_message(pane, true, cx),
            "pageup" => return self.page(pane, false, cx),
            "pagedown" => return self.page(pane, true, cx),
            _ => {},
        }
        let draft = self.conversations.drafts.entry(pane).or_default();
        match event.keystroke.key.as_str() {
            // Nothing written: your last message, to send again or change.
            "up" if draft.text.is_empty() && !modifiers.modified() => {
                let last = cx.global::<Shared>().conversations.get(&pane).and_then(|shown| {
                    shown.items.iter().rev().find_map(|(_, item)| match item {
                        artty_core::conversation::Item::User { text, from: None } => {
                            Some(without_files(text))
                        },
                        _ => None,
                    })
                });
                let Some(last) = last else { return false };
                let draft = self.conversations.drafts.entry(pane).or_default();
                draft.insert(&last);
            },
            "enter" if modifiers.shift || modifiers.alt => draft.insert("\n"),
            "enter" if !modifiers.platform => {
                let attached =
                    self.conversations.attachments.get(&pane).is_some_and(|a| !a.is_empty());
                if draft.text.trim().is_empty() && !attached {
                    *draft = Default::default();
                } else {
                    let text = std::mem::take(&mut draft.text);
                    draft.cursor = 0;
                    let files = self.conversations.attachments.remove(&pane).unwrap_or_default();
                    crate::app_state::conversation_input(pane, Input::Send { text, files }, cx);
                    // (Sent: to its end, to follow what comes.)
                    self.conversations.left_end.remove(&pane);
                }
            },
            "backspace" if modifiers.platform => draft.delete_line_start(),
            "backspace" => draft.backspace(),
            "left" if modifiers.platform => draft.cursor = draft.line_start(),
            "right" if modifiers.platform => draft.cursor = draft.line_end(),
            "left" => draft.left(),
            "right" => draft.right(),
            // A list open: closed first (a setting's; a command's, the
            // draft's `/` taken back). Else, the agent stopped.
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
                draft.text = format!("/{} ", first.name);
                draft.cursor = draft.text.len();
            },
            _ => return false,
        }
        cx.notify();
        true
    }

    /// To your message before the one at the top (`next`: after it); past
    /// the last, to the end (following it again).
    fn jump_to_message(&mut self, pane: PaneId, next: bool, cx: &mut Context<Self>) -> bool {
        let Some(shown) = cx.global::<Shared>().conversations.get(&pane) else { return false };
        let mine: Vec<usize> = shown
            .items
            .iter()
            .enumerate()
            .filter(|(_, (_, item))| matches!(item, artty_core::conversation::Item::User { .. }))
            .map(|(at, _)| at)
            .collect();
        let scroll = self.conversations.scrolls.entry(pane).or_default().clone();
        let (top, into) = scroll.logical_scroll_top();
        let target = if next {
            mine.iter().copied().find(|&at| at > top)
        } else {
            // (One part scrolled past counts as before.)
            mine.iter().copied().rev().find(|&at| at < top || at == top && into > px(1.))
        };
        match target {
            Some(at) => {
                scroll.scroll_to_top_of_item(at);
                self.conversations.left_end.insert(pane);
            },
            None if next => {
                scroll.scroll_to_bottom();
                self.conversations.left_end.remove(&pane);
            },
            None => {
                scroll.set_offset(point(px(0.), px(0.)));
                self.conversations.left_end.insert(pane);
            },
        }
        cx.notify();
        true
    }

    /// A page up or down (`down`).
    fn page(&mut self, pane: PaneId, down: bool, cx: &mut Context<Self>) -> bool {
        let scroll = self.conversations.scrolls.entry(pane).or_default().clone();
        let page = scroll.bounds().size.height * 0.85;
        let offset = scroll.offset();
        let lowest = -scroll.max_offset().height;
        let y = if down { offset.y - page } else { offset.y + page };
        let y = y.clamp(lowest, px(0.));
        scroll.set_offset(point(offset.x, y));
        if y <= lowest + px(4.) {
            self.conversations.left_end.remove(&pane);
        } else {
            self.conversations.left_end.insert(pane);
        }
        cx.notify();
        true
    }

    pub(super) fn stop_conversation(&mut self, pane: PaneId, cx: &App) {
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
        let rects: Vec<(PaneId, Rect)> = self
            .pane_rects
            .iter()
            .copied()
            .filter(|&(id, _)| self.shows_conversation(id, cx))
            .collect();
        rects
            .into_iter()
            .filter_map(|(id, r)| {
                let shown = cx.global::<Shared>().conversations.get(&id)?.clone();
                // At its end, it follows what comes; scrolled up, it stays
                // (till it's scrolled back down to its end).
                let scroll = self.conversations.scrolls.entry(id).or_default().clone();
                let at_end = scroll.offset().y <= -scroll.max_offset().height + px(4.);
                if at_end {
                    self.conversations.left_end.remove(&id);
                }
                if !self.conversations.left_end.contains(&id) {
                    scroll.scroll_to_bottom();
                }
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
                        .text_size(px(13.5))
                        .text_color(ui(0xffffffe0))
                        // Its own: not the terminal's selection, nor its
                        // scrolling.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.focus_pane(id, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .child(self.conversation_items(id, &shown, scroll, cx))
                        .child(self.conversation_box(id, &shown, typing == Some(id), cx))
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
}

/// A message as it was written: the files' names shown after it left off.
fn without_files(text: &str) -> String {
    text.lines().filter(|line| !line.starts_with("📎 ")).collect::<Vec<_>>().join("\n")
}
