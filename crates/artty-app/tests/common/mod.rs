//! A scratch artty server for the tests, and the stand-in agent
//! (`fake_agent.py`) they run in its panes.
#![allow(dead_code)]

use std::path::PathBuf;
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant};

pub const ARTTY: &str = env!("CARGO_BIN_EXE_artty");
pub const AGENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_agent.py");

/// What the artty the tests may run in tells its panes, and where the
/// agents' own files are: not for these (theirs are in their home).
const OUTSIDE: [&str; 4] = ["ARTTY_SOCKET", "ARTTY_SESSION_ID", "CLAUDE_CONFIG_DIR", "CODEX_HOME"];

/// A scratch server with a home of its own; stopped (and gone) when dropped.
pub struct Scratch {
    pub dir: PathBuf,
    server: Child,
}

impl Scratch {
    pub fn new() -> Scratch {
        Scratch::with_config("")
    }

    /// One whose config file says `config`.
    pub fn with_config(config: &str) -> Scratch {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Short: the socket's in it.
        let dir = std::env::temp_dir().join(format!("artty-t-{}-{n}", std::process::id()));
        std::fs::create_dir_all(dir.join("t")).unwrap();
        std::fs::create_dir_all(dir.join("config/artty")).unwrap();
        // No notifications: with no app attached, the server posts them
        // itself, to whoever runs the tests.
        let config = format!("notifications = false\n{config}");
        std::fs::write(dir.join("config/artty/config.toml"), config).unwrap();
        let server = spawn_server(&dir);
        let scratch = Scratch { dir, server };
        scratch.wait_for_server();
        scratch
    }

    fn wait_for_server(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.artty(&["server", "status"]).status.success() {
            assert!(Instant::now() < deadline, "the scratch server didn't start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Restart the server as the app's Restart Server does: it stops
    /// (everything it runs with it), and a new one reopens its tabs.
    pub fn restart(&mut self) {
        self.control(r#"{"cmd":"restart-server"}"#);
        let _ = self.server.wait();
        self.server = spawn_server(&self.dir);
        self.wait_for_server();
    }

    /// Kill the server (as a crash would: nothing saved on the way out),
    /// and start a new one, which reopens the tabs it last saved.
    pub fn crash(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        self.server = spawn_server(&self.dir);
        self.wait_for_server();
    }

    /// Hand the server over to (this same) build: everything keeps running.
    pub fn hand_over(&self) {
        let out = self.artty(&["server", "restart"]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert!(stdout(&out).contains("now runs this build"), "{}", stdout(&out));
    }

    /// Send a control request (JSON) as is; the reply.
    pub fn control(&self, request: &str) -> String {
        use std::io::{BufRead, Write};
        let socket = if cfg!(target_os = "macos") {
            self.dir.join("t/artty-server.sock")
        } else {
            // SAFETY: getuid can't fail.
            self.dir.join(format!("t/artty-{}/server.sock", unsafe { libc_getuid() }))
        };
        let mut stream = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        stream.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut reply = String::new();
        std::io::BufReader::new(stream).read_line(&mut reply).unwrap();
        reply
    }

    /// `artty ARGS`, run to its end; one that takes over a minute fails
    /// the test, naming it (rather than the test hanging on it).
    pub fn artty(&self, args: &[&str]) -> Output {
        run_in_time(self.command(args), &format!("artty {}", args.join(" ")))
    }

    /// `artty ARGS`, to run.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ARTTY);
        command.args(args).envs(env(&self.dir));
        for name in OUTSIDE {
            command.env_remove(name);
        }
        command
    }

    /// A pane running the stand-in agent; a turn takes `delay` seconds.
    pub fn agent(&self, delay: &str) -> String {
        let out = self.artty(&["new", "--background", "--", "python3", AGENT, ARTTY, delay]);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out)
    }

    /// `artty ask ARGS`, once the pane's agent has started (its hooks
    /// reported): till then, it says there's no agent.
    pub fn ask(&self, args: &[&str]) -> Output {
        let mut all = vec!["ask"];
        all.extend(args);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let out = self.artty(&all);
            if !stderr(&out).contains("no agent is running") || Instant::now() > deadline {
                return out;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.artty(&["server", "stop"]);
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

unsafe extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

fn spawn_server(dir: &std::path::Path) -> Child {
    let mut command = Command::new(ARTTY);
    command.arg("server").envs(env(dir));
    for name in OUTSIDE {
        command.env_remove(name);
    }
    command.spawn().unwrap()
}

pub fn env(dir: &std::path::Path) -> Vec<(String, String)> {
    let d = dir.display();
    vec![
        ("HOME".into(), d.to_string()),
        ("XDG_CONFIG_HOME".into(), format!("{d}/config")),
        ("XDG_STATE_HOME".into(), format!("{d}/state")),
        ("TMPDIR".into(), format!("{d}/t/")),
        ("SHELL".into(), "/bin/sh".into()),
    ]
}

pub fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim_end().to_owned()
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim_end().to_owned()
}

/// `command`'s output, as `Command::output` gives it, if it ends (and its
/// output closes) within a minute; else it's killed and the test fails.
pub fn run_in_time(mut command: Command, what: &str) -> Output {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (out_tx, err_tx) = (tx.clone(), tx);
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = out_tx.send((true, buf));
    });
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err.read_to_end(&mut buf);
        let _ = err_tx.send((false, buf));
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut stdout, mut stderr) = (None, None);
    while stdout.is_none() || stderr.is_none() {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok((true, buf)) => stdout = Some(buf),
            Ok((false, buf)) => stderr = Some(buf),
            Err(_) => {
                let _ = child.kill();
                panic!("`{what}` didn't finish within a minute");
            },
        }
    }
    // (Its output closed: it has ended, or soon will.)
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("`{what}` didn't finish within a minute");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    Output { status, stdout: stdout.unwrap(), stderr: stderr.unwrap() }
}
