// Agents run through their Agent Client Protocol adapter, here a stand-in
// (`fake_acp.py`), against a scratch server: asks, permission requests,
// edits, interrupts, and turns of the agent's own. Included by `acp.rs`
// (by `artty acp`, in a terminal) and `acp_in_server.rs` (by the server,
// `acp-in-server`), each saying which (`IN_SERVER`).


use std::time::{Duration, Instant};

use common::{ARTTY, Scratch, stderr, stdout};
use serde_json::Value;

const ADAPTER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_acp.py");

/// A scratch server's config, with conversations run by the server if
/// that's what's tested.
fn config(config: &str) -> String {
    // (The server's on ACP v2; `artty acp`'s stays on v1: both are tested.)
    let version = if IN_SERVER { 2 } else { 1 };
    format!("acp-in-server = {IN_SERVER}\nacp-version = {version}\n{config}")
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Each entry's kind and item.
fn thread(scratch: &Scratch, pane: &str) -> Vec<(String, Value)> {
    let out = scratch.artty(&["thread", "--tab", pane, "--json"]);
    let entries: Value = serde_json::from_str(&stdout(&out)).unwrap();
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let (kind, item) = e["item"].as_object().unwrap().iter().next().unwrap();
            (kind.clone(), item.clone())
        })
        .collect()
}

/// An ask not waited for: its id.
fn no_wait(scratch: &Scratch, pane: &str, text: &str) -> String {
    let out = scratch.ask(&["--tab", pane, "--no-wait", text]);
    let said = stderr(&out);
    let id = said.split("ask ").nth(1).and_then(|s| s.split_whitespace().next());
    id.unwrap_or_else(|| panic!("no ask id: {said}")).to_owned()
}

fn started() -> (Scratch, String) {
    // (Resumed by this build: `artty` on the PATH may be another.)
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n[resume.claude-acp]\nsession = \"'{ARTTY}' acp \
         claude --resume {{session}}\"\n"
    )));
    let out = scratch.artty(&["new", "--background", "--agent", "claude-acp"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    wait_for("the agent to start", || {
        let agents = stdout(&scratch.artty(&["agents", "--json"]));
        // (Told as it starts, "starting…": till it's ready.)
        agents.contains("claude-acp") && !agents.contains("starting")
    });
    if IN_SERVER {
        // Run by the server: no process in its tab (`artty acp` would be).
        assert!(tab(&scratch, &pane)["process"].is_null(), "{}", tab(&scratch, &pane));
    } else {
        wait_for("`artty acp` in its tab", || tab(&scratch, &pane)["process"] == "artty");
    }
    (scratch, pane)
}

#[test]
fn asked_through_the_adapter() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "hello there"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "echo: hello there");

    // Multi-line, typed in as a paste.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "one\ntwo"]);
    assert_eq!(stdout(&out), "echo: one\ntwo");

    let kinds: Vec<String> = thread(&scratch, &pane).into_iter().map(|(k, _)| k).collect();
    assert_eq!(kinds, ["Session", "Prompt", "Reply", "Prompt", "Reply"], "{kinds:?}");
}

#[test]
fn permission_asked_in_artty() {
    let (scratch, pane) = started();
    let file = scratch.dir.join("notes.txt");
    let ask = format!("edit {}", file.display());
    let id = no_wait(&scratch, &pane, &ask);

    let mut request = String::new();
    wait_for("the permission request", || {
        let out = stdout(&scratch.artty(&["approvals", "--json"]));
        let list: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        let pending = list
            .as_array()
            .and_then(|l| l.iter().find(|a| a["state"] == "pending" && a["tool_name"] == "Edit"));
        if let Some(found) = pending {
            request = found["id"].to_string();
        }
        pending.is_some()
    });
    let out = scratch.artty(&["approval", "allow", &request]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = scratch.artty(&["ask", "--result", &id, "--timeout", "20"]);
    assert_eq!(stdout(&out), "edited", "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "edited\n");
    let entries = thread(&scratch, &pane);
    let edited = entries.iter().find(|(k, _)| k == "Edited").expect("files changed");
    assert!(edited.1.to_string().contains("notes.txt"), "{edited:?}");
    let permission = entries.iter().find(|(k, _)| k == "Permission").expect("its request");
    assert_eq!(permission.1["state"], "allowed", "{permission:?}");
}

#[test]
fn interrupted_with_esc() {
    let (scratch, pane) = started();
    let id = no_wait(&scratch, &pane, "slow");
    wait_for("the turn to start", || thread(&scratch, &pane).iter().any(|(k, _)| k == "Prompt"));
    std::thread::sleep(Duration::from_millis(500));
    let out = scratch.artty(&["send", "--tab", &pane, "--no-enter", "\x1b"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = scratch.artty(&["ask", "--result", &id, "--timeout", "20"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("interrupted"), "{}", stderr(&out));
    assert!(thread(&scratch, &pane).iter().any(|(k, _)| k == "Interrupted"));

    // The next goes on.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "still there?"]);
    assert_eq!(stdout(&out), "echo: still there?", "{}", stderr(&out));
}

#[test]
fn a_turn_of_its_own() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "bg"]);
    assert_eq!(stdout(&out), "started", "{}", stderr(&out));
    wait_for("the agent's own turn", || {
        let entries = thread(&scratch, &pane);
        entries.iter().any(|(k, _)| k == "Notice")
            && entries.last().is_some_and(|(k, v)| k == "Reply" && v["text"] == "background done")
    });
    // Its own turn is over: an ask is answered as usual.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
}

#[test]
fn resumed_after_a_restart() {
    let (mut scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "before"]);
    assert_eq!(stdout(&out), "echo: before", "{}", stderr(&out));
    let before = thread(&scratch, &pane).len();

    scratch.restart();
    wait_for("the agent to resume", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
    // The conversation replayed as it loads isn't taken for new.
    let entries = thread(&scratch, &pane);
    assert!(!entries.iter().any(|(_, v)| v.to_string().contains("an old")), "{entries:?}");
    assert_eq!(entries.len(), before + 3, "{entries:?}");
}

#[test]
fn started_with_a_task() {
    let scratch = Scratch::with_config(&config(&format!("[acp]\nclaude = \"python3 '{ADAPTER}'\"\n")));
    // Started with a task, plain `claude` runs headless (`headless-tasks`).
    let out = scratch.artty(&["new", "--background", "--agent", "claude", "--task", "first"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    wait_for("its answer", || {
        thread(&scratch, &pane).iter().any(|(k, v)| k == "Reply" && v["text"] == "echo: first")
    });
    assert!(stdout(&scratch.artty(&["agents"])).contains("claude-acp"));
}

#[test]
fn a_long_ask() {
    let (scratch, pane) = started();
    // Read in pieces: the paste's end may come split across them.
    let long: String = (0..400).map(|n| format!("line {n} of a long message\n")).collect();
    let long = long.trim_end();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "30", long]);
    assert_eq!(stdout(&out), format!("echo: {long}"), "{}", stderr(&out));
}

#[test]
fn its_own_turn_interrupted() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "bgslow"]);
    assert_eq!(stdout(&out), "started", "{}", stderr(&out));
    wait_for("its own turn", || thread(&scratch, &pane).iter().any(|(k, _)| k == "Notice"));
    let out = scratch.artty(&["send", "--tab", &pane, "--no-enter", "\x1b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    // Over: asks go on.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
    assert!(thread(&scratch, &pane).iter().any(|(k, _)| k == "Interrupted"));
}

#[test]
fn its_hooks_keep_quiet() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "hook"]);
    assert_eq!(stdout(&out), "echo: hook", "{}", stderr(&out));
    let replies: Vec<Value> = thread(&scratch, &pane)
        .into_iter()
        .filter(|(k, _)| k == "Reply")
        .map(|(_, v)| v["text"].clone())
        .collect();
    assert_eq!(replies, ["echo: hook"]);
}

