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

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use artty_core::conversation::{Input, Item, Shown, State, ToolStatus};

use super::compose::Draft;
use super::*;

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
    scrolls: HashMap<PaneId, gpui::ScrollHandle>,
    /// How much each showed when last drawn (its items, and its last one's
    /// length): more, and it goes to its end.
    seen: HashMap<PaneId, (usize, usize)>,
    /// Agents' messages parsed as markdown: by pane and item, with the
    /// length they were parsed at.
    parsed: std::cell::RefCell<Parsed>,
}

/// A conversation's state, as a word and its color.
fn state_mark(state: Option<&State>) -> (String, u32) {
    match state {
        Some(State::Running) => ("working…".into(), 0x8fb4ffff),
        Some(State::NeedsYou) => ("needs you".into(), 0xe0af68ff),
        Some(State::Idle { stop: Some(stop) }) if stop == "end_turn" => ("done".into(), 0x9ece6aff),
        Some(State::Idle { stop: Some(stop) }) => (stop.clone(), 0xffffff70),
        Some(State::Idle { stop: None }) => (String::new(), 0xffffff70),
        Some(State::Starting) => ("starting…".into(), 0xffffff70),
        Some(State::Unknown) | None => (String::new(), 0xffffff70),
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
        self.conversations.drafts.entry(pane).or_default().insert(text);
        cx.notify();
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
        let draft = self.conversations.drafts.entry(pane).or_default();
        match event.keystroke.key.as_str() {
            "enter" if modifiers.shift || modifiers.alt => draft.insert("\n"),
            "enter" if !modifiers.platform => {
                let text = std::mem::take(&mut draft.text);
                draft.cursor = 0;
                if !text.trim().is_empty() {
                    crate::app_state::conversation_input(pane, Input::Send { text }, cx);
                    self.conversations.scrolls.entry(pane).or_default().scroll_to_bottom();
                }
            },
            "backspace" if modifiers.platform => draft.delete_line_start(),
            "backspace" => draft.backspace(),
            "left" if modifiers.platform => draft.cursor = draft.line_start(),
            "right" if modifiers.platform => draft.cursor = draft.line_end(),
            "left" => draft.left(),
            "right" => draft.right(),
            "escape" => self.stop_conversation(pane, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    fn stop_conversation(&mut self, pane: PaneId, cx: &App) {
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
                // More since it was last drawn: to its end.
                let size =
                    (shown.items.len(), shown.items.last().map_or(0, |(_, item)| item_len(item)));
                let scroll = self.conversations.scrolls.entry(id).or_default().clone();
                if self.conversations.seen.insert(id, size) != Some(size) {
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

    fn conversation_items(
        &self,
        pane: PaneId,
        shown: &Shown,
        scroll: gpui::ScrollHandle,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (mark, color) = state_mark(shown.state.as_ref());
        div()
            .id(("conversation-items", pane as usize))
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(14.))
            .py(px(10.))
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .children(
                shown.items.iter().map(|(id, item)| self.conversation_item(pane, id, item, cx)),
            )
            .child(div().text_size(px(12.)).text_color(ui(color)).child(mark))
    }

    fn conversation_item(
        &self,
        pane: PaneId,
        id: &str,
        item: &Item,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match item {
            Item::User { text, from } => {
                let who = from.as_ref().map_or("›".to_owned(), |from| format!("› {from}:"));
                div()
                    .flex()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(ui(0xffffff10))
                    .child(div().text_color(ui(0xffffff60)).child(who))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(text.clone()),
                    )
                    .into_any_element()
            },
            Item::Agent { text } => div()
                .min_w(px(0.))
                .child(self.conversation_markdown(pane, id, text))
                .into_any_element(),
            Item::Thought { text } => {
                div().text_color(ui(0xffffff70)).child(text.clone()).into_any_element()
            },
            Item::Tool { title, kind, status, .. } => {
                let (mark, color) = match status {
                    ToolStatus::Done => ("⏺", 0x9ece6aff),
                    ToolStatus::Failed => ("✕", 0xf7768eff),
                    ToolStatus::Cancelled => ("✕", 0xffffff60),
                    ToolStatus::Running => ("⏺", 0x8fb4ffff),
                    ToolStatus::Pending | ToolStatus::Paused => ("○", 0xffffff60),
                };
                let mark = if kind.as_deref() == Some("subagent") { "↳" } else { mark };
                div()
                    .flex()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .child(div().flex_none().text_color(ui(color)).child(mark))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_color(ui(0xffffff90))
                            .child(title.clone()),
                    )
                    .into_any_element()
            },
            Item::Permission { request, title, options, decided } => {
                let (said, color) = match decided.as_deref() {
                    None => ("waits for an answer", 0xe0af68ff),
                    Some(kind) if kind.starts_with("allow") => ("allowed", 0x9ece6aff),
                    Some("cancelled") => ("cancelled", 0xffffff60),
                    Some(_) => ("denied", 0xf7768eff),
                };
                let request = *request;
                let buttons = decided.is_none().then(|| {
                    div().flex().gap(px(6.)).children(options.iter().map(|option| {
                        let choice = option.id.clone();
                        let allow = option.kind.starts_with("allow");
                        div()
                            .id(SharedString::from(format!("permission-{pane}-{id}-{}", option.id)))
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(ui(if allow { 0x9ece6a99 } else { 0xffffff30 }))
                            .hover(|b| b.bg(ui(0xffffff14)))
                            .cursor_pointer()
                            .child(option.label.clone())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let choice = choice.clone();
                                let input = Input::Decide { request, choice };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            }))
                    }))
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(ui(if decided.is_none() { 0xe0af6899 } else { 0xffffff1a }))
                    .text_size(px(12.5))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().text_color(ui(0xe0af68ff)).child("?"))
                            .child(div().flex_1().min_w(px(0.)).child(title.clone()))
                            .child(div().text_color(ui(color)).child(said)),
                    )
                    .children(buttons)
                    .into_any_element()
            },
            Item::Plan { entries } => div()
                .flex()
                .flex_col()
                .text_color(ui(0xffffff90))
                .children(entries.iter().map(|entry| {
                    let mark = match entry.status.as_str() {
                        "completed" => "☑",
                        "in_progress" => "▸",
                        _ => "☐",
                    };
                    div().child(format!("{mark} {}", entry.text))
                }))
                .into_any_element(),
            Item::Question { text, answer, .. } => div()
                .flex()
                .flex_col()
                .child(div().text_color(ui(0xe0af68ff)).child(format!("? {text}")))
                .children(answer.clone().map(|a| div().text_color(ui(0xffffff90)).child(a)))
                .into_any_element(),
            Item::Notice { text } => div()
                .text_size(px(12.))
                .text_color(ui(0xffffff60))
                .child(text.clone())
                .into_any_element(),
        }
    }

    /// An agent's message, as markdown (parsed once per length it's had).
    fn conversation_markdown(&self, pane: PaneId, id: &str, text: &str) -> gpui::Div {
        let key = (pane, id.to_owned());
        let doc = {
            let mut parsed = self.conversations.parsed.borrow_mut();
            // (A long-running window: start over now and then.)
            if parsed.len() > 4000 {
                parsed.clear();
            }
            match parsed.get(&key).filter(|(len, _)| *len == text.len()) {
                Some((_, doc)) => doc.clone(),
                None => {
                    let doc = Rc::new(crate::markdown::parse_doc(text));
                    parsed.insert(key, (text.len(), doc.clone()));
                    doc
                },
            }
        };
        let look = crate::markdown::Look {
            text: ui(0xffffffe0).into(),
            dim: ui(0xffffff90).into(),
            link: ui(0x8fb4ffff).into(),
            code_bg: ui(0x00000040).into(),
            rule: ui(0xffffff22).into(),
            font: ".SystemUIFont".into(),
            mono: self.metrics.font.family.clone(),
            selection: ui(0x5c8ae6aa).into(),
            colors: agents_view::code_color,
        };
        let pieces = crate::markdown::Pieces::default();
        crate::markdown::view(&doc, text, &look, &format!("conv-{pane}-{id}"), &pieces, None)
    }

    /// Where a message is written, and Stop while it works.
    fn conversation_box(
        &self,
        pane: PaneId,
        shown: &Shown,
        typing: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let draft = self.conversations.drafts.get(&pane).cloned().unwrap_or_default();
        let marked =
            if typing { self.marked_text.clone().unwrap_or_default() } else { String::new() };
        let cursor = if typing { "▏" } else { "" };
        let (before, after) = draft.text.split_at(draft.cursor);
        let empty = draft.text.is_empty() && marked.is_empty();
        let working = matches!(shown.state, Some(State::Running | State::NeedsYou));
        div()
            .flex()
            .flex_none()
            .items_end()
            .gap(px(8.))
            .px(px(10.))
            .pb(px(10.))
            .pt(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .max_h(px(160.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(ui(0xffffff10))
                    .border_1()
                    .border_color(ui(if typing { 0x8fb4ff66 } else { 0xffffff14 }))
                    .child(if empty {
                        let hint = format!(
                            "{cursor}Message {}… (Enter sends · ⇧Enter a new line · Esc stops · \
                             ⇧⌘V its terminal)",
                            if shown.agent.is_empty() { "the agent" } else { &shown.agent }
                        );
                        div().text_color(ui(0xffffff50)).child(hint)
                    } else {
                        div().child(format!("{before}{marked}{cursor}{after}"))
                    }),
            )
            .children(working.then(|| {
                div()
                    .id(("conversation-stop", pane as usize))
                    .px(px(12.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .text_color(ui(0xf7768eff))
                    .cursor_pointer()
                    .hover(|b| b.bg(ui(0xffffff14)))
                    .child("Stop")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stop_conversation(pane, cx);
                        cx.stop_propagation();
                    }))
            }))
    }
}

/// How long an item's text is (what grows as it streams).
fn item_len(item: &Item) -> usize {
    match item {
        Item::Agent { text } | Item::Thought { text } | Item::User { text, .. } => text.len(),
        _ => 0,
    }
}
