//! Conversation panes (`acp-in-server`): an agent run through its Agent
//! Client Protocol adapter by the server itself, not by `artty acp` in a
//! terminal. The pane's terminal has no PTY here ([`Session::remote`]); its
//! program is a thread of the server's running `artty_acp::tab`, as `artty
//! acp` does, drawing the conversation into the terminal and reading its
//! keys from it, and reporting to the server on its socket as `artty acp`
//! does. The adapter is the server's child, in a process group of its own.
//!
//! ^T runs the agent's terminal UI on a PTY of its own, its output drawn
//! into the pane and the pane's keys sent to it, till it ends.
//!
//! The pane's program ends when the conversation is quit (^D), when its
//! adapter fails (once that's been read), and when the pane is closed or put
//! to sleep ([`Session::on_end`]).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use artty_acp::tab::{self, HOST_ENV, Input, Options, Screen};
use artty_core::layout::PaneId;
use artty_core::vt::event::Event;
use artty_core::{Session, SessionOptions, TerminalSize, Theme};

/// `argv`'s arguments to `artty acp`, if it runs `artty acp` (as `artty new
/// --agent claude-acp` and the resume command `artty acp claude --resume
/// ID` do). The server's own copy runs it too (`server-bin/artty-server-N`,
/// off the Mac app: the server names itself so in the commands it makes).
pub fn acp_args(argv: &[String]) -> Option<&[String]> {
    let program = Path::new(argv.first()?).file_name()?.to_str()?;
    let artty = program == "artty" || program.starts_with("artty-server-");
    (artty && argv.get(1)? == "acp").then(|| &argv[2..])
}

/// A command line's words: split at spaces, quotes (`'…'`, `"…"`) kept
/// together, as a shell would for a plain command.
pub fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    word.get_or_insert_with(String::new).push(next);
                }
            },
            (Some(_), c) => word.get_or_insert_with(String::new).push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            },
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.get_or_insert_with(String::new).push(next);
                }
            },
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            (None, c) => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word);
    words
}

/// What starting one takes beyond the terminal's options.
pub struct Start<'a> {
    pub id: PaneId,
    /// `artty acp`'s arguments.
    pub args: &'a [String],
    pub cwd: Option<PathBuf>,
    /// The pane's environment (its id, the socket, PATH with `artty`).
    pub env: Vec<(String, String)>,
    /// The adapters (`acp`).
    pub adapters: &'a std::collections::BTreeMap<String, String>,
    pub socket: &'a Path,
    /// Where `artty` is, for the agent (first on its PATH).
    pub cli_dir: Option<&'a Path>,
    /// Where its conversation goes as data.
    pub updates: tab::Updates,
    /// The protocol version to ask for (`acp-version`).
    pub version: u8,
}

/// What the server keeps of a conversation pane, to hand it over.
#[derive(Clone)]
pub struct Handle {
    events: Sender<Input>,
    group: Arc<AtomicI32>,
    pub cwd: PathBuf,
}

impl Handle {
    /// Its conversation stopped where it can be carried on from (see
    /// `Input::Freeze`); none if it can't be now.
    pub fn freeze(&self) -> Option<tab::State> {
        let (reply, state) = mpsc::channel();
        self.events.send(Input::Freeze(reply)).ok()?;
        state.recv_timeout(std::time::Duration::from_secs(3)).ok().flatten()
    }

    /// What an app asked of its conversation.
    pub fn input(&self, input: artty_core::conversation::Input) {
        let _ = self.events.send(Input::App(input));
    }

    /// Carry on after `freeze` (the hand-over called off).
    pub fn thaw(&self) {
        let _ = self.events.send(Input::Thaw);
    }

    /// Its adapter's process group (0: none).
    pub fn group(&self) -> i32 {
        self.group.load(Ordering::SeqCst)
    }
}

/// How its conversation begins.
// (One made per pane: its size doesn't matter.)
#[allow(clippy::large_enum_variant)]
enum Begin {
    New { agent: String, adapter: String, setup: artty_acp::Setup, env: Vec<(String, String)> },
    Handed(Box<tab::State>),
}

