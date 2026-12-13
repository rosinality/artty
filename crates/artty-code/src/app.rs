//! The window, and the connection to the server it shows.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use artty_core::conversation::{Changed, Input, Item, Shown, State, ToolStatus};
use artty_ui::markdown;
use gpui::{
    App, Application, Bounds, Context, Div, ElementInputHandler, EntityInputHandler, FocusHandle,
    FontWeight, Hsla, KeyDownEvent, Pixels, Point, ScrollHandle, Stateful, UTF16Selection, Window,
    WindowBounds, WindowOptions, canvas, div, prelude::*, px, rgb, size,
};

use crate::draft::Draft;

/// How often the window takes what the connection received.
const TAKE_EVERY: Duration = Duration::from_millis(50);
/// How long before trying again to reach a server that isn't there.
const RETRY: Duration = Duration::from_secs(2);

const BACKGROUND: u32 = 0x1a1b26;
const PANEL: u32 = 0x16161e;
const TEXT: u32 = 0xc0caf5;
const DIM: u32 = 0x737aa2;
const LINE: u32 = 0x292e42;
const SELECTED: u32 = 0x283457;
const BUSY: u32 = 0x7aa2f7;
const WAITING: u32 = 0xe0af68;
const DONE: u32 = 0x9ece6a;
const FAILED: u32 = 0xf7768e;

pub fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1100.), px(720.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            cx.new(|cx| {
                let mut code = Code::new(cx);
                window.focus(&code.focus);
                code.take_in_turn(cx);
                code
            })
        });
        if let Err(err) = opened {
            eprintln!("artty-code: {err}");
            cx.quit();
        }
        cx.activate(true);
    });
}

/// Agents' messages parsed as markdown, by pane and item: the length they
/// were parsed at, and what they made.
type Parsed = HashMap<(u64, String), (usize, Rc<markdown::Doc>)>;

/// The connection's client, while there is one: what's done in a
/// conversation goes by it.
type Connected = Arc<Mutex<Option<Arc<artty_client::Client>>>>;

/// What the connection says.
enum Heard {
    Connected,
    Changed(Changed),
    /// Not connected, and why.
    Lost(String),
}

/// Reach the server (this Mac's, or `ARTTY_SOCKET`'s), ask for its
/// conversations, and pass on what comes; again when the connection goes.
fn connect(heard: Sender<Heard>, client: Connected) {
    std::thread::spawn(move || {
        loop {
            let why = match watch(&heard, &client) {
                Ok(()) => "the server went away".to_owned(),
                Err(err) => err,
            };
            *client.lock().unwrap() = None;
            if heard.send(Heard::Lost(why)).is_err() {
                return;
            }
            std::thread::sleep(RETRY);
        }
    });
}

fn watch(heard: &Sender<Heard>, connected: &Connected) -> Result<(), String> {
    let socket = std::env::var_os(artty_core::control::SOCKET_ENV)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(artty_core::control::server_socket_path);
    let stream = std::os::unix::net::UnixStream::connect(&socket)
        .map_err(|_| "artty isn't running".to_owned())?;
    let link = artty_client::Link::socket(stream)?;
    let kinds = [artty_core::protocol::extension::CONVERSATIONS];
    let (client, events) = artty_client::Client::start_with(link, "artty-code", &kinds)
        .map_err(|err| format!("{err:?}"))?;
    client.watch_conversations()?;
    *connected.lock().unwrap() = Some(Arc::new(client));
    let _ = heard.send(Heard::Connected);
    for event in events {
        if let artty_client::Event::Conversation(changed) = event
            && heard.send(Heard::Changed(changed)).is_err()
        {
            return Ok(());
        }
    }
    Ok(())
}

struct Code {
    heard: Receiver<Heard>,
    client: Connected,
    /// Each conversation pane's conversation, by pane.
    shown: BTreeMap<u64, Shown>,
    chosen: Option<u64>,
    /// Not connected: why.
    lost: Option<String>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    /// What's being written to the chosen conversation.
    draft: Draft,
    /// What an input method composes, before it's committed.
    marked: Option<String>,
    /// Agents' messages parsed as markdown: by pane and item, with the
    /// text's length they were parsed at.
    parsed: RefCell<Parsed>,
}

impl Code {
    fn new(cx: &mut Context<Self>) -> Self {
        let (tx, heard) = mpsc::channel();
        let client = Connected::default();
        connect(tx, client.clone());
        Code {
            heard,
            client,
            shown: BTreeMap::new(),
            chosen: None,
            lost: Some("connecting…".into()),
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            draft: Draft::default(),
            marked: None,
            parsed: RefCell::default(),
        }
    }