#[test]
fn an_adapter_that_fails_says_why() {
    let scratch =
        Scratch::with_config(&config("[acp]\nclaude = \"echo no such adapter here >&2; exit 1\"\n"));
    let out = scratch.artty(&["new", "--background", "--agent", "claude-acp"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    // The tab stays, saying why.
    wait_for("the adapter's error", || {
        let screen = stdout(&scratch.artty(&["read", "--tab", &pane, "--screen"]));
        screen.contains("no such adapter here") && screen.contains("a key closes this")
    });
}

#[test]
fn what_it_is_doing() {
    let (scratch, pane) = started();
    no_wait(&scratch, &pane, "busy");
    // The tool in use, by its own title (not the generic first one).
    wait_for("its activity", || {
        stdout(&scratch.artty(&["agents", "--json"]))
            .contains("\"message\": \"cargo test --workspace\"")
    });
    scratch.artty(&["send", "--tab", &pane, "--no-enter", "\x1b"]);
    wait_for("it to stop", || {
        let agents = stdout(&scratch.artty(&["agents", "--json"]));
        agents.contains("\"state\": \"idle\"")
    });
}

#[test]
fn an_edit_shown_before_it_is_allowed() {
    let (scratch, pane) = started();
    let file = scratch.dir.join("draft.md");
    no_wait(&scratch, &pane, &format!("edit {}", file.display()));
    wait_for("its permission request", || {
        thread(&scratch, &pane).iter().any(|(k, _)| k == "Permission")
    });
    let entries = thread(&scratch, &pane);
    let (_, permission) = entries.iter().find(|(k, _)| k == "Permission").unwrap();
    assert_eq!(permission["input"]["new_string"], "edited\n", "{permission:?}");
}

#[test]
fn a_thread_cleared() {
    let (mut scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "to be forgotten"]);
    assert_eq!(stdout(&out), "echo: to be forgotten", "{}", stderr(&out));
    let out = scratch.artty(&["thread", "--clear", "--tab", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    let left = thread(&scratch, &pane);
    assert!(left.is_empty(), "{left:?}");
    // Gone on disk too; the agent goes on.
    scratch.restart();
    wait_for("the agent to resume", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    let entries = thread(&scratch, &pane);
    assert!(!entries.iter().any(|(_, v)| v.to_string().contains("forgotten")), "{entries:?}");
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "again"]);
    assert_eq!(stdout(&out), "echo: again", "{}", stderr(&out));
}

#[test]
fn a_copy_of_a_conversation() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "which"]);
    assert_eq!(stdout(&out), "session: fake-acp-session", "{}", stderr(&out));
    let before = thread(&scratch, &pane);

    let out = scratch.artty(&[
        "new",
        "--background",
        "--agent",
        "claude",
        "--fork",
        "fake-acp-session",
        "--task",
        "which",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let copy = stdout(&out);
    wait_for("the copy's answer", || {
        thread(&scratch, &copy)
            .iter()
            .any(|(k, v)| k == "Reply" && v["text"] == "session: fork-of-fake-acp-session")
    });
    // The conversation copied isn't given anything.
    assert_eq!(thread(&scratch, &pane), before);
    // The copy is listed under the agent it's a copy of, with its own id.
    let agents: Value =
        serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"]))).unwrap();
    let listed = agents.as_array().unwrap();
    let find =
        |p: &str| listed.iter().find(|a| a["pane"] == p.parse::<u64>().unwrap()).unwrap().clone();
    assert_eq!(find(&copy)["session"], "fork-of-fake-acp-session", "{listed:?}");
    assert_eq!(find(&copy)["parent"].to_string(), pane, "{listed:?}");
    assert_eq!(find(&pane)["session"], "fake-acp-session");

    // Not another agent's, nor anything but an id.
    let out = scratch.artty(&["new", "--background", "--agent", "codex", "--fork", "x"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("only Claude Code"), "{}", stderr(&out));
    let out = scratch.artty(&["new", "--background", "--agent", "claude", "--fork", "a b;c"]);
    assert!(!out.status.success());
}

#[test]
fn who_started_whom_kept_in_a_restart() {
    let (mut scratch, pane) = started();
    let out =
        scratch.artty(&["new", "--background", "--agent", "claude", "--fork", "fake-acp-session"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let copy = stdout(&out);
    let parent_of = |scratch: &Scratch| {
        let agents: Value =
            serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"]))).unwrap();
        agents
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["session"] == "fork-of-fake-acp-session")
            .map(|a| (a["pane"].to_string(), a["parent"].to_string()))
    };
    wait_for("the copy to start", || parent_of(&scratch).is_some());
    assert_eq!(parent_of(&scratch), Some((copy, pane)));

    scratch.restart();
    wait_for("both to resume", || {
        let agents = stdout(&scratch.artty(&["agents", "--json"]));
        agents.contains("\"fake-acp-session\"") && agents.contains("fork-of-fake-acp-session")
    });
    let (copy, parent) = parent_of(&scratch).unwrap();
    let agents: Value =
        serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"]))).unwrap();
    let source = agents
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["session"] == "fake-acp-session")
        .map(|a| a["pane"].to_string())
        .unwrap();
    assert_ne!(copy, source);
    assert_eq!(parent, source);
}

#[test]
fn past_conversations_listed() {
    let (scratch, pane) = started();
    // Two conversations had here: one's the agent's own (going on: not
    // listed), one's over.
    let project = scratch.dir.join(".claude/projects/-src");
    std::fs::create_dir_all(&project).unwrap();
    let transcript = |title: &str| {
        [
            r#"{"type":"user","uuid":"a","parentUuid":null,"cwd":"/src","message":{"role":"user","content":"Plan the parser"}}"#.to_owned(),
            r#"{"type":"assistant","uuid":"b","parentUuid":"a","message":{"content":[{"type":"text","text":"Table-driven."}]}}"#.to_owned(),
            format!(r#"{{"type":"ai-title","aiTitle":"{title}"}}"#),
        ]
        .join("\n")
    };
    std::fs::write(project.join("fake-acp-session.jsonl"), transcript("Going on")).unwrap();
    std::fs::write(project.join("over-1.jsonl"), transcript("Parser plan")).unwrap();

    let out = scratch.artty(&["sessions", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let listed: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let ids: Vec<&str> =
        listed.as_array().unwrap().iter().filter_map(|h| h["session"].as_str()).collect();
    assert_eq!(ids, ["over-1"], "{listed}");
    assert_eq!(listed[0]["title"], "Parser plan");
    let out = scratch.artty(&["sessions", "--search", "table-driven"]);
    assert!(
        stdout(&out).contains("over-1") && !stdout(&out).contains("fake-acp"),
        "{}",
        stdout(&out)
    );

    let out = scratch.artty(&["sessions", "over-1"]);
    assert_eq!(stdout(&out), "── user\nPlan the parser\n\n── agent\nTable-driven.");
    let out = scratch.artty(&["sessions", "nothing-1"]);
    assert!(!out.status.success());
    let _ = pane;
}

/// A pane whose "shell" says a command ran (shell integration's marks):
/// "hello", "world", then exit 3; and stays.
fn a_command_that_fails(scratch: &Scratch) -> String {
    let script = r#"sleep 2; printf '\033]133;A\007$ \033]133;B\007'; printf '\033]133;C\007'; echo hello; echo world; printf '\033]133;D;3\007'; sleep 60"#;
    let out = scratch.artty(&["new", "--background", "--", "sh", "-c", script]);
    assert!(out.status.success(), "{}", stderr(&out));
    stdout(&out)
}

#[test]
fn a_command_finishing_handed_to_an_agent() {
    let (scratch, agent) = started();
    let watched = a_command_that_fails(&scratch);
    let out =
        scratch.artty(&["when", "--tab", &watched, "--failed", "--ask", &agent, "Look at why."]);
    assert!(out.status.success(), "{}", stderr(&out));
    let listed = stdout(&scratch.artty(&["when", "--list"]));
    assert!(listed.contains(&format!("if it fails → ask pane {agent}: Look at why.")), "{listed}");
    // The agent is asked: what ran, how it ended, its last lines, the note.
    wait_for("the agent asked", || {
        thread(&scratch, &agent).iter().any(|(k, v)| {
            k == "Reply" && v["text"].as_str().is_some_and(|t| t.contains("failed (exit 3)"))
        })
    });
    let entries = thread(&scratch, &agent);
    let prompt = entries
        .iter()
        .find_map(|(k, v)| {
            (k == "Prompt").then(|| v["text"].as_str().unwrap_or_default().to_owned())
        })
        .filter(|t| t.contains("exit 3"))
        .expect("asked");
    assert!(prompt.contains("hello\nworld"), "{prompt}");
    assert!(prompt.ends_with("Look at why."), "{prompt}");
    // Once: gone.
    assert_eq!(stdout(&scratch.artty(&["when", "--list"])), "");
}

#[test]
fn a_command_finishing_handed_to_a_new_agent() {
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    let watched = a_command_that_fails(&scratch);
    let out = scratch.artty(&["when", "--tab", &watched, "--new"]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("a new agent with it", || {
        let agents: Value = serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"])))
            .unwrap_or(Value::Null);
        agents.as_array().is_some_and(|list| {
            list.iter().any(|a| {
                let pane = a["pane"].to_string();
                thread(&scratch, &pane).iter().any(|(k, v)| {
                    k == "Reply" && v["text"].as_str().is_some_and(|t| t.contains("in tab"))
                })
            })
        })
    });
    // Asking nobody, from outside a pane: refused, saying so.
    let out = scratch.artty(&["when", "--tab", &watched]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("who handles it"), "{}", stderr(&out));
}

#[test]
fn a_when_kept_in_a_restart() {
    let (mut scratch, agent) = started();
    let out = scratch.artty(&["new", "--background", "--", "sleep", "600"]);
    let watched = stdout(&out);
    let out = scratch.artty(&["when", "--tab", &watched, "--every", "--ask", &agent, "Check it."]);
    assert!(out.status.success(), "{}", stderr(&out));
    scratch.restart();
    wait_for("it back", || {
        stdout(&scratch.artty(&["when", "--list"])).contains("every time it finishes")
    });
    assert!(stdout(&scratch.artty(&["when", "--list"])).ends_with("Check it."));
    // And cancelled.
    let id =
        stdout(&scratch.artty(&["when", "--list"])).split_whitespace().next().unwrap().to_owned();
    assert!(scratch.artty(&["when", "--cancel", &id]).status.success());
    assert_eq!(stdout(&scratch.artty(&["when", "--list"])), "");
}

/// A tab, as `artty list` has it.
fn tab(scratch: &Scratch, pane: &str) -> Value {
    let out = scratch.artty(&["list", "--json"]);
    let list: Value = serde_json::from_str(&stdout(&out)).unwrap_or(Value::Null);
    let tabs = list.as_array().cloned().unwrap_or_default();
    let tab = tabs.iter().find(|t| t["id"] == pane.parse::<u64>().unwrap_or(0));
    tab.cloned().unwrap_or(Value::Null)
}

/// A tab's status, as `artty list` has it.
fn status(scratch: &Scratch, pane: &str) -> String {
    tab(scratch, pane)["status"].as_str().unwrap_or_default().to_owned()
}

/// Whether a process whose command line has `text` runs.
fn running(text: &str) -> bool {
    std::process::Command::new("pgrep")
        .args(["-fx", text])
        .output()
        .is_ok_and(|out| out.status.success())
}

#[test]
fn closed_with_what_it_started() {
    // The adapter leaves a process of its own (as npx leaves node, and
    // node the agent): it ends with the tab.
    let marker = if IN_SERVER { "sleep 4711" } else { "sleep 4712" };
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"{marker} & ARTTY_BIN='{ARTTY}' exec python3 '{ADAPTER}'\"\n"
    )));
    let out = scratch.artty(&["new", "--background", "--agent", "claude-acp"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    wait_for("the agent to start", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    assert!(running(marker));
    let out = scratch.artty(&["close", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("what it started to end", || !running(marker));
}

#[test]
fn asleep_and_woken_into_its_conversation() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "before"]);
    assert_eq!(stdout(&out), "echo: before", "{}", stderr(&out));
    let out = scratch.artty(&["sleep", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("it to sleep", || status(&scratch, &pane) == "asleep");
    // An ask wakes it, into the same conversation, and waits for it.
    let out = scratch.artty(&["ask", "--tab", &pane, "--timeout", "30", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
    let screen = stdout(&scratch.artty(&["read", "--tab", &pane, "--screen"]));
    assert!(screen.contains("conversation fake-acp-session"), "{screen}");
}

/// The permission request waiting (for an Edit): its id.
fn permission_waiting(scratch: &Scratch) -> String {
    let mut request = String::new();
    wait_for("the permission request", || {
        let out = stdout(&scratch.artty(&["approvals", "--json"]));
        let list: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
        let pending = list
            .as_array()
            .and_then(|l| l.iter().find(|a| a["state"] == "pending" && a["tool_name"] == "Edit"));
        if let Some(found) = pending {
            request = found["id"].to_string();
        }
        pending.is_some()
    });
    request
}

#[test]
fn a_new_build_taking_over() {
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "pid"]);
    let before = stdout(&out);
    assert!(before.starts_with("pid: "), "{before} {}", stderr(&out));
    scratch.hand_over();
    // The same adapter, carried on (not started again).
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "pid"]);
    assert_eq!(stdout(&out), before, "{}", stderr(&out));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
}

#[test]
fn a_turn_under_way_carried_across_a_new_build() {
    let (scratch, pane) = started();
    let id = no_wait(&scratch, &pane, "later");
    wait_for("the turn to start", || thread(&scratch, &pane).iter().any(|(k, _)| k == "Prompt"));
    scratch.hand_over();
    let out = scratch.artty(&["ask", "--result", &id, "--timeout", "20"]);
    assert_eq!(stdout(&out), "echo: later", "{}", stderr(&out));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "next"]);
    assert_eq!(stdout(&out), "echo: next", "{}", stderr(&out));
}

#[test]
fn a_permission_request_carried_across_a_new_build() {
    if !IN_SERVER {
        // `artty acp` doesn't: what it put the request to goes with the
        // earlier build, and it doesn't put it again (only y / n answer it).
        return;
    }
    let (scratch, pane) = started();
    let file = scratch.dir.join("notes.txt");
    let id = no_wait(&scratch, &pane, &format!("edit {}", file.display()));
    permission_waiting(&scratch);
    scratch.hand_over();
    // Still asked, and answered from artty.
    let request = permission_waiting(&scratch);
    let out = scratch.artty(&["approval", "allow", &request]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = scratch.artty(&["ask", "--result", &id, "--timeout", "20"]);
    assert_eq!(stdout(&out), "edited", "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "edited\n");
}

#[test]
fn a_crash_leaves_no_adapter_behind() {
    let (mut scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "pid"]);
    let pid = stdout(&out).trim_start_matches("pid: ").to_owned();
    assert!(pid.parse::<u32>().is_ok(), "{pid} {}", stderr(&out));
    scratch.crash();
    // Its stdin gone with the server, the adapter ends: a conversation the
    // new server resumes isn't carried on by two.
    let alive =
        || std::process::Command::new("kill").args(["-0", &pid]).status().is_ok_and(|s| s.success());
    wait_for("the old adapter to end", || !alive());
}

#[test]
fn a_crash_leaves_nothing_it_started() {
    // The adapter leaves a process of its own (an agent's): a crash of the
    // server ends it too, as closing its tab does.
    let marker = if IN_SERVER { "sleep 4721" } else { "sleep 4722" };
    let mut scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"{marker} & ARTTY_BIN='{ARTTY}' exec python3 '{ADAPTER}'\"\n"
    )));
    let out = scratch.artty(&["new", "--background", "--agent", "claude-acp"]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("the agent to start", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    assert!(running(marker));
    scratch.crash();
    wait_for("what it started to end", || !running(marker));
}

/// An app's view of the scratch server's conversations: connected, asking
/// for them (`extension::CONVERSATIONS`).
struct Watching {
    client: artty_client::Client,
    events: std::sync::mpsc::Receiver<artty_client::Event>,
    shown: std::collections::HashMap<u64, artty_core::conversation::Shown>,
}

impl Watching {
    fn new(scratch: &Scratch) -> Watching {
        let socket = if cfg!(target_os = "macos") {
            scratch.dir.join("t/artty-server.sock")
        } else {
            // SAFETY: getuid can't fail.
            scratch.dir.join(format!("t/artty-{}/server.sock", unsafe { common::libc_getuid() }))
        };
        let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
        let link = artty_client::Link::socket(stream).unwrap();
        let kinds = [artty_core::protocol::extension::CONVERSATIONS];
        let (client, events) = artty_client::Client::start_with(link, "test", &kinds).unwrap();
        client.watch_conversations().unwrap();
        Watching { client, events, shown: Default::default() }
    }

    /// Wait till `pane`'s conversation is as `done` says.
    fn until(&mut self, pane: &str, mut done: impl FnMut(&artty_core::conversation::Shown) -> bool) {
        let pane: u64 = pane.parse().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if self.shown.get(&pane).is_some_and(&mut done) {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "waited too long: {:?}", self.shown.get(&pane));
            if let Ok(artty_client::Event::Conversation(changed)) = self.events.recv_timeout(left) {
                let shown = self.shown.entry(changed.pane).or_default();
                if changed.whole {
                    *shown = Default::default();
                }
                for change in &changed.changes {
                    shown.apply(change);
                }
            }
        }
    }
}

fn says(shown: &artty_core::conversation::Shown, text: &str) -> bool {
    use artty_core::conversation::Item;
    shown.items.iter().any(|(_, item)| matches!(item, Item::Agent { text: t } if t == text))
}

#[test]
fn its_conversation_sent_to_apps() {
    use artty_core::conversation::{Item, State};
    if !IN_SERVER {
        // (`artty acp` tells the server only what hooks would.)
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "hello there"]);
    assert_eq!(stdout(&out), "echo: hello there", "{}", stderr(&out));
    app.until(&pane, |shown| {
        says(shown, "echo: hello there")
            && matches!(shown.state, Some(State::Idle { .. }))
            && shown.agent == "claude"
            && shown
                .items
                .iter()
                .any(|(_, i)| matches!(i, Item::User { text, .. } if text == "hello there"))
    });

    // A permission request, and how it went.
    let file = scratch.dir.join("notes.txt");
    let id = no_wait(&scratch, &pane, &format!("edit {}", file.display()));
    app.until(&pane, |shown| matches!(shown.state, Some(State::NeedsYou)));
    let request = permission_waiting(&scratch);
    scratch.artty(&["approval", "allow", &request]);
    scratch.artty(&["ask", "--result", &id, "--timeout", "20"]);
    app.until(&pane, |shown| {
        let decided = shown.items.iter().any(|(_, i)| {
            matches!(i, Item::Permission { decided: Some(d), .. } if d == "allow_once")
        });
        let tool = shown.items.iter().any(|(_, i)| matches!(i, Item::Tool { title, .. } if title == "Edit notes.txt"));
        decided && tool && says(shown, "edited")
    });

    // Across a new build taking over: as it stood, to an app connecting
    // after.
    scratch.hand_over();
    let mut after = Watching::new(&scratch);
    after.until(&pane, |shown| says(shown, "echo: hello there") && says(shown, "edited"));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "more"]);
    assert_eq!(stdout(&out), "echo: more", "{}", stderr(&out));
    after.until(&pane, |shown| says(shown, "echo: more"));
}