/// A conversation pane's terminal, its program started.
pub fn start(
    start: Start,
    options: SessionOptions,
    size: TerminalSize,
    theme: Arc<Theme>,
    sink: Arc<dyn Fn(PaneId, Event) + Send + Sync>,
) -> Result<(Session, Handle), String> {
    let Some((agent, mut setup)) = tab::parse(start.args)? else {
        return Err("acp: --help isn't a conversation".into());
    };
    let adapter = start
        .adapters
        .get(&agent)
        .cloned()
        .ok_or_else(|| format!("acp: no adapter for {agent} (the acp.{agent} setting)"))?;
    let cwd = start
        .cwd
        .filter(|dir| dir.is_dir())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"));
    setup.cwd = cwd.display().to_string();
    setup.version = start.version;
    // (Shown and answered in the app's conversation view.)
    setup.questions = true;
    // What a terminal gives its programs, as a PTY pane's are given it.
    let mut env = start.env;
    env.extend([
        ("TERM".to_owned(), "xterm-256color".to_owned()),
        ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ("TERM_PROGRAM".to_owned(), "artty".to_owned()),
    ]);
    if let Some((name, locale)) = artty_core::pane_locale() {
        env.push((name.to_owned(), locale));
    }
    // (The agent installed here, not the adapter's own copy, if it is.)
    let set = |name: &str| env.iter().any(|(n, _)| n == name) || std::env::var_os(name).is_some();
    if let Some(var) = artty_core::launch::adapter_env(&agent, set, artty_core::find_program) {
        env.push(var);
    }
    let begin = Begin::New { agent, adapter, setup, env };
    let opened = Open {
        id: start.id,
        cwd,
        socket: start.socket,
        cli_dir: start.cli_dir,
        updates: start.updates,
    };
    open(opened, begin, options, size, theme, sink)
}

/// A conversation pane an earlier build handed over (`Handle::freeze`): its
/// terminal as it was (`options.snapshot`), its conversation carried on.
pub fn adopt(
    handed: Adopt,
    options: SessionOptions,
    size: TerminalSize,
    theme: Arc<Theme>,
    sink: Arc<dyn Fn(PaneId, Event) + Send + Sync>,
) -> Result<(Session, Handle), String> {
    let Adopt { id, state, cwd, socket, updates } = handed;
    let opened = Open { id, cwd, socket, cli_dir: None, updates };
    open(opened, Begin::Handed(Box::new(state)), options, size, theme, sink)
}

/// What [`adopt`] carries on with.
pub struct Adopt<'a> {
    pub id: PaneId,
    pub state: tab::State,
    pub cwd: PathBuf,
    pub socket: &'a Path,
    pub updates: tab::Updates,
}

struct Open<'a> {
    id: PaneId,
    cwd: PathBuf,
    socket: &'a Path,
    cli_dir: Option<&'a Path>,
    updates: tab::Updates,
}

fn open(
    opened: Open,
    begin: Begin,
    options: SessionOptions,
    size: TerminalSize,
    theme: Arc<Theme>,
    sink: Arc<dyn Fn(PaneId, Event) + Send + Sync>,
) -> Result<(Session, Handle), String> {
    let Open { id, cwd, socket, cli_dir, updates } = opened;
    let shown = Arc::new(Mutex::new((size.columns, size.lines)));
    // The agent's terminal UI, while it has the pane (^T): its PTY, and its
    // process (its session's leader).
    let ui: Arc<Mutex<Option<File>>> = Arc::new(Mutex::new(None));
    let ui_pid: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
    let resize = {
        let (shown, ui) = (shown.clone(), ui.clone());
        Box::new(move |size: TerminalSize| {
            let (columns, lines) = (size.columns, size.lines);
            *shown.lock().unwrap() = (columns, lines);
            if let Some(pty) = ui.lock().unwrap().as_ref() {
                set_size(pty, columns, lines);
            }
        })
    };
    let (mut session, ends) = Session::remote(id, options, size, theme, sink, resize)
        .map_err(|err| format!("failed to start: {err}"))?;
    let (events, rx) = mpsc::channel();
    let quit = Mutex::new(events.clone());
    let hang_up = ui_pid.clone();
    let group = Arc::new(AtomicI32::new(0));
    let adapter_group = group.clone();
    session.on_end(Box::new(move || {
        let _ = quit.lock().unwrap().send(Input::Quit);
        // Its adapter told to end now, not only once the conversation's
        // thread gets to it: the server may be about to exit (its last pane
        // closed), and nothing else would end what the adapter started.
        let group = adapter_group.load(Ordering::SeqCst);
        if group > 0 {
            // SAFETY: plain syscall, on the adapter's own group.
            unsafe { libc::killpg(group, libc::SIGTERM) };
        }
        // The terminal UI, if it has the pane: hung up, as a terminal
        // closing would.
        hang_up_ui(&hang_up);
    }));
    let cli_dir = cli_dir.map(Path::to_path_buf);
    let log = std::env::temp_dir().join(format!("artty-acp-{}-{id}.log", std::process::id()));
    let artty = Some((socket.to_path_buf(), id));
    let keys = ends.stream.try_clone().map_err(|err| err.to_string())?;
    read_keys(keys, events.clone(), ui.clone());
    let handle = Handle { events: events.clone(), group: group.clone(), cwd: cwd.clone() };
    std::thread::Builder::new()
        .name(format!("conversation {id}"))
        .spawn(move || {
            let ended = ends.ended;
            let mut screen = PaneScreen { stream: ends.stream, ui, ui_pid, shown, cwd };
            let ran = match begin {
                Begin::New { agent, adapter, setup, env } => {
                    // (The login shell's PATH may take a shell's start to
                    // learn: here, not on the server's loop.)
                    let path = match &cli_dir {
                        Some(dir) => format!("{}:{}", dir.display(), artty_core::tool_path()),
                        None => artty_core::tool_path().to_owned(),
                    };
                    let options = Options {
                        agent,
                        adapter,
                        setup,
                        env,
                        path,
                        log,
                        own_group: true,
                        // This `artty` leads the adapter's group: it ends it
                        // if the server crashes.
                        guard: std::env::current_exe().ok(),
                        group: Some(group),
                        artty,
                        updates: Some(updates),
                    };
                    screen.write(cwd_report(&screen.cwd).as_bytes());
                    tab::run(options, &mut screen, events, &rx)
                },
                Begin::Handed(state) => {
                    tab::resume(*state, &mut screen, Some(group), artty, Some(updates), events, &rx)
                },
            };
            if let Err(err) = ran {
                screen.write(format!("\x1b[31m{err}\x1b[0m\r\n").as_bytes());
                log::warn!("pane {id}: {err}");
            }
            // Its program ended: the pane's terminal sees it.
            drop(ended);
        })
        .map_err(|err| err.to_string())?;
    Ok((session, handle))
}

