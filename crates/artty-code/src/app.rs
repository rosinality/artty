//! The window, and the connection to the server it shows.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use artty_core::conversation::{Changed, Item, Shown, State, ToolStatus};
use gpui::{
    App, Application, Bounds, Context, Div, FontWeight, ScrollHandle, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};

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
        let opened = cx.open_window(options, |_, cx| {
            cx.new(|cx| {
                let mut code = Code::new();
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

/// What the connection says.
enum Heard {
    Connected,
    Changed(Changed),
    /// Not connected, and why.
    Lost(String),
}

/// Reach the server (this Mac's, or `ARTTY_SOCKET`'s), ask for its
/// conversations, and pass on what comes; again when the connection goes.
fn connect(heard: Sender<Heard>) {
    std::thread::spawn(move || {
        loop {
            let why = match watch(&heard) {
                Ok(()) => "the server went away".to_owned(),
                Err(err) => err,
            };
            if heard.send(Heard::Lost(why)).is_err() {
                return;
            }
            std::thread::sleep(RETRY);
        }
    });
}

fn watch(heard: &Sender<Heard>) -> Result<(), String> {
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
    /// Each conversation pane's conversation, by pane.
    shown: BTreeMap<u64, Shown>,
    chosen: Option<u64>,
    /// Not connected: why.
    lost: Option<String>,
    scroll: ScrollHandle,
}

impl Code {
    fn new() -> Self {
        let (tx, heard) = mpsc::channel();
        connect(tx);
        Code {
            heard,
            shown: BTreeMap::new(),
            chosen: None,
            lost: Some("connecting…".into()),
            scroll: ScrollHandle::new(),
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
                .on_click(cx.listener(move |code, _, _, cx| {
                    code.chosen = Some(pane);
                    code.scroll.scroll_to_bottom();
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

    fn conversation(&self) -> Stateful<Div> {
        let mut view = div()
            .id("conversation")
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let Some(shown) = self.chosen.and_then(|pane| self.shown.get(&pane)) else {
            return view;
        };
        for (_, item) in &shown.items {
            view = view.child(item_view(item));
        }
        let (mark, color) = state_mark(shown.state.as_ref());
        view.child(div().text_size(px(12.)).text_color(rgb(color)).child(mark))
    }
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
        Item::Tool { title, status, .. } => {
            let (mark, color) = match status {
                ToolStatus::Done => ("⏺", DONE),
                ToolStatus::Failed => ("✕", FAILED),
                ToolStatus::Cancelled => ("✕", DIM),
                ToolStatus::Running => ("⏺", BUSY),
                ToolStatus::Pending | ToolStatus::Paused => ("○", DIM),
            };
            div()
                .flex()
                .gap(px(8.))
                .text_size(px(13.))
                .child(div().text_color(rgb(color)).child(mark))
                .child(div().flex_1().min_w(px(0.)).text_color(rgb(DIM)).child(title.clone()))
        },
        Item::Permission { title, decided, .. } => {
            let (said, color) = match decided.as_deref() {
                None => ("waits for an answer (in artty, or y / n in its tab)".to_owned(), WAITING),
                Some(kind) if kind.starts_with("allow") => ("allowed".to_owned(), DONE),
                Some("cancelled") => ("cancelled".to_owned(), DIM),
                Some(_) => ("denied".to_owned(), FAILED),
            };
            div()
                .flex()
                .gap(px(8.))
                .text_size(px(13.))
                .child(div().text_color(rgb(WAITING)).child("?"))
                .child(div().text_color(rgb(TEXT)).child(title.clone()))
                .child(div().text_color(rgb(color)).child(said))
        },
        Item::Plan { entries } => div().flex().flex_col().children(
            entries.iter().map(|entry| dim(format!("{} {}", plan_mark(&entry.status), entry.text))),
        ),
        Item::Question { text, answer, .. } => div()
            .flex()
            .flex_col()
            .child(div().text_color(rgb(WAITING)).child(format!("? {text}")))
            .children(answer.clone().map(|answer| dim(format!("  {answer}")))),
        Item::Notice { text } => dim(text.clone()).text_size(px(12.)),
    }
}

fn plan_mark(status: &str) -> &'static str {
    match status {
        "completed" => "☑",
        "in_progress" => "▸",
        _ => "☐",
    }
}

impl Render for Code {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .text_size(px(14.))
            .child(self.list(cx))
            .child(self.conversation())
    }
}