#[test]
fn a_subagents_own_end_isnt_its_turns() {
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "delegate"]);
    assert_eq!(stdout(&out), "delegated", "{}", stderr(&out));
}

#[test]
fn resumed_with_its_history_for_apps() {
    use artty_core::conversation::Item;
    if !IN_SERVER {
        return;
    }
    let (mut scratch, pane) = started();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "before"]);
    assert_eq!(stdout(&out), "echo: before", "{}", stderr(&out));
    scratch.restart();
    wait_for("the agent to resume", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    // Its history, as the adapter replays it.
    let mut app = Watching::new(&scratch);
    app.until(&pane, |shown| {
        let user = shown
            .items
            .iter()
            .any(|(_, i)| matches!(i, Item::User { text, .. } if text == "an old message"));
        user && says(shown, "an old reply")
    });
}

#[test]
fn written_to_and_answered_from_an_app() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    app.until(&pane, |shown| matches!(shown.state, Some(State::Idle { .. })));

    // A message, as typed in the app.
    app.client.conversation_input(id, Input::Send { text: "from the app".into(), files: Vec::new() }).unwrap();
    app.until(&pane, |shown| says(shown, "echo: from the app"));
    // As any turn: in its thread too.
    wait_for("its thread", || {
        thread(&scratch, &pane).iter().any(|(k, v)| k == "Reply" && v["text"] == "echo: from the app")
    });

    // A permission request, answered in the app with one of its options.
    let file = scratch.dir.join("notes.txt");
    let text = format!("edit {}", file.display());
    app.client.conversation_input(id, Input::Send { text, files: Vec::new() }).unwrap();
    let mut request = None;
    app.until(&pane, |shown| {
        request = shown.items.iter().find_map(|(_, i)| match i {
            Item::Permission { request, options, decided: None, .. } => {
                options.iter().any(|o| o.kind == "allow_once").then_some(*request)
            },
            _ => None,
        });
        request.is_some()
    });
    let choice = "allow".to_owned();
    app.client.conversation_input(id, Input::Decide { request: request.unwrap(), choice }).unwrap();
    app.until(&pane, |shown| says(shown, "edited"));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "edited\n");
    // Answered here, its card in artty goes.
    wait_for("no request waiting in artty", || {
        !stdout(&scratch.artty(&["approvals", "--json"])).contains("\"pending\"")
    });

    // A turn stopped from the app.
    app.client.conversation_input(id, Input::Send { text: "slow".into(), files: Vec::new() }).unwrap();
    app.until(&pane, |shown| matches!(shown.state, Some(State::Running)));
    app.client.conversation_input(id, Input::Cancel { item: None }).unwrap();
    app.until(&pane, |shown| {
        matches!(&shown.state, Some(State::Idle { stop: Some(stop) }) if stop == "interrupted")
    });
}

