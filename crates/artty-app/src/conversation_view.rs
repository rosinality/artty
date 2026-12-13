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
    /// How much each showed when last drawn (its items, and its last one's
    /// length): more, and it goes to its end.
    seen: HashMap<PaneId, (usize, usize)>,
    /// Agents' messages parsed as markdown: by pane and item, with the
    /// length they were parsed at.
    parsed: std::cell::RefCell<Parsed>,
}

/// A question's answer, as it's being given: what's typed in its text (and
/// number) fields, picked in its choices, and set in its yes/no ones.
#[derive(Clone, Default)]
struct Form {
    texts: HashMap<String, Draft>,
    picks: HashMap<String, Vec<String>>,
    flags: HashMap<String, bool>,
    /// Required fields left empty, as last submitted.
    missing: Vec<String>,
}

impl Form {
    /// One as its fields' defaults have it.
    fn new(fields: &[artty_core::conversation::Field]) -> Form {
        use artty_core::conversation::FieldKind;
        let mut form = Form::default();
        for field in fields {
            match &field.kind {
                FieldKind::Text { default: Some(text) } => {
                    let mut draft = Draft::default();
                    draft.insert(text);
                    form.texts.insert(field.key.clone(), draft);
                },
                FieldKind::Number { default: Some(n), .. } => {
                    let mut draft = Draft::default();
                    draft.insert(&n.to_string());
                    form.texts.insert(field.key.clone(), draft);
                },
                FieldKind::Choice { default, .. } if !default.is_empty() => {
                    form.picks.insert(field.key.clone(), default.clone());
                },
                FieldKind::Boolean { default: Some(flag) } => {
                    form.flags.insert(field.key.clone(), *flag);
                },
                _ => {},
            }
        }
        form
    }