    /// Take what the connection received, now and then.
    fn take_in_turn(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TAKE_EVERY).await;
                if this.update(cx, |code, cx| code.take(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn take(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut chosen_changed = false;
        while let Ok(heard) = self.heard.try_recv() {
            changed = true;
            match heard {
                Heard::Connected => {
                    self.lost = None;
                    self.shown.clear();
                },
                Heard::Lost(why) => self.lost = Some(why),
                Heard::Changed(update) => {
                    chosen_changed |= self.chosen == Some(update.pane);
                    let ended = update
                        .changes
                        .iter()
                        .any(|c| matches!(c, artty_core::conversation::Change::Ended));
                    let shown = self.shown.entry(update.pane).or_default();
                    if update.whole {
                        *shown = Shown::default();
                    }
                    for change in &update.changes {
                        shown.apply(change);
                    }
                    if ended {
                        self.shown.remove(&update.pane);
                    }
                },
            }
        }
        if self.chosen.is_none_or(|pane| !self.shown.contains_key(&pane)) {
            self.chosen = self.shown.keys().next().copied();
            chosen_changed = true;
        }
        if chosen_changed {
            self.scroll.scroll_to_bottom();
        }
        if changed {
            cx.notify();
        }
    }

    /// Do `input` in the chosen conversation.
    fn input(&self, pane: u64, input: Input) {
        let client = self.client.lock().unwrap().clone();
        if let Some(client) = client
            && let Err(err) = client.conversation_input(pane, input)
        {
            eprintln!("artty-code: {err}");
        }
    }

    fn chosen_state(&self) -> Option<&State> {
        self.chosen.and_then(|pane| self.shown.get(&pane)?.state.as_ref())
    }

    fn working(&self) -> bool {
        matches!(self.chosen_state(), Some(State::Running | State::NeedsYou))
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let Some(pane) = self.chosen else { return };
        let text = self.draft.take();
        if !text.trim().is_empty() {
            self.input(pane, Input::Send { text, files: Vec::new() });
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(pane) = self.chosen.filter(|_| self.working()) {
            self.input(pane, Input::Cancel { item: None });
        }
        cx.notify();
    }

    /// Keys that edit or send; the rest (text, and what input methods
    /// compose) come by the input handler.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let draft = &mut self.draft;
        match event.keystroke.key.as_str() {
            "enter" if modifiers.shift || modifiers.alt => draft.insert("\n"),
            "enter" => {
                self.send(cx);
                cx.stop_propagation();
                return;
            },
            "backspace" if modifiers.platform => draft.delete_line_start(),
            "backspace" => draft.backspace(),
            "left" if modifiers.platform => draft.cursor = draft.line_start(),
            "right" if modifiers.platform => draft.cursor = draft.line_end(),
            "left" => draft.left(),
            "right" => draft.right(),
            "escape" => {
                self.stop(cx);
                cx.stop_propagation();
                return;
            },
            "v" if modifiers.platform => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    draft.insert(&text);
                }
            },
            _ => return,
        }
        let _ = window;
        cx.stop_propagation();
        cx.notify();
    }

    fn list(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut list = div()
            .id("conversations")
            .w(px(260.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(8.))
            .bg(rgb(PANEL))
            .border_r_1()
            .border_color(rgb(LINE))
            .overflow_y_scroll();
        if let Some(lost) = &self.lost {
            list = list.child(div().p(px(6.)).text_color(rgb(DIM)).child(lost.clone()));
        } else if self.shown.is_empty() {
            list = list.child(
                div()
                    .p(px(6.))
                    .text_color(rgb(DIM))
                    .child("No conversations: start one with artty new --agent claude-acp"),
            );
        }
        for (&pane, shown) in &self.shown {
            let (mark, color) = state_mark(shown.state.as_ref());
            let title = shown.title.clone().unwrap_or_else(|| format!("pane {pane}"));
            let row = div()
                .id(("conversation", pane as usize))
                .flex()
                .flex_col()
                .px(px(8.))
                .py(px(6.))
                .rounded(px(5.))
                .when(self.chosen == Some(pane), |row| row.bg(rgb(SELECTED)))
                .hover(|row| row.bg(rgb(LINE)))
                .on_click(cx.listener(move |code, _, window, cx| {
                    code.chosen = Some(pane);
                    code.scroll.scroll_to_bottom();
                    window.focus(&code.focus);
                    cx.notify();
                }))
                .child(div().text_color(rgb(TEXT)).truncate().child(title))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .child(div().text_color(rgb(color)).child(mark))
                        .child(div().text_color(rgb(DIM)).child(shown.agent.clone())),
                );
            list = list.child(row);
        }
        list
    }

