//! The conversation in a terminal: drawn there as text, a message typed
//! there (or an ask, typed in as a paste), Esc to interrupt, y / n to answer
//! a permission request, ^T to hand it to the agent's terminal UI and back.
//! What happens is told to the artty server as the agent's hooks would tell
//! it (`Request::Status`), and permission requests are put to it
//! (`Request::Approve`), on its socket.
//!
//! The terminal is the owner's ([`Screen`]): `artty acp`'s own (its stdin
//! and stdout), or a pane the server draws into. So is reading its keys:
//! the owner sends them in as [`Input::Keys`].

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use artty_core::SessionId;
use artty_core::control::{AgentState, Decision, HookEvent, Request, Response};
use serde_json::Value;

use serde::{Deserialize, Serialize};

use artty_core::conversation::{Change, Item, State as Shown, ToolStatus};

use crate::{Adapter, Conversation, Phase, Setup};

/// Where the conversation goes as data (see `artty_core::conversation`),
/// as it changes: the server's, for apps.
pub type Updates = Arc<dyn Fn(Vec<Change>) + Send + Sync>;

/// Set for the adapter (and so the agent): its hooks don't report to artty,
/// this does.
pub const HOST_ENV: &str = "ARTTY_ACP_HOST";

/// What comes in, in order.
pub enum Input {
    /// A message from the adapter (of this start: see `Tab::started`).
    Rpc(u64, Value),
    /// The adapter exited (or closed its output).
    AdapterGone(u64),
    Keys(Vec<u8>),
    /// A permission request (the adapter's request id) put to artty, decided
    /// there, or not (`None`: dismissed, expired, artty not running).
    Decided(Value, Option<Decision>),
    /// End it (its pane closed, or put to sleep).
    Quit,
    /// Hand it over (a new server build taking over): everything it's been
    /// told so far done, it answers with its [`State`] (none: it can't be,
    /// now), then waits for [`Input::Thaw`] (the hand-over called off) or
    /// the `exec`.
    Freeze(Sender<Option<State>>),
    Thaw,
    /// What an app asked of the conversation (the server's).
    App(artty_core::conversation::Input),
}

/// A conversation handed over, for [`resume`]: everything but its terminal
/// (the owner's) and its adapter's process (kept running, its descriptors
/// kept open).
#[derive(Serialize, Deserialize)]
pub struct State {
    pub agent: String,
    pub adapter_command: String,
    pub env: Vec<(String, String)>,
    pub path: String,
    pub log: PathBuf,
    pub own_group: bool,
    #[serde(default)]
    pub guard: Option<PathBuf>,
    /// [`Conversation`]'s, serialized.
    pub conversation: Value,
    pub input: String,
    pub unshown: String,
    /// What the conversation's changes are numbered by (see [`Updates`]).
    #[serde(default)]
    pub shown: Told,
    pub adapter: crate::adapter::Handed,
}

/// The terminal it's shown in.
pub trait Screen {
    fn write(&mut self, bytes: &[u8]);
    /// Run the agent's terminal UI (`command`) on this terminal until it
    /// ends, with `env` (without [`HOST_ENV`]). Keys typed meanwhile are
    /// its, not sent as [`Input::Keys`].
    fn terminal_ui(&mut self, command: &[String], env: &[(String, String)]) -> Result<(), String>;
}

/// What to run, and where to report.
pub struct Options {
    pub agent: String,
    /// The adapter's command (the `acp` setting's).
    pub adapter: String,
    pub setup: Setup,
    /// For the adapter (and the agent's terminal UI): the pane's.
    pub env: Vec<(String, String)>,
    /// The PATH the adapter's found on (the login shell's).
    pub path: String,
    /// Where the adapter's own messages go (not onto the terminal).
    pub log: PathBuf,
    /// The adapter in a process group of its own, ended with it (run by the
    /// server: no terminal hangs up on it).
    pub own_group: bool,
    /// Its group led by `artty acp-guard` (this `artty`): ended if the
    /// server crashes.
    pub guard: Option<PathBuf>,
    /// Kept up to date with the adapter's process group while it runs (0:
    /// none), for its owner to end it at once if it must (the server,
    /// exiting).
    pub group: Option<Arc<AtomicI32>>,
    /// The artty server's socket and this tab's id there; none: nothing
    /// told.
    pub artty: Option<(PathBuf, SessionId)>,
    /// Where it goes as data; none: nowhere.
    pub updates: Option<Updates>,
}

/// `artty acp`'s arguments: `[AGENT] [--resume ID | --fork ID] [--model M]
/// [--mode MODE]`. `None`: help asked for.
pub fn parse(args: &[String]) -> Result<Option<(String, Setup)>, String> {
    let mut agent = "claude".to_owned();
    let mut setup = Setup::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--resume" => {
                setup.resume = Some(rest.next().ok_or("--resume: which conversation?")?.clone())
            },
            "--fork" => {
                setup.fork = Some(rest.next().ok_or("--fork: which conversation?")?.clone())
            },
            "--at" => setup.fork_at = Some(rest.next().ok_or("--at: where in it?")?.clone()),
            "--model" => setup.model = Some(rest.next().ok_or("--model: which?")?.clone()),
            "--mode" => setup.mode = Some(rest.next().ok_or("--mode: which?")?.clone()),
            "-h" | "--help" => return Ok(None),
            name if !name.starts_with('-') => agent = name.to_owned(),
            other => return Err(format!("acp: unknown option {other}")),
        }
    }
    if setup.resume.is_some() && setup.fork.is_some() {
        return Err("acp: --resume or --fork, not both".into());
    }
    Ok(Some((agent, setup)))
}

pub const HELP: &str = "artty acp [AGENT] [--resume ID | --fork ID] [--model M] [--mode MODE]\n  \
                        runs AGENT (claude) through its Agent Client Protocol adapter, in this \
                        tab (--fork: on a copy of conversation ID):\n  Enter sends, Esc \
                        interrupts, ^T opens the conversation in its terminal UI, ^D quits.\n  \
                        The adapter's command is the `acp` setting (acp.AGENT).";

/// The agent as artty names it: not its terminal UI's name (restoring a
/// tab resumes it here, not there).
fn reported_name(agent: &str) -> String {
    format!("{agent}-acp")
}

/// The command for the agent's terminal UI, resuming a conversation.
fn terminal_ui(agent: &str, session: &str) -> Option<Vec<String>> {
    match agent {
        "claude" => Some(vec!["claude".into(), "--resume".into(), session.into()]),
        _ => None,
    }
}

fn hook(event: &str) -> HookEvent {
    HookEvent { event: event.to_owned(), ..Default::default() }
}

/// One request to the server at `socket`, and its answer; `written` once
/// it's sent.
fn send(
    socket: &PathBuf,
    request: &Request,
    timeout: Duration,
    written: impl FnOnce(),
) -> Result<Response, String> {
    let mut stream = UnixStream::connect(socket).map_err(|err| err.to_string())?;
    stream.set_read_timeout(Some(timeout)).map_err(|err| err.to_string())?;
    let mut line = serde_json::to_string(request).map_err(|err| err.to_string())?;
    line.push('\n');
    let sent = stream.write_all(line.as_bytes());
    written();
    sent.map_err(|err| err.to_string())?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply).map_err(|err| err.to_string())?;
    serde_json::from_str(&reply).map_err(|err| err.to_string())
}

/// What's told to the artty server, in order, off the main loop.
struct Reporter {
    tx: Sender<Request>,
    sent: u64,
    /// How many have been written to the server (answered or not).
    written: Arc<AtomicU64>,
}

