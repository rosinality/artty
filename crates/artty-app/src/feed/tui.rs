//! `artty feed` in a terminal: what agents say on every server, newest at
//! the bottom, each message under its agent's `@name`; a line to write to
//! them on (`@name` completed as it's typed), sent as `artty feed send`
//! does. With nothing written, ↑ picks a message: Enter shows all of it,
//! `r` answers its agent, `o` opens its tab.
//!
//! Painted in the terminal's own colors (its theme, its background showing
//! through), the whole screen each time something changes.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::mpsc;
use std::time::Duration;

use artty_client::attach::input::{Decoder, Input, KeyPress};
use artty_client::attach::screen::char_width;
use artty_client::attach::term;
use artty_core::SessionId;
use artty_core::control::{Request, ThreadItem};
use artty_core::feed::{self, FeedItem};

use super::{Conn, Heard, Known, Server, To, listen, now_ms};

/// What's shown to begin with: what was said this long ago on.
pub const SINCE: Duration = Duration::from_secs(24 * 3600);
/// Messages kept (the oldest go).
const KEEP: usize = 5000;
/// Lines of a message shown till it's opened: a reply's, others'.
const REPLY_LINES: usize = 6;
const OTHER_LINES: usize = 3;
/// A message's text begins this far in.
const INDENT: usize = 6;
/// Completions shown at most.
const CHOICES: usize = 6;

/// Whether this is a terminal to take over (both ends of it).
pub fn interactive() -> bool {
    // SAFETY: isatty on the standard descriptors.
    unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 }
}

enum Ui {
    Heard(Heard),
    Typed(Vec<u8>),
    Signal(libc::c_int),
    /// How something done in the background went, for the bottom line.
    Said(String),
}

/// A message's place, which stays as others come in around it.
type Key = (usize, u64);

struct View {
    servers: Vec<Server>,
    known: Known,
    /// Oldest first, by time.
    items: Vec<(usize, FeedItem)>,
    /// Lines drawn of each (as wide as the screen was), till it changes.
    drawn: Vec<Option<Vec<String>>>,
    open: HashSet<Key>,
    selected: Option<Key>,
    /// Lines up from the newest (0: following it).
    scroll: usize,
    /// Messages come in while scrolled up.
    unseen: usize,
    input: String,
    /// In `input`, a byte offset.
    cursor: usize,
    /// The completion picked, and the name being written it was left for
    /// (Escape).
    choice: usize,
    dismissed: Option<String>,
    said: String,
    down: BTreeMap<usize, String>,
    width: usize,
    height: usize,
    /// Which message each line of the screen shows (for the mouse).
    rows: Vec<Option<Key>>,
    quit: bool,
    /// For what's done in the background to tell how it went.
    ui: mpsc::Sender<Ui>,
    /// The pane this runs in, if one of this machine's server's.
    own: Option<SessionId>,
}