    fn conversation(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut view = div()
            .id("conversation")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let Some((pane, shown)) = self.chosen.and_then(|pane| Some((pane, self.shown.get(&pane)?)))
        else {
            return view;
        };
        for (id, item) in &shown.items {
            view = view.child(self.item_view(pane, id, item, cx));
        }
        let (mark, color) = state_mark(shown.state.as_ref());
        view.child(div().text_size(px(12.)).text_color(rgb(color)).child(mark))
    }

    fn item_view(&self, pane: u64, id: &str, item: &Item, cx: &mut Context<Self>) -> Div {
        match item {
            Item::Agent { text } => div().min_w(px(0.)).child(self.markdown(pane, id, text)),
            Item::Permission { request, title, options, decided, .. } => {
                let mut row = permission_view(title, decided.as_deref());
                if decided.is_none() {
                    let request = *request;
                    let buttons = options.iter().map(|option| {
                        let choice = option.id.clone();
                        let allow = option.kind.starts_with("allow");
                        div()
                            .id(gpui::SharedString::from(format!("{id}-{}", option.id)))
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(rgb(if allow { DONE } else { LINE }))
                            .text_color(rgb(TEXT))
                            .hover(|b| b.bg(rgb(LINE)))
                            .cursor_pointer()
                            .child(option.label.clone())
                            .on_click(cx.listener(move |code, _, _, cx| {
                                let choice = choice.clone();
                                code.input(pane, Input::Decide { request, choice });
                                cx.notify();
                            }))
                    });
                    row = row.child(div().flex().gap(px(6.)).children(buttons));
                }
                row
            },
            item => item_view(item),
        }
    }

    /// An agent's message, as markdown (parsed once per length it's had).
    fn markdown(&self, pane: u64, id: &str, text: &str) -> Div {
        let key = (pane, id.to_owned());
        let doc = {
            let mut parsed = self.parsed.borrow_mut();
            match parsed.get(&key).filter(|(len, _)| *len == text.len()) {
                Some((_, doc)) => doc.clone(),
                None => {
                    let doc = Rc::new(markdown::parse_doc(text));
                    parsed.insert(key, (text.len(), doc.clone()));
                    doc
                },
            }
        };
        let look = markdown::Look {
            text: color(TEXT),
            dim: color(DIM),
            link: color(BUSY),
            code_bg: color(PANEL),
            rule: color(LINE),
            font: ".SystemUIFont".into(),
            mono: "Menlo".into(),
            selection: color(SELECTED),
            colors: code_color,
        };
        markdown::view(
            &doc,
            text,
            &look,
            &format!("md-{pane}-{id}"),
            &markdown::Pieces::default(),
            None,
        )
    }

    /// Where a message is written: the box, and Stop while it works.
    fn composer(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let entity = cx.entity();
        let focus = self.focus.clone();
        let focused = self.focus.is_focused(window);
        let (before, after) = self.draft.text.split_at(self.draft.cursor);
        let marked = self.marked.clone().unwrap_or_default();
        let cursor = if focused { "▏" } else { "" };
        let empty = self.draft.text.is_empty() && marked.is_empty();
        let writing = self.chosen.is_some() && self.lost.is_none();
        let box_ = div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(36.))
            .max_h(px(200.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(8.))
            .bg(rgb(LINE))
            .text_color(rgb(TEXT))
            // The input handler: typing and input methods come here.
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(&focus, ElementInputHandler::new(bounds, entity), cx);
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(if empty {
                let hint = if writing {
                    "Message… (Enter sends · Shift-Enter: a new line · Esc stops)"
                } else {
                    "No conversation to write to"
                };
                div().text_color(rgb(DIM)).child(format!("{cursor}{hint}"))
            } else {
                div().child(format!("{before}{marked}{cursor}{after}"))
            });
        let stop = self.working().then(|| {
            div()
                .id("stop")
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(FAILED))
                .text_color(rgb(FAILED))
                .cursor_pointer()
                .hover(|b| b.bg(rgb(LINE)))
                .child("Stop")
                .on_click(cx.listener(|code, _, _, cx| code.stop(cx)))
        });
        div()
            .flex()
            .items_end()
            .gap(px(8.))
            .p(px(12.))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(box_)
            .children(stop)
    }
}

fn color(rgb: u32) -> Hsla {
    gpui::rgb(rgb).into()
}

fn code_color(kind: artty_ui::highlight::Kind) -> Hsla {
    use artty_ui::highlight::Kind;
    color(match kind {
        Kind::Keyword => 0xbb9af7,
        Kind::String => 0x9ece6a,
        Kind::Comment => 0x7f86a8,
        Kind::Number => 0xff9e64,
        Kind::Type => 0x2ac3de,
        Kind::Call => 0x7aa2f7,
        Kind::Added => 0x9ece6a,
        Kind::Removed => 0xf7768e,
        Kind::Hunk => 0x7dcfff,
    })
}

