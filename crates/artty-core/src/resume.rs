//! The Program Resume Protocol (OSC 7577): a program in a pane tells how to
//! bring it back (`claude --resume 0f1e`, `nvim -S session.vim`), so a pane
//! reopened after a restart, or woken from sleep, runs that instead of a
//! bare shell. <https://www.superlogical.com/rex/docs/build/program-resume>
//!
//! Each pane's first process gets a token of its own in `OSC7577_TOKEN`.
//! A report carries a SHA-256 of its body and that token, so text that
//! merely passes through the terminal (a file shown, ssh's output) can't
//! make one. A report that fails the hash or the time is ignored; one that
//! passes them but breaks a rule is rejected, which drops its owner's
//! records (its command changed, to one not kept).

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where a pane's first process finds its token.
pub const TOKEN_ENV: &str = "OSC7577_TOKEN";

/// How far a report's time may be from the clock (the spec's 60 s).
const WINDOW: u64 = 60;
/// What's taken: well over the spec's minimums (2048 bytes, 64 arguments).
const MAX_BODY: usize = 16 * 1024;
const MAX_ARGS: usize = 256;
/// An owner that exited this recently is still taken for running: at a
/// logout a program can end just before the server does.
pub const GONE_GRACE: Duration = Duration::from_secs(2);

/// Keys this terminal knows (for `need`).
const KNOWN: &[&str] = &["pid", "time", "mac", "argv", "cwd", "clear", "need"];

/// A fresh token: 43 characters of `[A-Za-z0-9_-]` (256 random bits).
pub fn new_token() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut bytes)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// What a report comes to, checked against `token` at `now` (Unix seconds).
#[derive(Debug, PartialEq)]
pub enum Verdict {
    /// No effect at all: a wrong hash, a stale time, cut short.
    Ignored(&'static str),
    /// Verified, but not taken: the owner's records go.
    Rejected {
        pid: Option<u32>,
        why: String,
    },
    Set {
        pid: u32,
        time: u64,
        argv: Vec<String>,
        cwd: Option<PathBuf>,
    },
    Clear {
        pid: u32,
        time: u64,
    },
}

pub fn check(body: &[u8], token: &str, now: u64) -> Verdict {
    if body.len() > MAX_BODY {
        return Verdict::Ignored("too long");
    }
    let Ok(body) = std::str::from_utf8(body) else { return Verdict::Ignored("not text") };
    // (The value characters exclude `:`, so the last `:mac=` is the key.)
    let Some((signed, mac)) = body.rsplit_once(":mac=") else {
        return Verdict::Ignored("no mac at the end");
    };
    if mac.len() != 64 || !mac.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Verdict::Ignored("no mac at the end");
    }
    let mut hash = Sha256::new();
    hash.update(signed.as_bytes());
    hash.update(b":");
    hash.update(token.as_bytes());
    let expected: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if expected != mac {
        return Verdict::Ignored("the mac doesn't match");
    }
    let pairs: Vec<&str> = signed.split(':').collect();
    let value = |key: &str| {
        pairs.iter().find_map(|p| p.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')))
    };
    let Some(time) = value("time").and_then(number) else { return Verdict::Ignored("no time") };
    if time.abs_diff(now) > WINDOW {
        return Verdict::Ignored("its time is too far from the clock");
    }
    let pid = value("pid").and_then(number).and_then(|pid| u32::try_from(pid).ok());
    let pid = pid.filter(|&pid| pid <= i32::MAX as u32);
    let reject = |why: &str| Verdict::Rejected { pid, why: why.to_owned() };

    let mut keys: HashMap<&str, &str> = HashMap::new();
    for pair in &pairs {
        let Some((key, value)) = pair.split_once('=') else { return reject("a malformed pair") };
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_lowercase()) {
            return reject("a malformed key");
        }
        let allowed = |b: u8| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b);
        if !value.bytes().all(allowed) {
            return reject("a malformed value");
        }
        if keys.insert(key, value).is_some() {
            return reject("a key twice");
        }
    }
    let Some(pid) = pid else { return reject("no pid") };
    if let Some(need) = keys.get("need")
        && let Some(unknown) = need.split(',').find(|key| !KNOWN.contains(key))
    {
        return reject(&format!("it needs {unknown:?}"));
    }
    match (keys.get("argv"), keys.get("clear")) {
        (None, Some(&"1")) => Verdict::Clear { pid, time },
        (Some(argv), None) => {
            let mut args = Vec::new();
            for element in argv.split(',') {
                if args.len() == MAX_ARGS {
                    return reject("too many arguments");
                }
                match decode(element) {
                    Some(arg) => args.push(arg),
                    None => return reject("an argument that doesn't decode"),
                }
            }
            let program = &args[0];
            let bare = !program.is_empty() && !program.contains('/') && !program.starts_with('-');
            if !bare && !program.starts_with('/') {
                return reject("the program isn't a command name or an absolute path");
            }
            let cwd = match keys.get("cwd") {
                None => None,
                Some(cwd) => match decode(cwd).filter(|dir| dir.starts_with('/')) {
                    Some(dir) => Some(PathBuf::from(dir)),
                    None => return reject("cwd isn't an absolute path"),
                },
            };
            Verdict::Set { pid, time, argv: args, cwd }
        },
        _ => reject("not one of argv and clear"),
    }
}

