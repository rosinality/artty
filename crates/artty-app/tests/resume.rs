//! Programs that say how to resume them (OSC 7577), against scratch
//! servers: put to sleep and woken, restarted, crashed. As a tab's first
//! process, and run from each shell (resumed at its first prompt).

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{Scratch, stderr, stdout};
use serde_json::Value;

const RESUMABLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_resumable.py");

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Each start the program logged: its words, and its pid.
fn starts(log: &Path) -> Vec<(String, i32)> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let (words, pid) = line.strip_prefix("started ")?.rsplit_once(" pid=")?;
            Some((words.to_owned(), pid.parse().ok()?))
        })
        .collect()
}

fn running(pid: i32) -> bool {
    // SAFETY: a signal 0 only asks.
    unsafe { libc_kill(pid, 0) == 0 }
}

unsafe extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, signal: i32) -> i32;
}

/// The panes, as `artty list` has them: (id, status).
fn panes(scratch: &Scratch) -> Vec<(String, String)> {
    let out = scratch.artty(&["list", "--json"]);
    let list: Value = serde_json::from_str(&stdout(&out)).unwrap_or(Value::Null);
    let tabs = list.as_array().cloned().unwrap_or_default();
    tabs.iter()
        .map(|t| (t["id"].to_string(), t["status"].as_str().unwrap_or_default().to_owned()))
        .collect()
}

fn status(scratch: &Scratch, pane: &str) -> String {
    panes(scratch).into_iter().find(|(id, _)| id == pane).map(|(_, s)| s).unwrap_or_default()
}

fn screen(scratch: &Scratch, pane: &str) -> String {
    stdout(&scratch.artty(&["read", "--tab", pane, "--screen"]))
}

fn only_pane(scratch: &Scratch) -> String {
    let mut all = Vec::new();
    wait_for("the tab to reopen", || {
        all = panes(scratch);
        all.len() == 1
    });
    all.remove(0).0
}

