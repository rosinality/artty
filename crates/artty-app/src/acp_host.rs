//! `artty acp AGENT [--resume ID | --fork ID]`: an agent run without its terminal UI,
//! through its Agent Client Protocol adapter (JSON-RPC over the adapter's
//! stdin and stdout), in a tab of its own. What the agent does comes as
//! data: its messages, its tools' use, its permission requests, a turn's
//! end (or its being cancelled). This tells the artty server what the
//! agent's hooks would (`artty status --hook`), so asks, threads, edits and
//! permission requests work as for any agent; the agent's own hooks are
//! told to keep quiet (`ARTTY_ACP_HOST`), so nothing is said twice.
//!
//! The tab shows the conversation and takes a message typed there (or an
//! ask, typed in as a paste). Esc interrupts; ^T hands the conversation to
//! the agent's terminal UI (`claude --resume`) in the same tab, and back
//! once that's quit: one of the two at a time, never both.
//!
//! What the adapter's messages mean is `artty_acp::Conversation`'s; this is
//! the tab: keys in, the conversation drawn, what happens told to artty.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use artty_acp::{Adapter, Conversation, Phase, Setup};
use artty_core::control::{AgentState, Decision, HookEvent, Request, Response};
use serde_json::Value;

/// Set for the adapter (and so the agent): its hooks don't report to artty,
/// this does.
pub const HOST_ENV: &str = "ARTTY_ACP_HOST";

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

enum Event {
    /// A message from the adapter (of this start: see `Host::started`).
    Rpc(u64, Value),
    /// The adapter exited (or closed its output).
    AdapterGone(u64),
    Keys(Vec<u8>),
    /// A permission request (the adapter's request id) put to artty, decided
    /// there, or not (`None`: dismissed, expired, artty not running).
    Decided(Value, Option<Decision>),
}

/// The terminal, raw while this runs (restored when dropped).
struct Raw(Option<libc::termios>);

impl Raw {
    fn on() -> Self {
        // SAFETY: tcgetattr/tcsetattr on stdin with a valid termios.
        unsafe {
            let mut old: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut old) != 0 {
                return Self(None);
            }
            let mut raw = old;
            libc::cfmakeraw(&mut raw);
            // (Output as usual: \n is a new line.)
            raw.c_oflag |= libc::OPOST;
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            // Pastes (and asks) come bracketed.
            print!("\x1b[?2004h");
            let _ = std::io::stdout().flush();
            Self(Some(old))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(old) = self.0 {
            print!("\x1b[?2004l");
            let _ = std::io::stdout().flush();
            // SAFETY: restoring the attributes read in `on`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &old) };
        }
    }
}

/// Keys typed, read off the main loop (paused while the agent's terminal UI
/// has the tab).
fn read_keys(events: Sender<Event>, paused: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            if paused.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let mut fds = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
            // SAFETY: one valid pollfd.
            let ready = unsafe { libc::poll(&mut fds, 1, 100) };
            if ready <= 0 || paused.load(Ordering::SeqCst) {
                continue;
            }
            match std::io::stdin().read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if events.send(Event::Keys(buf[..n].to_vec())).is_err() {
                        return;
                    }
                },
            }
        }
    });
}

/// What's told to the artty server, in order, off the main loop.
fn reporter() -> Option<Sender<Request>> {
    let tab = crate::cli::own_tab()?;
    let (tx, rx) = mpsc::channel::<Request>();
    std::thread::spawn(move || {
        for mut request in rx {
            if let Request::Status { tab: t, .. } = &mut request {
                *t = Some(tab);
            }
            let _ = crate::cli::send(&request, Some(Duration::from_secs(10)));
        }
    });
    Some(tx)
}