    /// Its answer, as the agent takes it (each field answered, by its key),
    /// or the required fields left empty.
    fn content(
        &self,
        fields: &[artty_core::conversation::Field],
    ) -> Result<serde_json::Value, Vec<String>> {
        use artty_core::conversation::FieldKind;
        let mut content = serde_json::Map::new();
        let mut missing = Vec::new();
        for field in fields {
            let value = match &field.kind {
                FieldKind::Text { .. } => self
                    .texts
                    .get(&field.key)
                    .map(|d| d.text.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .map(serde_json::Value::from),
                FieldKind::Number { integer, .. } => {
                    let text = self.texts.get(&field.key).map(|d| d.text.trim().to_owned());
                    match text.filter(|t| !t.is_empty()) {
                        Some(text) => match (integer, text.parse::<f64>()) {
                            (true, Ok(n)) if n.fract() == 0. => {
                                Some(serde_json::Value::from(n as i64))
                            },
                            (false, Ok(n)) => Some(serde_json::Value::from(n)),
                            // (Not a number: as if left empty, and said so.)
                            _ => {
                                missing.push(field.key.clone());
                                continue;
                            },
                        },
                        None => None,
                    }
                },
                FieldKind::Choice { multi: true, .. } => self
                    .picks
                    .get(&field.key)
                    .filter(|p| !p.is_empty())
                    .map(|p| serde_json::Value::from(p.clone())),
                FieldKind::Choice { multi: false, .. } => self
                    .picks
                    .get(&field.key)
                    .and_then(|p| p.first())
                    .map(|p| serde_json::Value::from(p.clone())),
                FieldKind::Boolean { .. } => self.flags.get(&field.key).map(|&f| f.into()),
            };
            match value {
                Some(value) => {
                    content.insert(field.key.clone(), value);
                },
                None if field.required => missing.push(field.key.clone()),
                None => {},
            }
        }
        if missing.is_empty() { Ok(content.into()) } else { Err(missing) }
    }
}

/// A URL's host, as it's shown before it's opened.
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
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
        match self.field_draft(pane) {
            Some(draft) => draft.insert(text),
            None => self.conversations.drafts.entry(pane).or_default().insert(text),
        }
        cx.notify();
    }

    /// The question's field being typed in, in `pane`, if one is.
    fn field_draft(&mut self, pane: PaneId) -> Option<&mut Draft> {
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
        let draft = self.conversations.drafts.entry(pane).or_default();
        match event.keystroke.key.as_str() {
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
                    self.conversations.scrolls.entry(pane).or_default().scroll_to_bottom();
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
                shown
                    .items
                    .iter()
                    .map(|(id, item)| self.conversation_item(pane, id, item, shown, cx)),
            )
            .child(div().text_size(px(12.)).text_color(ui(color)).child(mark))
    }

    /// An item; `root`: the pane's conversation (its subagents' own are in
    /// it).
    fn conversation_item(
        &self,
        pane: PaneId,
        id: &str,
        item: &Item,
        root: &Shown,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match item {
            Item::Tool { title, status, input, cancel, child: Some(session), .. } => self
                .subagent_view(
                    pane,
                    id,
                    title,
                    *status,
                    input.as_deref(),
                    *cancel,
                    session,
                    root,
                    cx,
                )
                .into_any_element(),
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
                self.fold_view(pane, id, "✻", "Thinking", 0xffffff70, text, cx).into_any_element()
            },
            Item::SignIn { message, methods } => {
                self.sign_in_view(pane, message, methods, cx).into_any_element()
            },
            Item::Compaction { status, summary } => {
                let (label, color) = match status.as_str() {
                    "in_progress" => ("Compacting the context…", 0x8fb4ffff),
                    "completed" => ("Context compacted", 0xffffff70),
                    "failed" => ("Compacting the context failed", 0xf7768eff),
                    _ => ("Context compaction", 0xffffff70),
                };
                self.fold_view(pane, id, "⇲", label, color, summary, cx).into_any_element()
            },
            Item::Tool { title, kind, status, content, input, cancel, .. } => self
                .tool_view(
                    pane,
                    id,
                    title,
                    kind.as_deref(),
                    *status,
                    content,
                    input.as_deref(),
                    *cancel,
                    cx,
                )
                .into_any_element(),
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
            Item::Question { request, message, fields, url, answered } => self
                .question_view(
                    pane,
                    *request,
                    message,
                    fields,
                    url.as_deref(),
                    answered.as_ref(),
                    cx,
                )
                .into_any_element(),
            Item::Notice { text, severity } => {
                let (mark, color) = match severity.as_deref() {
                    Some("warning") => ("⚠", 0xe0af68ff),
                    Some("error") => ("✕", 0xf7768eff),
                    Some(_) => ("ⓘ", 0xffffff70),
                    None => ("", 0xffffff60),
                };
                let mut lines = text.lines();
                let first = lines.next().unwrap_or_default().to_owned();
                let rest = lines.collect::<Vec<_>>().join("\n");
                div()
                    .flex()
                    .gap(px(6.))
                    .text_size(px(12.))
                    .children(
                        (!mark.is_empty())
                            .then(|| div().flex_none().text_color(ui(color)).child(mark)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().text_color(ui(color)).child(first))
                            .children(
                                (!rest.is_empty())
                                    .then(|| div().text_color(ui(0xffffff60)).child(rest)),
                            ),
                    )
                    .into_any_element()
            },
        }
    }

    /// A row that opens to its text (the agent's reasoning, a compaction's
    /// summary): closed, the text's first line beside it.
    #[allow(clippy::too_many_arguments)]
    fn fold_view(
        &self,
        pane: PaneId,
        id: &str,
        mark: &'static str,
        label: &str,
        color: u32,
        text: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let key = (pane, id.to_owned());
        let open = self.conversations.toggled.contains(&key);
        let opens = !text.trim().is_empty();
        let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().to_owned();
        let row = div()
            .id(SharedString::from(format!("fold-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.5))
            .rounded(px(4.))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .child(div().flex_none().text_color(ui(color)).child(mark))
            .child(div().flex_none().text_color(ui(color)).child(label.to_owned()))
            .child(
                div().flex_1().min_w(px(0.)).truncate().text_color(ui(0xffffff48)).child(if open {
                    String::new()
                } else {
                    first
                }),
            )
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        div().flex().flex_col().gap(px(4.)).child(row).children(open.then(|| {
            div()
                .ml(px(6.))
                .pl(px(12.))
                .border_l_1()
                .border_color(ui(0xffffff1a))
                .text_size(px(12.5))
                .text_color(ui(0xffffff80))
                .child(text.to_owned())
        }))
    }

    /// A subagent: a row (its title, what it was asked to do, its state;
    /// Stop, if it can be stopped alone) that opens to its own conversation,
    /// shown as this one is. At work and closed, its last line.
    #[allow(clippy::too_many_arguments)]
    fn subagent_view(
        &self,
        pane: PaneId,
        id: &str,
        title: &str,
        status: ToolStatus,
        description: Option<&str>,
        cancel: bool,
        session: &str,
        root: &Shown,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let own = root.children.iter().find(|(s, _)| s == session).map(|(_, shown)| shown);
        let (word, color) = match status {
            ToolStatus::Running | ToolStatus::Pending | ToolStatus::Paused => {
                ("working…", 0x8fb4ffff)
            },
            ToolStatus::Done => ("done", 0x9ece6aff),
            ToolStatus::Failed => ("failed", 0xf7768eff),
            ToolStatus::Cancelled => ("stopped", 0xffffff60),
        };
        let key = (pane, id.to_owned());
        let open = self.conversations.toggled.contains(&key);
        let opens = own.is_some_and(|own| !own.items.is_empty());
        let last = own.filter(|_| !open && status == ToolStatus::Running).and_then(|own| {
            own.items.iter().rev().find_map(|(_, item)| match item {
                Item::Agent { text } => {
                    text.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_owned)
                },
                Item::Tool { title, .. } => Some(title.clone()),
                _ => None,
            })
        });
        let row = div()
            .id(SharedString::from(format!("subagent-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.5))
            .rounded(px(4.))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .child(div().flex_none().text_color(ui(color)).child("↳"))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui(0xffffffd0))
                            .child(title.to_owned()),
                    )
                    .children(description.map(|d| {
                        let line = d.lines().next().unwrap_or_default().to_owned();
                        div().min_w(px(0.)).truncate().text_color(ui(0xffffff60)).child(line)
                    })),
            )
            .child(div().flex_none().text_size(px(11.5)).text_color(ui(color)).child(word))
            .children(cancel.then(|| {
                let item = id.to_owned();
                div()
                    .id(SharedString::from(format!("subagent-stop-{pane}-{id}")))
                    .flex_none()
                    .px(px(8.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .text_size(px(11.5))
                    .text_color(ui(0xf7768eff))
                    .cursor_pointer()
                    .child("Stop")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let input = Input::Cancel { item: Some(item.clone()) };
                        crate::app_state::conversation_input(pane, input, cx);
                        cx.stop_propagation();
                    }))
            }))
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        let mut view = div().flex().flex_col().gap(px(4.)).child(row);
        if let Some(last) = last {
            view = view.child(
                div()
                    .pl(px(20.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(ui(0xffffff60))
                    .child(last),
            );
        }
        let (Some(own), true) = (own, open) else { return view };
        // Its own conversation, indented under a line.
        view.child(
            div()
                .ml(px(5.))
                .pl(px(14.))
                .border_l_2()
                .border_color(ui(0x8fb4ff40))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(own.items.iter().map(|(item_id, item)| {
                    self.conversation_item(pane, &format!("{session}/{item_id}"), item, root, cx)
                }))
                .children(own.state.as_ref().map(|state| {
                    let (mark, color) = state_mark(Some(state));
                    div().text_size(px(11.5)).text_color(ui(color)).child(mark)
                })),
        )
    }

    /// A tool call: a row (its title, what it was given, its edits' size,
    /// its exit; Stop, if it can be stopped alone) that opens to its content
    /// (its edits' diffs, its command's output, what it said).
    #[allow(clippy::too_many_arguments)]
    fn tool_view(
        &self,
        pane: PaneId,
        id: &str,
        title: &str,
        kind: Option<&str>,
        status: ToolStatus,
        content: &[artty_core::conversation::ToolContent],
        input: Option<&str>,
        cancel: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use artty_core::conversation::ToolContent;
        let (mark, color) = match status {
            ToolStatus::Done => ("⏺", 0x9ece6aff),
            ToolStatus::Failed => ("✕", 0xf7768eff),
            ToolStatus::Cancelled => ("✕", 0xffffff60),
            ToolStatus::Running => ("⏺", 0x8fb4ffff),
            ToolStatus::Pending | ToolStatus::Paused => ("○", 0xffffff60),
        };
        let mark = if kind == Some("subagent") { "↳" } else { mark };
        let key = (pane, id.to_owned());
        // (An edit's diff starts open, as Claude Code's own UI shows it.)
        let edit = content.iter().any(|c| matches!(c, ToolContent::Patch { .. }));
        let open = edit != self.conversations.toggled.contains(&key);
        let opens = !content.is_empty() || input.is_some_and(|i| i.len() > 60 || i.contains('\n'));
        // A file's path in the row: from the home folder (`~`).
        let short = input.map(short_home);
        // Its edits' size, its command's exit.
        let (added, removed) = content.iter().fold((0, 0), |(a, r), c| match c {
            ToolContent::Patch { patch, .. } => {
                let (pa, pr) = patch_size(patch);
                (a + pa, r + pr)
            },
            _ => (a, r),
        });
        let exit = content.iter().find_map(|c| match c {
            ToolContent::Output { exit: Some(exit), .. } => Some(exit.clone()),
            _ => None,
        });
        // A command at work: its last line.
        let last = (status == ToolStatus::Running)
            .then(|| {
                content.iter().find_map(|c| match c {
                    ToolContent::Output { text, .. } => plain_output(text)
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map(str::to_owned),
                    _ => None,
                })
            })
            .flatten();
        let mono = self.metrics.font.family.clone();
        let row = div()
            .id(SharedString::from(format!("tool-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(12.5))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .rounded(px(4.))
            .child(div().flex_none().text_color(ui(color)).child(mark))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.6))
                            .truncate()
                            .text_color(ui(0xffffffb0))
                            .child(title.to_owned()),
                    )
                    .children(short.filter(|i| i != title).map(|input| {
                        let line = input.lines().next().unwrap_or_default().to_owned();
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(11.5))
                            .text_color(ui(0xffffff60))
                            .child(line)
                    })),
            )
            .children((added + removed > 0).then(|| {
                div()
                    .flex()
                    .flex_none()
                    .gap(px(4.))
                    .text_size(px(11.5))
                    .child(div().text_color(ui(0x9ece6aff)).child(format!("+{added}")))
                    .child(div().text_color(ui(0xf7768eff)).child(format!("−{removed}")))
            }))
            .children(exit.clone().map(|exit| {
                let ok = exit == "exit 0";
                div()
                    .flex_none()
                    .text_size(px(11.5))
                    .text_color(ui(if ok { 0xffffff60 } else { 0xf7768eff }))
                    .child(exit)
            }))
            .children(cancel.then(|| {
                let item = id.to_owned();
                div()
                    .id(SharedString::from(format!("tool-stop-{pane}-{id}")))
                    .flex_none()
                    .px(px(8.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .text_size(px(11.5))
                    .text_color(ui(0xf7768eff))
                    .cursor_pointer()
                    .child("Stop")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let input = Input::Cancel { item: Some(item.clone()) };
                        crate::app_state::conversation_input(pane, input, cx);
                        cx.stop_propagation();
                    }))
            }))
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        let mut view = div().flex().flex_col().gap(px(4.)).child(row);
        if let Some(last) = last.filter(|_| !open) {
            view = view.child(
                div()
                    .pl(px(20.))
                    .truncate()
                    .font_family(mono.clone())
                    .text_size(px(11.5))
                    .text_color(ui(0xffffff60))
                    .child(last),
            );
        }
        if !open {
            return view;
        }
        let block = || {
            div()
                .ml(px(20.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(5.))
                .bg(ui(0x00000033))
                .font_family(mono.clone())
                .text_size(px(11.5))
                .flex()
                .flex_col()
        };
        // (Its file's path: what its diff says already.)
        let a_path = content
            .iter()
            .any(|c| matches!(c, ToolContent::Patch { path, .. } if Some(path.as_str()) == input));
        if let Some(input) = input.filter(|i| (i.len() > 60 || i.contains('\n')) && !a_path) {
            view = view.child(block().text_color(ui(0xffffffa0)).child(input.to_owned()));
        }
        for piece in content {
            match piece {
                ToolContent::Text(text) => {
                    view = view.child(
                        div()
                            .ml(px(20.))
                            .text_size(px(12.5))
                            .text_color(ui(0xffffffb0))
                            .child(text.clone()),
                    );
                },
                ToolContent::Patch { path, patch } => {
                    const MOST: usize = 400;
                    // (Git's headers left out: the path is above, once.)
                    let lines: Vec<&str> = patch
                        .lines()
                        .filter(|l| {
                            !(l.starts_with("diff --git")
                                || l.starts_with("--- ")
                                || l.starts_with("+++ ")
                                || l.starts_with("index "))
                        })
                        .collect();
                    let mut shown =
                        block().child(div().text_color(ui(0xffffff60)).child(path.clone()));
                    for line in lines.iter().take(MOST) {
                        let (ink, back) = if line.starts_with("+++")
                            || line.starts_with("---")
                            || line.starts_with("diff ")
                            || line.starts_with("index ")
                        {
                            (0xffffff50, None)
                        } else if line.starts_with('+') {
                            (0x9ece6aff, Some(0x9ece6a1a))
                        } else if line.starts_with('-') {
                            (0xf7768eff, Some(0xf7768e1a))
                        } else if line.starts_with("@@") {
                            (0x7dcfffff, None)
                        } else {
                            (0xffffff90, None)
                        };
                        let text =
                            if line.is_empty() { " ".to_owned() } else { (*line).to_owned() };
                        shown = shown.child(
                            div()
                                .text_color(ui(ink))
                                .when_some(back, |d, b| d.bg(ui(b)))
                                .child(text),
                        );
                    }
                    if lines.len() > MOST {
                        shown = shown.child(
                            div()
                                .text_color(ui(0xffffff50))
                                .child(format!("… {} more lines", lines.len() - MOST)),
                        );
                    }
                    view = view.child(shown);
                },
                ToolContent::Output { text, exit, .. } => {
                    const MOST: usize = 200;
                    let output = plain_output(text);
                    let lines: Vec<&str> = output.lines().collect();
                    let from = lines.len().saturating_sub(MOST);
                    let mut shown = block().text_color(ui(0xffffffc0));
                    if from > 0 {
                        shown = shown.child(
                            div()
                                .text_color(ui(0xffffff50))
                                .child(format!("… {from} lines before")),
                        );
                    }
                    for line in &lines[from..] {
                        shown = shown.child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            (*line).to_owned()
                        });
                    }
                    if let Some(exit) = exit {
                        shown = shown
                            .child(div().text_color(ui(0xffffff60)).child(format!("— {exit}")));
                    }
                    view = view.child(shown);
                },
            }
        }
        view
    }

    /// A question of the agent's: its form (or the page it asks to open),
    /// answered with Submit, Decline or Dismiss; once answered, what was.
    #[allow(clippy::too_many_arguments)]
    fn question_view(
        &self,
        pane: PaneId,
        request: u64,
        message: &str,
        fields: &[artty_core::conversation::Field],
        url: Option<&str>,
        answered: Option<&(String, String)>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use artty_core::conversation::FieldKind;
        let waiting = answered.is_none();
        let mut view = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui(if waiting { 0xe0af6899 } else { 0xffffff1a }))
            .text_size(px(12.5))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().text_color(ui(0xe0af68ff)).child("?"))
                    .child(div().flex_1().min_w(px(0.)).child(message.to_owned())),
            );
        if let Some((action, said)) = answered {
            let color = match action.as_str() {
                "accept" | "completed" => 0x9ece6aff,
                _ => 0xffffff60,
            };
            let said = match action.as_str() {
                "decline" => "declined".to_owned(),
                "cancel" => "dismissed".to_owned(),
                _ => said.clone(),
            };
            return view.child(div().pl(px(18.)).text_color(ui(color)).child(said));
        }
        let key = (pane, request);
        let form = self.conversations.forms.get(&key).cloned().unwrap_or_else(|| Form::new(fields));
        let typing = self
            .conversations
            .typing_into
            .get(&pane)
            .filter(|(r, _)| *r == request)
            .map(|(_, k)| k.clone());
        let button = |name: String, label: String, ink: u32, edge: u32| {
            div()
                .id(SharedString::from(name))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(ui(edge))
                .text_color(ui(ink))
                .hover(|b| b.bg(ui(0xffffff14)))
                .cursor_pointer()
                .child(label)
        };
        // A page to open: its host first, then consent.
        if let Some(url) = url {
            let open = url.to_owned();
            return view
                .child(
                    div()
                        .pl(px(18.))
                        .flex()
                        .flex_col()
                        .child(div().child(format!("Opens {}", host(url))))
                        .child(div().text_color(ui(0xffffff60)).child(url.to_owned())),
                )
                .child(
                    div()
                        .pl(px(18.))
                        .flex()
                        .gap(px(6.))
                        .child(
                            button(
                                format!("q-open-{pane}-{request}"),
                                format!("Open {}", host(url)),
                                0xffffffe0,
                                0x9ece6a99,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.open_url(&open);
                                    let input = Input::Answer {
                                        request,
                                        action: "accept".into(),
                                        content: None,
                                    };
                                    crate::app_state::conversation_input(pane, input, cx);
                                    cx.stop_propagation();
                                },
                            )),
                        )
                        .child(
                            button(
                                format!("q-decline-{pane}-{request}"),
                                "Decline".into(),
                                0xffffffb0,
                                0xffffff30,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    let input = Input::Answer {
                                        request,
                                        action: "decline".into(),
                                        content: None,
                                    };
                                    crate::app_state::conversation_input(pane, input, cx);
                                    cx.stop_propagation();
                                },
                            )),
                        ),
                );
        }
        for field in fields {
            let field_key = field.key.clone();
            let missing = form.missing.contains(&field.key);
            let mut row = div().pl(px(18.)).flex().flex_col().gap(px(4.));
            let title =
                field.title.clone().or_else(|| (fields.len() > 1).then(|| field.key.clone()));
            if let Some(title) = title {
                let star = if field.required { " *" } else { "" };
                row = row.child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui(if missing { 0xf7768eff } else { 0xffffffd0 }))
                        .child(format!("{title}{star}")),
                );
            }
            if let Some(description) = &field.description {
                row = row.child(div().text_color(ui(0xffffff70)).child(description.clone()));
            }
            match &field.kind {
                FieldKind::Choice { options, multi, .. } => {
                    let picked = form.picks.get(&field.key).cloned().unwrap_or_default();
                    let multi = *multi;
                    let choices = options.iter().map(|(value, title, description)| {
                        let on = picked.contains(value);
                        let value = value.clone();
                        let field_key = field_key.clone();
                        let fields = fields.to_vec();
                        div()
                            .id(SharedString::from(format!(
                                "q-{pane}-{request}-{}-{value}",
                                field.key
                            )))
                            .flex()
                            .flex_col()
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(ui(if on { 0x8fb4ffcc } else { 0xffffff30 }))
                            .when(on, |b| b.bg(ui(0x8fb4ff26)))
                            .hover(|b| b.bg(ui(0xffffff14)))
                            .cursor_pointer()
                            .child(format!(
                                "{} {title}",
                                if on {
                                    if multi { "☑" } else { "●" }
                                } else if multi {
                                    "☐"
                                } else {
                                    "○"
                                }
                            ))
                            .children(description.clone().map(|d| {
                                div().text_size(px(11.5)).text_color(ui(0xffffff70)).child(d)
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let form = this
                                    .conversations
                                    .forms
                                    .entry(key)
                                    .or_insert_with(|| Form::new(&fields));
                                let picks = form.picks.entry(field_key.clone()).or_default();
                                match (multi, picks.contains(&value)) {
                                    (_, true) => picks.retain(|p| *p != value),
                                    (true, false) => picks.push(value.clone()),
                                    (false, false) => *picks = vec![value.clone()],
                                }
                                cx.notify();
                                cx.stop_propagation();
                            }))
                    });
                    row = row.child(div().flex().flex_wrap().gap(px(6.)).children(choices));
                },
                FieldKind::Boolean { .. } => {
                    let on = form.flags.get(&field.key).copied().unwrap_or(false);
                    let fields = fields.to_vec();
                    row = row.child(
                        button(
                            format!("q-flag-{pane}-{request}-{}", field.key),
                            format!(
                                "{} {}",
                                if on { "☑" } else { "☐" },
                                if on { "Yes" } else { "No" }
                            ),
                            0xffffffd0,
                            0xffffff30,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let form = this
                                .conversations
                                .forms
                                .entry(key)
                                .or_insert_with(|| Form::new(&fields));
                            let flag = form.flags.entry(field_key.clone()).or_insert(false);
                            *flag = !*flag;
                            cx.notify();
                            cx.stop_propagation();
                        })),
                    );
                },
                FieldKind::Text { .. } | FieldKind::Number { .. } => {
                    let draft = form.texts.get(&field.key).cloned().unwrap_or_default();
                    let active = typing.as_deref() == Some(field.key.as_str());
                    let marked = if active {
                        self.marked_text.clone().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let (before, after) = draft.text.split_at(draft.cursor);
                    let shown = if draft.text.is_empty() && marked.is_empty() {
                        div().text_color(ui(0xffffff40)).child(if active {
                            "▏"
                        } else {
                            "type here…"
                        })
                    } else if active {
                        div().child(format!("{before}{marked}▏{after}"))
                    } else {
                        div().child(draft.text.clone())
                    };
                    let fields = fields.to_vec();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!(
                                "q-text-{pane}-{request}-{}",
                                field.key
                            )))
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(5.))
                            .bg(ui(0xffffff10))
                            .border_1()
                            .border_color(ui(if active { 0x8fb4ff99 } else { 0xffffff1a }))
                            .cursor_text()
                            .child(shown)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.conversations
                                    .forms
                                    .entry(key)
                                    .or_insert_with(|| Form::new(&fields));
                                this.conversations
                                    .typing_into
                                    .insert(pane, (request, field_key.clone()));
                                this.focus_pane(pane, cx);
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    );
                },
            }
            view = view.child(row);
        }
        let fields_submit = fields.to_vec();
        let answer = |action: &'static str| {
            move |this: &mut WindowView,
                  _: &gpui::ClickEvent,
                  _: &mut Window,
                  cx: &mut Context<WindowView>| {
                this.conversations.forms.remove(&key);
                this.conversations.typing_into.remove(&pane);
                let input = Input::Answer { request, action: action.into(), content: None };
                crate::app_state::conversation_input(pane, input, cx);
                cx.stop_propagation();
            }
        };
        view.child(
            div()
                .pl(px(18.))
                .flex()
                .gap(px(6.))
                .child(
                    button(
                        format!("q-submit-{pane}-{request}"),
                        "Submit".into(),
                        0xffffffe0,
                        0x9ece6a99,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let form = this
                            .conversations
                            .forms
                            .entry(key)
                            .or_insert_with(|| Form::new(&fields_submit));
                        match form.content(&fields_submit) {
                            Ok(content) => {
                                this.conversations.forms.remove(&key);
                                this.conversations.typing_into.remove(&pane);
                                let content = Some(content.to_string());
                                let input =
                                    Input::Answer { request, action: "accept".into(), content };
                                crate::app_state::conversation_input(pane, input, cx);
                            },
                            Err(missing) => form.missing = missing,
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
                )
                .child(
                    button(
                        format!("q-decline-{pane}-{request}"),
                        "Decline".into(),
                        0xffffffb0,
                        0xffffff30,
                    )
                    .on_click(cx.listener(answer("decline"))),
                )
                .child(
                    button(
                        format!("q-cancel-{pane}-{request}"),
                        "Dismiss".into(),
                        0xffffff80,
                        0xffffff1a,
                    )
                    .on_click(cx.listener(answer("cancel"))),
                ),
        )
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

    /// The files attached to the next message: each, by name, to take off.
    fn attachments_row(&self, pane: PaneId, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let attached = self.conversations.attachments.get(&pane).filter(|a| !a.is_empty())?;
        Some(div().flex().flex_wrap().gap(px(6.)).px(px(10.)).pt(px(4.)).children(
            attached.iter().map(|path| {
                let name = std::path::Path::new(path)
                    .file_name()
                    .map_or(path.clone(), |n| n.to_string_lossy().into_owned());
                let gone = path.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(ui(0xffffff0c))
                    .border_1()
                    .border_color(ui(0xffffff1a))
                    .text_size(px(12.))
                    .child(div().text_color(ui(0xffffff70)).child("📎"))
                    .child(div().text_color(ui(0xffffffd0)).child(name))
                    .child(
                        div()
                            .id(SharedString::from(format!("unattach-{pane}-{path}")))
                            .px(px(2.))
                            .text_color(ui(0xffffff60))
                            .hover(|d| d.text_color(ui(0xffffffd0)))
                            .cursor_pointer()
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(attached) =
                                    this.conversations.attachments.get_mut(&pane)
                                {
                                    attached.retain(|p| *p != gone);
                                }
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    )
            }),
        ))
    }

    /// The agent asks to be signed in to: its ways, then to start again.
    fn sign_in_view(
        &self,
        pane: PaneId,
        message: &str,
        methods: &[artty_core::conversation::SignInMethod],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let button = |id: String, label: String, accent: bool| {
            div()
                .id(SharedString::from(id))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(ui(if accent { 0x8fb4ff99 } else { 0xffffff26 }))
                .text_size(px(12.5))
                .text_color(ui(if accent { 0x8fb4ffff } else { 0xffffffc0 }))
                .hover(|d| d.bg(ui(0xffffff10)))
                .cursor_pointer()
                .child(label)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui(0xe0af6866))
            .bg(ui(0xe0af680d))
            .child(div().text_size(px(13.)).text_color(ui(0xe0af68ff)).child("Sign in to go on"))
            .child(div().text_size(px(12.5)).text_color(ui(0xffffffa0)).child(message.to_owned()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(methods.iter().map(|method| {
                        let id = method.id.clone();
                        let label = if method.terminal {
                            format!("{} ↗", method.name)
                        } else {
                            method.name.clone()
                        };
                        button(format!("sign-in-{pane}-{}", method.id), label, true)
                            .when_some(method.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input = Input::SignIn { method: id.clone() };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            }))
                    }))
                    .child(
                        button(
                            format!("sign-in-again-{pane}"),
                            "Signed in: start again".into(),
                            false,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            crate::app_state::conversation_input(pane, Input::Restart, cx);
                            cx.stop_propagation();
                        })),
                    ),
            )
            .children(methods.iter().filter_map(|method| {
                let runs = method.runs.as_ref()?;
                Some(div().text_size(px(11.5)).text_color(ui(0xffffff58)).child(format!(
                    "{} ↗ opens a terminal below, the agent's adapter run with: {runs}",
                    method.name
                )))
            }))
    }

    /// The commands the draft names, to pick (Tab: the first).
    fn command_list(
        &self,
        pane: PaneId,
        commands: &[artty_core::conversation::Command],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .mx(px(10.))
            .mb(px(4.))
            .p(px(4.))
            .rounded(px(6.))
            .bg(ui(0x1f2430f8))
            .border_1()
            .border_color(ui(0xffffff1a))
            .flex()
            .flex_col()
            .text_size(px(12.5))
            .children(commands.iter().enumerate().map(|(n, command)| {
                let name = command.name.clone();
                div()
                    .id(SharedString::from(format!("command-{pane}-{}", command.name)))
                    .flex()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .when(n == 0, |d| d.bg(ui(0xffffff10)))
                    .hover(|d| d.bg(ui(0xffffff14)))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_none()
                            .text_color(ui(0x8fb4ffff))
                            .child(format!("/{}", command.name)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(ui(0xffffff90))
                            .child(command.description.clone()),
                    )
                    .children(command.hint.clone().map(|hint| {
                        div().flex_none().text_color(ui(0xffffff50)).child(format!("‹{hint}›"))
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let draft = this.conversations.drafts.entry(pane).or_default();
                        draft.text = format!("/{name} ");
                        draft.cursor = draft.text.len();
                        this.focus_pane(pane, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }))
            }))
    }

    /// The agent's settings, as it offers them: a select's value opens its
    /// list, a toggle turns on or off. None: none offered.
    fn settings_row(
        &self,
        pane: PaneId,
        shown: &Shown,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        use artty_core::conversation::OptionKind;
        let usage = usage_text(&shown.usage);
        let background = shown.background.clone().unwrap_or_default();
        if shown.options.is_empty() && usage.is_none() && background.is_empty() {
            return None;
        }
        let mut options: Vec<&artty_core::conversation::ConfigOption> =
            shown.options.iter().collect();
        options.sort_by_key(|o| setting_order(o.category.as_deref()));
        let open = self.conversations.menu.get(&pane).cloned();
        let chip = |id: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap(px(4.))
                .px(px(8.))
                .py(px(2.))
                .rounded(px(5.))
                .border_1()
                .border_color(ui(if on { 0x8fb4ff99 } else { 0xffffff1a }))
                .when(on, |d| d.bg(ui(0x8fb4ff1f)))
                .hover(|d| d.bg(ui(0xffffff14)))
                .cursor_pointer()
                .text_size(px(12.))
        };
        let mut row = div().flex().flex_wrap().gap(px(6.)).px(px(10.)).pt(px(4.));
        let mut list = None;
        for option in options {
            let config = option.id.clone();
            match &option.kind {
                OptionKind::Select { value, values } => {
                    let shown_value = values
                        .iter()
                        .find(|v| v.value == *value)
                        .map_or(value.as_str(), |v| v.name.as_str());
                    let is_open = open.as_deref() == Some(option.id.as_str());
                    let toggle = config.clone();
                    row = row.child(
                        chip(format!("setting-{pane}-{}", option.id), is_open)
                            .child(div().text_color(ui(0xffffff70)).child(option.name.clone()))
                            .child(div().text_color(ui(0xffffffd0)).child(shown_value.to_owned()))
                            .child(div().text_color(ui(0xffffff50)).child(if is_open {
                                "⌃"
                            } else {
                                "⌄"
                            }))
                            .when_some(option.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.conversations.menu.get(&pane) == Some(&toggle) {
                                    this.conversations.menu.remove(&pane);
                                } else {
                                    this.conversations.menu.insert(pane, toggle.clone());
                                }
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    );
                    if is_open {
                        let mut values_list = div()
                            .mx(px(10.))
                            .mt(px(4.))
                            .p(px(4.))
                            .rounded(px(6.))
                            .bg(ui(0x1f2430f8))
                            .border_1()
                            .border_color(ui(0xffffff1a))
                            .flex()
                            .flex_col()
                            .text_size(px(12.5));
                        let mut group: Option<&str> = None;
                        for entry in values {
                            if entry.group.as_deref() != group {
                                group = entry.group.as_deref();
                                if let Some(name) = group {
                                    values_list = values_list.child(
                                        div()
                                            .px(px(8.))
                                            .pt(px(4.))
                                            .text_size(px(11.))
                                            .text_color(ui(0xffffff50))
                                            .child(name.to_owned()),
                                    );
                                }
                            }
                            let current = entry.value == *value;
                            let (config, picked) = (config.clone(), entry.value.clone());
                            values_list = values_list.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "setting-{pane}-{}-{}",
                                        option.id, entry.value
                                    )))
                                    .flex()
                                    .gap(px(8.))
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .hover(|d| d.bg(ui(0xffffff14)))
                                    .cursor_pointer()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(10.))
                                            .text_color(ui(0x8fb4ffff))
                                            .child(if current { "●" } else { "" }),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(ui(0xffffffd8))
                                            .child(entry.name.clone()),
                                    )
                                    .children(entry.description.clone().map(|d| {
                                        div()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_color(ui(0xffffff60))
                                            .child(d)
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.conversations.menu.remove(&pane);
                                        let input = Input::SetOption {
                                            id: config.clone(),
                                            value: picked.clone(),
                                        };
                                        crate::app_state::conversation_input(pane, input, cx);
                                        cx.notify();
                                        cx.stop_propagation();
                                    })),
                            );
                        }
                        list = Some(values_list);
                    }
                },
                OptionKind::Boolean { value } => {
                    let to = (!*value).to_string();
                    row = row.child(
                        chip(format!("setting-{pane}-{}", option.id), *value)
                            .child(
                                div()
                                    .text_color(ui(if *value { 0x8fb4ffff } else { 0xffffff50 }))
                                    .child(if *value { "☑" } else { "☐" }),
                            )
                            .child(div().text_color(ui(0xffffffc0)).child(option.name.clone()))
                            .when_some(option.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input =
                                    Input::SetOption { id: config.clone(), value: to.clone() };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            })),
                    );
                },
            }
        }
        // The work going on apart from the turn: how much, and opened, what.
        if !background.is_empty() {
            let is_open = open.as_deref() == Some("\u{0}background");
            row = row.child(
                chip(format!("background-{pane}"), is_open)
                    .child(div().text_color(ui(0x8fb4ffff)).child("◌"))
                    .child(
                        div()
                            .text_color(ui(0xffffffc0))
                            .child(format!("{} in the background", background.len())),
                    )
                    .child(div().text_color(ui(0xffffff50)).child(if is_open {
                        "⌃"
                    } else {
                        "⌄"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.conversations.menu.get(&pane).map(String::as_str)
                            == Some("\u{0}background")
                        {
                            this.conversations.menu.remove(&pane);
                        } else {
                            this.conversations.menu.insert(pane, "\u{0}background".into());
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
            if is_open {
                list = Some(
                    div()
                        .mx(px(10.))
                        .mt(px(4.))
                        .p(px(4.))
                        .rounded(px(6.))
                        .bg(ui(0x1f2430f8))
                        .border_1()
                        .border_color(ui(0xffffff1a))
                        .flex()
                        .flex_col()
                        .text_size(px(12.5))
                        .children(background.iter().map(|work| {
                            let (mark, name) = background_name(shown, work);
                            div()
                                .flex()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(3.))
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(14.))
                                        .text_color(ui(0xffffff60))
                                        .child(mark),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_color(ui(0xffffffd0))
                                        .child(name),
                                )
                        })),
                );
            }
        }
        if let Some(usage) = usage {
            row = row.child(
                div()
                    .flex_1()
                    .flex()
                    .justify_end()
                    .items_center()
                    .text_size(px(11.5))
                    .text_color(ui(0xffffff58))
                    .child(usage),
            );
        }
        Some(div().flex().flex_col().children(list).child(row))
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
        // (Asked to be signed in to: no turn to stop.)
        let signing_in = shown
            .items
            .iter()
            .any(|(id, item)| id == "sign-in" && matches!(item, Item::SignIn { .. }));
        let working = matches!(shown.state, Some(State::Running | State::NeedsYou)) && !signing_in;
        let commands = command_matches(&draft.text, &shown.commands);
        let row = div()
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
            }));
        div()
            .flex()
            .flex_none()
            .flex_col()
            .children((!commands.is_empty()).then(|| self.command_list(pane, &commands, cx)))
            .children(self.settings_row(pane, shown, cx))
            .children(self.attachments_row(pane, cx))
            .child(row)
    }
}