#[test]
fn a_question_answered_from_an_app() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        // (`artty acp` shows no forms: the agent isn't told it may ask.)
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let ask = no_wait(&scratch, &pane, "ask");
    let mut request = None;
    app.until(&pane, |shown| {
        request = shown.items.iter().find_map(|(_, i)| match i {
            Item::Question { request, message, fields, answered: None, .. } if message == "Which color?" => {
                (fields.len() == 2).then_some(*request)
            },
            _ => None,
        });
        request.is_some() && matches!(shown.state, Some(State::NeedsYou))
    });
    // Waiting for it, as for a permission request: in artty too.
    wait_for("it to be waiting", || stdout(&scratch.artty(&["agents", "--json"])).contains("\"waiting\""));
    let content = Some(r#"{"question_0":"blue"}"#.to_owned());
    let input = Input::Answer { request: request.unwrap(), action: "accept".into(), content };
    app.client.conversation_input(id, input).unwrap();
    let out = scratch.artty(&["ask", "--result", &ask, "--timeout", "20"]);
    assert_eq!(stdout(&out), r#"answered: {"question_0": "blue"}"#, "{}", stderr(&out));
    app.until(&pane, |shown| {
        shown.items.iter().any(|(_, i)| {
            matches!(i, Item::Question { answered: Some((action, said)), .. } if action == "accept" && said == "Color: blue")
        })
    });

    // Declined.
    let ask = no_wait(&scratch, &pane, "ask");
    let mut request = None;
    app.until(&pane, |shown| {
        request = shown.items.iter().rev().find_map(|(_, i)| match i {
            Item::Question { request, answered: None, .. } => Some(*request),
            _ => None,
        });
        request.is_some()
    });
    let input = Input::Answer { request: request.unwrap(), action: "decline".into(), content: None };
    app.client.conversation_input(id, input).unwrap();
    let out = scratch.artty(&["ask", "--result", &ask, "--timeout", "20"]);
    assert_eq!(stdout(&out), "no answer: decline", "{}", stderr(&out));

    // Withdrawn, its turn stopped: dismissed.
    no_wait(&scratch, &pane, "ask");
    app.until(&pane, |shown| matches!(shown.state, Some(State::NeedsYou)));
    app.client.conversation_input(id, Input::Cancel { item: None }).unwrap();
    app.until(&pane, |shown| {
        let waiting = shown.items.iter().any(|(_, i)| matches!(i, Item::Question { answered: None, .. }));
        !waiting && matches!(shown.state, Some(State::Idle { .. }))
    });
}

#[test]
fn tool_calls_content_for_apps() {
    use artty_core::conversation::{Input, Item, ToolContent, ToolStatus};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let tool = |shown: &artty_core::conversation::Shown| {
        shown.items.iter().rev().find_map(|(item, i)| match i {
            Item::Tool { input: Some(input), content, status, cancel, .. } if input == "make all" => {
                Some((item.clone(), content.clone(), *status, *cancel))
            },
            _ => None,
        })
    };

    // A command: its output, as its terminal showed it, and its exit.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "run"]);
    assert_eq!(stdout(&out), "ran", "{}", stderr(&out));
    app.until(&pane, |shown| {
        tool(shown).is_some_and(|(_, content, status, _)| {
            status == ToolStatus::Done
                && matches!(&content[..], [ToolContent::Output { text, exit: Some(exit), .. }]
                    if text.contains("building") && text.contains("한글 ok") && exit == "exit 0")
        })
    });

    // An edit: its diff.
    let file = scratch.dir.join("notes.txt");
    let ask = no_wait(&scratch, &pane, &format!("edit {}", file.display()));
    let request = permission_waiting(&scratch);
    scratch.artty(&["approval", "allow", &request]);
    scratch.artty(&["ask", "--result", &ask, "--timeout", "20"]);
    app.until(&pane, |shown| {
        shown.items.iter().any(|(_, i)| {
            matches!(i, Item::Tool { content, .. }
                if content.iter().any(|c| matches!(c, ToolContent::Patch { patch, .. } if patch.contains("+edited"))))
        })
    });

    // A command stopped alone (its terminal): the turn goes on.
    let ask = no_wait(&scratch, &pane, "runlong");
    let mut item = String::new();
    app.until(&pane, |shown| {
        let found = tool(shown).filter(|(_, _, status, cancel)| *status == ToolStatus::Running && *cancel);
        if let Some((found, ..)) = &found {
            item = found.clone();
        }
        found.is_some()
    });
    app.client.conversation_input(id, Input::Cancel { item: Some(item) }).unwrap();
    let out = scratch.artty(&["ask", "--result", &ask, "--timeout", "20"]);
    assert_eq!(stdout(&out), "ran", "{}", stderr(&out));
    app.until(&pane, |shown| {
        tool(shown).is_some_and(|(_, content, status, cancel)| {
            status == ToolStatus::Failed
                && !cancel
                && matches!(&content[..], [ToolContent::Output { exit: Some(exit), .. }] if exit == "SIGTERM")
        })
    });
}

#[test]
fn a_subagents_own_conversation_for_apps() {
    use artty_core::conversation::{Input, Item, ToolStatus};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let row = |shown: &artty_core::conversation::Shown| {
        shown.items.iter().rev().find_map(|(item, i)| match i {
            Item::Tool { child: Some(session), status, cancel, input, title, .. } if title == "Helper" => {
                Some((item.clone(), session.clone(), *status, *cancel, input.clone()))
            },
            _ => None,
        })
    };
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "delegate"]);
    assert_eq!(stdout(&out), "delegated", "{}", stderr(&out));
    app.until(&pane, |shown| {
        let Some((_, session, status, _, input)) = row(shown) else { return false };
        let Some((_, own)) = shown.children.iter().find(|(s, _)| *s == session) else { return false };
        let task = own.items.iter().any(|(_, i)| matches!(i, Item::User { text, .. } if text == "Look into it"));
        let tool = own.items.iter().any(|(_, i)| matches!(i, Item::Tool { title, .. } if title == "Read notes"));
        let words = own.items.iter().any(|(_, i)| matches!(i, Item::Agent { text } if text == "the child's own words"));
        status == ToolStatus::Done && input.as_deref() == Some("Looks into it") && task && tool && words
    });

    // One stopped alone: its parent's turn goes on.
    let ask = no_wait(&scratch, &pane, "delegatelong");
    let mut item = String::new();
    app.until(&pane, |shown| {
        let running = row(shown).filter(|(_, _, status, cancel, _)| *status == ToolStatus::Running && *cancel);
        if let Some((found, ..)) = &running {
            item = found.clone();
        }
        running.is_some()
    });
    app.client.conversation_input(id, Input::Cancel { item: Some(item) }).unwrap();
    let out = scratch.artty(&["ask", "--result", &ask, "--timeout", "20"]);
    assert_eq!(stdout(&out), "delegation stopped", "{}", stderr(&out));
    app.until(&pane, |shown| row(shown).is_some_and(|(_, _, status, cancel, _)| status == ToolStatus::Cancelled && !cancel));
}

#[test]
fn its_settings_and_commands_for_apps() {
    use artty_core::conversation::{Input, OptionKind};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    app.until(&pane, |shown| {
        let mode = shown.options.iter().find(|o| o.id == "mode");
        let model = shown.options.iter().find(|o| o.id == "model");
        matches!(mode.map(|o| &o.kind), Some(OptionKind::Select { value, .. }) if value == "default")
            && matches!(model.map(|o| &o.kind), Some(OptionKind::Select { values, .. })
                if values.iter().all(|v| v.group.as_deref() == Some("Recommended")))
            && shown.commands.iter().any(|c| c.name == "review" && c.hint.as_deref() == Some("what to review"))
    });
    // Changed from the app: a select's, a toggle's.
    app.client.conversation_input(id, Input::SetOption { id: "mode".into(), value: "plan".into() }).unwrap();
    app.client.conversation_input(id, Input::SetOption { id: "fast".into(), value: "true".into() }).unwrap();
    app.until(&pane, |shown| {
        let mode = shown.options.iter().find(|o| o.id == "mode").map(|o| &o.kind);
        let fast = shown.options.iter().find(|o| o.id == "fast").map(|o| &o.kind);
        matches!(mode, Some(OptionKind::Select { value, .. }) if value == "plan")
            && fast == Some(&OptionKind::Boolean { value: true })
    });
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "mode?"]);
    assert_eq!(stdout(&out), "mode: plan, fast: true", "{}", stderr(&out));
    // A command, as a message.
    app.client.conversation_input(id, Input::Send { text: "/review the diff".into(), files: Vec::new() }).unwrap();
    app.until(&pane, |shown| says(shown, "reviewing: the diff"));
    // Kept across a restart: offered again as it's resumed.
    let mut scratch = scratch;
    scratch.restart();
    let mut after = Watching::new(&scratch);
    after.until(&pane, |shown| {
        shown.commands.iter().any(|c| c.name == "review")
            && matches!(shown.options.iter().find(|o| o.id == "mode").map(|o| &o.kind), Some(OptionKind::Select { .. }))
    });
}