/// `[1-9][0-9]*`.
fn number(text: &str) -> Option<u64> {
    if text.is_empty() || text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Standard base64 (padding optional, but right if there), of UTF-8 text
/// with no control characters.
fn decode(element: &str) -> Option<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    let bytes = match element.contains('=') {
        true => STANDARD.decode(element),
        false => STANDARD_NO_PAD.decode(element),
    }
    .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// Shown to people: characters that can mislead (direction overrides,
/// invisible ones) spelled out.
pub fn shown(argv: &[String]) -> String {
    let word = |arg: &String| {
        let mut out = String::new();
        for c in arg.chars() {
            let sneaky = matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}');
            match sneaky {
                true => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
                false => out.push(c),
            }
        }
        match out.is_empty() || out.contains(char::is_whitespace) {
            true => format!("'{out}'"),
            false => out,
        }
    };
    argv.iter().map(word).collect::<Vec<_>>().join(" ")
}

/// A command a pane can be brought back with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Its owner was the pane's first process (no shell under it): it's
    /// started as that again.
    #[serde(default)]
    pub first: bool,
}

/// Where a report's owner is in the pane: its parents, nearest first, up
/// to the pane's first process (none: it is that).
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub parents: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Held {
    pid: u32,
    record: Record,
    parents: Vec<u32>,
    /// Accepted in this order (the latest wins a tie).
    order: u64,
    #[serde(skip)]
    gone: Option<Instant>,
}

/// A pane's token and the records its programs reported.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Records {
    token: String,
    held: Vec<Held>,
    /// The latest time accepted from each owner (an earlier report can't
    /// replace a later one).
    times: HashMap<u32, u64>,
    order: u64,
    /// The command this pane was brought back with, till what it started
    /// reports, or ends.
    carried: Option<Record>,
}

/// What a report did.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Ignored(&'static str),
    Rejected(String),
    Kept,
    Cleared,
}