/// The commands a draft's start names (`/na…`): those whose name starts so,
/// while no space is typed after it.
fn command_matches(
    draft: &str,
    commands: &[artty_core::conversation::Command],
) -> Vec<artty_core::conversation::Command> {
    let Some(typed) = draft.strip_prefix('/').filter(|t| !t.contains(char::is_whitespace)) else {
        return Vec::new();
    };
    commands.iter().filter(|c| c.name.starts_with(typed)).take(8).cloned().collect()
}

/// What the conversation uses, in short (`53k / 200k context · $0.05`).
fn usage_text(usage: &artty_core::conversation::Usage) -> Option<String> {
    let tokens = |n: u64| {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M")
        } else if n >= 1_000 {
            format!("{}k", (n + 500) / 1_000)
        } else {
            n.to_string()
        }
    };
    let context = match (usage.used, usage.size) {
        (Some(used), Some(size)) if size > 0 => {
            Some(format!("{} / {} context ({}%)", tokens(used), tokens(size), used * 100 / size))
        },
        (Some(used), _) => Some(format!("{} context", tokens(used))),
        _ => None,
    };
    let cost = usage.cost.as_ref().map(|(amount, unit)| match unit.as_str() {
        "USD" => format!("${amount:.2}"),
        unit => format!("{amount:.2} {unit}"),
    });
    let parts: Vec<String> = context.into_iter().chain(cost).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A piece of background work, named by what the conversation shows of it:
/// its tool call's title, its terminal's (the tool call showing it), its
/// subagent's.
fn background_name(
    shown: &Shown,
    work: &artty_core::conversation::Background,
) -> (&'static str, String) {
    let tool = |id: &str| {
        shown.items.iter().find_map(|(item, it)| match it {
            Item::Tool { title, .. } if item == id => Some(title.clone()),
            _ => None,
        })
    };
    match work.kind.as_str() {
        "terminal" => {
            let name = shown.items.iter().find_map(|(_, it)| match it {
                Item::Tool { title, content, input, .. }
                    if content.iter().any(|c| matches!(c, artty_core::conversation::ToolContent::Output { terminal, .. } if *terminal == work.id)) =>
                {
                    Some(input.clone().unwrap_or_else(|| title.clone()))
                },
                _ => None,
            });
            ("$", name.unwrap_or_else(|| format!("terminal {}", work.id)))
        },
        "tool_call" => ("⚙", tool(&format!("t:{}", work.id)).unwrap_or_else(|| work.id.clone())),
        "subagent" => ("↳", tool(&format!("s:{}", work.id)).unwrap_or_else(|| work.id.clone())),
        _ => ("·", work.id.clone()),
    }
}

/// Where a setting's shown: by what it's about (the model first).
fn setting_order(category: Option<&str>) -> u8 {
    match category {
        Some("model") => 0,
        Some("model_config") => 1,
        Some("thought_level") => 2,
        Some("mode") => 3,
        Some("speed") => 4,
        _ => 5,
    }
}