#[test]
fn its_thoughts_notices_compactions_usage_and_background_for_apps() {
    use artty_core::conversation::{Background, Item, Usage};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "extras"]);
    assert_eq!(stdout(&out), "extras said", "{}", stderr(&out));
    app.until(&pane, |shown| {
        let item = |f: &dyn Fn(&Item) -> bool| shown.items.iter().any(|(_, i)| f(i));
        item(&|i| matches!(i, Item::Thought { text } if text == "Weighing the options"))
            && item(&|i| matches!(i, Item::Notice { text, severity: Some(s) }
                if s == "warning" && text == "MCP server unavailable\nContinuing without it."))
            && item(&|i| matches!(i, Item::Compaction { status, summary }
                if status == "completed" && summary == "Kept: the plan"))
            && shown.usage == Usage { used: Some(53000), size: Some(200000), cost: Some((0.045, "USD".into())) }
            && matches!(&shown.background, Some(list) if list.len() == 1
                && list[0] == Background { kind: "tool_call".into(), id: list[0].id.clone() }
                && list[0].id.starts_with("watch-"))
    });
    // Its background work done: the list said empty.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "quiet"]);
    assert_eq!(stdout(&out), "quiet now", "{}", stderr(&out));
    app.until(&pane, |shown| shown.background == Some(Vec::new()));
    // Resumed: the thought replayed with the conversation; usage as said now.
    let mut scratch = scratch;
    scratch.restart();
    let mut after = Watching::new(&scratch);
    after.until(&pane, |shown| {
        shown.items.iter().any(|(_, i)| matches!(i, Item::Thought { text } if text == "an old thought"))
            && shown.usage.used == Some(1000)
    });
}

#[test]
fn renamed_and_given_files_from_apps() {
    use artty_core::conversation::Input;
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    // Renamed in artty: the agent told, its title kept.
    let out = scratch.artty(&["rename", "--tab", &pane, "Fix the build"]);
    assert!(out.status.success(), "{}", stderr(&out));
    app.until(&pane, |shown| shown.title.as_deref() == Some("Fix the build"));
    // Files with a message: an image as one, the rest as links.
    let image = scratch.dir.join("shot.png");
    std::fs::write(&image, [0x89, b'P', b'N', b'G', 0, 0, 0, 0]).unwrap();
    let notes = scratch.dir.join("notes.txt");
    std::fs::write(&notes, "notes").unwrap();
    let files = vec![image.to_string_lossy().into_owned(), notes.to_string_lossy().into_owned()];
    app.client.conversation_input(id, Input::Send { text: "files?".into(), files }).unwrap();
    app.until(&pane, |shown| says(shown, "got: image image/png 12b, link notes.txt True"));
    // Shown with the message: its files by name.
    app.until(&pane, |shown| {
        shown.items.iter().any(|(_, item)| matches!(item,
            artty_core::conversation::Item::User { text, .. } if text == "files?\n📎 shot.png\n📎 notes.txt"))
    });
}

#[test]
fn signed_in_from_apps() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        return;
    }
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    let mut app = Watching::new(&scratch);
    let opened = |name: &str| {
        let work = scratch.dir.join(name);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("needs-login"), "").unwrap();
        let cwd = work.to_string_lossy().into_owned();
        let out = scratch.artty(&["new", "--background", "--cwd", &cwd, "--agent", "claude-acp"]);
        assert!(out.status.success(), "{}", stderr(&out));
        (stdout(&out), work)
    };
    let asks = |shown: &artty_core::conversation::Shown| {
        shown.items.iter().any(|(_, item)| matches!(item, Item::SignIn { methods, .. }
            if methods.len() == 2 && !methods[0].terminal && methods[1].terminal))
            && shown.state == Some(State::NeedsYou)
    };
    let signed_in = |shown: &artty_core::conversation::Shown| {
        shown.items.iter().any(|(_, item)| matches!(item, Item::Notice { text, .. } if text == "Signed in."))
            && matches!(shown.state, Some(State::Idle { .. }))
    };
    // The agent's own way: signed in, the conversation opened.
    let (pane, _) = opened("by-agent");
    app.until(&pane, asks);
    let id: u64 = pane.parse().unwrap();
    app.client.conversation_input(id, Input::SignIn { method: "fake-login".into() }).unwrap();
    app.until(&pane, signed_in);
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "hello"]);
    assert_eq!(stdout(&out), "echo: hello", "{}", stderr(&out));

    // A terminal's: a pane below runs the adapter to sign in; then started
    // again.
    let (pane, work) = opened("by-terminal");
    app.until(&pane, asks);
    let id: u64 = pane.parse().unwrap();
    let panes = || stdout(&scratch.artty(&["list"])).lines().count();
    let before = panes();
    app.client.conversation_input(id, Input::SignIn { method: "term-login".into() }).unwrap();
    wait_for("the sign-in pane, signed in", || !work.join("needs-login").exists());
    assert!(panes() > before || !work.join("needs-login").exists());
    app.client.conversation_input(id, Input::Restart).unwrap();
    app.until(&pane, signed_in);
}

#[test]
fn its_account_quota_and_keys_for_apps() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    // Its account (its label only) and quota.
    app.until(&pane, |shown| {
        shown.account.as_deref() == Some("Fake Pro")
            && shown.quota.iter().map(|m| (m.label.as_str(), m.used_percent)).collect::<Vec<_>>()
                == [("5-hour", Some(42.)), ("7-day", Some(85.))]
    });
    // Each message keyed.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "key?"]);
    assert_eq!(stdout(&out), "key: yes", "{}", stderr(&out));
    // Stopped at its length limit: said so.
    app.client.conversation_input(id, Input::Send { text: "maxed".into(), files: Vec::new() }).unwrap();
    app.until(&pane, |shown| shown.state == Some(State::Idle { stop: Some("max_tokens".into()) }));
    // A message refused for want of signing in: the ways to.
    app.client.conversation_input(id, Input::Send { text: "signedout".into(), files: Vec::new() }).unwrap();
    app.until(&pane, |shown| shown.items.iter().any(|(_, i)| matches!(i, Item::SignIn { .. })));
    // Signed out: no account.
    app.client.conversation_input(id, Input::SignOut).unwrap();
    app.until(&pane, |shown| shown.account.is_none());
}

#[test]
fn subagents_deeper_for_apps() {
    use artty_core::conversation::{Input, Item};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "deep"]);
    assert_eq!(stdout(&out), "went deep", "{}", stderr(&out));
    app.until(&pane, |shown| {
        let Some((_, child)) = shown.children.iter().find(|(s, _)| s.starts_with("child-")) else {
            return false;
        };
        // Its own notice, compaction and usage; its own subagent, in it.
        let notice = child.items.iter().any(|(_, i)| matches!(i, Item::Notice { text, .. } if text == "Child notice"));
        let compaction = child.items.iter().any(|(_, i)| matches!(i, Item::Compaction { summary, .. } if summary == "child kept"));
        let grand = child.children.iter().any(|(s, g)| s.starts_with("grand-")
            && g.items.iter().any(|(_, i)| matches!(i, Item::Agent { text } if text == "the grandchild's words")));
        notice && compaction && child.usage.used == Some(7000) && grand
            && !shown.children.iter().any(|(s, _)| s.starts_with("grand-"))
            && shown.usage.used.is_none_or(|used| used != 7000)
    });
    // A tool call's files.
    app.until(&pane, |shown| {
        shown.items.iter().any(|(_, i)| matches!(i, Item::Tool { locations, .. }
            if locations == &["/src/a.rs:12".to_owned(), "/src/b.rs".to_owned()]))
    });
    // A subagent's permission request: said whose, and for what.
    scratch.ask(&["--tab", &pane, "--no-wait", "childask"]);
    app.until(&pane, |shown| {
        shown.items.iter().any(|(_, i)| matches!(i, Item::Permission { from: Some(from), command: Some(c), decided: None, .. }
            if from == "Helper" && c == "make all"))
    });
    let request = app.shown[&id]
        .items
        .iter()
        .find_map(|(_, i)| match i {
            Item::Permission { request, decided: None, .. } => Some(*request),
            _ => None,
        })
        .unwrap();
    app.client.conversation_input(id, Input::Decide { request, choice: "allow".into() }).unwrap();
    app.until(&pane, |shown| says(shown, "child allowed"));
}