impl Reporter {
    fn new(socket: PathBuf, tab: SessionId) -> Self {
        let (tx, rx) = mpsc::channel::<Request>();
        let written = Arc::new(AtomicU64::new(0));
        let count = written.clone();
        std::thread::spawn(move || {
            for mut request in rx {
                if let Request::Status { tab: t, .. } = &mut request {
                    *t = Some(tab);
                }
                let _ = send(&socket, &request, Duration::from_secs(10), || {
                    count.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Self { tx, sent: 0, written }
    }

    fn send(&mut self, request: Request) {
        if self.tx.send(request).is_ok() {
            self.sent += 1;
        }
    }

    /// Wait (a while) till all it was given is written: a server taking over
    /// reads what was written before (its listening socket's queue carries
    /// over), not what wasn't.
    fn written(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while self.written.load(Ordering::SeqCst) < self.sent
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Run the conversation on `screen` till it's quit (^D, [`Input::Quit`]) or
/// its adapter fails (kept on the screen, saying why, till a key). `events`
/// sends into `rx`: the owner's keys go in by it too.
pub fn run(
    options: Options,
    screen: &mut dyn Screen,
    events: Sender<Input>,
    rx: &Receiver<Input>,
) -> Result<(), String> {
    let Options { agent, adapter, setup, env, path, log, own_group, guard, group, artty, updates } =
        options;
    let report = artty.as_ref().map(|(socket, tab)| Reporter::new(socket.clone(), *tab));
    let mut tab = Tab {
        agent,
        command: adapter,
        env,
        path,
        log,
        own_group,
        guard,
        group,
        artty,
        events,
        adapter: None,
        started: 0,
        conversation: Conversation::new(setup),
        report,
        input: String::new(),
        paste: None,
        partial: Vec::new(),
        unshown: String::new(),
        updates,
        told: Told::default(),
        asked: Vec::new(),
        quit: false,
        failed: false,
        screen,
    };
    // Pastes (and asks) come bracketed.
    tab.screen.write(b"\x1b[?2004h");
    tab.start()?;
    finish(tab, rx);
    Ok(())
}

/// Carry on with a conversation handed over ([`Input::Freeze`]) by an earlier
/// build of this process: its adapter still running, its terminal the
/// owner's again (as it was).
pub fn resume(
    state: State,
    screen: &mut dyn Screen,
    group: Option<Arc<AtomicI32>>,
    artty: Option<(PathBuf, SessionId)>,
    updates: Option<Updates>,
    events: Sender<Input>,
    rx: &Receiver<Input>,
) -> Result<(), String> {
    let conversation: Conversation =
        serde_json::from_value(state.conversation).map_err(|err| err.to_string())?;
    let report = artty.as_ref().map(|(socket, tab)| Reporter::new(socket.clone(), *tab));
    let deliver = events.clone();
    // SAFETY: the earlier build kept these open for exactly this.
    let adapter = unsafe {
        Adapter::adopt(state.adapter, move |m| {
            let input = match m {
                Some(message) => Input::Rpc(1, message),
                None => Input::AdapterGone(1),
            };
            deliver.send(input).is_ok()
        })
    };
    if let Some(group) = &group {
        group.store(adapter.group().unwrap_or(0), Ordering::SeqCst);
    }
    let mut tab = Tab {
        agent: state.agent,
        command: state.adapter_command,
        env: state.env,
        path: state.path,
        log: state.log,
        own_group: state.own_group,
        guard: state.guard,
        group,
        artty,
        events,
        adapter: Some(adapter),
        started: 1,
        conversation,
        report,
        input: state.input,
        paste: None,
        partial: Vec::new(),
        unshown: state.unshown,
        updates,
        told: state.shown,
        asked: Vec::new(),
        quit: false,
        failed: false,
        screen,
    };
    // A permission request waiting: put to artty again (what it was put to
    // went with the earlier build).
    for waiting in tab.conversation.permissions_waiting() {
        tab.happened(waiting);
    }
    for waiting in tab.conversation.questions_waiting() {
        tab.happened(waiting);
    }
    tab.prompt_line();
    finish(tab, rx);
    Ok(())
}

/// Its life, from started (or resumed) to its end.
fn finish(mut tab: Tab, rx: &Receiver<Input>) {
    tab.main(rx);
    // Its session closed first (its work, background work and subagents
    // stopped by the agent), waited for a moment.
    if tab.adapter.is_some() && !tab.failed {
        tab.conversation.close();
        tab.flush();
        let until = std::time::Instant::now() + Duration::from_secs(2);
        while !tab.conversation.closed() {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left) {
                Ok(Input::Rpc(started, message)) if started == tab.started => {
                    tab.conversation.receive(&message);
                    tab.flush();
                },
                Ok(Input::AdapterGone(_)) | Err(_) => break,
                Ok(_) => {},
            }
        }
    }
    tab.stop_adapter();
    tab.tell(vec![Change::Ended]);
    if tab.failed {
        // Kept open, to be read.
        let text = std::fs::read_to_string(&tab.log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        for line in &lines[lines.len().saturating_sub(15)..] {
            tab.say(&format!("\x1b[2m{line}\x1b[0m"));
        }
        let shown =
            format!("\x1b[2m(the adapter's log: {}) · a key closes this\x1b[0m", tab.log.display());
        tab.say(&shown);
        tab.status(AgentState::Idle, None, Some(hook("SessionEnd")));
        while let Ok(input) = rx.recv() {
            if matches!(input, Input::Keys(_) | Input::Quit) {
                break;
            }
        }
    } else {
        let _ = std::fs::remove_file(&tab.log);
    }
    tab.status(AgentState::Idle, None, Some(hook("SessionEnd")));
    // (Let the reporter finish.)
    drop(tab.report.take());
    std::thread::sleep(Duration::from_millis(200));
    tab.screen.write(b"\x1b[?2004l\r\n");
}

struct Tab<'a> {
    agent: String,
    command: String,
    env: Vec<(String, String)>,
    path: String,
    log: PathBuf,
    own_group: bool,
    guard: Option<PathBuf>,
    group: Option<Arc<AtomicI32>>,
    artty: Option<(PathBuf, SessionId)>,
    events: Sender<Input>,
    adapter: Option<Adapter>,
    /// How many times the adapter's been started (each hand-over back):
    /// what an earlier one said is stale.
    started: u64,
    conversation: Conversation,
    report: Option<Reporter>,
    /// The message being typed, and a paste coming in.
    input: String,
    paste: Option<Vec<u8>>,
    /// What a read ended in the middle of (an escape, a paste's end).
    partial: Vec<u8>,
    /// What of the reply isn't shown yet (a line at a time).
    unshown: String,
    updates: Option<Updates>,
    told: Told,
    /// The connection a permission request waiting is put to artty on
    /// (closed when it's answered here).
    asked: Vec<(Value, UnixStream)>,
    quit: bool,
    /// The adapter failed (the tab's kept open to say why).
    failed: bool,
    screen: &'a mut dyn Screen,
}

impl Tab<'_> {
    fn start(&mut self) -> Result<(), String> {
        self.started += 1;
        let (events, started) = (self.events.clone(), self.started);
        let mut env = self.env.clone();
        env.push((HOST_ENV.to_owned(), "1".to_owned()));
        env.push(("PATH".to_owned(), self.path.clone()));
        let cwd = PathBuf::from(&self.conversation_cwd());
        let own_group = self.own_group;
        let log = self.log.clone();
        let guard = self.guard.clone();
        let adapter = Adapter::start(
            &self.command,
            Some(&cwd),
            &env,
            Some(&log),
            own_group,
            guard.as_deref(),
            move |m| {
                let input = match m {
                    Some(message) => Input::Rpc(started, message),
                    None => Input::AdapterGone(started),
                };
                events.send(input).is_ok()
            },
        )?;
        if let Some(group) = &self.group {
            group.store(adapter.group().unwrap_or(0), Ordering::SeqCst);
        }
        self.adapter = Some(adapter);
        // The conversation told again from its start: as it's resumed, the
        // adapter replays it.
        self.told = Told::default();
        let started = Change::Started { agent: self.agent.clone(), parent: None, title: None };
        self.tell(vec![started, Change::State(Shown::Starting)]);
        self.conversation.start();
        self.flush();
        // (Told to artty at once: the pane's an agent's while it starts; at
        // work, so asks wait till it's ready.)
        self.status(AgentState::Working, Some("starting…".into()), None);
        self.say(&format!("\x1b[2mstarting {} …\x1b[0m", self.agent));
        Ok(())
    }

    fn stop_adapter(&mut self) {
        if let Some(group) = &self.group {
            group.store(0, Ordering::SeqCst);
        }
        self.adapter.take();
    }

    fn conversation_cwd(&self) -> String {
        self.conversation.cwd().to_owned()
    }

    fn main(&mut self, rx: &Receiver<Input>) {
        while !self.quit {
            let Ok(input) = rx.recv() else { break };
            self.handle(input, rx);
        }
    }

    fn handle(&mut self, input: Input, rx: &Receiver<Input>) {
        {
            match input {
                Input::Rpc(started, _) | Input::AdapterGone(started) if started != self.started => {
                },
                Input::Rpc(_, message) => {
                    self.conversation.receive(&message);
                    self.flush();
                },
                Input::AdapterGone(_) => {
                    if self.adapter.is_some() {
                        self.say("\x1b[31mthe agent's adapter exited\x1b[0m");
                        self.conversation.adapter_gone();
                        self.flush();
                        self.stop_adapter();
                        self.failed = true;
                        self.quit = true;
                    }
                },
                Input::Keys(keys) => self.keys(&keys),
                Input::Decided(id, decision) => self.decided(id, decision),
                Input::Quit => self.quit = true,
                Input::Freeze(reply) => {
                    let state = self.freeze(rx);
                    let frozen = state.is_some();
                    let _ = reply.send(state);
                    if frozen {
                        self.frozen(rx);
                    }
                },
                Input::Thaw => {},
                Input::App(input) => self.app(input),
            }
        }
    }

    /// Stopped where it can be carried on from: the adapter's reader at a
    /// line's end, all it had read (and all else that had come) done, all
    /// told to artty written. None if it can't be, now (its adapter gone,
    /// or quit, or stuck).
    fn freeze(&mut self, rx: &Receiver<Input>) -> Option<State> {
        if self.failed || self.quit || !self.adapter.as_mut()?.freeze() {
            return None;
        }
        while let Ok(input) = rx.try_recv() {
            match input {
                Input::Freeze(reply) => {
                    let _ = reply.send(None);
                },
                Input::Thaw => {},
                input => self.handle(input, rx),
            }
        }
        if self.failed || self.quit {
            if let Some(adapter) = &mut self.adapter {
                adapter.thaw();
            }
            return None;
        }
        if let Some(report) = &self.report {
            report.written();
        }
        let conversation = serde_json::to_value(&self.conversation).ok()?;
        let adapter = self.adapter.as_ref()?.hand()?;
        Some(State {
            agent: self.agent.clone(),
            adapter_command: self.command.clone(),
            env: self.env.clone(),
            path: self.path.clone(),
            log: self.log.clone(),
            own_group: self.own_group,
            guard: self.guard.clone(),
            conversation,
            input: self.input.clone(),
            unshown: self.unshown.clone(),
            shown: self.told.clone(),
            adapter,
        })
    }

    /// Handed over: nothing more till the `exec` (this thread goes with
    /// it), or [`Input::Thaw`].
    fn frozen(&mut self, rx: &Receiver<Input>) {
        let mut held = Vec::new();
        while let Ok(input) = rx.recv() {
            match input {
                Input::Thaw => break,
                Input::Freeze(reply) => {
                    let _ = reply.send(None);
                },
                input => held.push(input),
            }
        }
        if let Some(adapter) = &mut self.adapter {
            adapter.thaw();
        }
        for input in held {
            self.handle(input, rx);
        }
    }

    /// What the conversation has to send, sent; what happened, shown and
    /// told to artty.
    fn flush(&mut self) {
        loop {
            let outgoing = self.conversation.outgoing();
            let events = self.conversation.events();
            if outgoing.is_empty() && events.is_empty() {
                return;
            }
            if let Some(adapter) = &mut self.adapter {
                for message in &outgoing {
                    adapter.write(message);
                }
            }
            for event in events {
                self.happened(event);
            }
        }
    }

    fn happened(&mut self, event: crate::Event) {
        use crate::Event as E;
        // Replaced (an earlier message edited): told again from its start,
        // as the copy is resumed.
        if matches!(event, E::Replacing) {
            self.told = Told::default();
            let started = Change::Started { agent: self.agent.clone(), parent: None, title: None };
            self.tell(vec![started, Change::State(Shown::Starting)]);
            self.say(
                "\x1b[2m(an earlier message edited: the conversation from there again)\x1b[0m",
            );
            return;
        }
        let changes = self.told.changes(&event);
        self.tell(changes);
        match event {
            E::Error { what, text } => self.say(&format!("\x1b[31m{what}: {text}\x1b[0m")),
            E::Failed => {
                self.failed = true;
                self.quit = true;
            },
            E::SignIn { message, methods } => {
                // (The agent, told to artty: waiting for you.)
                self.status(AgentState::Waiting, Some("Sign in to go on".into()), None);
                self.show_reply(true);
                self.say(&format!("\x1b[33m{message}\x1b[0m"));
                for method in methods {
                    let how = if method.terminal { "a terminal" } else { "the agent" };
                    self.say(&format!(
                        "\x1b[2m  sign in: {} (in {how}; ⇧⌘V: from the conversation)\x1b[0m",
                        method.name
                    ));
                }
            },
            E::Ready { session, resumed } => {
                let source = if resumed { "resume" } else { "startup" };
                self.status(
                    AgentState::Idle,
                    // (Started: "starting…" said no more.)
                    Some(String::new()),
                    Some(HookEvent { source: Some(source.into()), ..hook("SessionStart") }),
                );
                self.say(&format!(
                    "\x1b[2m{} · conversation {} · ACP v{} · Enter sends · Esc interrupts · ^T \
                     opens it in its terminal UI · ^D quits\x1b[0m",
                    self.agent,
                    session.as_deref().unwrap_or("?"),
                    self.conversation.version(),
                ));
            },
            E::PromptSent { text } => {
                self.say(&format!("\x1b[1m›\x1b[0m {text}"));
                self.status(
                    AgentState::Working,
                    None,
                    Some(HookEvent { prompt: Some(text), ..hook("UserPromptSubmit") }),
                );
            },
            E::Queued { text } => self.say(&format!("\x1b[2m(after this turn) {text}\x1b[0m")),
            E::Replacing => {},
            // (For apps: see `told`.)
            E::Queue(_) => {},
            E::OwnTurn => {
                let notice = "<task-notification>\n<summary>The agent went on by itself (a \
                              background task finished)</summary>\n</task-notification>";
                self.status(
                    AgentState::Working,
                    None,
                    Some(HookEvent { prompt: Some(notice.to_owned()), ..hook("UserPromptSubmit") }),
                );
                self.say("\x1b[2m(the agent goes on by itself)\x1b[0m");
            },
            E::Chunk { text, new_message, .. } => {
                if new_message {
                    self.show_reply(true);
                }
                self.unshown.push_str(&text);
                self.show_reply(false);
            },
            E::Doing(doing) => self.status(AgentState::Working, Some(doing), None),
            // (Their content is for the conversation view: ⇧⌘V.)
            E::Tool { .. } | E::ToolChunk { .. } | E::Terminal { .. } | E::TerminalChunk { .. } => {
            },
            E::Message { text, new_message, .. } => {
                // (One said again whole can't be drawn again: what it said
                // first stays on the screen.)
                if new_message {
                    self.show_reply(true);
                    self.unshown.push_str(&text);
                    self.show_reply(true);
                }
            },
            E::Plan { entries, .. } => {
                self.show_reply(true);
                for (text, status) in entries {
                    let mark = match status.as_str() {
                        "completed" => "☑",
                        "in_progress" => "▸",
                        _ => "☐",
                    };
                    self.say(&format!("\x1b[2m{mark} {text}\x1b[0m"));
                }
            },
            E::Question { message, fields, url, .. } => {
                self.show_reply(true);
                self.say(&format!("\x1b[33m? {message}\x1b[0m"));
                for field in &fields {
                    let title = field.title.as_deref().or(field.description.as_deref());
                    if let artty_core::conversation::FieldKind::Choice { options, .. } = &field.kind
                    {
                        let titles: Vec<&str> = options.iter().map(|o| o.1.as_str()).collect();
                        let title = title.map(|t| format!("{t}: ")).unwrap_or_default();
                        self.say(&format!("\x1b[2m  {title}{}\x1b[0m", titles.join(" / ")));
                    }
                }
                if let Some(url) = &url {
                    self.say(&format!("\x1b[2m  {url}\x1b[0m"));
                }
                self.say("\x1b[2m  (answer it in artty's conversation view, ⇧⌘V; Esc stops the turn)\x1b[0m");
                let first = message.lines().next().unwrap_or_default().to_owned();
                self.status(AgentState::Waiting, Some(format!("Asks: {first}")), None);
            },
            E::QuestionAnswered { said, .. } => {
                self.say(&format!("\x1b[2m  — {said}\x1b[0m"));
                if matches!(self.conversation.phase(), Phase::Working(_)) {
                    self.status(AgentState::Working, None, None);
                }
            },
            // A subagent, once: its own conversation is the view's (⇧⌘V).
            E::Subagent { title: Some(title), .. } => {
                self.show_reply(true);
                self.say(&format!("\x1b[2m↳ {title}\x1b[0m"));
            },
            E::Subagent { .. } | E::Child { .. } | E::State { .. } | E::SessionMessage { .. } => {},
            // (The view's: ⇧⌘V.)
            E::Options(_)
            | E::Cursor { .. }
            | E::Accepted { .. }
            | E::Account(_)
            | E::Quota(_)
            | E::PlanRemoved { .. }
            | E::Commands(_)
            | E::Thought { .. }
            | E::Compaction { .. }
            | E::Usage(_)
            | E::Background(_) => {},
            E::Notice { severity, title, .. } => {
                self.show_reply(true);
                let mark =
                    if severity == "error" { "\x1b[31m!\x1b[0m" } else { "\x1b[2m·\x1b[0m" };
                self.say(&format!("{mark} \x1b[2m{title}\x1b[0m"));
            },
            // Told as data only (see `Event::Replay`).
            E::UserText { .. } | E::Replay(_) | E::Replayed => {},
            E::ToolDone { name, input, title, failed } => {
                self.show_reply(true);
                let mark = if failed { "\x1b[31m✕\x1b[0m" } else { "\x1b[2m⏺\x1b[0m" };
                self.say(&format!("{mark} \x1b[2m{title}\x1b[0m"));
                if !failed && !name.is_empty() {
                    // As Claude Code's PostToolUse: files changed, a
                    // permission request answered.
                    self.status(
                        AgentState::Working,
                        None,
                        Some(HookEvent {
                            tool_name: Some(name),
                            tool_input: Some(input),
                            ..hook("PostToolUse")
                        }),
                    );
                } else {
                    // (Not doing it any more.)
                    self.status(AgentState::Working, None, None);
                }
            },
            E::Permission { id, title, tool_name, tool_input, .. } => {
                self.show_reply(true);
                self.say(&format!(
                    "\x1b[33m? {title}: allow? y / n (or in artty, beside this tab)\x1b[0m"
                ));
                if let Some(stream) = self.put_to_artty(id.clone(), tool_name, tool_input) {
                    self.asked.push((id, stream));
                }
                self.status(AgentState::Waiting, Some(format!("Approve {title}?")), None);
            },
            E::PermissionAnswered { id, title, kind, working } => {
                if let Some(at) = self.asked.iter().position(|(asked, _)| *asked == id) {
                    let (_, stream) = self.asked.remove(at);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                let shown = match kind.as_deref() {
                    Some(k) if k.starts_with("allow") => "allowed",
                    Some(_) => "denied",
                    None => "cancelled",
                };
                self.say(&format!("\x1b[2m  {title} — {shown}\x1b[0m"));
                if working {
                    self.status(AgentState::Working, None, None);
                }
            },
            E::TurnEnded { reply } => {
                self.show_reply(true);
                self.status(
                    AgentState::Done,
                    None,
                    Some(HookEvent { reply: Some(reply), ..hook("Stop") }),
                );
            },
            E::Interrupted { how } => {
                self.show_reply(true);
                self.say("\x1b[2m(interrupted)\x1b[0m");
                self.asked.clear();
                self.status(
                    AgentState::Idle,
                    None,
                    Some(HookEvent { reply: Some(how), ..hook("Interrupt") }),
                );
            },
            E::Title(title) => self.screen.write(format!("\x1b]0;{title}\x07").as_bytes()),
        }
        self.prompt_line();
    }

    /// Its changes, to where it goes as data.
    fn tell(&self, changes: Vec<Change>) {
        if let (Some(updates), false) = (&self.updates, changes.is_empty()) {
            updates(changes);
        }
    }

    // --- What's shown -----------------------------------------------------

    /// A line above the one being typed.
    fn say(&mut self, line: &str) {
        let text = format!("\r\x1b[2K{}\r\n", line.replace('\n', "\r\n"));
        self.screen.write(text.as_bytes());
        self.prompt_line();
    }

    fn prompt_line(&mut self) {
        let phase = self.conversation.phase();
        let waits = self.conversation.waits_for_permission();
        let mark = match phase {
            Phase::Working(_) if !waits => "\x1b[2m…\x1b[0m ",
            _ if waits => "\x1b[33m?\x1b[0m ",
            _ => "\x1b[1m›\x1b[0m ",
        };
        let shown = self.input.replace('\n', "⏎");
        // Nothing typed, at work: what it's doing (dim, till typing).
        let doing = match (self.conversation.doing(), phase) {
            (Some(doing), Phase::Working(_)) if shown.is_empty() && !waits => {
                let line = doing.lines().next().unwrap_or_default();
                format!("\x1b[2m{}\x1b[0m", line.chars().take(100).collect::<String>())
            },
            _ => String::new(),
        };
        self.screen.write(format!("\r\x1b[2K{mark}{shown}{doing}").as_bytes());
    }

    /// The reply so far, its complete lines shown.
    fn show_reply(&mut self, all: bool) {
        while let Some(at) = self.unshown.find('\n') {
            let line: String = self.unshown.drain(..=at).collect();
            self.say(line.trim_end_matches('\n'));
        }
        if all && !self.unshown.is_empty() {
            let line = std::mem::take(&mut self.unshown);
            self.say(&line);
        }
    }

    // --- Told to artty ----------------------------------------------------

    fn status(&mut self, state: AgentState, message: Option<String>, hook: Option<HookEvent>) {
        let session = self.conversation.session().map(str::to_owned);
        let Some(report) = &mut self.report else { return };
        report.send(Request::Status {
            tab: None,
            state,
            message,
            agent_session: session,
            agent: Some(reported_name(&self.agent)),
            hook,
        });
    }

    /// A permission request put to artty, on a connection of its own: its
    /// decision comes back as `Input::Decided`.
    fn put_to_artty(&self, id: Value, tool_name: String, tool_input: Value) -> Option<UnixStream> {
        let (socket, tab) = self.artty.as_ref()?;
        let stream = UnixStream::connect(socket).ok()?;
        let request = Request::Approve {
            tab: Some(*tab),
            agent: Some(reported_name(&self.agent)),
            tool_name,
            tool_input,
            suggestions: Vec::new(),
        };
        let mut line = serde_json::to_string(&request).ok()?;
        line.push('\n');
        (&stream).write_all(line.as_bytes()).ok()?;
        let reader = stream.try_clone().ok()?;
        let events = self.events.clone();
        std::thread::spawn(move || {
            let mut reply = String::new();
            let _ = BufReader::new(reader).read_line(&mut reply);
            let decision = match serde_json::from_str::<Response>(&reply) {
                Ok(Response::Decision { decision }) => decision,
                _ => None,
            };
            let _ = events.send(Input::Decided(id, decision));
        });
        Some(stream)
    }

    fn decided(&mut self, id: Value, decision: Option<Decision>) {
        // Not decided in artty: it's for this tab (y / n), still.
        let Some(decision) = decision else { return };
        let kind = match (decision.allow, decision.permissions.is_empty()) {
            (true, true) => "allow_once",
            (true, false) => "allow_always",
            (false, _) => "reject_once",
        };
        self.conversation.decide(&id, kind);
        self.flush();
    }

    /// What an app asked: as if typed here (a message, Esc, a decision).
    fn app(&mut self, input: artty_core::conversation::Input) {
        use artty_core::conversation::Input as I;
        match input {
            // (A key is the server's to check: here, a message.)
            // (A key, a draft's start: the server's to see to. Here, a message.)
            I::Send { text, files }
            | I::SendKeyed { text, files, .. }
            | I::Begin { text, files, terminal: false, .. } => {
                let text = text.trim().to_owned();
                if !text.is_empty() || !files.is_empty() {
                    self.conversation.prompt_with(text, files);
                }
            },
            I::EditFrom { cursor, text, files } => {
                let text = text.trim().to_owned();
                if let Err(why) = self.conversation.edit_from(&cursor, text, files) {
                    let notice = self.told.notice(format!("Couldn't edit that message: {why}"));
                    self.tell(vec![notice]);
                }
            },
            I::Begin { terminal: true, .. } => {},
            I::SendNow { id } => {
                if let Err(why) = self.conversation.send_now(id) {
                    let notice = self.told.notice(format!("Couldn't send it now: {why}"));
                    self.tell(vec![notice]);
                }
            },
            I::Unqueue { id } => {
                self.conversation.unqueue(id);
            },
            I::SetTitle { title } => self.conversation.set_title(&title),
            I::SignIn { method } => {
                if let Some((args, env)) = self.conversation.sign_in(&method) {
                    self.sign_in_pane(&args, &env);
                }
            },
            // Signed in (in a terminal): the adapter started again, as ACP
            // asks (the one running may not see the new sign-in), and the
            // conversation opened. (Only while it asks to be signed in to.)
            I::SignOut => self.conversation.sign_out(),
            I::Fork { cursor } => self.fork_pane(&cursor),
            I::Restart => {
                if self.told.said.contains("sign-in") {
                    self.stop_adapter();
                    if let Err(err) = self.start() {
                        self.say(&format!("\x1b[31m{err}\x1b[0m"));
                        self.failed = true;
                        self.quit = true;
                    }
                    // (Told again from its start: still to say it's signed in.)
                    self.told.said.insert("sign-in".into());
                }
            },
            // One tool call (or its terminal) alone.
            // A subagent alone.
            I::Cancel { item: Some(item) } if item.starts_with("s:") => {
                self.conversation.cancel_child(&item[2..]);
            },
            // A subagent's own subagent, in its conversation: `SESSION/s:…`.
            I::Cancel { item: Some(item) }
                if item.split_once('/').is_some_and(|(_, item)| item.starts_with("s:")) =>
            {
                let (_, item) = item.rsplit_once('/').unwrap_or_default();
                self.conversation.cancel_child(&item[2..]);
            },
            // A tool call in a subagent's conversation: `SESSION/ITEM`.
            I::Cancel { item: Some(item) } if item.contains('/') => {
                let (session, item) = item.split_once('/').unwrap_or_default();
                let target =
                    self.told.child_told(session).and_then(|told| told.cancel_target(item));
                match target {
                    Some((true, tool)) => self.conversation.cancel_tool(Some(session), &tool),
                    Some((false, terminal)) => {
                        self.conversation.cancel_terminal(Some(session), &terminal)
                    },
                    None => {},
                }
            },
            I::Cancel { item: Some(item) } => match self.told.cancel_target(&item) {
                Some((true, tool)) => self.conversation.cancel_tool(None, &tool),
                Some((false, terminal)) => self.conversation.cancel_terminal(None, &terminal),
                None => {},
            },
            I::Cancel { item: None } => {
                if matches!(self.conversation.phase(), Phase::Working(_)) {
                    self.conversation.cancel();
                }
            },
            I::Decide { request, choice } => {
                self.conversation.decide_option(&Value::from(request), &choice)
            },
            I::SetOption { id, value } => self.conversation.set(&id, &value),
            I::Answer { request, action, content } => {
                let content = content.and_then(|c| serde_json::from_str(&c).ok());
                self.conversation.answer(&Value::from(request), &action, content);
            },
            // (The terminal UI is ^T in its tab.)
            I::HandOff => {},
        }
        self.flush();
    }

    fn cancel(&mut self) {
        self.conversation.cancel();
        self.flush();
    }

    /// A new conversation, in a new tab: this one's up to cursor `cursor`.
    fn fork_pane(&mut self, cursor: &str) {
        let (Some((socket, _)), Some(session)) =
            (self.artty.clone(), self.conversation.session().map(str::to_owned))
        else {
            return;
        };
        let request = Request::New {
            cwd: Some(PathBuf::from(self.conversation_cwd())),
            command: vec![self.agent.clone()],
            title: None,
            focus: true,
            split: None,
            target: None,
            workspace: None,
            worktree: None,
            task: None,
            thread: None,
            back: false,
            fork: Some(format!("{session}@{cursor}")),
        };
        std::thread::spawn(move || {
            let _ = send(&socket, &request, Duration::from_secs(10), || {});
        });
    }

    /// A terminal's way to sign in: the adapter run with its arguments, in a
    /// pane below this one, for the user to sign in there.
    fn sign_in_pane(&mut self, args: &[String], env: &[(String, String)]) {
        let Some((socket, tab)) = self.artty.clone() else { return };
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let mut script = String::new();
        // (The agent's variables already left out if they'd change how
        // programs are found: `safe_env`. PATH is the adapter's own.)
        for (name, value) in env.iter().chain([("PATH".to_owned(), self.path.clone())].iter()) {
            script.push_str(&format!("export {name}={}; ", quote(value)));
        }
        // (Not `exec`: the command may start by setting variables.)
        script.push_str(&self.command);
        for arg in args {
            script.push(' ');
            script.push_str(&quote(arg));
        }
        let request = Request::New {
            cwd: Some(PathBuf::from(self.conversation_cwd())),
            command: vec!["/bin/sh".into(), "-c".into(), script],
            title: Some(format!("Sign in to {}", self.agent)),
            focus: true,
            split: Some(artty_core::control::SplitDirection::Down),
            target: Some(tab),
            workspace: None,
            worktree: None,
            task: None,
            thread: None,
            back: false,
            fork: None,
        };
        std::thread::spawn(move || {
            let _ = send(&socket, &request, Duration::from_secs(10), || {});
        });
    }

    // --- Keys -------------------------------------------------------------

    fn keys(&mut self, read: &[u8]) {
        // (A key alone: Esc, as the user pressed it, not an escape's start.)
        let alone = read == b"\x1b" && self.partial.is_empty();
        let mut keys = std::mem::take(&mut self.partial);
        keys.extend_from_slice(read);
        let mut at = 0;
        while at < keys.len() {
            let rest = &keys[at..];
            if let Some(paste) = &mut self.paste {
                match find(rest, PASTE_END) {
                    Some(end) => {
                        paste.extend_from_slice(&rest[..end]);
                        let paste = self.paste.take().unwrap();
                        self.input.push_str(&String::from_utf8_lossy(&paste).replace('\r', "\n"));
                        at += end + 6;
                        self.prompt_line();
                    },
                    None => {
                        // (The end may come split, in the next read.)
                        let keep = (1..PASTE_END.len())
                            .rev()
                            .find(|&n| rest.ends_with(&PASTE_END[..n]))
                            .unwrap_or(0);
                        paste.extend_from_slice(&rest[..rest.len() - keep]);
                        self.partial = rest[rest.len() - keep..].to_vec();
                        at = keys.len();
                    },
                }
                continue;
            }
            // An escape cut short by the read: the rest comes next.
            if rest[0] == 0x1b && !alone && unfinished_escape(rest) {
                self.partial = rest.to_vec();
                break;
            }
            if rest.starts_with(b"\x1b[200~") {
                self.paste = Some(Vec::new());
                at += 6;
                continue;
            }
            match rest[0] {
                // Esc alone: interrupt. (Other escapes, as arrows: ignored.)
                0x1b => {
                    if alone {
                        if matches!(self.conversation.phase(), Phase::Working(_)) {
                            self.cancel();
                        }
                        at += 1;
                    } else {
                        // Skip the sequence: ESC [ ... final, or ESC x.
                        let len = if rest[1] == b'[' || rest[1] == b'O' {
                            rest[2..]
                                .iter()
                                .position(|b| (0x40..=0x7e).contains(b))
                                .map_or(rest.len(), |p| p + 3)
                        } else {
                            2
                        };
                        at += len;
                    }
                    continue;
                },
                b'\r' | b'\n' => self.submit(),
                // ^C: interrupt, else clear, else quit.
                0x03 => {
                    if matches!(self.conversation.phase(), Phase::Working(_)) {
                        self.cancel();
                    } else if !self.input.is_empty() {
                        self.input.clear();
                    } else {
                        self.quit = true;
                    }
                },
                0x04 if self.input.is_empty() => self.quit = true,
                0x14 => self.hand_over(),
                0x15 => self.input.clear(),
                0x7f | 0x08 => {
                    self.input.pop();
                },
                b'y' | b'n'
                    if self.conversation.waits_for_permission() && self.input.is_empty() =>
                {
                    let kind = if rest[0] == b'y' { "allow_once" } else { "reject_once" };
                    self.conversation.decide_waiting(kind);
                    self.flush();
                },
                byte if byte >= 0x20 || byte == b'\t' => {
                    // A character (UTF-8: its whole sequence).
                    let len = match byte {
                        0xf0.. => 4,
                        0xe0.. => 3,
                        0xc0.. => 2,
                        _ => 1,
                    }
                    .min(rest.len());
                    self.input.push_str(&String::from_utf8_lossy(&rest[..len]));
                    at += len;
                    self.prompt_line();
                    continue;
                },
                _ => {},
            }
            at += 1;
            self.prompt_line();
        }
    }

    fn submit(&mut self) {
        let text = std::mem::take(&mut self.input).trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.conversation.prompt(text);
        self.flush();
    }

    /// ^T: the conversation to the agent's terminal UI on this terminal,
    /// and back here once that's quit.
    fn hand_over(&mut self) {
        let (Phase::Idle, Some(session)) =
            (self.conversation.phase(), self.conversation.session().map(str::to_owned))
        else {
            self.say("\x1b[2m(once the turn is over)\x1b[0m");
            return;
        };
        let Some(command) = terminal_ui(&self.agent, &session) else {
            self.say(&format!("\x1b[2m(no terminal UI known for {})\x1b[0m", self.agent));
            return;
        };
        self.say(&format!("\x1b[2mopening it in {} (quit it to come back) …\x1b[0m", command[0]));
        // One at a time: the adapter goes first.
        self.stop_adapter();
        self.screen.write(b"\x1b[?2004l\r\n");
        let mut env = self.env.clone();
        env.push(("PATH".to_owned(), self.path.clone()));
        let ran = self.screen.terminal_ui(&command, &env);
        self.screen.write(b"\x1b[?2004h");
        if let Err(err) = ran {
            self.say(&format!("\x1b[31m{}: {err}\x1b[0m", command[0]));
        }
        self.say(&format!("\x1b[2mback from {} …\x1b[0m", command[0]));
        if let Some(title) = self.conversation.title() {
            let title = format!("\x1b]0;{title}\x07");
            self.screen.write(title.as_bytes());
        }
        if let Err(err) = self.start() {
            self.say(&format!("\x1b[31m{err}\x1b[0m"));
            self.failed = true;
            self.quit = true;
        }
    }
}

const PASTE_END: &[u8] = b"\x1b[201~";

/// Whether `rest` (from an ESC) ends before its escape does.
fn unfinished_escape(rest: &[u8]) -> bool {
    match rest {
        [_] => true,
        [_, b'[' | b'O', tail @ ..] => !tail.iter().any(|b| (0x40..=0x7e).contains(b)),
        _ => false,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A tool call, as told.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolTold {
    title: String,
    kind: Option<String>,
    status: ToolStatus,
    input: Option<String>,
    content: Vec<artty_core::conversation::ToolContent>,
    cancel: bool,
    #[serde(default)]
    locations: Vec<String>,
}

/// A subagent, as told (what an update leaves out stays as it was).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SubagentTold {
    title: String,
    description: Option<String>,
    status: ToolStatus,
    cancel: bool,
}

/// A terminal of the agent's, as told.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TerminalTold {
    /// The tool call that shows it.
    tool: Option<String>,
    output: String,
    exit: Option<String>,
    cancel: bool,
}

/// What's been told of the conversation as data: its items, by the agent's
/// ids where it has them (else numbered), and which are under way (the
/// reply being written, the permission requests waiting). Carried across a
/// hand-over with it ([`State`]).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Told {
    next: u64,
    /// The item last told of.
    last: Option<String>,
    /// The reply being written, its item's id.
    reply: Option<String>,
    /// The user's message being replayed, its item's id.
    #[serde(default)]
    user: Option<String>,
    /// Its reasoning being written (with no id), its item's id.
    #[serde(default)]
    thought: Option<String>,
    /// The user's messages' items, by the agent's ids for them (what its
    /// cursors name); the message last sent, till its id's known; cursors
    /// told before their message was (message, cursor, before, fork).
    #[serde(default)]
    user_items: HashMap<String, String>,
    /// (Its messages sent, oldest first, till the agent names each: two
    /// may be on their way, one sent during a turn.)
    #[serde(default)]
    sent_unnamed: std::collections::VecDeque<String>,
    #[serde(default)]
    early_cursors: Vec<(String, String, bool, bool)>,
    /// The agent's messages told of, by item id.
    #[serde(default)]
    said: std::collections::HashSet<String>,
    /// The permission requests waiting: request, item id, title.
    #[serde(default)]
    permissions: Vec<(Value, String, String)>,
    /// Theirs, by item id: the subagent asking, the command it's for.
    #[serde(default)]
    permission_details: HashMap<String, (Option<String>, Option<String>)>,
    /// The questions waiting: request, item id, and the item.
    #[serde(default)]
    questions: Vec<(Value, String, Item)>,
    /// Subagents told of, by session.
    #[serde(default)]
    subagents: HashMap<String, SubagentTold>,
    /// Subagents' own conversations, as told (as this one is).
    #[serde(default)]
    children: HashMap<String, Told>,
    /// Tool calls told of: title, kind, status (what an update leaves out
    /// stays as it was).
    #[serde(default)]
    tools: HashMap<String, ToolTold>,
    /// The agent's terminals, by id: what of them is told (a terminal may be
    /// told of before the tool call that shows it).
    #[serde(default)]
    terminals: HashMap<String, TerminalTold>,
}

impl Told {
    fn id(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}{}", self.next)
    }

    fn item(&mut self, id: String, item: Item) -> Change {
        self.last = Some(id.clone());
        Change::Item { id, item }
    }

    /// A user's message's item, now known by the agent's id for it: the
    /// cursors told before it was, now told.
    fn user_item(&mut self, message: &str, item: &str) -> Vec<Change> {
        self.user_items.insert(message.to_owned(), item.to_owned());
        let (now, later): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.early_cursors).into_iter().partition(|(m, ..)| m == message);
        self.early_cursors = later;
        now.into_iter()
            .map(|(_, cursor, before, fork)| Change::ForkPoint {
                item: item.to_owned(),
                cursor,
                before,
                fork,
            })
            .collect()
    }

    /// A subagent's title, as told (its session's id, if it's not).
    fn subagent_title(&self, session: &str) -> String {
        self.subagent_told(session)
            .map(|told| told.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "a subagent".to_owned())
    }

    /// A subagent as told, this conversation's or one of its subagents'.
    fn subagent_told(&self, session: &str) -> Option<&SubagentTold> {
        self.subagents
            .get(session)
            .or_else(|| self.children.values().find_map(|child| child.subagent_told(session)))
    }

    /// A subagent's own conversation as told, however deep.
    fn child_told(&self, session: &str) -> Option<&Told> {
        self.children
            .get(session)
            .or_else(|| self.children.values().find_map(|child| child.child_told(session)))
    }

    fn notice(&mut self, text: String) -> Change {
        let id = self.id("n");
        self.item(id, Item::Notice { text, severity: None })
    }

    /// `event` as changes to the conversation.
    fn changes(&mut self, event: &crate::Event) -> Vec<Change> {
        use crate::Event as E;
        match event {
            E::Error { what, text } => {
                // A message refused: it'll never be named.
                if what == "Prompt" {
                    self.sent_unnamed.pop_front();
                }
                vec![self.notice(format!("{what}: {text}"))]
            },
            E::Failed => vec![Change::State(Shown::Unknown)],
            // (Told in `happened`.)
            E::Replacing => Vec::new(),
            E::Ready { .. } => {
                let mut changes = Vec::new();
                // Signed in, since it asked.
                if self.said.remove("sign-in") {
                    let item =
                        Item::Notice { text: "Signed in.".into(), severity: Some("info".into()) };
                    changes.push(self.item("sign-in".into(), item));
                }
                changes.push(Change::State(Shown::Idle { stop: None }));
                changes
            },
            E::SignIn { message, methods } => {
                self.said.insert("sign-in".into());
                let item = Item::SignIn { message: message.clone(), methods: methods.clone() };
                vec![self.item("sign-in".into(), item), Change::State(Shown::NeedsYou)]
            },
            E::PromptSent { text } => {
                self.reply = None;
                let id = self.id("u");
                self.sent_unnamed.push_back(id.clone());
                let item = self.item(id, Item::User { text: text.clone(), from: None });
                vec![item, Change::State(Shown::Running)]
            },
            // (Shown as waiting, apart from the conversation: see `Queue`.)
            E::Queued { .. } => Vec::new(),
            E::Queue(queued) => vec![Change::Queue(queued.clone())],
            E::OwnTurn => {
                self.reply = None;
                let notice = self.notice("The agent went on by itself.".into());
                vec![notice, Change::State(Shown::Running)]
            },
            E::Chunk { id, text, new_message } => {
                let item = match id {
                    Some(id) => format!("a:{id}"),
                    // (No id: one message while nothing else is told.)
                    None => match &self.reply {
                        Some(reply) if !new_message && self.last.as_ref() == Some(reply) => {
                            reply.clone()
                        },
                        _ => self.id("a"),
                    },
                };
                self.reply = Some(item.clone());
                if self.said.contains(&item) {
                    vec![Change::Chunk { id: item, text: text.clone() }]
                } else {
                    self.said.insert(item.clone());
                    vec![self.item(item, Item::Agent { text: text.clone() })]
                }
            },
            E::Message { id, text, .. } => {
                let item = format!("a:{id}");
                self.reply = Some(item.clone());
                self.said.insert(item.clone());
                vec![self.item(item, Item::Agent { text: text.clone() })]
            },
            E::UserText { id, text, new_message } => {
                let item = match (id, &self.user) {
                    (Some(id), _) => format!("u:{id}"),
                    (None, Some(user)) if !new_message => user.clone(),
                    (None, _) => self.id("u"),
                };
                let mut known = Vec::new();
                if let Some(id) = id {
                    known = self.user_item(id, &item);
                }
                let mut changes = if self.user.as_ref() == Some(&item) && !new_message {
                    vec![Change::Chunk { id: item, text: text.clone() }]
                } else {
                    self.user = Some(item.clone());
                    vec![self.item(item, Item::User { text: text.clone(), from: None })]
                };
                changes.extend(known);
                changes
            },
            E::Accepted { message } => match self.sent_unnamed.pop_front() {
                Some(item) => self.user_item(message, &item),
                None => Vec::new(),
            },
            E::Cursor { message, agent, cursor, before, fork } => match match agent {
                // (The agent's message: its item named by its id.)
                true => Some(format!("a:{message}")),
                false => self.user_items.get(message).cloned(),
            } {
                Some(item) => vec![Change::ForkPoint {
                    item,
                    cursor: cursor.clone(),
                    before: *before,
                    fork: *fork,
                }],
                None => {
                    let early = (message.clone(), cursor.clone(), *before, *fork);
                    self.early_cursors.push(early);
                    Vec::new()
                },
            },
            E::Doing(_) | E::ToolDone { .. } => Vec::new(),
            E::Tool { id, title, kind, status, input, content, cancel, locations } => {
                use artty_core::conversation::ToolContent;
                let told = self.tools.entry(id.clone()).or_insert(ToolTold {
                    title: String::new(),
                    kind: None,
                    status: ToolStatus::Pending,
                    input: None,
                    content: Vec::new(),
                    cancel: false,
                    locations: Vec::new(),
                });
                if let Some(locations) = locations {
                    told.locations = locations.clone();
                }
                if !title.is_empty() {
                    told.title = title.clone();
                }
                if kind.is_some() {
                    told.kind = kind.clone();
                }
                if input.is_some() {
                    told.input = input.clone();
                }
                if let Some(cancel) = cancel {
                    told.cancel = *cancel;
                }
                told.status = match status.as_deref() {
                    Some("pending") => ToolStatus::Pending,
                    Some("in_progress") => ToolStatus::Running,
                    Some("completed") => ToolStatus::Done,
                    Some("failed") => ToolStatus::Failed,
                    Some("cancelled") => ToolStatus::Cancelled,
                    Some("paused") => ToolStatus::Paused,
                    _ => told.status,
                };
                if let Some(content) = content {
                    told.content = Vec::new();
                    for piece in content {
                        let content = match piece {
                            crate::Piece::Text(text) => ToolContent::Text(text.clone()),
                            crate::Piece::Patch { path, patch } => {
                                ToolContent::Patch { path: path.clone(), patch: patch.clone() }
                            },
                            crate::Piece::Terminal(terminal) => {
                                let shown = self.terminals.entry(terminal.clone()).or_default();
                                shown.tool = Some(id.clone());
                                ToolContent::Output {
                                    exit: shown.exit.clone(),
                                    terminal: terminal.clone(),
                                    text: shown.output.clone(),
                                }
                            },
                        };
                        told.content.push(content);
                    }
                }
                vec![self.tool_item(id)]
            },
            E::ToolChunk { id, piece } => {
                use artty_core::conversation::ToolContent;
                let content = match piece {
                    crate::Piece::Text(text) => ToolContent::Text(text.clone()),
                    crate::Piece::Patch { path, patch } => {
                        ToolContent::Patch { path: path.clone(), patch: patch.clone() }
                    },
                    crate::Piece::Terminal(terminal) => {
                        let shown = self.terminals.entry(terminal.clone()).or_default();
                        shown.tool = Some(id.clone());
                        ToolContent::Output {
                            exit: shown.exit.clone(),
                            terminal: terminal.clone(),
                            text: shown.output.clone(),
                        }
                    },
                };
                let Some(told) = self.tools.get_mut(id) else { return Vec::new() };
                told.content.push(content);
                vec![self.tool_item(id)]
            },
            E::Terminal { id, output, cancel, exit, .. } => {
                let shown = self.terminals.entry(id.clone()).or_default();
                if let Some(output) = output {
                    shown.output = kept(output.clone());
                }
                if exit.is_some() {
                    shown.exit = exit.clone();
                }
                let cancel_changed = cancel.is_some_and(|c| c != shown.cancel);
                if let Some(cancel) = cancel {
                    shown.cancel = *cancel;
                }
                let Some(tool) = shown.tool.clone() else { return Vec::new() };
                let mut changes = Vec::new();
                if output.is_some() || exit.is_some() {
                    changes.push(Change::Output {
                        id: format!("t:{tool}"),
                        terminal: id.clone(),
                        text: output.clone().unwrap_or_default(),
                        whole: output.is_some(),
                        exit: exit.clone(),
                    });
                }
                if cancel_changed {
                    changes.push(self.tool_item(&tool));
                }
                changes
            },
            E::TerminalChunk { id, text } => {
                let shown = self.terminals.entry(id.clone()).or_default();
                shown.output = kept(format!("{}{text}", shown.output));
                let Some(tool) = shown.tool.clone() else { return Vec::new() };
                vec![Change::Output {
                    id: format!("t:{tool}"),
                    terminal: id.clone(),
                    text: text.clone(),
                    whole: false,
                    exit: None,
                }]
            },
            E::PlanRemoved { id } => {
                // (One not known: nothing.)
                let item = format!("plan:{id}");
                if !self.said.remove(&item) {
                    return Vec::new();
                }
                let notice = Item::Notice { text: "(plan withdrawn)".into(), severity: None };
                vec![Change::Item { id: item, item: notice }]
            },
            E::Plan { id, entries } => {
                self.said.insert(format!("plan:{id}"));
                let entries = entries
                    .iter()
                    .map(|(text, status)| artty_core::conversation::PlanEntry {
                        text: text.clone(),
                        status: status.clone(),
                    })
                    .collect();
                vec![self.item(format!("plan:{id}"), Item::Plan { entries })]
            },
            E::Subagent { session, title, description, state, cancel } => {
                let told = self.subagents.entry(session.clone()).or_insert(SubagentTold {
                    title: "A subagent".into(),
                    description: None,
                    status: ToolStatus::Running,
                    cancel: false,
                });
                if let Some(title) = title {
                    told.title = title.clone();
                }
                if description.is_some() {
                    told.description = description.clone();
                }
                if let Some(cancel) = cancel {
                    told.cancel = *cancel;
                }
                if let Some((state, stop)) = state {
                    told.status = match (state.as_str(), stop.as_deref()) {
                        ("running" | "requires_action", _) => ToolStatus::Running,
                        ("idle", Some("cancelled")) => ToolStatus::Cancelled,
                        ("idle", Some("error" | "refusal")) => ToolStatus::Failed,
                        ("idle", _) => ToolStatus::Done,
                        _ => told.status,
                    };
                }
                let tool = Item::Tool {
                    title: told.title.clone(),
                    kind: Some("subagent".into()),
                    status: told.status,
                    content: Vec::new(),
                    child: Some(session.clone()),
                    input: told.description.clone(),
                    cancel: told.cancel && told.status == ToolStatus::Running,
                    locations: Vec::new(),
                };
                let item_id = format!("s:{session}");
                // (Not `item` but for its first: it's the same row, kept in
                // its place.)
                if self.said.contains(&item_id) {
                    vec![Change::Item { id: item_id, item: tool }]
                } else {
                    self.said.insert(item_id.clone());
                    vec![self.item(item_id, tool)]
                }
            },
            E::Child { session, event } => {
                let child = self.children.entry(session.clone()).or_default();
                child
                    .changes(event)
                    .into_iter()
                    .map(|change| Change::Child {
                        session: session.clone(),
                        change: Box::new(change),
                    })
                    .collect()
            },
            E::State { state, stop } => vec![Change::State(match state.as_str() {
                "running" => Shown::Running,
                "requires_action" => Shown::NeedsYou,
                "idle" => Shown::Idle { stop: stop.clone() },
                _ => Shown::Unknown,
            })],
            E::SessionMessage { id, text, from } => {
                let item_id = format!("m:{id}");
                let from = Some(match from {
                    Some(_) => "its task".to_owned(),
                    None => "given".to_owned(),
                });
                if self.said.contains(&item_id) {
                    // (Its chunks: added to.)
                    return vec![Change::Chunk { id: item_id, text: text.clone() }];
                }
                self.said.insert(item_id.clone());
                vec![self.item(item_id, Item::User { text: text.clone(), from })]
            },
            E::Permission { id, title, options, session, command, .. } => {
                let from = session.as_ref().map(|s| self.subagent_title(s));
                let item_id = format!("p:{id}");
                let request = id.as_u64().unwrap_or(0);
                self.permissions.push((id.clone(), item_id.clone(), title.clone()));
                let options = options
                    .iter()
                    .map(|(id, label, kind)| artty_core::conversation::Choice {
                        id: id.clone(),
                        label: label.clone(),
                        kind: kind.clone(),
                    })
                    .collect();
                self.permission_details.insert(item_id.clone(), (from.clone(), command.clone()));
                let item = Item::Permission {
                    request,
                    title: title.clone(),
                    options,
                    decided: None,
                    from,
                    command: command.clone(),
                };
                vec![self.item(item_id, item), Change::State(Shown::NeedsYou)]
            },
            E::PermissionAnswered { id, kind, working, .. } => {
                let decided = kind.as_deref().unwrap_or("cancelled");
                let mut changes = self.permission_decided(Some(id), decided);
                if *working && self.permissions.is_empty() {
                    changes.push(Change::State(Shown::Running));
                }
                changes
            },
            E::TurnEnded { .. } => {
                vec![Change::State(Shown::Idle { stop: Some("end_turn".into()) })]
            },
            E::Interrupted { how } => {
                let mut changes = self.permission_decided(None, "cancelled");
                changes.push(Change::State(Shown::Idle { stop: Some(how.clone()) }));
                changes
            },
            E::Question { id, message, fields, url, session } => {
                let from = session.as_ref().map(|s| self.subagent_title(s));
                let item_id = format!("q:{id}");
                let item = Item::Question {
                    request: id.as_u64().unwrap_or(0),
                    message: message.clone(),
                    fields: fields.clone(),
                    url: url.clone(),
                    answered: None,
                    from,
                };
                self.questions.push((id.clone(), item_id.clone(), item.clone()));
                vec![self.item(item_id, item), Change::State(Shown::NeedsYou)]
            },
            E::QuestionAnswered { id, action, said } => {
                let Some(at) = self.questions.iter().position(|(q, _, _)| q == id) else {
                    return Vec::new();
                };
                let (_, item_id, mut item) = self.questions.remove(at);
                if let Item::Question { answered, .. } = &mut item {
                    *answered = Some((action.clone(), said.clone()));
                }
                // (A page opened: kept, till its work's done.)
                if action == "accept" && matches!(&item, Item::Question { url: Some(_), .. }) {
                    self.questions.push((id.clone(), item_id.clone(), item.clone()));
                }
                // (Not `item`: it changes one told before, not the last.)
                vec![Change::Item { id: item_id, item }]
            },
            E::Title(title) => vec![Change::Title(title.clone())],
            E::Options(options) => vec![Change::Options(options.clone())],
            E::Thought { id, text, whole } => {
                let item = match id {
                    Some(id) => format!("th:{id}"),
                    None => match &self.thought {
                        Some(thought) if self.last.as_ref() == Some(thought) => thought.clone(),
                        _ => self.id("th"),
                    },
                };
                self.thought = Some(item.clone());
                if !*whole && self.said.contains(&item) {
                    self.last = Some(item.clone());
                    vec![Change::Chunk { id: item, text: text.clone() }]
                } else {
                    self.said.insert(item.clone());
                    vec![self.item(item, Item::Thought { text: text.clone() })]
                }
            },
            E::Notice { severity, title, description } => {
                let text = match description {
                    Some(description) => format!("{title}\n{description}"),
                    None => title.clone(),
                };
                let id = self.id("n");
                vec![self.item(id, Item::Notice { text, severity: Some(severity.clone()) })]
            },
            E::Compaction { id, status, summary } => vec![self.item(
                format!("c:{id}"),
                Item::Compaction { status: status.clone(), summary: summary.clone() },
            )],
            E::Usage(usage) => vec![Change::Usage(usage.clone())],
            E::Account(account) => vec![Change::Account(account.clone())],
            E::Quota(quota) => vec![Change::Quota(quota.clone())],
            E::Background(background) => vec![Change::Background(background.clone())],
            E::Commands(commands) => vec![Change::Commands(commands.clone())],
            E::Replay(event) => self.changes(event),
            E::Replayed => vec![Change::Replayed],
        }
    }

    /// Tool call `id` as an item, what's told of it (and of its terminals)
    /// so far.
    fn tool_item(&mut self, id: &str) -> Change {
        let told = self.tools.get(id).cloned();
        let Some(told) = told else { return Change::Replayed };
        let running =
            matches!(told.status, ToolStatus::Pending | ToolStatus::Running | ToolStatus::Paused);
        let terminal_cancel = self
            .terminals
            .values()
            .any(|t| t.tool.as_deref() == Some(id) && t.cancel && t.exit.is_none());
        // (Its terminals' output as it is now, not as when it was first told.)
        let content = told
            .content
            .into_iter()
            .map(|content| match content {
                artty_core::conversation::ToolContent::Output { terminal, .. } => {
                    let shown = self.terminals.get(&terminal).cloned().unwrap_or_default();
                    artty_core::conversation::ToolContent::Output {
                        exit: shown.exit,
                        terminal,
                        text: shown.output,
                    }
                },
                content => content,
            })
            .collect();
        let tool = Item::Tool {
            title: told.title,
            kind: told.kind,
            status: told.status,
            content,
            child: None,
            input: told.input,
            cancel: running && (told.cancel || terminal_cancel),
            locations: told.locations,
        };
        self.item(format!("t:{id}"), tool)
    }

    /// What stopping tool call item `item` alone stops: the tool call (true)
    /// or its terminal (false), by id.
    pub fn cancel_target(&self, item: &str) -> Option<(bool, String)> {
        let id = item.strip_prefix("t:")?;
        let told = self.tools.get(id)?;
        if told.cancel {
            return Some((true, id.to_owned()));
        }
        self.terminals
            .iter()
            .find(|(_, t)| t.tool.as_deref() == Some(id) && t.cancel && t.exit.is_none())
            .map(|(terminal, _)| (false, terminal.clone()))
    }

    /// The permission request `id` (none: every one waiting) decided.
    fn permission_decided(&mut self, id: Option<&Value>, decided: &str) -> Vec<Change> {
        let (done, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.permissions)
            .into_iter()
            .partition(|(request, _, _)| id.is_none_or(|id| id == request));
        self.permissions = waiting;
        done.into_iter()
            .map(|(request, id, title)| {
                let (from, command) = self.permission_details.remove(&id).unwrap_or_default();
                let item = Item::Permission {
                    request: request.as_u64().unwrap_or(0),
                    title,
                    options: Vec::new(),
                    decided: Some(decided.to_owned()),
                    from,
                    command,
                };
                // (Not `item`: it changes one told before, not the last.)
                Change::Item { id, item }
            })
            .collect()
    }
}

/// A terminal's output as it's kept: its last part (see
/// `conversation::OUTPUT_KEPT`).
fn kept(mut output: String) -> String {
    let most = artty_core::conversation::OUTPUT_KEPT;
    if output.len() > most {
        let mut cut = output.len() - most;
        while !output.is_char_boundary(cut) {
            cut += 1;
        }
        output.drain(..cut);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;

    /// A tool call's later updates leave out what they don't change (a
    /// replay's especially): what's told keeps it.
    #[test]
    fn tool_updates_merge() {
        let mut told = Told::default();
        told.changes(&Event::Tool {
            id: "t1".into(),
            title: "Read a.rs".into(),
            kind: Some("read".into()),
            status: Some("pending".into()),
            input: Some("a.rs".into()),
            content: None,
            cancel: None,
            locations: None,
        });
        let changes = told.changes(&Event::Tool {
            id: "t1".into(),
            title: String::new(),
            kind: None,
            status: Some("completed".into()),
            input: None,
            content: None,
            cancel: None,
            locations: None,
        });
        let tool = Item::Tool {
            title: "Read a.rs".into(),
            kind: Some("read".into()),
            status: ToolStatus::Done,
            content: Vec::new(),
            child: None,
            input: Some("a.rs".into()),
            cancel: false,
            locations: Vec::new(),
        };
        assert_eq!(changes, [Change::Item { id: "t:t1".into(), item: tool }]);
    }

    /// A terminal's output goes to the tool call that shows it, though it's
    /// told of first; Stop stops it while it runs.
    #[test]
    fn a_terminal_in_its_tool_call() {
        use artty_core::conversation::ToolContent;
        let mut told = Told::default();
        told.changes(&Event::TerminalChunk { id: "term".into(), text: "early ".into() });
        let changes = told.changes(&Event::Tool {
            id: "t1".into(),
            title: "make".into(),
            kind: Some("execute".into()),
            status: Some("in_progress".into()),
            input: Some("make".into()),
            content: Some(vec![crate::Piece::Terminal("term".into())]),
            cancel: None,
            locations: None,
        });
        let Change::Item { item: Item::Tool { content, cancel: false, .. }, .. } = &changes[0]
        else {
            panic!("{changes:?}")
        };
        assert_eq!(
            content,
            &[ToolContent::Output { exit: None, terminal: "term".into(), text: "early ".into() }]
        );
        let changes =
            told.changes(&Event::TerminalChunk { id: "term".into(), text: "late".into() });
        assert_eq!(
            changes,
            [Change::Output {
                id: "t:t1".into(),
                terminal: "term".into(),
                text: "late".into(),
                whole: false,
                exit: None,
            }]
        );
        // Stoppable: its terminal is.
        let changes = told.changes(&Event::Terminal {
            id: "term".into(),
            command: None,
            output: None,
            cancel: Some(true),
            exit: None,
        });
        assert!(matches!(
            &changes[..],
            [Change::Item { item: Item::Tool { cancel: true, .. }, .. }]
        ));
        assert_eq!(told.cancel_target("t:t1"), Some((false, "term".into())));
        // Told again (done), it keeps what its terminal showed.
        let changes = told.changes(&Event::Tool {
            id: "t1".into(),
            title: String::new(),
            kind: None,
            status: Some("completed".into()),
            input: None,
            content: None,
            cancel: None,
            locations: None,
        });
        let Change::Item { item: Item::Tool { content, .. }, .. } = &changes[0] else { panic!() };
        assert_eq!(
            content,
            &[ToolContent::Output {
                exit: None,
                terminal: "term".into(),
                text: "early late".into()
            }]
        );
    }

    /// Chunks of the agent's messages go to their message, by its id, though
    /// others come between.
    #[test]
    fn chunks_by_their_message() {
        let mut told = Told::default();
        let chunk = |id: &str, text: &str, new_message| Event::Chunk {
            id: Some(id.into()),
            text: text.into(),
            new_message,
        };
        told.changes(&chunk("m1", "one", true));
        told.changes(&chunk("m2", "two", true));
        let changes = told.changes(&chunk("m1", " more", true));
        assert_eq!(changes, [Change::Chunk { id: "a:m1".into(), text: " more".into() }]);
    }
}