/// How long an item's text is (what grows as it streams).
fn item_len(item: &Item) -> usize {
    match item {
        Item::Agent { text } | Item::Thought { text } | Item::User { text, .. } => text.len(),
        _ => 0,
    }
}

/// A patch's size: lines added, removed (its headers not counted).
fn patch_size(patch: &str) -> (usize, usize) {
    patch.lines().fold((0, 0), |(a, r), line| {
        if line.starts_with("+++") || line.starts_with("---") {
            (a, r)
        } else if line.starts_with('+') {
            (a + 1, r)
        } else if line.starts_with('-') {
            (a, r + 1)
        } else {
            (a, r)
        }
    })
}

/// A terminal's output as plain text: its escape sequences left out, and
/// each line as a terminal would end up showing it (what a carriage return
/// went back over, gone: a progress bar's last state).
fn plain_output(output: &str) -> String {
    let mut plain = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: to its final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                },
                // OSC: to BEL or ST.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                            if c == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                },
                _ => {},
            },
            c if c.is_control() && c != '\n' && c != '\r' && c != '\t' => {},
            c => plain.push(c),
        }
    }
    plain
        .split('\n')
        .map(|line| line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A path as it's shown: from the home folder (`~`) if it's in it.
fn short_home(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&format!("{home}/")) => {
            format!("~{}", &path[home.len()..])
        },
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_as_shown() {
        let output =
            "\x1b[1;32mok\x1b[0m line\r\nprogress 10%\rprogress 100%\n\x1b]0;title\x07done\n";
        assert_eq!(plain_output(output), "ok line\nprogress 100%\ndone\n");
    }

    #[test]
    fn a_patchs_size() {
        assert_eq!(patch_size("--- a\n+++ a\n@@ -1 +1 @@\n-x\n+y\n+z\n"), (2, 1));
    }
}