pub fn run(servers: Vec<Server>, since: Duration) -> Result<i32, String> {
    let since_ms = Some(now_ms().saturating_sub(since.as_millis() as u64));
    let (ui, events) = mpsc::channel();
    let (heard, from_servers) = mpsc::channel();
    for (index, server) in servers.iter().cloned().enumerate() {
        let heard = heard.clone();
        std::thread::spawn(move || listen(index, server, since_ms, false, heard));
    }
    drop(heard);
    {
        let ui = ui.clone();
        std::thread::spawn(move || {
            for heard in from_servers {
                if ui.send(Ui::Heard(heard)).is_err() {
                    return;
                }
            }
        });
    }
    let _terminal = term::Terminal::enter()?;
    {
        let ui = ui.clone();
        term::read_input(move |bytes| ui.send(Ui::Typed(bytes)).is_ok());
    }
    {
        let ui = ui.clone();
        term::watch_signals(move |signal| ui.send(Ui::Signal(signal)).is_ok())?;
    }
    let (width, height, ..) = term::size();
    let mut view = View {
        known: Known::new(servers.clone()),
        servers,
        items: Vec::new(),
        drawn: Vec::new(),
        open: HashSet::new(),
        selected: None,
        scroll: 0,
        unseen: 0,
        input: String::new(),
        cursor: 0,
        choice: 0,
        dismissed: None,
        said: String::new(),
        down: BTreeMap::new(),
        width,
        height,
        rows: Vec::new(),
        quit: false,
        ui: ui.clone(),
        own: crate::cli::own_tab(),
    };
    let mut decoder = Decoder::default();
    view.paint();
    loop {
        // An Escape on its own: what waits of a sequence, after a moment.
        let wait =
            if decoder.waiting() { Duration::from_millis(30) } else { Duration::from_secs(60) };
        let mut inputs = Vec::new();
        let mut take = |ui: Ui, view: &mut View, inputs: &mut Vec<Input>| match ui {
            Ui::Typed(bytes) => inputs.extend(decoder.feed(&bytes)),
            Ui::Heard(heard) => view.heard(heard),
            other => view.other(other),
        };
        match events.recv_timeout(wait) {
            Ok(ui) => {
                take(ui, &mut view, &mut inputs);
                // Everything already waiting (a burst of messages, keys typed
                // meanwhile), before painting.
                while let Ok(more) = events.try_recv() {
                    take(more, &mut view, &mut inputs);
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => inputs = decoder.flush(),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        for input in inputs {
            view.input(input);
        }
        if view.quit {
            break;
        }
        view.paint();
    }
    Ok(0)
}

impl View {
    fn other(&mut self, ui: Ui) {
        match ui {
            Ui::Signal(libc::SIGWINCH) => {
                let (width, height, ..) = term::size();
                (self.width, self.height) = (width, height);
                self.drawn.iter_mut().for_each(|d| *d = None);
            },
            Ui::Signal(_) => self.quit = true,
            Ui::Said(said) => self.said = said,
            Ui::Typed(_) | Ui::Heard(_) => {},
        }
    }

    fn heard(&mut self, heard: Heard) {
        match heard {
            Heard::Agents(server, agents, sources) => self.known.set(server, agents, sources),
            Heard::Events { server, mut events, posts, .. } => {
                // This tab's own (a card for each message sent from here):
                // not shown again.
                if self.servers[server].config.is_none() {
                    events.retain(|event| Some(event.pane) != self.own);
                }
                for item in self.known.items(server, events, posts) {
                    self.add(server, item);
                }
                if self.items.len() > KEEP {
                    let gone = self.items.len() - KEEP;
                    self.items.drain(..gone);
                    self.drawn.drain(..gone);
                }
            },
            Heard::Down(server, why) => _ = self.down.insert(server, why),
            Heard::Up(server) => _ = self.down.remove(&server),
        }
    }

    /// In time order (servers' messages come in separately).
    fn add(&mut self, server: usize, item: FeedItem) {
        let at = self.items.partition_point(|(_, i)| i.entry.at_ms <= item.entry.at_ms);
        let newest = at == self.items.len();
        self.items.insert(at, (server, item));
        self.drawn.insert(at, None);
        if self.scroll > 0 || !newest {
            // Kept where it was: what's shown stays.
            let lines = self.count_of(at);
            if self.scroll > 0 {
                self.scroll += lines;
                self.unseen += 1;
            }
        }
    }

    fn key_of(&self, at: usize) -> Key {
        let (server, item) = &self.items[at];
        (*server, item.entry.seq)
    }

    fn index_of(&self, key: Key) -> Option<usize> {
        self.items.iter().position(|(s, i)| (*s, i.entry.seq) == key)
    }

    // Typing.

    fn input(&mut self, input: Input) {
        // What was said of the last thing done goes with the next.
        if matches!(input, Input::Text(_) | Input::Key(_) | Input::Paste(_)) {
            self.said.clear();
        }
        match input {
            Input::Text(text) => self.typed(&text),
            Input::Paste(text) => self.insert(&text.replace("\r\n", "\n").replace('\r', "\n")),
            Input::Key(key) => self.key(&key),
            Input::Mouse(mouse) => {
                let wheel = |lines: isize, view: &mut View| view.scroll_by(lines);
                match mouse.code & !(4 | 8 | 16) {
                    64 => wheel(3, self),
                    65 => wheel(-3, self),
                    0 if !mouse.release => {
                        if let Some(Some(key)) = self.rows.get(mouse.line).copied() {
                            if self.selected == Some(key) {
                                self.toggle(key);
                            }
                            self.selected = Some(key);
                        }
                    },
                    _ => {},
                }
            },
            Input::Focus(_) => {},
        }
    }

    fn typed(&mut self, text: &str) {
        // A message picked and nothing written: keys for it.
        if let Some(key) = self.selected.filter(|_| self.input.is_empty()) {
            match text {
                "r" => return self.answer(key),
                "o" => return self.open_tab(key),
                _ => {},
            }
        }
        self.insert(text);
    }

    fn insert(&mut self, text: &str) {
        self.input.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.choice = 0;
    }

    fn key(&mut self, key: &KeyPress) {
        let choices = self.choices();
        let named = |name: &str| key.name == name && !key.control && !key.alt && !key.shift;
        let ctrl = |name: &str| key.name == name && key.control && !key.alt;
        if ctrl("c") || (ctrl("d") && self.input.is_empty()) {
            self.quit = true;
        } else if !choices.is_empty() && (named("up") || ctrl("p")) {
            self.choice = (self.choice + choices.len() - 1) % choices.len();
        } else if !choices.is_empty() && (named("down") || ctrl("n")) {
            self.choice = (self.choice + 1) % choices.len();
        } else if !choices.is_empty() && (named("tab") || named("enter")) {
            let name = choices[self.choice.min(choices.len() - 1)].clone();
            self.complete(&name);
        } else if key.name == "enter" && (key.alt || key.shift) {
            self.insert("\n");
        } else if named("enter") {
            match self.selected.filter(|_| self.input.trim().is_empty()) {
                Some(key) => self.toggle(key),
                None => self.send(),
            }
        } else if named("escape") {
            if !choices.is_empty() {
                self.dismissed = self.writing().map(|(_, name)| name);
            } else {
                self.selected = None;
                self.scroll = 0;
                self.unseen = 0;
            }
        } else if named("up") && (self.input.is_empty() || self.selected.is_some()) {
            self.pick(-1);
        } else if named("down") && self.selected.is_some() {
            self.pick(1);
        } else if ctrl("o") && self.input.is_empty() {
            if let Some(key) = self.selected {
                self.open_tab(key);
            }
        } else if named("tab") && self.input.is_empty() {
            if let Some(key) = self.selected {
                self.answer(key);
            }
        } else if named("pageup") {
            self.scroll_by(self.messages_height().saturating_sub(1) as isize);
        } else if named("pagedown") {
            self.scroll_by(-(self.messages_height().saturating_sub(1) as isize));
        } else if named("backspace") || ctrl("h") {
            if let Some(c) = self.input[..self.cursor].chars().next_back() {
                self.cursor -= c.len_utf8();
                self.input.remove(self.cursor);
            }
        } else if named("delete") {
            if self.cursor < self.input.len() {
                self.input.remove(self.cursor);
            }
        } else if named("left") || ctrl("b") {
            if let Some(c) = self.input[..self.cursor].chars().next_back() {
                self.cursor -= c.len_utf8();
            }
        } else if named("right") || ctrl("f") {
            if let Some(c) = self.input[self.cursor..].chars().next() {
                self.cursor += c.len_utf8();
            }
        } else if named("home") || ctrl("a") {
            self.cursor = 0;
        } else if named("end") || ctrl("e") {
            self.cursor = self.input.len();
        } else if ctrl("u") {
            self.input.drain(..self.cursor);
            self.cursor = 0;
        } else if ctrl("k") {
            self.input.truncate(self.cursor);
        } else if ctrl("w") || (key.alt && key.name == "backspace") {
            let before = self.input[..self.cursor].trim_end();
            let start = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
            self.input.drain(start..self.cursor);
            self.cursor = start;
        }
    }

    /// The `@name` being written where the cursor is (among those the
    /// message starts with): where it starts, and what's written of it.
    fn writing(&self) -> Option<(usize, String)> {
        let before = &self.input[..self.cursor];
        let start = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
        let word = before[start..].strip_prefix('@')?;
        // Only the names it starts with address it.
        let (to, _) = feed::addressed(&before[..start]);
        let earlier = before[..start].split_whitespace().count();
        (to.len() == earlier).then(|| (start, word.to_lowercase()))
    }

    /// Names for the one being written.
    fn choices(&self) -> Vec<String> {
        let Some((_, written)) = self.writing() else { return Vec::new() };
        if self.dismissed.as_ref() == Some(&written) {
            return Vec::new();
        }
        let names = self.names();
        let mut found: Vec<String> = names
            .iter()
            .filter(|(_, _, n)| n.starts_with(&written))
            .map(|(_, _, n)| n.clone())
            .collect();
        // Then those it's in (`@eval` for `train-eval`).
        found.extend(
            names
                .iter()
                .filter(|(_, _, n)| !n.starts_with(&written) && n.contains(&written))
                .map(|(_, _, n)| n.clone()),
        );
        // Written whole already: nothing to complete.
        if found.len() == 1 && found[0] == written {
            return Vec::new();
        }
        found.truncate(CHOICES);
        found
    }

    fn complete(&mut self, name: &str) {
        let Some((start, _)) = self.writing() else { return };
        let end = self.input[self.cursor..]
            .find(char::is_whitespace)
            .map_or(self.input.len(), |i| self.cursor + i);
        let with = format!("@{name} ");
        self.input.replace_range(start..end, &with);
        self.cursor = start + with.len();
        // (Its space after: the next written begins.)
        if self.input[self.cursor..].starts_with(' ') {
            self.input.remove(self.cursor);
        }
        self.choice = 0;
    }

    /// The agents there are, with their servers and panes; then the
    /// sources listened for.
    fn names(&self) -> Vec<(usize, To, String)> {
        let mut agents: Vec<(usize, SessionId, String)> = self
            .known
            .agents
            .iter()
            .enumerate()
            .flat_map(|(s, list)| list.iter().map(move |a| (s, a.pane)))
            .filter_map(|(s, pane)| Some((s, pane, self.known.names.get(&(s, pane))?.clone())))
            .collect();
        agents.sort_by_key(|(s, pane, _)| (*s, *pane));
        let mut names: Vec<(usize, To, String)> =
            agents.into_iter().map(|(s, pane, n)| (s, To::Agent(pane), n)).collect();
        for (s, list) in self.known.sources.iter().enumerate() {
            for source in list {
                let name = feed::source_name(&source.name, &self.servers[s].name);
                names.push((s, To::Source(source.name.clone()), name));
            }
        }
        names
    }

    /// Whether `@name` is a source listened for now.
    fn listened(&self, name: &str) -> bool {
        self.names().iter().any(|(_, to, n)| matches!(to, To::Source(_)) && n == name)
    }

    fn send(&mut self) {
        let text = self.input.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let (to, message) = feed::addressed(&text);
        if to.is_empty() {
            self.said = "Start with whom it's to: @name".into();
            return;
        }
        if message.trim().is_empty() {
            self.said = "Nothing to send after the names".into();
            return;
        }
        let names = self.names();
        let mut chosen = Vec::new();
        for name in &to {
            match super::resolve(name, &names) {
                Some(at) if !chosen.contains(&at) => chosen.push(at),
                Some(_) => {},
                None => {
                    let source = self.items.iter().any(|(_, i)| {
                        source_of(i).is_some()
                            && feed::find(name, std::slice::from_ref(&i.name)).is_some()
                    });
                    self.said = match source {
                        true => format!("Nothing listens for @{name} now: it can't be answered"),
                        false => format!("No agent @{name}"),
                    };
                    return;
                },
            }
        }
        let targets: Vec<(Server, To, String)> = chosen
            .into_iter()
            .map(|at| (self.servers[names[at].0].clone(), names[at].1.clone(), names[at].2.clone()))
            .collect();
        let who: Vec<String> = targets.iter().map(|(_, _, n)| format!("@{n}")).collect();
        self.said = format!("Sending to {}…", who.join(", "));
        let message = message.to_owned();
        let ui = self.ui.clone();
        std::thread::spawn(move || {
            let went: Vec<String> = targets
                .iter()
                .map(|(server, to, name)| match (super::deliver_to(server, to, &message), to) {
                    (Ok(_), To::Agent(_)) => {
                        format!("@{name}: sent (given once it's between turns)")
                    },
                    (Ok(_), To::Source(_)) => format!("@{name}: sent to its listener"),
                    (Err(why), _) => format!("@{name}: {why}"),
                })
                .collect();
            let _ = ui.send(Ui::Said(went.join(" · ")));
        });
        self.input.clear();
        self.cursor = 0;
        self.selected = None;
        self.scroll = 0;
        self.unseen = 0;
    }

    /// Write to the picked message's agent.
    fn answer(&mut self, key: Key) {
        let Some(at) = self.index_of(key) else { return };
        let item = &self.items[at].1;
        let name = item.name.clone();
        if source_of(item).is_some() && !self.listened(&name) {
            self.said = format!("Nothing listens for @{name} now: it can't be answered");
            return;
        }
        self.input = format!("@{name} ");
        self.cursor = self.input.len();
        self.selected = None;
    }

    fn open_tab(&mut self, key: Key) {
        let Some(at) = self.index_of(key) else { return };
        let (server, item) = &self.items[at];
        let (server, name) = (self.servers[*server].clone(), item.name.clone());
        let Some(tab) = item.tab else {
            self.said = match source_of(item) {
                Some(_) => format!("@{name} is a source: it has no tab"),
                None => format!("@{name}'s tab is gone"),
            };
            return;
        };
        self.said = format!("Opening @{name}'s tab…");
        let ui = self.ui.clone();
        std::thread::spawn(move || {
            let went = Conn::open(&server)
                .and_then(|conn| conn.ask(&Request::Focus { tab }, Duration::from_secs(10)));
            let said = match went {
                Ok(_) => format!("@{name}'s tab is in front"),
                Err(why) => format!("@{name}'s tab: {why}"),
            };
            let _ = ui.send(Ui::Said(said));
        });
    }

    fn toggle(&mut self, key: Key) {
        if !self.open.remove(&key) {
            self.open.insert(key);
        }
        if let Some(at) = self.index_of(key) {
            self.drawn[at] = None;
        }
    }

    /// The message before (-1) or after (1) the one picked; past the newest,
    /// none.
    fn pick(&mut self, by: isize) {
        let count = self.items.len();
        if count == 0 {
            return;
        }
        let at = match self.selected.and_then(|k| self.index_of(k)) {
            None if by < 0 => Some(count - 1),
            None => None,
            Some(at) if by < 0 => Some(at.saturating_sub(1)),
            Some(at) if at + 1 < count => Some(at + 1),
            Some(_) => None,
        };
        self.selected = at.map(|at| self.key_of(at));
        match at {
            Some(at) => self.show(at),
            None => self.scroll = 0,
        }
    }

    /// Scrolled so message `at` shows (as much of it as fits).
    fn show(&mut self, at: usize) {
        let below: usize = (at + 1..self.items.len()).map(|i| self.count_of(i)).sum();
        let lines = self.count_of(at);
        let height = self.messages_height();
        if below < self.scroll {
            self.scroll = below;
        } else if below + lines > self.scroll + height {
            self.scroll = (below + lines).saturating_sub(height);
        }
        if self.scroll == 0 {
            self.unseen = 0;
        }
    }

    fn scroll_by(&mut self, lines: isize) {
        let total: usize = (0..self.items.len()).map(|i| self.count_of(i)).sum();
        let most = total.saturating_sub(self.messages_height());
        self.scroll = self.scroll.saturating_add_signed(lines).min(most);
        if self.scroll == 0 {
            self.unseen = 0;
        }
    }

    // Painting.

    /// Lines for messages: all but the top line, the one written on and
    /// the bottom one.
    fn messages_height(&self) -> usize {
        self.height.saturating_sub(3)
    }

    /// Message `at`'s lines (drawn once, till the screen's width or it
    /// changes).
    fn count_of(&mut self, at: usize) -> usize {
        if self.drawn[at].is_none() {
            self.lines_of(at);
        }
        self.drawn[at].as_ref().map_or(0, Vec::len)
    }

    fn lines_of(&mut self, at: usize) -> Vec<String> {
        if let Some(lines) = &self.drawn[at] {
            return lines.clone();
        }
        let key = self.key_of(at);
        let (server, item) = &self.items[at];
        // Sent from this tab: by the user (the server names the tab).
        let mine = self.servers[*server].config.is_none()
            && matches!(&item.entry.item, ThreadItem::Prompt { from: Some(from), .. }
                if Some(from.pane) == self.own);
        let lines = message(item, self.width, self.open.contains(&key), mine);
        self.drawn[at] = Some(lines.clone());
        lines
    }

    fn paint(&mut self) {
        let (width, height) = (self.width, self.height);
        let mut screen: Vec<(String, Option<Key>)> = Vec::with_capacity(height);
        // The top line: how many agents, and the servers out of reach.
        let agents = self.known.agents.iter().map(Vec::len).sum::<usize>();
        let mut top = format!(
            "\x1b[1martty feed\x1b[22m  \x1b[2m{}",
            match agents {
                1 => "1 agent".to_owned(),
                n => format!("{n} agents"),
            }
        );
        let servers = self.servers.len() - 1;
        if servers > 0 {
            let _ = write!(
                top,
                " · {} other {}",
                servers,
                if servers == 1 { "server" } else { "servers" }
            );
        }
        top.push_str("\x1b[22m");
        for (server, why) in &self.down {
            let name = match self.servers[*server].name.as_str() {
                "" => "this machine's server",
                name => name,
            };
            let _ = write!(top, "  \x1b[31m{name}: {why}\x1b[39m");
        }
        screen.push((clip(&top, width), None));

        // Messages, newest at the bottom.
        let room = self.messages_height();
        let mut shown: Vec<(String, Option<Key>)> = Vec::new();
        let mut skip = self.scroll;
        for at in (0..self.items.len()).rev() {
            if shown.len() >= room {
                break;
            }
            let key = self.key_of(at);
            let mut lines = self.lines_of(at);
            if self.selected == Some(key)
                && let Some(first) = lines.iter_mut().find(|l| !l.is_empty())
            {
                *first = marked(first);
            }
            for line in lines.into_iter().rev() {
                if skip > 0 {
                    skip -= 1;
                    continue;
                }
                if shown.len() < room {
                    shown.push((line, Some(key)));
                }
            }
        }
        if self.items.is_empty() {
            shown.push((
                "\x1b[2mNothing said yet. What agents say (and are told) comes in here.\x1b[22m"
                    .into(),
                None,
            ));
        }
        while shown.len() < room {
            shown.push((String::new(), None));
        }
        shown.reverse();

        // The names being written, over the messages' last lines.
        let choices = self.choices();
        if !choices.is_empty() {
            let names = self.names();
            let start = room.saturating_sub(choices.len());
            for (i, choice) in choices.iter().enumerate() {
                let target = names.iter().find(|(_, _, n)| n == choice);
                let about = target
                    .and_then(|(s, to, _)| match to {
                        To::Agent(pane) => self.known.agents[*s].iter().find(|a| a.pane == *pane),
                        To::Source(_) => None,
                    })
                    .map(|a| {
                        let state = serde_json::to_value(a.state).unwrap_or_default();
                        format!(
                            "{} · {} · {}",
                            a.agent,
                            state.as_str().unwrap_or_default(),
                            a.title
                        )
                    })
                    .unwrap_or_else(|| match target {
                        Some((s, To::Source(source), _)) => {
                            let via = self.known.sources[*s]
                                .iter()
                                .find(|i| i.name == *source)
                                .and_then(|i| i.via.as_deref());
                            match via {
                                Some(tab) => format!("source · listening, in {tab}"),
                                None => "source · listening".to_owned(),
                            }
                        },
                        _ => String::new(),
                    });
                let mark = if i == self.choice.min(choices.len() - 1) { "\x1b[7m" } else { "" };
                let line = format!(
                    "  {mark}\x1b[{}m@{choice}\x1b[39m\x1b[27m  \x1b[2m{about}\x1b[22m",
                    color(choice)
                );
                if let Some(row) = shown.get_mut(start + i) {
                    *row = (clip(&line, width), None);
                }
            }
        }
        screen.extend(shown);

        // The line written on.
        let (line, cursor_x) = input_line(&self.input, self.cursor, width);
        screen.push((line, None));

        // The bottom line: what happened, or the keys.
        let bottom = if !self.said.is_empty() {
            self.said.clone()
        } else if !choices.is_empty() {
            "↑↓ pick · Tab or Enter: this one · Esc: none".into()
        } else if self.selected.is_some() {
            "Enter: all of it · r or Tab: answer · o or Ctrl-O: open its tab · ↑↓ · Esc".into()
        } else if self.unseen > 0 {
            format!("↓ {} new (Esc)", self.unseen)
        } else {
            "@name message, Enter sends · ↑: pick a message · PgUp/PgDn · Ctrl-C quits".into()
        };
        screen.push((format!("\x1b[2m{}\x1b[22m", clip(&bottom, width)), None));

        let mut out = String::from("\x1b[?2026h\x1b[?25l\x1b[H");
        for (i, (line, _)) in screen.iter().take(height).enumerate() {
            let _ = write!(out, "\x1b[{};1H\x1b[0m{line}\x1b[0m\x1b[K", i + 1);
        }
        let _ =
            write!(out, "\x1b[{};{}H\x1b[?25h\x1b[?2026l", height.saturating_sub(1), cursor_x + 1);
        self.rows = screen.into_iter().map(|(_, key)| key).collect();
        term::write_out(&out);
    }
}

/// A message's first line, picked: its time in reverse video (not dim).
fn marked(line: &str) -> String {
    match line.strip_prefix("\x1b[2m").and_then(|rest| rest.split_once("\x1b[22m")) {
        Some((time, rest)) => format!("\x1b[7m{time}\x1b[27m{rest}"),
        None => format!("\x1b[7m{line}\x1b[27m"),
    }
}

/// The line written on: `› ` and what's written (a new line as `⏎`),
/// scrolled so the cursor shows; and where the cursor is.
fn input_line(input: &str, cursor: usize, width: usize) -> (String, usize) {
    let shown = |text: &str| text.replace('\n', "⏎");
    let before = shown(&input[..cursor]);
    let after = shown(&input[cursor..]);
    let room = width.saturating_sub(3).max(1);
    // From the end of what's before the cursor, back as far as fits.
    let mut start = before.len();
    let mut used = 0;
    for (i, c) in before.char_indices().rev() {
        let w = char_width(c);
        if used + w > room {
            break;
        }
        used += w;
        start = i;
    }
    let mut line = format!("\x1b[1m›\x1b[22m {}", &before[start..]);
    let mut rest = room - used;
    for c in after.chars() {
        let w = char_width(c);
        if w > rest {
            break;
        }
        rest -= w;
        line.push(c);
    }
    (line, 2 + used)
}

/// The source a post is from (none: an agent's, or not a post).
fn source_of(item: &FeedItem) -> Option<&str> {
    match &item.entry.item {
        ThreadItem::Posted { source, .. } => source.as_deref(),
        _ => None,
    }
}

/// A message's lines: its time, its agent's name and what it is; then what
/// it says, wrapped, cut short unless `open`.
fn message(item: &FeedItem, width: usize, open: bool, mine: bool) -> Vec<String> {
    let (mark, what, tint, body, most) = match &item.entry.item {
        ThreadItem::Prompt { text, from: Some(from), .. } if !mine => {
            ("›", format!("from {}", from.title), None, text.clone(), OTHER_LINES)
        },
        ThreadItem::Prompt { text, from: None, .. } if feed::handed_on(text) => {
            ("›", "handed on".into(), None, text.clone(), OTHER_LINES)
        },
        ThreadItem::Prompt { text, .. } => ("›", "you".into(), None, text.clone(), OTHER_LINES),
        ThreadItem::Reply { text } => ("‹", String::new(), None, text.clone(), REPLY_LINES),
        // (Their states change after they come in, unseen here: none said.)
        ThreadItem::Handoff { to, text, .. } => {
            ("→", format!("to {}", to.title), None, text.clone(), OTHER_LINES)
        },
        ThreadItem::Permission { tool_name, summary, .. } => {
            ("⚑", format!("asked to use {tool_name}"), None, summary.clone(), OTHER_LINES)
        },
        ThreadItem::Waiting { message } => {
            ("!", "waits for you".into(), Some(33), message.clone(), OTHER_LINES)
        },
        ThreadItem::Interrupted { reason } => {
            ("✕", "stopped".into(), Some(31), reason.clone(), OTHER_LINES)
        },
        ThreadItem::Notice { tag, summary, .. } => ("⚙", tag.clone(), None, summary.clone(), 1),
        ThreadItem::Edited { files } => {
            let list: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
            let what = match files.len() {
                1 => "changed a file".to_owned(),
                n => format!("changed {n} files"),
            };
            ("✎", what, None, list.join("\n"), 1)
        },
        ThreadItem::Overlap { file, other } => (
            "!",
            "overlap".into(),
            Some(33),
            format!("{} also changed {file}", other.title),
            OTHER_LINES,
        ),
        ThreadItem::Session { event } => ("·", format!("session {event}"), None, String::new(), 0),
        ThreadItem::Posted { source, text, needs_you, about, to } => {
            // A source's: the agent it's about or was handed to, or the tab
            // it came from.
            let via = match (source, &item.title, about, to) {
                (Some(_), Some(title), Some(_), _) => format!("about {title}"),
                (Some(_), Some(title), _, Some(_)) => format!("to {title}"),
                (Some(_), Some(title), None, None) => format!("via {title}"),
                _ => String::new(),
            };
            let (mark, what, tint) = match needs_you {
                true if via.is_empty() => ("!", "needs you".to_owned(), Some(33)),
                true => ("!", format!("needs you · {via}"), Some(33)),
                false => ("◆", via, None),
            };
            (mark, what, tint, text.clone(), REPLY_LINES)
        },
    };
    let quiet = matches!(
        item.entry.item,
        ThreadItem::Notice { .. } | ThreadItem::Edited { .. } | ThreadItem::Session { .. }
    );
    let mut head = format!(
        "\x1b[2m{}\x1b[22m \x1b[1;{}m@{}\x1b[22;39m \x1b[2m{mark}\x1b[22m",
        crate::cli::clock(item.entry.at_ms),
        color(&item.name),
        item.name
    );
    if !what.is_empty() {
        match tint {
            Some(tint) => _ = write!(head, " \x1b[{tint}m{what}\x1b[39m"),
            None => _ = write!(head, " \x1b[2m{what}\x1b[22m"),
        }
    }
    if item.entry.rewound {
        head.push_str(" \x1b[2m(undone)\x1b[22m");
    }
    // A turn's beginning, apart from what came before.
    let mut lines = match item.entry.item {
        ThreadItem::Prompt { .. } => vec![String::new()],
        _ => Vec::new(),
    };
    lines.push(clip(&head, width));
    let wrapped = wrap(body.trim_end(), width.saturating_sub(INDENT).max(10));
    let most = if open { usize::MAX } else { most };
    let pad = " ".repeat(INDENT);
    let (dim, undim) = if quiet { ("\x1b[2m", "\x1b[22m") } else { ("", "") };
    for line in wrapped.iter().take(most) {
        lines.push(format!("{pad}{dim}{line}{undim}"));
    }
    if wrapped.len() > most {
        let more = wrapped.len() - most;
        let more = if more == 1 { "1 more line".to_owned() } else { format!("{more} more lines") };
        lines.push(format!("{pad}\x1b[2m… {more}\x1b[22m"));
    }
    lines
}

/// `text` in lines of at most `width` cells (at spaces where it can).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.replace('\t', "    ");
        let mut current = String::new();
        let mut used = 0;
        // Where the last space in `current` is, and the cells up to it.
        let mut space: Option<(usize, usize)> = None;
        for c in line.chars() {
            let w = char_width(c);
            if used + w > width {
                match space.filter(|(_, at)| *at > 0) {
                    Some((byte, cells)) => {
                        let rest = current.split_off(byte + 1);
                        out.push(current.trim_end().to_owned());
                        current = rest;
                        used -= cells + 1;
                    },
                    None => {
                        out.push(std::mem::take(&mut current));
                        used = 0;
                    },
                }
                space = None;
            }
            if c == ' ' {
                space = Some((current.len(), used));
            }
            current.push(c);
            used += w;
        }
        out.push(current);
    }
    out
}

/// What fits in `width` cells of a line with escape codes in it (which take
/// none): cut short, with `…` in its last cell.
fn clip(line: &str, width: usize) -> String {
    let visible = |text: &str| {
        let mut cells = 0;
        let mut escape = false;
        for c in text.chars() {
            match (escape, c) {
                (false, '\x1b') => escape = true,
                (true, c) if c.is_ascii_alphabetic() => escape = false,
                (true, _) => {},
                (false, c) => cells += char_width(c),
            }
        }
        cells
    };
    if visible(line) <= width {
        return line.to_owned();
    }
    let room = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            out.push(c);
            // To the sequence's last letter.
            for c in chars.by_ref() {
                out.push(c);
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        let w = char_width(c);
        if used + w > room {
            break;
        }
        used += w;
        out.push(c);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// A name's color, the same each time: one of the ANSI ones (not red).
fn color(name: &str) -> u8 {
    const COLORS: [u8; 10] = [36, 32, 33, 35, 34, 96, 92, 93, 95, 94];
    let hash = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    COLORS[hash as usize % COLORS.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapped_at_spaces_and_wide_characters_counted() {
        assert_eq!(wrap("the quick brown fox", 10), ["the quick", "brown fox"]);
        assert_eq!(wrap("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        assert_eq!(wrap("학습이 끝났습니다", 8), ["학습이", "끝났습니", "다"]);
        assert_eq!(wrap("one\n\ntwo", 10), ["one", "", "two"]);
    }

    #[test]
    fn clipped_past_escape_codes() {
        assert_eq!(clip("\x1b[1mabcdef\x1b[22m", 4), "\x1b[1mabc…");
        assert_eq!(clip("\x1b[2mab\x1b[22m", 4), "\x1b[2mab\x1b[22m");
    }

    #[test]
    fn a_picked_messages_time_reversed() {
        let line = "\x1b[2m14:03\x1b[22m \x1b[1;36m@eval\x1b[22;39m";
        assert_eq!(marked(line), "\x1b[7m14:03\x1b[27m \x1b[1;36m@eval\x1b[22;39m");
    }

    #[test]
    fn the_line_written_on_follows_the_cursor() {
        assert_eq!(input_line("@a hi", 5, 40), ("\x1b[1m›\x1b[22m @a hi".into(), 7));
        let (line, x) = input_line("0123456789", 10, 8);
        assert_eq!((line.as_str(), x), ("\x1b[1m›\x1b[22m 56789", 7));
        assert_eq!(input_line("a\nb", 1, 40).0, "\x1b[1m›\x1b[22m a⏎b");
    }
}
