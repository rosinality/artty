//! The adapter's process: started by a shell command, JSON-RPC as lines on
//! its stdin and stdout, its stderr to a file of the owner's choosing.
//!
//! Its end: told by its stdin closing, then the shell killed. Run by the
//! server (`own_group`), it has a process group of its own, which goes with
//! it: the shell, the adapter (npx, node) and the agent it starts all end,
//! as nothing else (a terminal hanging up) would end them. Run in a
//! terminal (`artty acp`), it's in the terminal's group, which ends with it.
//!
//! A new server build taking over (`exec`) keeps it running: its reader
//! stops at a line's end ([`Adapter::freeze`]), its descriptors are kept
//! across the `exec` ([`Adapter::hand`]), and the new build carries on with
//! them ([`Adapter::adopt`]).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long it has to end by itself, its stdin closed (an owner's own group
/// only: the shell is killed at once otherwise, as before).
const GRACE: Duration = Duration::from_millis(500);
/// A line longer than this isn't a message: it's dropped.
const MAX_LINE: usize = 64 << 20;

/// Where its messages go: each (`Some`), then its end (`None`); false
/// stops the reading.
pub type Deliver = Arc<dyn Fn(Option<Value>) -> bool + Send + Sync>;

enum Process {
    Child(Child),
    /// Started by an earlier build of this process: known by its pid.
    Adopted(i32),
}

/// What carries it across an `exec`: its descriptors (kept open), its
/// pid, and what its reader had read past the last line.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Handed {
    pub pid: i32,
    pub stdin: i32,
    pub stdout: i32,
    pub own_group: bool,
    pub unread: Vec<u8>,
}

/// Its reader, stopped: what it reads from, and what it had read past the
/// last line.
struct Stopped {
    stdout: File,
    unread: Vec<u8>,
}

pub struct Adapter {
    process: Process,
    stdin: Option<File>,
    own_group: bool,
    deliver: Deliver,
    /// Set to stop the reader (at a line's end); it then sends what it had.
    stop: Arc<AtomicBool>,
    stopped: Option<Receiver<Stopped>>,
    /// The reader, stopped (`freeze`).
    frozen: Option<Stopped>,
}

