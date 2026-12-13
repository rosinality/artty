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
//! All that is `artty_acp::tab`'s, which the server runs too (a pane of its
//! own, `acp-in-server`); this is the terminal it runs on here: this
//! process's, raw, its keys read from stdin.

use std::io::{Read, Write};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use artty_acp::tab::{self, Input, Options, Screen};

pub use artty_acp::tab::HOST_ENV;

pub fn run(args: &[String]) -> Result<i32, String> {
    let Some((agent, mut setup)) = tab::parse(args)? else {
        println!("{}", tab::HELP);
        return Ok(0);
    };
    setup.cwd = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
    let (config, _) = artty_core::Config::load();
    setup.version = config.acp_version;
    let adapter = config
        .acp
        .get(&agent)
        .cloned()
        .ok_or_else(|| format!("acp: no adapter for {agent} (the acp.{agent} setting)"))?;
    let artty = crate::cli::own_tab().and_then(|tab| Some((crate::cli::socket().ok()?, tab)));
    let env = artty_core::launch::adapter_env(
        &agent,
        |name| std::env::var_os(name).is_some(),
        artty_core::find_program,
    )
    .into_iter()
    .collect();
    let options = Options {
        agent,
        adapter,
        setup,
        // (Its own environment is the pane's: the adapter inherits it; and
        // the agent installed here, not the adapter's own copy, if it is.)
        env,
        // The login shell's PATH (an adapter run by npx, node from a version
        // manager): the app, started from the Dock, has only macOS's.
        path: artty_core::tool_path().to_owned(),
        log: std::env::temp_dir().join(format!("artty-acp-{}.log", std::process::id())),
        own_group: false,
        guard: None,
        group: None,
        artty,
        updates: None,
    };
    let (events, rx) = mpsc::channel();
    let paused = Arc::new(AtomicBool::new(false));
    let _raw = Raw::on();
    read_keys(events.clone(), paused.clone());
    let mut screen = Terminal { paused };
    tab::run(options, &mut screen, events, &rx)?;
    Ok(0)
}

/// This process's terminal.
struct Terminal {
    /// Keys aren't read while the agent's terminal UI has the terminal.
    paused: Arc<AtomicBool>,
}

impl Screen for Terminal {
    fn write(&mut self, bytes: &[u8]) {
        let mut out = std::io::stdout();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }

    fn terminal_ui(&mut self, command: &[String], env: &[(String, String)]) -> Result<(), String> {
        self.paused.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(150));
        let ran = {
            // (Its own terminal modes, and its own hooks report.)
            let _cooked = Cooked::now();
            Command::new(&command[0])
                .args(&command[1..])
                .envs(env.iter().map(|(k, v)| (k, v)))
                .env_remove(HOST_ENV)
                .status()
        };
        self.paused.store(false, Ordering::SeqCst);
        ran.map(|_| ()).map_err(|err| err.to_string())
    }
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
            Self(Some(old))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        if let Some(old) = self.0 {
            // SAFETY: restoring the attributes read in `on`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &old) };
        }
    }
}

/// Keys typed, read off the main loop (paused while the agent's terminal UI
/// has the tab).
fn read_keys(events: Sender<Input>, paused: Arc<AtomicBool>) {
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
                    if events.send(Input::Keys(buf[..n].to_vec())).is_err() {
                        return;
                    }
                },
            }
        }
    });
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
            Self(Some(raw))
        }
    }
}

impl Drop for Cooked {
    fn drop(&mut self) {
        if let Some(raw) = self.0 {
            // SAFETY: restoring the attributes read in `now`.
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &raw) };
        }
    }
}
