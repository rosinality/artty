//! The adapter's process: started by a shell command, JSON-RPC as lines on
//! its stdin and stdout, its stderr to a file of the owner's choosing.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};

use serde_json::Value;

pub struct Adapter {
    child: Child,
    stdin: ChildStdin,
}

impl Adapter {
    /// Start `command` (by `sh -c`) with `env` added. Each message it sends
    /// goes to `deliver` (`Some`), then its end (`None`), from a thread of
    /// its own; `deliver` returning false stops the reading.
    pub fn start(
        command: &str,
        env: &[(&str, &str)],
        stderr: Option<&Path>,
        deliver: impl Fn(Option<Value>) -> bool + Send + 'static,
    ) -> Result<Self, String> {
        let stderr = stderr
            .and_then(|path| std::fs::File::create(path).ok())
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(command)
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .map_err(|err| format!("{command}: {err}"))?;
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

    pub fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