impl Adapter {
    /// Start `command` (by `sh -c`) in `cwd` with `env` added, in a process
    /// group of its own if `own_group`, led by `guard` (`artty`, run as
    /// `artty acp-guard`: see `guard`) if given. Each message it sends goes
    /// to `deliver`, from a thread of its own.
    pub fn start(
        command: &str,
        cwd: Option<&Path>,
        env: &[(String, String)],
        stderr: Option<&Path>,
        own_group: bool,
        guard: Option<&Path>,
        deliver: impl Fn(Option<Value>) -> bool + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let stderr = stderr
            .and_then(|path| std::fs::File::create(path).ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);
        let mut shell = match guard.filter(|_| own_group) {
            Some(guard) => {
                let mut guarded = Command::new(guard);
                guarded.args(["acp-guard", "--", "sh"]);
                guarded
            },
            None => Command::new("sh"),
        };
        shell
            .arg("-c")
            .arg(command)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr);
        if own_group {
            shell.process_group(0);
        }
        if let Some(cwd) = cwd.filter(|dir| dir.is_dir()) {
            shell.current_dir(cwd);
        }
        let mut child = shell.spawn().map_err(|err| format!("{command}: {err}"))?;
        let stdin = File::from(OwnedFd::from(child.stdin.take().ok_or("no stdin")?));
        let stdout = File::from(OwnedFd::from(child.stdout.take().ok_or("no stdout")?));
        let mut adapter = Self {
            process: Process::Child(child),
            stdin: Some(stdin),
            own_group,
            deliver: Arc::new(deliver),
            stop: Arc::new(AtomicBool::new(false)),
            stopped: None,
            frozen: None,
        };
        adapter.read(Stopped { stdout, unread: Vec::new() });
        Ok(adapter)
    }

    /// Carry on with one an earlier build of this process handed over.
    ///
    /// # Safety
    /// `handed`'s descriptors must be open, inherited for exactly this, and
    /// owned by nothing else.
    pub unsafe fn adopt(
        handed: Handed,
        deliver: impl Fn(Option<Value>) -> bool + Send + Sync + 'static,
    ) -> Self {
        // SAFETY: as the caller promises.
        let (stdin, stdout) =
            unsafe { (File::from_raw_fd(handed.stdin), File::from_raw_fd(handed.stdout)) };
        for file in [&stdin, &stdout] {
            // SAFETY: plain syscall, on a descriptor now ours.
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let mut adapter = Self {
            process: Process::Adopted(handed.pid),
            stdin: Some(stdin),
            own_group: handed.own_group,
            deliver: Arc::new(deliver),
            stop: Arc::new(AtomicBool::new(false)),
            stopped: None,
            frozen: None,
        };
        adapter.read(Stopped { stdout, unread: handed.unread });
        adapter
    }

    fn pid(&self) -> i32 {
        match &self.process {
            Process::Child(child) => child.id() as i32,
            Process::Adopted(pid) => *pid,
        }
    }

    /// Its process group, if it has one of its own.
    pub fn group(&self) -> Option<i32> {
        self.own_group.then_some(self.pid())
    }

    pub fn write(&mut self, message: &Value) {
        let Some(stdin) = &mut self.stdin else { return };
        let mut line = message.to_string();
        line.push('\n');
        let _ = stdin.write_all(line.as_bytes());
        let _ = stdin.flush();
    }

    /// Read its messages, from a thread of its own, till its end or `stop`.
    fn read(&mut self, from: Stopped) {
        let (deliver, stop) = (self.deliver.clone(), self.stop.clone());
        stop.store(false, Ordering::SeqCst);
        let (stopped, told) = mpsc::channel();
        self.stopped = Some(told);
        std::thread::spawn(move || {
            let Stopped { mut stdout, mut unread } = from;
            let mut buf = vec![0u8; 64 << 10];
            loop {
                // Whole lines first: none is left half-read when it stops.
                while let Some(at) = unread.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = unread.drain(..=at).collect();
                    if let Ok(value) = serde_json::from_slice::<Value>(&line)
                        && !deliver(Some(value))
                    {
                        return;
                    }
                }
                if unread.len() > MAX_LINE {
                    unread.clear();
                }
                if stop.load(Ordering::SeqCst) {
                    let _ = stopped.send(Stopped { stdout, unread });
                    return;
                }
                let mut fd =
                    libc::pollfd { fd: stdout.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd.
                if unsafe { libc::poll(&mut fd, 1, 50) } <= 0 {
                    continue;
                }
                match stdout.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => unread.extend_from_slice(&buf[..n]),
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {},
                    Err(_) => break,
                }
            }
            deliver(None);
        });
    }

    /// Stop its reader at a line's end, everything before delivered. False
    /// if it didn't stop in time (or had ended).
    pub fn freeze(&mut self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        let stopped =
            self.stopped.take().and_then(|told| told.recv_timeout(Duration::from_secs(2)).ok());
        self.frozen = stopped;
        self.frozen.is_some()
    }

    /// Read on, after [`Adapter::freeze`] (a hand-over called off).
    pub fn thaw(&mut self) {
        for fd in
            [self.stdin.as_ref().map(AsRawFd::as_raw_fd), self.frozen_fd()].into_iter().flatten()
        {
            // SAFETY: plain syscall, on a descriptor ours.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        if let Some(frozen) = self.frozen.take() {
            self.read(frozen);
        }
    }

    fn frozen_fd(&self) -> Option<i32> {
        self.frozen.as_ref().map(|f| f.stdout.as_raw_fd())
    }

    /// What carries it across an `exec` (after [`Adapter::freeze`]): its
    /// descriptors kept open across it. It stays this process's till then
    /// (and if the `exec` fails, [`Adapter::thaw`] carries on).
    pub fn hand(&self) -> Option<Handed> {
        let frozen = self.frozen.as_ref()?;
        let stdin = self.stdin.as_ref()?.as_raw_fd();
        let stdout = frozen.stdout.as_raw_fd();
        for fd in [stdin, stdout] {
            // SAFETY: plain syscall, on a descriptor ours.
            unsafe { libc::fcntl(fd, libc::F_SETFD, 0) };
        }
        Some(Handed {
            pid: self.pid(),
            stdin,
            stdout,
            own_group: self.own_group,
            unread: frozen.unread.clone(),
        })
    }

    /// Whether its process is (still) a child of this one, to be waited
    /// for (`Some(true)`: it has ended).
    fn ended(&mut self) -> Option<bool> {
        match &mut self.process {
            Process::Child(child) => child.try_wait().ok().map(|status| status.is_some()),
            Process::Adopted(pid) => {
                let mut status = 0;
                // SAFETY: plain syscall.
                match unsafe { libc::waitpid(*pid, &mut status, libc::WNOHANG) } {
                    0 => Some(false),
                    n if n == *pid => Some(true),
                    // Not ours (ECHILD): someone else's to end.
                    _ => None,
                }
            },
        }
    }

    fn kill_and_reap(&mut self) {
        match &mut self.process {
            Process::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            },
            Process::Adopted(pid) => {
                let mut status = 0;
                // SAFETY: plain syscalls, on our child (checked by `ended`).
                unsafe {
                    libc::kill(*pid, libc::SIGKILL);
                    libc::waitpid(*pid, &mut status, 0);
                }
            },
        }
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        // Ours to end only while it's our child (an adopted one may not be).
        let Some(ended) = self.ended() else { return };
        if !self.own_group {
            if !ended {
                self.kill_and_reap();
            }
            return;
        }
        // Its stdin closed: an adapter ends by itself.
        self.stdin.take();
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline && self.ended() == Some(false) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Then whatever's left of its group (the group's id is the shell's
        // pid, `process_group(0)`).
        // SAFETY: plain syscall, on the group this started.
        unsafe { libc::killpg(self.pid(), libc::SIGKILL) };
        if self.ended() == Some(false) {
            self.kill_and_reap();
        }
    }
}

impl Handed {
    /// Its descriptors closed (it wasn't carried on after all).
    pub fn close(self) {
        for fd in [self.stdin, self.stdout] {
            // SAFETY: the caller hands these over to be closed.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
        }
    }
}