#[test]
fn forked_from_a_message() {
    use artty_core::conversation::Input;
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "first"]);
    assert_eq!(stdout(&out), "echo: first", "{}", stderr(&out));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "second"]);
    assert_eq!(stdout(&out), "echo: second", "{}", stderr(&out));
    // Before the second message: a fork point, at its item.
    let at_second = |shown: &artty_core::conversation::Shown| {
        shown.fork_points.iter().find(|p| p.before
            && shown.items.iter().any(|(item, i)| *item == p.item
                && matches!(i, artty_core::conversation::Item::User { text, .. } if text == "second")))
            .map(|p| p.cursor.clone())
    };
    app.until(&pane, |shown| at_second(shown).is_some());
    let cursor = at_second(&app.shown[&id]).unwrap();
    let before = stdout(&scratch.artty(&["list"])).lines().count();
    app.client.conversation_input(id, Input::Fork { cursor: cursor.clone() }).unwrap();
    // A new tab: the conversation forked up to that point.
    wait_for("the fork's tab", || stdout(&scratch.artty(&["list"])).lines().count() > before);
    let list = stdout(&scratch.artty(&["list"]));
    let fork = list
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().find(|w| w.parse::<u64>().is_ok()).map(str::to_owned))
        .find(|p| *p != pane)
        .unwrap();
    wait_for("the fork to be ready", || {
        stdout(&scratch.artty(&["agents", "--json"])).matches("claude-acp").count() >= 2
            && !stdout(&scratch.artty(&["agents", "--json"])).contains("starting")
    });
    // Shown with what it has (replayed as it's resumed).
    let fork_id: u64 = fork.parse().unwrap();
    app.until(&fork, |shown| {
        shown.items.iter().any(|(_, i)| matches!(i, artty_core::conversation::Item::User { text, .. } if text == "an old message"))
    });
    let _ = fork_id;
    let out = scratch.ask(&["--tab", &fork, "--timeout", "20", "which"]);
    let expected = format!("session: fork-of-fake-acp-session-at-{}", cursor.replace(':', "-"));
    assert_eq!(stdout(&out), expected, "{}", stderr(&out));
}

#[test]
fn queued_and_taken_back_from_apps() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let send = |app: &mut Watching, text: &str| {
        let input = Input::Send { text: text.into(), files: Vec::new() };
        app.client.conversation_input(id, input).unwrap();
    };
    send(&mut app, "slow");
    app.until(&pane, |shown| matches!(shown.state, Some(State::Running)));
    // Written during the turn: waiting for its end, shown as waiting.
    send(&mut app, "later one");
    send(&mut app, "later two");
    app.until(&pane, |shown| shown.queued.len() == 2);
    let first = app.shown[&id].queued[0].clone();
    assert_eq!(first.text, "later one");
    // Taken back: no longer waiting.
    app.client.conversation_input(id, Input::Unqueue { id: first.id }).unwrap();
    app.until(&pane, |shown| shown.queued.len() == 1 && shown.queued[0].text == "later two");
    // The turn's end: the one left sent, the one taken back not.
    app.client.conversation_input(id, Input::Cancel { item: None }).unwrap();
    app.until(&pane, |shown| says(shown, "echo: later two") && shown.queued.is_empty());
    let sent = |text: &str| {
        app.shown[&id]
            .items
            .iter()
            .any(|(_, item)| matches!(item, Item::User { text: t, .. } if t == text))
    };
    assert!(sent("later two"));
    assert!(!sent("later one"));
}

#[test]
fn new_sessions_from_apps() {
    use artty_core::control::{Request, Response};
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    // (A window to open tabs in.)
    let out = scratch.artty(&["new", "--background"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let app = Watching::new(&scratch);
    // What a new session can start here: each agent artty knows, Claude
    // Code as a conversation (its adapter's program, python3, is here).
    let Ok(Response::Startable { agents }) = app.client.control(&Request::Startable) else {
        panic!("no answer");
    };
    let ids: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["claude", "codex", "agy"]);
    assert_eq!(agents[0].conversation, Some(true));
    assert_eq!(agents[0].missing, None);
    app.client.list_windows().unwrap();
    let window = loop {
        match app.events.recv_timeout(Duration::from_secs(10)) {
            Ok(artty_client::Event::Windows(windows)) => break windows[0].window,
            Ok(_) => {},
            Err(err) => panic!("no windows: {err}"),
        }
    };
    // Its conversation, in a new tab.
    let spec = artty_core::protocol::PaneSpec {
        command: Some(vec!["claude-acp".into()]),
        ..Default::default()
    };
    app.client.new_tab_with(window, None, spec).unwrap();
    wait_for("its conversation", || {
        stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp")
    });
    // A shell whose first command is given (an agent's terminal UI, an
    // install): run in it.
    let marker = scratch.dir.join("ran-in-its-shell");
    let argv = vec!["touch".to_owned(), marker.display().to_string()];
    app.client.new_tab_running(window, None, argv).unwrap();
    wait_for("it to run in the new tab's shell", || marker.exists());
}

/// An app reading numbered changes (`extension::CONVERSATIONS_RESUME`).
/// Once an app watching conversations has `pane`'s as it stands: what it
/// hears from then on (a message being had, say) it hears as it comes. (A
/// watch and another app's input race; what's sent whole never says a
/// message was had.)
fn watching(events: &std::sync::mpsc::Receiver<artty_client::Event>, pane: u64) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "never watching");
        if let Ok(artty_client::Event::ConversationAt(numbered)) = events.recv_timeout(left)
            && numbered.changed.pane == pane
        {
            return;
        }
    }
}

fn numbered(
    scratch: &Scratch,
) -> (artty_client::Client, std::sync::mpsc::Receiver<artty_client::Event>) {
    let socket = if cfg!(target_os = "macos") {
        scratch.dir.join("t/artty-server.sock")
    } else {
        // SAFETY: getuid can't fail.
        scratch.dir.join(format!("t/artty-{}/server.sock", unsafe { common::libc_getuid() }))
    };
    let stream = std::os::unix::net::UnixStream::connect(socket).unwrap();
    let link = artty_client::Link::socket(stream).unwrap();
    let kinds = [
        artty_core::protocol::extension::CONVERSATIONS,
        artty_core::protocol::extension::CONVERSATIONS_RESUME,
    ];
    artty_client::Client::start_with(link, "test", &kinds).unwrap()
}

#[test]
fn resumed_after_a_lost_connection() {
    use artty_client::Event;
    use artty_core::conversation::{Change, Shown, Since};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let id: u64 = pane.parse().unwrap();
    // What comes for the pane, applied, till `done`: each message's
    // wholeness, and where it was.
    let follow = |events: &std::sync::mpsc::Receiver<Event>,
                  shown: &mut Shown,
                  at: &mut (u64, u64),
                  done: &dyn Fn(&Shown) -> bool|
     -> Vec<(bool, Vec<Change>)> {
        let mut got = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(shown) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "waited too long: {shown:?}");
            if let Ok(Event::ConversationAt(numbered)) = events.recv_timeout(left)
                && numbered.changed.pane == id
            {
                if numbered.changed.whole {
                    *shown = Shown::default();
                }
                for change in &numbered.changed.changes {
                    shown.apply(change);
                }
                *at = (numbered.epoch, numbered.seq);
                got.push((numbered.changed.whole, numbered.changed.changes));
            }
        }
        got
    };
    let (client, events) = numbered(&scratch);
    client.watch_conversations_since(Vec::new()).unwrap();
    let (mut shown, mut at) = (Shown::default(), (0, 0));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "first"]);
    assert_eq!(stdout(&out), "echo: first", "{}", stderr(&out));
    follow(&events, &mut shown, &mut at, &|s| says(s, "echo: first"));
    // The connection lost; meanwhile, more said.
    drop((client, events));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "second"]);
    assert_eq!(stdout(&out), "echo: second", "{}", stderr(&out));
    // Back: only what was missed, never all of it again.
    let (client, events) = numbered(&scratch);
    let since = Since { pane: id, epoch: at.0, seq: at.1 };
    client.watch_conversations_since(vec![since]).unwrap();
    let got = follow(&events, &mut shown, &mut at, &|s| says(s, "echo: second"));
    assert!(got.iter().all(|(whole, _)| !whole), "{got:?}");
    // As one connecting now has it.
    let (fresh_client, fresh_events) = numbered(&scratch);
    fresh_client.watch_conversations_since(Vec::new()).unwrap();
    let (mut fresh, mut fresh_at) = (Shown::default(), (0, 0));
    follow(&fresh_events, &mut fresh, &mut fresh_at, &|s| says(s, "echo: second"));
    assert_eq!(shown.items, fresh.items);
    assert_eq!(shown.state, fresh.state);
    drop((client, events));
    // Numbers from another run of the server (a restart): whole.
    let (client, events) = numbered(&scratch);
    let since = Since { pane: id, epoch: at.0 ^ 1, seq: at.1 };
    client.watch_conversations_since(vec![since]).unwrap();
    let (mut again, mut again_at) = (Shown::default(), (0, 0));
    let got = follow(&events, &mut again, &mut again_at, &|s| says(s, "echo: second"));
    assert!(got[0].0, "{got:?}");
    // A pane gone while it was away: ended.
    let gone = Since { pane: 9999, epoch: at.0, seq: 1 };
    client.watch_conversations_since(vec![gone]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no word of the pane gone");
        if let Ok(Event::ConversationAt(numbered)) = events.recv_timeout(left)
            && numbered.changed.pane == 9999
        {
            assert_eq!(numbered.changed.changes, [Change::Ended]);
            break;
        }
    }
}