/// Hang up the terminal UI running in `pid`'s session, if one is.
fn hang_up_ui(pid: &Mutex<Option<i32>>) {
    if let Some(pid) = *pid.lock().unwrap() {
        // SAFETY: plain syscall, on the session it leads (`setsid`).
        unsafe { libc::killpg(pid, libc::SIGHUP) };
    }
}

/// Its directory, told to its terminal (OSC 7), as a shell tells it.
fn cwd_report(cwd: &Path) -> String {
    format!("\x1b]7;file://localhost{}\x07", cwd.display())
}

/// The pane's keys: the conversation's, or the terminal UI's while it has
/// the pane.
fn read_keys(mut stream: UnixStream, events: Sender<Input>, ui: Arc<Mutex<Option<File>>>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if let Some(pty) = ui.lock().unwrap().as_mut() {
                        let _ = pty.write_all(&buf[..n]);
                    } else if events.send(Input::Keys(buf[..n].to_vec())).is_err() {
                        return;
                    }
                },
            }
        }
    });
}

fn set_size(pty: &File, columns: u16, lines: u16) {
    use std::os::fd::AsRawFd;
    let size = libc::winsize { ws_row: lines, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: TIOCSWINSZ with a valid winsize, on a PTY we hold.
    unsafe { libc::ioctl(pty.as_raw_fd(), libc::TIOCSWINSZ, &size) };
}

struct PaneScreen {
    stream: UnixStream,
    ui: Arc<Mutex<Option<File>>>,
    ui_pid: Arc<Mutex<Option<i32>>>,
    shown: Arc<Mutex<(u16, u16)>>,
    cwd: PathBuf,
}

impl Screen for PaneScreen {
    fn write(&mut self, bytes: &[u8]) {
        let _ = self.stream.write_all(bytes);
    }

    fn terminal_ui(&mut self, command: &[String], env: &[(String, String)]) -> Result<(), String> {
        let (columns, lines) = *self.shown.lock().unwrap();
        let size = libc::winsize { ws_row: lines, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
        let (mut leader, mut follower) = (-1, -1);
        // SAFETY: openpty with out-pointers to two ints and a valid winsize.
        let opened = unsafe {
            libc::openpty(
                &mut leader,
                &mut follower,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &size as *const _ as *mut _,
            )
        };
        if opened != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: both just opened, and ours alone.
        let (leader, follower) =
            unsafe { (File::from_raw_fd(leader), OwnedFd::from_raw_fd(follower)) };
        let io = |fd: &OwnedFd| fd.try_clone().map(Stdio::from).map_err(|err| err.to_string());
        let mut command_line = Command::new(&command[0]);
        command_line
            .args(&command[1..])
            .envs(env.iter().map(|(k, v)| (k, v)))
            .env_remove(HOST_ENV)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "artty")
            .current_dir(&self.cwd)
            .stdin(io(&follower)?)
            .stdout(io(&follower)?)
            .stderr(io(&follower)?);
        // SAFETY: only async-signal-safe calls, in the child before exec:
        // a session of its own, with the PTY as its terminal.
        unsafe {
            command_line.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }
        let mut child = command_line.spawn().map_err(|err| err.to_string())?;
        *self.ui_pid.lock().unwrap() = Some(child.id() as i32);
        drop(follower);
        *self.ui.lock().unwrap() = Some(leader.try_clone().map_err(|err| err.to_string())?);
        let mut reader = leader;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                // (EIO once it's gone, on macOS.)
                Ok(0) | Err(_) => break,
                Ok(n) => self.write(&buf[..n]),
            }
        }
        *self.ui.lock().unwrap() = None;
        let _ = child.wait();
        *self.ui_pid.lock().unwrap() = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_words() {
        assert_eq!(
            words("artty acp claude --resume abc"),
            ["artty", "acp", "claude", "--resume", "abc"]
        );
        assert_eq!(
            words("'/a b/artty' acp claude --resume x"),
            ["/a b/artty", "acp", "claude", "--resume", "x"]
        );
        assert_eq!(words(r#"say "it's" a\ b ''"#), ["say", "it's", "a b", ""]);
    }

    /// ^T: the terminal UI on a PTY of its own, its output on the pane's
    /// terminal, the pane's keys its.
    #[test]
    fn a_terminal_ui_bridged() {
        let (terminal, theirs) = UnixStream::pair().unwrap();
        let ui = Arc::new(Mutex::new(None));
        let (events, _rx) = mpsc::channel();
        read_keys(theirs.try_clone().unwrap(), events, ui.clone());
        let mut screen = PaneScreen {
            stream: theirs,
            ui: ui.clone(),
            ui_pid: Arc::new(Mutex::new(None)),
            shown: Arc::new(Mutex::new((80, 24))),
            cwd: PathBuf::from("/"),
        };
        let ran = std::thread::spawn(move || {
            let command = ["sh", "-c", "printf 'ready '; read x; printf \"got:$x \"; tty"];
            let command: Vec<String> = command.iter().map(|s| s.to_string()).collect();
            screen.terminal_ui(&command, &[])
        });
        let mut shown = String::new();
        let mut read_till = |text: &str, terminal: &mut UnixStream| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            terminal.set_read_timeout(Some(std::time::Duration::from_millis(100))).unwrap();
            let mut buf = [0u8; 1024];
            while !shown.contains(text) {
                assert!(std::time::Instant::now() < deadline, "no {text:?} in {shown:?}");
                if let Ok(n) = terminal.read(&mut buf) {
                    shown.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
        };
        let mut terminal = terminal;
        read_till("ready", &mut terminal);
        terminal.write_all(b"abc\r").unwrap();
        read_till("got:abc", &mut terminal);
        // Its own terminal: a PTY.
        read_till("/dev/tty", &mut terminal);
        assert_eq!(ran.join().unwrap(), Ok(()));
        assert!(ui.lock().unwrap().is_none(), "keys are the conversation's again");
    }

    /// Its pane closed while it runs: hung up, it ends.
    #[test]
    fn a_terminal_ui_hung_up() {
        let (_terminal, theirs) = UnixStream::pair().unwrap();
        let pid = Arc::new(Mutex::new(None));
        let mut screen = PaneScreen {
            stream: theirs,
            ui: Arc::new(Mutex::new(None)),
            ui_pid: pid.clone(),
            shown: Arc::new(Mutex::new((80, 24))),
            cwd: PathBuf::from("/"),
        };
        let (done, ended) = mpsc::channel();
        std::thread::spawn(move || {
            let command: Vec<String> = ["sleep", "600"].iter().map(|s| s.to_string()).collect();
            let _ = done.send(screen.terminal_ui(&command, &[]));
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while pid.lock().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "it didn't start");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        hang_up_ui(&pid);
        let ran = ended.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(ran, Ok(Ok(())), "it went on running");
    }

    #[test]
    fn artty_acp_known() {
        let argv = words("/usr/local/bin/artty acp claude --fork x");
        assert_eq!(acp_args(&argv), Some(&argv[2..]));
        assert_eq!(acp_args(&words("claude --resume x")), None);
        assert_eq!(acp_args(&words("artty new")), None);
        // The server's own copy (a server not in the Mac app's bundle).
        assert_eq!(
            acp_args(&words("/x/server-bin/artty-server-17971 acp claude")),
            Some(&words("claude")[..])
        );
        assert_eq!(acp_args(&words("/x/artty-servers acp claude")), None);
    }
}
