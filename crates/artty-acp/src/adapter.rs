//! The adapter's process: started by a shell command, JSON-RPC as lines on
//! its stdin and stdout, its stderr to a file of the owner's choosing.
//!
//! Its end: told by its stdin closing, then the shell killed. Run by the
//! server (`own_group`), it has a process group of its own, which goes with
//! it: the shell, the adapter (npx, node) and the agent it starts all end,
//! as nothing else (a terminal hanging up) would end them. Run in a
//! terminal (`artty acp`), it's in the terminal's group, which ends with it.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long it has to end by itself, its stdin closed (an owner's own group
/// only: the shell is killed at once otherwise, as before).
const GRACE: Duration = Duration::from_millis(500);

pub struct Adapter {
    child: Child,
    stdin: Option<ChildStdin>,
    own_group: bool,
}

impl Adapter {
    /// Start `command` (by `sh -c`) in `cwd` with `env` added, in a process
    /// group of its own if `own_group`. Each message it sends goes to
    /// `deliver` (`Some`), then its end (`None`), from a thread of its own;
    /// `deliver` returning false stops the reading.
    pub fn start(
        command: &str,
        cwd: Option<&Path>,
        env: &[(String, String)],
        stderr: Option<&Path>,
        own_group: bool,
        deliver: impl Fn(Option<Value>) -> bool + Send + 'static,
    ) -> Result<Self, String> {
        let stderr = stderr
            .and_then(|path| std::fs::File::create(path).ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);
        let mut shell = Command::new("sh");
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
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(value) = serde_json::from_str::<Value>(&line)
                    && !deliver(Some(value))
                {
                    return;
                }
            }
            deliver(None);
        });
        Ok(Self { child, stdin: Some(stdin), own_group })
    }

    /// Its process group, if it has one of its own.
    pub fn group(&self) -> Option<i32> {
        self.own_group.then_some(self.child.id() as i32)
    }

    pub fn write(&mut self, message: &Value) {
        let Some(stdin) = &mut self.stdin else { return };
        let mut line = message.to_string();
        line.push('\n');
        let _ = stdin.write_all(line.as_bytes());
        let _ = stdin.flush();
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        if !self.own_group {
            let _ = self.child.kill();
            let _ = self.child.wait();
            return;
        }
        // Its stdin closed: an adapter ends by itself.
        self.stdin.take();
        let deadline = Instant::now() + GRACE;
        while Instant::now() < deadline && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Then whatever's left of its group (the group's id is the shell's
        // pid, `process_group(0)`).
        // SAFETY: plain syscall, on the group this started.
        unsafe { libc::killpg(self.child.id() as i32, libc::SIGKILL) };
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