#[test]
fn a_program_sleeps_and_wakes_as_it_said() {
    let mut scratch = Scratch::new();
    let log = scratch.dir.join("log");
    let log_arg = log.display().to_string();
    let out =
        scratch.artty(&["new", "--background", "--", "python3", RESUMABLE, &log_arg, "first"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    wait_for("it to start", || screen(&scratch, &pane).contains("ready (token)"));
    let first = starts(&log)[0].1;

    // Asleep: it's ended, its screen says so, nothing's typed into it.
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to end", || !running(first));
    assert_eq!(status(&scratch, &pane), "asleep");
    wait_for("its screen to say so", || screen(&scratch, &pane).contains("asleep"));
    let out = scratch.artty(&["send", "--tab", &pane, "x"]);
    assert!(stderr(&out).contains("asleep"), "{}", stderr(&out));

    // Woken: brought back as it said, in the same tab.
    let out = scratch.artty(&["wake", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to be resumed", || starts(&log).len() == 2);
    assert_eq!(starts(&log)[1].0, "resumed");
    wait_for("it to be awake", || status(&scratch, &pane) != "asleep");
    wait_for("it to say how again", || screen(&scratch, &pane).contains("ready (token)"));

    // A restart brings it back too (it said how, again, once resumed).
    std::thread::sleep(Duration::from_millis(500));
    scratch.restart();
    wait_for("it to be resumed after the restart", || starts(&log).len() == 3);
    assert_eq!(starts(&log)[2].0, "resumed");

    // Asleep through a crash: reopened asleep, not started.
    let pane = only_pane(&scratch);
    wait_for("it to say how", || screen(&scratch, &pane).contains("ready (token)"));
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to end", || !running(starts(&log)[2].1));
    scratch.crash();
    let pane = only_pane(&scratch);
    wait_for("it to reopen asleep", || status(&scratch, &pane) == "asleep");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(starts(&log).len(), 3);
    // A key wakes it (as typed in the app): `wake` here.
    let out = scratch.artty(&["wake", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to be resumed after waking", || starts(&log).len() == 4);
}

#[test]
fn what_cant_be_brought_back_doesnt_sleep() {
    let scratch = Scratch::new();
    let out = scratch.artty(&["new", "--background"]);
    let pane = stdout(&out);
    let out = scratch.artty(&["sleep", &pane]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("said how to bring it back"), "{}", stderr(&out));
    let out = scratch.artty(&["wake", &pane]);
    assert!(stderr(&out).contains("isn't asleep"), "{}", stderr(&out));
}

#[test]
fn programs_off_get_no_token() {
    let scratch = Scratch::with_config("resume-programs = false");
    let log = scratch.dir.join("log");
    let log_arg = log.display().to_string();
    let out = scratch.artty(&["new", "--background", "--", "python3", RESUMABLE, &log_arg]);
    let pane = stdout(&out);
    wait_for("it to start", || screen(&scratch, &pane).contains("ready (no token)"));
    let out = scratch.artty(&["sleep", &pane]);
    assert!(!out.status.success());
}

/// Run from `shell`, it's resumed at the shell's first prompt, under it.
fn resumed_in(shell: &str) {
    let scratch = Scratch::with_config(&format!("shell = [\"{shell}\"]"));
    let log = scratch.dir.join("log");
    let out = scratch.artty(&["new", "--background"]);
    let pane = stdout(&out);
    std::thread::sleep(Duration::from_secs(1));
    // What it says to resume it with doesn't say again (as a program
    // that reports once might not): the command it was brought back with
    // stands for it till it ends.
    let line = format!("python3 {RESUMABLE} {} in-shell then-quiet", log.display());
    let out = scratch.artty(&["send", "--tab", &pane, &line]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to start", || screen(&scratch, &pane).contains("ready (token)"));
    std::thread::sleep(Duration::from_millis(300));
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{shell}: {}", stderr(&out));
    wait_for("it to end", || !running(starts(&log)[0].1));
    let out = scratch.artty(&["wake", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for(&format!("it to be resumed in {shell}"), || starts(&log).len() == 2);
    assert_eq!(starts(&log)[1].0, "resumed quiet");
    let pid = starts(&log)[1].1;
    // In the foreground: it set the terminal raw and said so (a job in
    // the background is stopped doing that), and takes keys.
    wait_for(&format!("it to be ready in {shell}"), || {
        let screen = screen(&scratch, &pane);
        screen.rsplit_once("woken").is_some_and(|(_, after)| after.contains("ready ("))
    });
    let ps = |what: &str, pid: i32| {
        let out = std::process::Command::new("ps")
            .args(["-o", what, "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    assert!(ps("stat=", pid).contains('+'), "{shell}: not in the foreground: {}", ps("stat=", pid));
    // Under the shell.
    let parent = ps("comm=", ps("ppid=", pid).parse().unwrap());
    let name = Path::new(shell).file_name().unwrap().to_str().unwrap();
    // (bash is started as `sh`, for its integration.)
    let name = if name == "bash" { "sh" } else { name };
    assert!(parent.ends_with(name), "{shell}: its parent is {parent:?}");
    // It quits, back to the shell (the tab stays), and with it goes the
    // command it was brought back with: nothing to sleep with now.
    scratch.artty(&["send", "--tab", &pane, "--keys", "q"]);
    wait_for("it to quit", || !running(pid));
    let log_text = std::fs::read_to_string(&log).unwrap();
    assert!(log_text.contains(&format!("got b'q' pid={pid}")), "{log_text}");
    std::thread::sleep(Duration::from_millis(500));
    assert_ne!(status(&scratch, &pane), "", "{shell}: the tab closed");
    let out = scratch.artty(&["sleep", &pane]);
    assert!(stderr(&out).contains("said how"), "{shell}: {}", stderr(&out));
}

#[test]
fn resumed_in_zsh() {
    resumed_in("/bin/zsh");
}

#[test]
fn resumed_in_bash() {
    resumed_in("/bin/bash");
}

#[test]
fn resumed_in_fish() {
    let fish = ["/opt/homebrew/bin/fish", "/usr/local/bin/fish", "/usr/bin/fish"]
        .into_iter()
        .find(|path| Path::new(path).exists());
    match fish {
        Some(fish) => resumed_in(fish),
        None => eprintln!("no fish here: skipped"),
    }
}

#[test]
fn an_agent_sleeps_and_wakes_into_its_conversation() {
    // The stand-in reports its conversation through its hooks, as agent
    // "fake": resumed (as artty resumes agents) by running it again.
    let scratch = Scratch::with_config(&format!(
        "[resume.fake]\nsession = \"python3 '{}' '{}' 0.3\"\n",
        common::AGENT,
        common::ARTTY
    ));
    let pane = scratch.agent("0.3");
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "hello"]);
    assert!(stdout(&out).contains("echo: hello"), "{}", stderr(&out));
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to sleep", || status(&scratch, &pane) == "asleep");
    // An ask wakes it, and waits for it.
    let out = scratch.artty(&["ask", "--tab", &pane, "--timeout", "30", "again"]);
    assert!(stdout(&out).contains("echo: again"), "{}", stderr(&out));
    // Sleep and an ask at once: the same.
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = scratch.artty(&["ask", "--tab", &pane, "--timeout", "30", "at once"]);
    assert!(stdout(&out).contains("echo: at once"), "{}", stderr(&out));
}

#[test]
fn a_hand_over_keeps_tokens_and_sleep() {
    let scratch = Scratch::new();
    let log = scratch.dir.join("log");
    let log_arg = log.display().to_string();
    let new = |words: &str| {
        let out =
            scratch.artty(&["new", "--background", "--", "python3", RESUMABLE, &log_arg, words]);
        stdout(&out)
    };
    let (awake, asleep) = (new("awake"), new("asleep"));
    wait_for("them to start", || starts(&log).len() == 2);
    wait_for("them to say how", || {
        screen(&scratch, &awake).contains("ready (token)")
            && screen(&scratch, &asleep).contains("ready (token)")
    });
    let out = scratch.artty(&["sleep", &asleep]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to sleep", || status(&scratch, &asleep) == "asleep");
    std::thread::sleep(Duration::from_millis(300));
    scratch.hand_over();
    // The one awake still runs, and still has its record: it sleeps.
    assert_eq!(status(&scratch, &asleep), "asleep");
    let awake_pid = starts(&log).iter().find(|(w, _)| w == "awake").unwrap().1;
    assert!(running(awake_pid));
    let out = scratch.artty(&["sleep", &awake]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to end", || !running(awake_pid));
    // Both wake.
    for pane in [&awake, &asleep] {
        let out = scratch.artty(&["wake", pane]);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    wait_for("both to be resumed", || {
        starts(&log).iter().filter(|(w, _)| w == "resumed").count() == 2
    });
}

#[test]
fn woken_at_once_it_still_comes_back() {
    // Woken while its programs are still ending (their end is told twice):
    // the tab stays, and the program's brought back once.
    let scratch = Scratch::new();
    let log = scratch.dir.join("log");
    let log_arg = log.display().to_string();
    let out =
        scratch.artty(&["new", "--background", "--", "python3", RESUMABLE, &log_arg, "slow-exit"]);
    let pane = stdout(&out);
    wait_for("it to say how", || screen(&scratch, &pane).contains("ready (token)"));
    for round in 2..5 {
        let out = scratch.artty(&["sleep", &pane]);
        assert!(out.status.success(), "{}", stderr(&out));
        let out = scratch.artty(&["wake", &pane]);
        assert!(out.status.success(), "{}", stderr(&out));
        wait_for("it to be resumed", || starts(&log).len() == round);
        wait_for("it to say how again", || {
            let screen = screen(&scratch, &pane);
            screen.rsplit_once("woken").is_some_and(|(_, after)| after.contains("ready (token)"))
        });
        std::thread::sleep(Duration::from_millis(300));
        let now = status(&scratch, &pane);
        assert!(!now.is_empty() && now != "asleep", "round {round}: {now:?}");
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(starts(&log).len(), 4);
}

#[test]
fn what_can_sleep_is_listed_and_quiet_ones_sleep_together() {
    let scratch = Scratch::new();
    let log = scratch.dir.join("log");
    let log_arg = log.display().to_string();
    let new = |words: &str| {
        let out =
            scratch.artty(&["new", "--background", "--", "python3", RESUMABLE, &log_arg, words]);
        stdout(&out)
    };
    let (one, two) = (new("one"), new("two"));
    let shell = stdout(&scratch.artty(&["new", "--background"]));
    wait_for("them to say how", || {
        screen(&scratch, &one).contains("ready (token)")
            && screen(&scratch, &two).contains("ready (token)")
    });
    let listed = |scratch: &Scratch| -> Vec<(String, bool)> {
        let out = scratch.artty(&["sleep", "--list", "--json"]);
        let tabs: Value = serde_json::from_str(&stdout(&out)).unwrap_or(Value::Null);
        tabs.as_array()
            .into_iter()
            .flatten()
            .map(|t| (t["pane"].to_string(), t["asleep"].as_bool().unwrap_or_default()))
            .collect()
    };
    // The two that can be brought back, awake; not the shell.
    assert_eq!(listed(&scratch), [(one.clone(), false), (two.clone(), false)]);
    assert!(!listed(&scratch).iter().any(|(p, _)| *p == shell));
    // Quiet an hour: none. Quiet at all: both (no app shows them).
    let out = scratch.artty(&["sleep", "--idle", "1h"]);
    assert!(stdout(&out).contains("nothing quiet"), "{}", stdout(&out));
    std::thread::sleep(Duration::from_millis(1100));
    let out = scratch.artty(&["sleep", "--idle", "1s"]);
    assert!(stdout(&out).contains(&format!("put to sleep: {one}, {two}")), "{}", stdout(&out));
    wait_for("both asleep", || listed(&scratch) == [(one.clone(), true), (two.clone(), true)]);
}