#[test]
fn a_message_sent_again_is_sent_once() {
    use artty_core::conversation::{Input, Item};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    // (Another app, to see the server say it has it.)
    let (other, other_events) = numbered(&scratch);
    other.watch_conversations_since(Vec::new()).unwrap();
    watching(&other_events, id);
    // Sent, and sent again (as after a lost connection, not knowing).
    let keyed = || Input::SendKeyed { key: "k1".into(), text: "once".into(), files: Vec::new() };
    app.client.conversation_input(id, keyed()).unwrap();
    app.client.conversation_input(id, keyed()).unwrap();
    // Said to be had; answered once.
    app.until(&pane, |shown| says(shown, "echo: once"));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "never said to be had");
        if let Ok(artty_client::Event::ConversationAt(numbered)) = other_events.recv_timeout(left)
            && numbered.changed.changes.contains(&artty_core::conversation::Change::Received("k1".into()))
        {
            break;
        }
    }
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "after"]);
    assert_eq!(stdout(&out), "echo: after", "{}", stderr(&out));
    app.until(&pane, |shown| says(shown, "echo: after"));
    let sent = app.shown[&id]
        .items
        .iter()
        .filter(|(_, item)| matches!(item, Item::User { text, .. } if text == "once"))
        .count();
    assert_eq!(sent, 1);
    // Sent once more much later: still had, still not sent again.
    app.client.conversation_input(id, keyed()).unwrap();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "last"]);
    assert_eq!(stdout(&out), "echo: last", "{}", stderr(&out));
    app.until(&pane, |shown| says(shown, "echo: last"));
    let sent = app.shown[&id]
        .items
        .iter()
        .filter(|(_, item)| matches!(item, Item::User { text, .. } if text == "once"))
        .count();
    assert_eq!(sent, 1);
}

#[test]
fn no_screens_for_a_pane_shown_as_its_conversation() {
    use artty_client::Event;
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let id: u64 = pane.parse().unwrap();
    let out = scratch.artty(&["focus", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    let (client, events) = numbered(&scratch);
    client.watch_conversations_since(Vec::new()).unwrap();
    client.list_windows().unwrap();
    // Screens of the pane while `message` is answered.
    let screens_while = |message: &str| {
        let out = scratch.ask(&["--tab", &pane, "--timeout", "20", message]);
        assert_eq!(stdout(&out), format!("echo: {message}"), "{}", stderr(&out));
        std::thread::sleep(Duration::from_millis(500));
        let mut screens = 0;
        while let Ok(event) = events.try_recv() {
            match event {
                Event::Windows(windows) => client.attach(Some(windows[0].window), true).unwrap(),
                Event::Screen { pane, .. } if pane == id => screens += 1,
                _ => {},
            }
        }
        screens
    };
    // Attached, as an app's window: its screens come.
    screens_while("warm up");
    assert!(screens_while("first") > 0);
    // Shown as its conversation here: they don't.
    client.shown_as_conversations(vec![id]).unwrap();
    screens_while("settle");
    assert_eq!(screens_while("second"), 0);
    // Its terminal again (⇧⌘V): they come again.
    client.shown_as_conversations(Vec::new()).unwrap();
    assert!(screens_while("third") > 0);
}

#[test]
fn an_earlier_message_edited_from_apps() {
    use artty_core::conversation::{Input, Item};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "which"]);
    let first_session = stdout(&out).trim_start_matches("session: ").to_owned();
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "second"]);
    assert_eq!(stdout(&out), "echo: second", "{}", stderr(&out));
    // The point before the second message.
    let before_second = |shown: &artty_core::conversation::Shown| {
        shown.fork_points.iter().find(|p| p.before
            && shown.items.iter().any(|(item, i)| *item == p.item
                && matches!(i, Item::User { text, .. } if text == "second")))
            .map(|p| p.cursor.clone())
    };
    app.until(&pane, |shown| before_second(shown).is_some());
    let cursor = before_second(&app.shown[&id]).unwrap();
    // Edited: the conversation from there again, in the same pane.
    let input = Input::EditFrom { cursor: cursor.clone(), text: "edited".into(), files: Vec::new() };
    app.client.conversation_input(id, input).unwrap();
    app.until(&pane, |shown| says(shown, "echo: edited"));
    let shown = &app.shown[&id];
    assert!(
        !shown.items.iter().any(|(_, i)| matches!(i, Item::User { text, .. } if text == "second")),
        "{:?}",
        shown.items
    );
    // On the copy; the conversation it left closed and deleted.
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "which"]);
    let expected = format!("session: fork-of-{first_session}-at-{}", cursor.replace(':', "-"));
    assert_eq!(stdout(&out), expected, "{}", stderr(&out));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "gone?"]);
    assert!(stdout(&out).contains(&format!("deleted: {first_session}")), "{}", stdout(&out));
    // And artty knows it as the copy (to resume it, after a restart).
    let agents = stdout(&scratch.artty(&["agents", "--json"]));
    assert!(agents.contains(&format!("fork-of-{first_session}")), "{agents}");
}

/// The running reply in `shown` has `text` in it.
fn replying(shown: &artty_core::conversation::Shown, text: &str) -> bool {
    use artty_core::conversation::Item;
    shown.items.iter().any(|(_, item)| matches!(item, Item::Agent { text: t } if t.contains(text)))
}

#[test]
fn a_held_message_sent_now_steers_the_turn() {
    use artty_core::conversation::{Input, Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, pane) = started();
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let send = |app: &mut Watching, text: &str| {
        let input = Input::Send { text: text.into(), files: Vec::new() };
        app.client.conversation_input(id, input).unwrap();
    };
    send(&mut app, "slow");
    app.until(&pane, |shown| matches!(shown.state, Some(State::Running)));
    // Held for the turn's end (this agent doesn't say it steers)...
    send(&mut app, "steer: left");
    app.until(&pane, |shown| shown.queued.len() == 1);
    // ...sent now: the turn at work takes it.
    let held = app.shown[&id].queued[0].id;
    app.client.conversation_input(id, Input::SendNow { id: held }).unwrap();
    app.until(&pane, |shown| shown.queued.is_empty() && replying(shown, "[steered by: left]"));
    let shown = &app.shown[&id];
    assert!(matches!(shown.state, Some(State::Running)), "{:?}", shown.state);
    assert!(shown.items.iter().any(|(_, i)| matches!(i, Item::User { text, .. } if text == "steer: left")));
    app.client.conversation_input(id, Input::Cancel { item: None }).unwrap();
}

#[test]
fn an_agent_that_steers_gets_a_message_during_its_turn() {
    use artty_core::conversation::{Input, State};
    if !IN_SERVER {
        return;
    }
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"FAKE_STEERS=1 ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    let out = scratch.artty(&["new", "--background", "--agent", "claude-acp"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    wait_for("the agent to start", || {
        let agents = stdout(&scratch.artty(&["agents", "--json"]));
        agents.contains("claude-acp") && !agents.contains("starting")
    });
    let mut app = Watching::new(&scratch);
    let id: u64 = pane.parse().unwrap();
    let send = |app: &mut Watching, text: &str| {
        let input = Input::Send { text: text.into(), files: Vec::new() };
        app.client.conversation_input(id, input).unwrap();
    };
    send(&mut app, "slow");
    app.until(&pane, |shown| matches!(shown.state, Some(State::Running)));
    // Not held: the turn at work takes it.
    send(&mut app, "steer: right");
    app.until(&pane, |shown| replying(shown, "[steered by: right]"));
    assert!(app.shown[&id].queued.is_empty());
    app.client.conversation_input(id, Input::Cancel { item: None }).unwrap();
}

/// Panes listed by `artty list`.
fn panes_listed(scratch: &Scratch) -> Vec<String> {
    stdout(&scratch.artty(&["list"]))
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().find(|w| w.parse::<u64>().is_ok()).map(str::to_owned))
        .collect()
}

/// A scratch server with the fake agent, a window, and an app watching;
/// and a new session's tab opened in it (its pane).
fn with_a_draft() -> (Scratch, Watching, String) {
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    let out = scratch.artty(&["new", "--background"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mut app = Watching::new(&scratch);
    app.client.list_windows().unwrap();
    let window = loop {
        match app.events.recv_timeout(Duration::from_secs(10)) {
            Ok(artty_client::Event::Windows(windows)) => break windows[0].window,
            Ok(_) => {},
            Err(err) => panic!("no windows: {err}"),
        }
    };
    let before = panes_listed(&scratch);
    app.client.new_draft_tab(window, None).unwrap();
    wait_for("the new session's tab", || panes_listed(&scratch).len() > before.len());
    let pane = panes_listed(&scratch).into_iter().find(|p| !before.contains(p)).unwrap();
    app.until(&pane, |shown| shown.state == Some(artty_core::conversation::State::Draft));
    (scratch, app, pane)
}

fn begin(
    agent: &str,
    cwd: &std::path::Path,
    worktree: Option<&str>,
    key: &str,
    text: &str,
) -> artty_core::conversation::Input {
    artty_core::conversation::Input::Begin {
        agent: agent.into(),
        cwd: cwd.display().to_string(),
        worktree: worktree.map(str::to_owned),
        terminal: false,
        key: key.into(),
        text: text.into(),
        files: Vec::new(),
    }
}

#[test]
fn a_new_sessions_tab_started_in_place() {
    use artty_core::conversation::{Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, mut app, pane) = with_a_draft();
    let id: u64 = pane.parse().unwrap();
    // A tab, but no agent yet (nothing started).
    let agents: Value = serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"]))).unwrap();
    let listed = |pane: &str| {
        agents.as_array().unwrap().iter().any(|a| a["pane"].as_u64() == pane.parse::<u64>().ok())
    };
    assert!(!listed(&pane), "{agents}");
    let work = scratch.dir.join("project");
    std::fs::create_dir_all(&work).unwrap();
    // Started with its first message; sent again (as after a lost
    // connection): started once, the message sent once.
    app.client.conversation_input(id, begin("claude", &work, None, "b1", "hello")).unwrap();
    app.client.conversation_input(id, begin("claude", &work, None, "b1", "hello")).unwrap();
    app.until(&pane, |shown| says(shown, "echo: hello"));
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "cwd?"]);
    assert_eq!(stdout(&out), format!("cwd: {}", work.display()), "{}", stderr(&out));
    app.until(&pane, |shown| says(shown, &format!("cwd: {}", work.display())));
    let shown = &app.shown[&id];
    let hellos = shown
        .items
        .iter()
        .filter(|(_, i)| matches!(i, Item::User { text, .. } if text == "hello"))
        .count();
    assert_eq!(hellos, 1);
    assert_ne!(shown.state, Some(State::Draft));
    // The same pane, now an agent's.
    assert!(panes_listed(&scratch).contains(&pane));
    let agents: Value = serde_json::from_str(&stdout(&scratch.artty(&["agents", "--json"]))).unwrap();
    assert!(
        agents.as_array().unwrap().iter().any(|a| a["pane"].as_u64() == pane.parse::<u64>().ok() && a["agent"] == "claude-acp"),
        "{agents}"
    );
}