impl Records {
    pub fn new(token: String) -> Self {
        Self { token, ..Default::default() }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Take a report. `owner` places a pid in the pane, if it's there
    /// (alive, the user's, under the pane's first process).
    pub fn report(
        &mut self,
        body: &[u8],
        now: u64,
        owner: impl Fn(u32) -> Option<Owner>,
    ) -> Outcome {
        let verdict = check(body, &self.token, now);
        let (pid, time) = match &verdict {
            Verdict::Ignored(why) => return Outcome::Ignored(why),
            Verdict::Rejected { pid: None, why } => return Outcome::Rejected(why.clone()),
            Verdict::Rejected { pid: Some(pid), why } => {
                self.held.retain(|h| h.pid != *pid);
                return Outcome::Rejected(why.clone());
            },
            Verdict::Set { pid, time, .. } | Verdict::Clear { pid, time } => (*pid, *time),
        };
        if self.times.get(&pid).is_some_and(|&last| time < last) {
            return Outcome::Ignored("older than one taken");
        }
        self.carried = None;
        self.held.retain(|h| h.pid != pid);
        let Some(owner) = owner(pid) else {
            return Outcome::Rejected(format!("pid {pid} isn't a process in this pane"));
        };
        self.times.insert(pid, time);
        match verdict {
            Verdict::Set { argv, cwd, .. } => {
                self.order += 1;
                let first = owner.parents.is_empty();
                self.held.push(Held {
                    pid,
                    record: Record { argv, cwd, first },
                    parents: owner.parents,
                    order: self.order,
                    gone: None,
                });
                Outcome::Kept
            },
            _ => Outcome::Cleared,
        }
    }

    /// The command to bring the pane back with: an owner's that runs under
    /// no other owner (what a program started may not make sense without
    /// it), the latest of those. Owners gone a while don't count.
    pub fn best(&self) -> Option<&Record> {
        let live: Vec<&Held> = self
            .held
            .iter()
            .filter(|h| h.gone.is_none_or(|gone| gone.elapsed() < GONE_GRACE))
            .collect();
        let pids: Vec<u32> = live.iter().map(|h| h.pid).collect();
        live.iter()
            .filter(|h| !h.parents.iter().any(|p| pids.contains(p)))
            .max_by_key(|h| h.order)
            .map(|h| &h.record)
            .or(self.carried.as_ref())
    }

    /// Note owners that ended (`alive` says), and drop those gone a while.
    /// Whether anything changed.
    pub fn check_owners(&mut self, alive: impl Fn(u32, Option<u32>) -> bool) -> bool {
        let before = self.held.len();
        for held in &mut self.held {
            if held.gone.is_none() && !alive(held.pid, held.parents.first().copied()) {
                held.gone = Some(Instant::now());
            }
        }
        self.held.retain(|h| h.gone.is_none_or(|gone| gone.elapsed() < GONE_GRACE));
        before != self.held.len()
    }

    /// Brought back with `record`: it stands till what it started reports.
    pub fn carry(&mut self, record: Record) {
        self.carried = Some(record);
    }

    /// The program brought back has ended (the shell's back at its prompt).
    pub fn program_ended(&mut self) {
        self.carried = None;
    }
}

/// Where `pid` is in a pane whose first process is `first`: under it, the
/// user's, and running.
pub fn owner_in(pid: u32, first: i32) -> Option<Owner> {
    let pid = pid as i32;
    if !crate::process::same_user(pid) {
        return None;
    }
    let mut parents = Vec::new();
    let mut at = pid;
    for _ in 0..64 {
        if at == first {
            return Some(Owner { parents });
        }
        let parent = crate::process::parent_pid(at).filter(|&p| p > 1 && p != at)?;
        parents.push(parent as u32);
        at = parent;
    }
    None
}

/// Whether an owner still runs: `pid` alive, under the parent it had.
pub fn still_running(pid: u32, parent: Option<u32>) -> bool {
    match crate::process::parent_pid(pid as i32) {
        None => false,
        Some(now) => parent.is_none_or(|p| p as i32 == now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "dummy-token-replace-me";
    const T: u64 = 1795543200;

    fn signed(body: &str) -> String {
        let mut hash = Sha256::new();
        hash.update(format!("{body}:{TOKEN}"));
        let mac: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        format!("{body}:mac={mac}")
    }

    #[test]
    fn the_specs_examples() {
        let nvim = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";
        assert_eq!(
            check(nvim.as_bytes(), TOKEN, T + 30),
            Verdict::Set {
                pid: 74877,
                time: T,
                argv: vec![
                    "nvim".into(),
                    "-S".into(),
                    "/home/user/.local/state/nvim/sessions/8f2c1d.vim".into()
                ],
                cwd: None,
            }
        );
        let clear = "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
        assert_eq!(check(clear.as_bytes(), TOKEN, T), Verdict::Clear { pid: 74877, time: T });
        let lazygit = "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1";
        let Verdict::Set { cwd, .. } = check(lazygit.as_bytes(), TOKEN, T) else { panic!() };
        assert_eq!(cwd, Some("/home/user/src/project".into()));
        let wrap = "pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65";
        let Verdict::Set { argv, .. } = check(wrap.as_bytes(), TOKEN, T) else { panic!() };
        assert_eq!(argv, ["resume-wrap", "ssh", "devbox"]);
    }

    #[test]
    fn the_specs_invalid_reports() {
        let ignored = |body: &str| matches!(check(body.as_bytes(), TOKEN, T), Verdict::Ignored(_));
        let rejected =
            |body: &str| matches!(check(body.as_bytes(), TOKEN, T), Verdict::Rejected { .. });
        let zeros = "0".repeat(64);
        assert!(ignored(&format!("pid=74877:time={T}:argv=bnZpbQ==:mac={zeros}")));
        assert!(ignored(&format!("pid=74877:time={T}:argv=bnZpbQ==")));
        let mac_first = signed(&format!("pid=74877:time={T}:argv=bnZpbQ=="));
        let (rest, mac) = mac_first.rsplit_once(":mac=").unwrap();
        assert!(ignored(&format!("mac={mac}:{rest}")));
        assert!(ignored(&signed("pid=74877:time=1000000000:argv=bnZpbQ==")));
        assert!(ignored(&signed("pid=74877:argv=bnZpbQ==")));
        // A different token.
        assert!(matches!(
            check(signed(&format!("pid=1:time={T}:clear=1")).as_bytes(), "other-token", T),
            Verdict::Ignored(_)
        ));
        assert!(rejected(&signed(&format!("pid=74877:time={T}:argv=Li9ydW4uc2g="))));
        assert!(rejected(&signed(&format!("pid=74877:time={T}:argv=bnZpbQ==:clear=1"))));
        assert!(rejected(&signed(&format!("pid=74877:time={T}:argv=bnZpbQ==:cwd=cHJvamVjdA=="))));
        assert!(rejected(&signed(&format!("pid=74877:time={T}:argv=bnZpbQ==:need=later"))));
        // More of the rules: padding wrong, an empty program, control
        // characters, a key twice, a program that's an option.
        assert!(rejected(&signed(&format!("pid=1:time={T}:argv=bnZpbQ="))));
        assert!(rejected(&signed(&format!("pid=1:time={T}:argv="))));
        assert!(rejected(&signed(&format!("pid=1:time={T}:argv=bnZpbQ==,YQpi"))));
        assert!(rejected(&signed(&format!("pid=1:time={T}:pid=2:clear=1"))));
        assert!(rejected(&signed(&format!("pid=1:time={T}:argv=LXg="))));
        // Unknown keys pass; empty arguments are arguments; no padding is fine.
        let Verdict::Set { argv, .. } =
            check(signed(&format!("pid=1:time={T}:x=y:argv=bnZpbQ,,LVM")).as_bytes(), TOKEN, T)
        else {
            panic!()
        };
        assert_eq!(argv, ["nvim", "", "-S"]);
    }

    #[test]
    fn records_keep_the_outermost_owner() {
        let mut records = Records::new(TOKEN.into());
        // 10 is the pane's first process; 20 runs under it, 30 under 20.
        let owner = |pid: u32| match pid {
            10 => Some(Owner { parents: vec![] }),
            20 => Some(Owner { parents: vec![10] }),
            30 => Some(Owner { parents: vec![20, 10] }),
            _ => None,
        };
        let set = |pid: u32, arg: &str, time: u64| {
            let arg = base64::engine::general_purpose::STANDARD.encode(arg);
            signed(&format!("pid={pid}:time={time}:argv={arg}"))
        };
        assert_eq!(records.report(set(30, "inner", T).as_bytes(), T, owner), Outcome::Kept);
        assert_eq!(records.best().unwrap().argv, ["inner"]);
        assert_eq!(records.report(set(20, "outer", T).as_bytes(), T, owner), Outcome::Kept);
        assert_eq!(records.best().unwrap().argv, ["outer"]);
        assert!(!records.best().unwrap().first);
        // An earlier time from the same owner doesn't replace a later one.
        let stale = set(20, "stale", T - 5);
        assert_eq!(
            records.report(stale.as_bytes(), T, owner),
            Outcome::Ignored("older than one taken")
        );
        // Someone not in the pane: rejected (and nothing of its kept).
        assert!(matches!(
            records.report(set(99, "x", T).as_bytes(), T, owner),
            Outcome::Rejected(_)
        ));
        // The outer one clears: the inner one's is next.
        let clear = signed(&format!("pid=20:time={T}:clear=1"));
        assert_eq!(records.report(clear.as_bytes(), T, owner), Outcome::Cleared);
        assert_eq!(records.best().unwrap().argv, ["inner"]);
        // The inner one ends: gone, after a grace.
        assert!(!records.check_owners(|pid, _| pid != 30));
        assert_eq!(records.best().unwrap().argv, ["inner"]);
        std::thread::sleep(GONE_GRACE);
        assert!(records.check_owners(|pid, _| pid != 30));
        assert_eq!(records.best(), None);
        // A rejected report drops its owner's record.
        assert_eq!(records.report(set(10, "first", T).as_bytes(), T, owner), Outcome::Kept);
        assert!(records.best().unwrap().first);
        let bad = signed(&format!("pid=10:time={T}:argv=Li9ydW4uc2g="));
        assert!(matches!(records.report(bad.as_bytes(), T, owner), Outcome::Rejected(_)));
        assert_eq!(records.best(), None);
    }

    #[test]
    fn tokens_are_long_and_plain() {
        let token = new_token().unwrap();
        assert_eq!(token.len(), 43);
        assert!(token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        assert_ne!(token, new_token().unwrap());
    }

    #[test]
    fn commands_shown_safely() {
        let argv =
            vec!["claude".into(), "--resume".into(), "a\u{202e}b".into(), "two words".into()];
        assert_eq!(shown(&argv), "claude --resume a\\u{202e}b 'two words'");
    }
}