struct Host {
    agent: String,
    command: String,
    events: Sender<Event>,
    adapter: Option<Adapter>,
    /// How many times the adapter's been started (each hand-over back):
    /// what an earlier one said is stale.
    started: u64,
    conversation: Conversation,
    report: Option<Sender<Request>>,
    /// The message being typed, and a paste coming in.
    input: String,
    paste: Option<Vec<u8>>,
    /// What a read ended in the middle of (an escape, a paste's end).
    partial: Vec<u8>,
    /// What of the reply isn't shown yet (a line at a time).
    unshown: String,
    /// The connection a permission request waiting is put to artty on
    /// (closed when it's answered here).
    asked: Option<UnixStream>,
    paused: Arc<AtomicBool>,
    quit: bool,
    /// The adapter failed (the tab's kept open to say why).
    failed: bool,
}

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut agent = "claude".to_owned();
    let cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
    let mut setup = Setup { cwd, ..Setup::default() };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--resume" => {
                setup.resume = Some(rest.next().ok_or("--resume: which conversation?")?.clone())
            },
            "--fork" => {
                setup.fork = Some(rest.next().ok_or("--fork: which conversation?")?.clone())
            },
            "--model" => setup.model = Some(rest.next().ok_or("--model: which?")?.clone()),
            "--mode" => setup.mode = Some(rest.next().ok_or("--mode: which?")?.clone()),
            "-h" | "--help" => {
                println!(
                    "artty acp [AGENT] [--resume ID | --fork ID] [--model M] [--mode MODE]\n  runs AGENT \
                     (claude) through its Agent Client Protocol adapter, in this tab (--fork: on \
                     a copy of conversation ID):\n  Enter sends, Esc \
                     interrupts, ^T opens the conversation in its terminal UI, ^D quits.\n  The \
                     adapter's command is the `acp` setting (acp.AGENT)."
                );
                return Ok(0);
            },
            name if !name.starts_with('-') => agent = name.to_owned(),
            other => return Err(format!("acp: unknown option {other}")),
        }
    }
    if setup.resume.is_some() && setup.fork.is_some() {
        return Err("acp: --resume or --fork, not both".into());
    }
    let (config, _) = artty_core::Config::load();
    let command = config
        .acp
        .get(&agent)
        .cloned()
        .ok_or_else(|| format!("acp: no adapter for {agent} (the acp.{agent} setting)"))?;
    let (events, rx) = mpsc::channel();
    let paused = Arc::new(AtomicBool::new(false));
    let _raw = Raw::on();
    read_keys(events.clone(), paused.clone());
    let mut host = Host {
        agent,
        command,
        events,
        adapter: None,
        started: 0,
        conversation: Conversation::new(setup),
        report: reporter(),
        input: String::new(),
        paste: None,
        partial: Vec::new(),
        unshown: String::new(),
        asked: None,
        paused,
        quit: false,
        failed: false,
    };
    host.start()?;
    host.main(&rx);
    if let Some(adapter) = host.adapter.take() {
        adapter.stop();
    }
    let log = log_path();
    if host.failed {
        // Kept open, to be read.
        let tail = std::fs::read_to_string(&log).unwrap_or_default();
        let lines: Vec<&str> = tail.lines().collect();
        for line in &lines[lines.len().saturating_sub(15)..] {
            host.say(&format!("\x1b[2m{line}\x1b[0m"));
        }
        host.say(&format!(
            "\x1b[2m(the adapter's log: {}) · a key closes this\x1b[0m",
            log.display()
        ));
        host.status(AgentState::Idle, None, Some(hook("SessionEnd")));
        while let Ok(event) = rx.recv() {
            if matches!(event, Event::Keys(_)) {
                break;
            }
        }
    } else {
        let _ = std::fs::remove_file(&log);
    }
    host.status(AgentState::Idle, None, Some(hook("SessionEnd")));
    // (Let the reporter finish.)
    drop(host.report.take());
    std::thread::sleep(Duration::from_millis(200));
    print!("\r\n");
    Ok(0)
}

/// Where the adapter's own messages go (not into the tab).
fn log_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("artty-acp-{}.log", std::process::id()))
}

fn hook(event: &str) -> HookEvent {
    HookEvent { event: event.to_owned(), ..Default::default() }
}

impl Host {
    fn start(&mut self) -> Result<(), String> {
        self.started += 1;
        let (events, started) = (self.events.clone(), self.started);
        let adapter = Adapter::start(
            &self.command,
            // The login shell's PATH (an adapter run by npx, node from a
            // version manager): the app, started from the Dock, has only
            // macOS's.
            &[(HOST_ENV, "1"), ("PATH", artty_core::tool_path())],
            Some(&log_path()),
            move |message| {
                let event = match message {
                    Some(message) => Event::Rpc(started, message),
                    None => Event::AdapterGone(started),
                };
                events.send(event).is_ok()
            },
        )?;
        self.adapter = Some(adapter);
        self.conversation.start();
        self.flush();
        self.say(&format!("\x1b[2mstarting {} …\x1b[0m", self.agent));
        Ok(())
    }

