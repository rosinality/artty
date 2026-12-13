//! The adapter's process: started by a shell command, JSON-RPC as lines on
//! its stdin and stdout, its stderr to a file of the owner's choosing.
//!
//! It runs in a process group of its own, which goes with it: the shell,
//! the adapter (npx, node) and the agent it starts all end when it's
//! stopped or dropped, not only the shell.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use serde_json::Value;

pub struct Adapter {
    child: Child,
    stdin: ChildStdin,
}

impl Adapter {
    /// Start `command` (by `sh -c`) in `cwd` with `env` added. Each message
    /// it sends goes to `deliver` (`Some`), then its end (`None`), from a
    /// thread of its own; `deliver` returning false stops the reading.
    pub fn start(
        command: &str,
        cwd: Option<&Path>,
        env: &[(String, String)],
        stderr: Option<&Path>,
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
            .stderr(stderr)
            .process_group(0);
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
        Ok(Self { child, stdin })
    }

    pub fn write(&mut self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        let _ = self.stdin.write_all(line.as_bytes());
        let _ = self.stdin.flush();
    }

    pub fn stop(self) {
        // (Drop does it.)
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        // The group is the shell's pid (`process_group(0)`).
        let group = self.child.id() as i32;
        // SAFETY: plain syscall, on the group this started.
        unsafe { libc::killpg(group, libc::SIGKILL) };
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