#[test]
fn a_new_session_in_a_worktree() {
    if !IN_SERVER {
        return;
    }
    let (scratch, mut app, pane) = with_a_draft();
    let id: u64 = pane.parse().unwrap();
    let repo = scratch.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    git(&["add", "."]);
    git(&["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "a"]);
    app.client.conversation_input(id, begin("claude", &repo, Some("try-1"), "w1", "hello")).unwrap();
    app.until(&pane, |shown| says(shown, "echo: hello"));
    // In the worktree, on its branch.
    let tree = std::fs::canonicalize(&repo).unwrap();
    let tree = std::path::PathBuf::from(format!("{}.worktrees/try-1", tree.display()));
    assert!(tree.join("a.txt").exists());
    let out = scratch.ask(&["--tab", &pane, "--timeout", "20", "cwd?"]);
    assert_eq!(stdout(&out), format!("cwd: {}", tree.display()), "{}", stderr(&out));
    // Closed: the worktree removed (nothing changed in it), as `artty new
    // --worktree`'s.
    let out = scratch.artty(&["close", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    wait_for("the worktree removed", || !tree.exists());
}

#[test]
fn a_new_session_that_cant_start_stays_a_draft() {
    use artty_core::conversation::{Item, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, mut app, pane) = with_a_draft();
    let id: u64 = pane.parse().unwrap();
    let plain = scratch.dir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let cases = [
        (begin("claude", &scratch.dir.join("nowhere"), None, "f1", "x"), "isn't a folder"),
        (begin("claude", &plain, Some("try"), "f2", "x"), "isn't in a git repository"),
        (begin("claude", &plain, Some("bad name"), "f3", "x"), "the branch"),
        (begin("nope", &plain, None, "f4", "x"), "has no adapter"),
    ];
    for (n, (input, why)) in cases.into_iter().enumerate() {
        app.client.conversation_input(id, input).unwrap();
        app.until(&pane, |shown| {
            shown.items.iter().filter(|(_, i)| matches!(i, Item::Notice { .. })).count() == n + 1
        });
        let shown = &app.shown[&id];
        let last = shown.items.iter().rev().find_map(|(_, i)| match i {
            Item::Notice { text, .. } => Some(text.clone()),
            _ => None,
        });
        assert!(last.as_deref().is_some_and(|t| t.contains(why)), "{last:?} ({why})");
        assert_eq!(shown.state, Some(State::Draft));
    }
    // Closed: gone, nothing having run.
    assert!(!stdout(&scratch.artty(&["agents", "--json"])).contains("claude-acp"));
    let out = scratch.artty(&["close", &pane]);
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.shown.contains_key(&id) {
        assert!(Instant::now() < deadline, "the draft's conversation not ended");
        if let Ok(artty_client::Event::Conversation(changed)) =
            app.events.recv_timeout(Duration::from_millis(200))
            && changed.pane == id
            && changed.changes.contains(&artty_core::conversation::Change::Ended)
        {
            app.shown.remove(&id);
        }
    }
}

#[test]
fn a_started_draft_is_never_taken_for_one_that_failed() {
    use artty_core::conversation::{Change, Shown, State};
    if !IN_SERVER {
        return;
    }
    let (scratch, app, pane) = with_a_draft();
    let id: u64 = pane.parse().unwrap();
    // (Another app, following every change as it comes.)
    let (other, events) = numbered(&scratch);
    other.watch_conversations_since(Vec::new()).unwrap();
    watching(&events, id);
    let work = scratch.dir.join("project");
    std::fs::create_dir_all(&work).unwrap();
    app.client.conversation_input(id, begin("claude", &work, None, "s1", "hello")).unwrap();
    // When it hears the message was had, the tab isn't a draft any more.
    let mut shown = Shown::default();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "never had: {shown:?}");
        let Ok(artty_client::Event::ConversationAt(numbered)) = events.recv_timeout(left) else {
            continue;
        };
        if numbered.changed.pane != id {
            continue;
        }
        if numbered.changed.whole {
            shown = Shown::default();
        }
        for change in &numbered.changed.changes {
            shown.apply(change);
        }
        if numbered.changed.changes.contains(&Change::Received("s1".into())) {
            assert_ne!(shown.state, Some(State::Draft), "{shown:?}");
            break;
        }
    }
}

#[test]
fn a_draft_opened_in_its_agents_terminal_ui() {
    use artty_core::conversation::Input;
    if !IN_SERVER {
        return;
    }
    let (scratch, mut app, pane) = with_a_draft();
    let id: u64 = pane.parse().unwrap();
    let work = scratch.dir.join("project");
    std::fs::create_dir_all(&work).unwrap();
    // (`env`: a program, as an agent's terminal UI would be, that ends.)
    let input = Input::Begin {
        agent: "env".into(),
        cwd: work.display().to_string(),
        worktree: None,
        terminal: true,
        key: "t1".into(),
        text: String::new(),
        files: Vec::new(),
    };
    app.client.conversation_input(id, input).unwrap();
    // No conversation: the draft's ended; the tab, a terminal, still there.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "the draft's conversation not ended");
        if let Ok(artty_client::Event::Conversation(changed)) =
            app.events.recv_timeout(Duration::from_millis(200))
            && changed.pane == id
            && changed.changes.contains(&artty_core::conversation::Change::Ended)
        {
            break;
        }
    }
    assert!(panes_listed(&scratch).contains(&pane));
    let _ = &mut app;
}

#[test]
fn a_drafts_project_is_the_folder_it_was_opened_beside() {
    use artty_core::control::{Request, Response};
    if !IN_SERVER {
        return;
    }
    let scratch = Scratch::with_config(&config(&format!(
        "[acp]\nclaude = \"ARTTY_BIN='{ARTTY}' python3 '{ADAPTER}'\"\n"
    )));
    let (a, b) = (scratch.dir.join("a"), scratch.dir.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // (Each says its folder, as a shell does: OSC 7; this test's shells
    // can't be asked the OS's way.)
    let new_in = |dir: &std::path::Path| {
        let dir = dir.display().to_string();
        let script = format!("printf '\\033]7;file://localhost{dir}\\007'; sleep 100");
        let out = scratch.artty(&["new", "--background", "--cwd", &dir, "--", "sh", "-c", &script]);
        assert!(out.status.success(), "{}", stderr(&out));
        let pane = stdout(&out);
        wait_for("its folder said", || {
            stdout(&scratch.artty(&["list", "--json"])).contains(&format!("\"cwd\": \"{dir}\""))
        });
        pane
    };
    // B's pane focused, though A's is the newer.
    let older = new_in(&b);
    new_in(&a);
    let out = scratch.artty(&["focus", &older]);
    assert!(out.status.success(), "{}", stderr(&out));
    let app = Watching::new(&scratch);
    app.client.list_windows().unwrap();
    let window = loop {
        if let Ok(artty_client::Event::Windows(windows)) =
            app.events.recv_timeout(Duration::from_secs(10))
        {
            break windows[0].window;
        }
    };
    let before = panes_listed(&scratch);
    app.client.new_draft_tab(window, None).unwrap();
    wait_for("the draft", || panes_listed(&scratch).len() > before.len());
    let draft: u64 =
        panes_listed(&scratch).into_iter().find(|p| !before.contains(p)).unwrap().parse().unwrap();
    let Ok(Response::Folders { folders }) =
        app.client.control(&Request::RecentFolders { near: Some(draft) })
    else {
        panic!("no folders");
    };
    let first = std::fs::canonicalize(&folders[0].path).unwrap();
    assert_eq!(first, std::fs::canonicalize(&b).unwrap(), "{folders:?}");
}

#[test]
fn a_draft_kept_across_a_restart() {
    use artty_core::conversation::State;
    if !IN_SERVER {
        return;
    }
    let (mut scratch, app, pane) = with_a_draft();
    drop(app);
    scratch.restart();
    // Reopened: a draft again (its tab, "New session").
    let mut app = Watching::new(&scratch);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "no draft after the restart: {:?}", app.shown);
        if app.shown.values().any(|s| s.state == Some(State::Draft)) {
            break;
        }
        if let Ok(artty_client::Event::Conversation(changed)) =
            app.events.recv_timeout(Duration::from_millis(200))
        {
            let shown = app.shown.entry(changed.pane).or_default();
            if changed.whole {
                *shown = Default::default();
            }
            for change in &changed.changes {
                shown.apply(change);
            }
        }
    }
    let _ = pane;
}