    fn main(&mut self, rx: &Receiver<Event>) {
        while !self.quit {
            let Ok(event) = rx.recv() else { break };
            match event {
                Event::Rpc(started, _) | Event::AdapterGone(started) if started != self.started => {
                },
                Event::Rpc(_, message) => {
                    self.conversation.receive(&message);
                    self.flush();
                },
                Event::AdapterGone(_) => {
                    if self.adapter.is_some() {
                        self.say("\x1b[31mthe agent's adapter exited\x1b[0m");
                        self.conversation.adapter_gone();
                        self.flush();
                        if let Some(adapter) = self.adapter.take() {
                            adapter.stop();
                        }
                        self.failed = true;
                        self.quit = true;
                    }
                },
                Event::Keys(keys) => self.keys(&keys),
                Event::Decided(id, decision) => self.decided(id, decision),
            }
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

    fn happened(&mut self, event: artty_acp::Event) {
        use artty_acp::Event as E;
        match event {
            E::Error { what, text } => self.say(&format!("\x1b[31m{what}: {text}\x1b[0m")),
            E::Failed => {
                self.failed = true;
                self.quit = true;
            },
            E::Ready { session, resumed } => {
                let source = if resumed { "resume" } else { "startup" };
                self.status(
                    AgentState::Idle,
                    None,
                    Some(HookEvent { source: Some(source.into()), ..hook("SessionStart") }),
                );
                self.say(&format!(
                    "\x1b[2m{} · conversation {} · Enter sends · Esc interrupts · ^T opens it in \
                     its terminal UI · ^D quits\x1b[0m",
                    self.agent,
                    session.as_deref().unwrap_or("?")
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
            E::Chunk { text, new_message } => {
                if new_message {
                    self.show_reply(true);
                }
                self.unshown.push_str(&text);
                self.show_reply(false);
            },
            E::Doing(doing) => self.status(AgentState::Working, Some(doing), None),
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
            E::Permission { id, title, tool_name, tool_input } => {
                self.show_reply(true);
                self.say(&format!(
                    "\x1b[33m? {title}: allow? y / n (or in artty, beside this tab)\x1b[0m"
                ));
                self.asked = self.put_to_artty(id, tool_name, tool_input);
                self.status(AgentState::Waiting, Some(format!("Approve {title}?")), None);
            },
            E::PermissionAnswered { title, kind, working } => {
                if let Some(stream) = self.asked.take() {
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
                self.asked = None;
                self.status(
                    AgentState::Idle,
                    None,
                    Some(HookEvent { reply: Some(how), ..hook("Interrupt") }),
                );
            },
            E::Title(title) => {
                print!("\x1b]0;{title}\x07");
                let _ = std::io::stdout().flush();
            },
        }
        self.prompt_line();
    }

    // --- What's shown -----------------------------------------------------

    /// A line above the one being typed.
    fn say(&mut self, line: &str) {
        let mut out = std::io::stdout();
        let _ = write!(out, "\r\x1b[2K{}\r\n", line.replace('\n', "\r\n"));
        self.prompt_line();
    }

    fn prompt_line(&self) {
        let mut out = std::io::stdout();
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
        let _ = write!(out, "\r\x1b[2K{mark}{shown}{doing}");
        let _ = out.flush();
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

    fn status(&self, state: AgentState, message: Option<String>, hook: Option<HookEvent>) {
        let Some(report) = &self.report else { return };
        let _ = report.send(Request::Status {
            tab: None,
            state,
            message,
            agent_session: self.conversation.session().map(str::to_owned),
            agent: Some(reported_name(&self.agent)),
            hook,
        });
    }

    /// A permission request put to artty, on a connection of its own: its
    /// decision comes back as `Event::Decided`.
    fn put_to_artty(&self, id: Value, tool_name: String, tool_input: Value) -> Option<UnixStream> {
        self.report.as_ref()?;
        let path = crate::cli::socket().ok()?;
        let stream = UnixStream::connect(path).ok()?;
        let request = Request::Approve {
            tab: crate::cli::own_tab(),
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
            let _ = events.send(Event::Decided(id, decision));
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

    fn cancel(&mut self) {
        self.conversation.cancel();
        self.flush();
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

    /// ^T: the conversation to the agent's terminal UI in this tab, and
    /// back here once that's quit.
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
        if let Some(adapter) = self.adapter.take() {
            adapter.stop();
        }
        self.paused.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(150));
        let mut ran = {
            // (Its own terminal modes, and its own hooks report.)
            let _cooked = Cooked::now();
            Command::new(&command[0]).args(&command[1..]).env_remove(HOST_ENV).status()
        };
        self.paused.store(false, Ordering::SeqCst);
        if let Err(err) = &mut ran {
            self.say(&format!("\x1b[31m{}: {err}\x1b[0m", command[0]));
        }
        self.say(&format!("\x1b[2mback from {} …\x1b[0m", command[0]));
        if let Some(title) = self.conversation.title() {
            print!("\x1b]0;{title}\x07");
        }
        if let Err(err) = self.start() {
            self.say(&format!("\x1b[31m{err}\x1b[0m"));
            self.failed = true;
            self.quit = true;
        }
    }
}

/// The terminal as it was before `artty acp` (for the agent's terminal UI),
/// raw again when dropped.
struct Cooked(Option<libc::termios>);

impl Cooked {
    fn now() -> Self {
        // SAFETY: tcgetattr on stdin with a valid termios.
        unsafe {
            let mut raw: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut raw) != 0 {
                return Self(None);
            }
            let mut cooked = raw;
            cooked.c_lflag |= libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN;
            cooked.c_iflag |= libc::ICRNL | libc::IXON;
            libc::tcsetattr(0, libc::TCSANOW, &cooked);
            print!("\x1b[?2004l\r\n");
            let _ = std::io::stdout().flush();
            Self(Some(raw))
        }
    }
}

impl Drop for Cooked {
    fn drop(&mut self) {
        if let Some(raw) = self.0 {
            // SAFETY: restoring the attributes read in `now`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) };
            print!("\x1b[?2004h");
            let _ = std::io::stdout().flush();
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