/// What a conversation's doing, as a word and a color.
fn state_mark(state: Option<&State>) -> (String, u32) {
    match state {
        Some(State::Running) => ("working".into(), BUSY),
        Some(State::NeedsYou) => ("needs you".into(), WAITING),
        Some(State::Idle { stop: Some(stop) }) if stop == "end_turn" => ("done".into(), DONE),
        Some(State::Idle { stop: Some(stop) }) => (stop.clone(), DIM),
        Some(State::Idle { stop: None }) => ("idle".into(), DIM),
        Some(State::Starting) => ("starting".into(), DIM),
        Some(State::Unknown) | None => (String::new(), DIM),
    }
}

fn dim(text: impl Into<gpui::SharedString>) -> Div {
    div().text_color(rgb(DIM)).child(text.into())
}

fn permission_view(title: &str, decided: Option<&str>) -> Div {
    let (said, color) = match decided {
        None => ("waits for an answer".to_owned(), WAITING),
        Some(kind) if kind.starts_with("allow") => ("allowed".to_owned(), DONE),
        Some("cancelled") => ("cancelled".to_owned(), DIM),
        Some(_) => ("denied".to_owned(), FAILED),
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(if decided.is_none() { WAITING } else { LINE }))
        .text_size(px(13.))
        .child(
            div()
                .flex()
                .gap(px(8.))
                .child(div().text_color(rgb(WAITING)).child("?"))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(TEXT)).child(title.to_owned()))
                .child(div().text_color(rgb(color)).child(said)),
        )
}

fn item_view(item: &Item) -> Div {
    match item {
        Item::User { text, from } => {
            let who = from.as_ref().map_or("›".to_owned(), |from| format!("› from {from}:"));
            div()
                .flex()
                .gap(px(8.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(rgb(LINE))
                .child(div().text_color(rgb(DIM)).child(who))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(rgb(TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .child(text.clone()),
                )
        },
        Item::Agent { text } => div().text_color(rgb(TEXT)).child(text.clone()),
        Item::Thought { text } => dim(text.clone()),
        Item::Tool { title, status, kind, .. } => {
            let (mark, color) = match status {
                ToolStatus::Done => ("⏺", DONE),
                ToolStatus::Failed => ("✕", FAILED),
                ToolStatus::Cancelled => ("✕", DIM),
                ToolStatus::Running => ("⏺", BUSY),
                ToolStatus::Pending | ToolStatus::Paused => ("○", DIM),
            };
            let mark = if kind.as_deref() == Some("subagent") { "↳" } else { mark };
            div()
                .flex()
                .gap(px(8.))
                .text_size(px(13.))
                .child(div().text_color(rgb(color)).child(mark))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(DIM)).child(title.clone()))
        },
        Item::Permission { title, decided, .. } => permission_view(title, decided.as_deref()),
        Item::Plan { entries } => div().flex().flex_col().children(
            entries.iter().map(|entry| dim(format!("{} {}", plan_mark(&entry.status), entry.text))),
        ),
        Item::Question { message, answered, .. } => {
            let said = match answered {
                Some((_, said)) => said.clone(),
                None => "waits for an answer (in artty's conversation view)".to_owned(),
            };
            div()
                .flex()
                .flex_col()
                .child(div().text_color(rgb(WAITING)).child(format!("? {message}")))
                .child(dim(format!("  {said}")))
        },
        Item::Notice { text, .. } => dim(text.clone()).text_size(px(12.)),
        Item::SignIn { message, .. } => {
            dim(format!("{message} (sign in from artty)")).text_size(px(12.))
        },
        Item::Compaction { status, .. } => {
            dim(format!("context compacted ({status})")).text_size(px(12.))
        },
    }
}

fn plan_mark(status: &str) -> &'static str {
    match status {
        "completed" => "☑",
        "in_progress" => "▸",
        _ => "☐",
    }
}

/// Input methods: what they compose is held aside, and committed text goes
/// into the draft at its cursor, so Hangul or kana is written as in any Mac
/// app.
impl EntityInputHandler for Code {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let marked: Vec<u16> = self.marked.as_deref().unwrap_or_default().encode_utf16().collect();
        let range = range.start.min(marked.len())..range.end.min(marked.len());
        *adjusted_range = Some(range.clone());
        Some(String::from_utf16_lossy(&marked[range]))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.as_deref().map_or(0, |text| text.encode_utf16().count());
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked.as_deref().map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        // (Enter comes as a key: a newline here is from a paste or an input
        // method.)
        self.draft.insert(text);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The input method's window by the box.
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Code {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(self.list(cx))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(self.conversation(cx))
                    .child(self.composer(window, cx)),
            )
    }
}
