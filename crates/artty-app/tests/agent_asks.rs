//! Agents asking agents, against a scratch server: an ask from a program in
//! one of artty's panes says which pane asked; asking your own is refused.

mod common;

use std::time::{Duration, Instant};

use common::{ARTTY, Scratch, stderr, stdout};
use serde_json::Value;

/// Run `script` (sh) in a new pane titled `title`; what it printed, once it
/// wrote it (to `name` in the scratch folder).
fn in_a_pane(scratch: &Scratch, title: &str, name: &str, script: &str) -> String {
    let out = scratch.dir.join(name);
    let script = format!("{script} > '{}.tmp' 2>&1; mv '{0}.tmp' '{0}'; sleep 60", out.display());
    let opened =
        scratch.artty(&["new", "--background", "--title", title, "--", "sh", "-c", &script]);
    assert!(opened.status.success(), "{}", stderr(&opened));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(&out) {
            return text.trim().to_owned();
        }
        assert!(Instant::now() < deadline, "{title}: nothing written");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn an_agent_asking_another_is_named_and_its_own_pane_refused() {
    let scratch = Scratch::new();
    let agent = scratch.agent("0.3");
    // Wait for it to be up (its hooks reported).
    let out = scratch.ask(&["--tab", &agent, "--timeout", "20", "warm up"]);
    assert_eq!(stdout(&out), "echo: warm up", "{}", stderr(&out));

    let reply = in_a_pane(
        &scratch,
        "planner",
        "asked.txt",
        &format!("'{ARTTY}' ask --tab {agent} --timeout 20 'from the planner'"),
    );
    assert!(reply.ends_with("echo: from the planner"), "{reply}");

    // Its thread says who asked.
    let out = scratch.artty(&["thread", "--tab", &agent, "--json"]);
    let entries: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let prompts: Vec<&Value> =
        entries.as_array().unwrap().iter().filter_map(|e| e["item"].get("Prompt")).collect();
    assert_eq!(prompts.len(), 2, "{entries}");
    assert!(prompts[0]["from"].is_null(), "{entries}");
    assert_eq!(prompts[1]["from"]["title"], "planner", "{entries}");
    let text = stdout(&scratch.artty(&["thread", "--tab", &agent]));
    assert!(text.contains("planner (pane "), "{text}");
    // And the planner's own thread has the card, as the asker.
    let planner = prompts[1]["from"]["pane"].to_string();
    let card = handoffs(&scratch, &planner);
    assert_eq!(card.len(), 1, "{card:?}");
    assert_eq!(
        (card[0]["by_agent"].as_bool(), card[0]["state"].as_str()),
        (Some(true), Some("answered"))
    );

    // An ask of its own pane would wait for the turn it's in: refused by
    // the command, and (not knowing its pane) by the server.
    let refused = in_a_pane(
        &scratch,
        "loner",
        "self.txt",
        &format!("'{ARTTY}' ask --tab \"$ARTTY_SESSION_ID\" --timeout 5 'me?'"),
    );
    assert!(refused.contains("is your own"), "{refused}");
    let refused = in_a_pane(
        &scratch,
        "loner",
        "self2.txt",
        &format!(
            "id=$ARTTY_SESSION_ID; env -u ARTTY_SESSION_ID '{ARTTY}' ask --tab \"$id\" \
             --timeout 5 'me?'"
        ),
    );
    assert!(refused.contains("would wait for the turn"), "{refused}");
}

/// `pane`'s thread's handoff cards.
fn handoffs(scratch: &Scratch, pane: &str) -> Vec<Value> {
    let out = scratch.artty(&["thread", "--tab", pane, "--json"]);
    let entries: Value = serde_json::from_str(&stdout(&out)).unwrap();
    entries.as_array().unwrap().iter().filter_map(|e| e["item"].get("Handoff").cloned()).collect()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// An ask written in `here`'s thread to `to` (as the app sends one).
fn ask_from_thread(scratch: &Scratch, to: &str, here: &str, text: &str, back: bool) -> String {
    let request = serde_json::json!({
        "cmd": "ask", "tab": to.parse::<u64>().unwrap(), "text": text, "wait": false,
        "thread": here.parse::<u64>().unwrap(), "back": back,
    });
    let reply: Value = serde_json::from_str(&scratch.control(&request.to_string())).unwrap();
    reply["ask"]["id"].to_string()
}

#[test]
fn answers_brought_back_to_the_thread_they_were_asked_from() {
    let scratch = Scratch::new();
    let (api, web) = (scratch.agent("0.3"), scratch.agent("0.3"));
    for pane in [&api, &web] {
        let out = scratch.ask(&["--tab", pane, "--timeout", "20", "warm up"]);
        assert_eq!(stdout(&out), "echo: warm up", "{}", stderr(&out));
    }

    // Written from api's thread to web, its answer to come back.
    ask_from_thread(&scratch, &web, &api, "which tests cover login?", true);
    wait_for("the answer to come back", || {
        handoffs(&scratch, &api).first().is_some_and(|c| !c["forwarded"].is_null())
    });
    let card = &handoffs(&scratch, &api)[0];
    assert_eq!(card["state"], "answered", "{card}");
    assert_eq!(card["reply"], "echo: which tests cover login?", "{card}");
    // api is given it, from web.
    let forwarded = card["forwarded"].to_string();
    let out = scratch.ask(&["--result", &forwarded, "--timeout", "20"]);
    let answer = stdout(&out);
    assert!(answer.starts_with("echo: Answer from "), "{answer}");
    assert!(
        answer.contains("> which tests cover login?")
            && answer.ends_with("echo: which tests cover login?"),
        "{answer}"
    );
    let out = scratch.artty(&["thread", "--tab", &api, "--json"]);
    assert!(stdout(&out).contains(&format!("\"pane\": {web}")), "from web");

    // Not asked to come back: brought back by hand, once.
    let id = ask_from_thread(&scratch, &web, &api, "and the logout ones?", false);
    let out = scratch.ask(&["--result", &id, "--timeout", "20"]);
    assert_eq!(stdout(&out), "echo: and the logout ones?", "{}", stderr(&out));
    // (Exit 3: the new ask isn't answered yet.)
    let out = scratch.artty(&["ask", "--bring-back", &id, "--json"]);
    let brought: Value = serde_json::from_str(&stdout(&out)).unwrap_or(Value::Null);
    assert_eq!(brought["pane"].to_string(), api, "{}", stderr(&out));
    let again = scratch.artty(&["ask", "--bring-back", &id]);
    assert!(stderr(&again).contains("already brought back"), "{}", stderr(&again));
    wait_for("the card to say so", || {
        handoffs(&scratch, &api).get(1).is_some_and(|c| !c["forwarded"].is_null())
    });
    // web's own thread has no cards: it was only asked.
    assert!(handoffs(&scratch, &web).is_empty());
}

/// `pane`'s thread's prompts and replies, as (kind, text, from pane).
fn turns(scratch: &Scratch, pane: &str) -> Vec<(String, String, String)> {
    let out = scratch.artty(&["thread", "--tab", pane, "--json"]);
    let entries: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let mut turns = Vec::new();
    for entry in entries.as_array().unwrap() {
        for kind in ["Prompt", "Reply"] {
            if let Some(item) = entry["item"].get(kind) {
                let text = item["text"].as_str().unwrap_or_default().to_owned();
                turns.push((kind.to_owned(), text, item["from"]["pane"].to_string()));
            }
        }
    }
    turns
}

/// Whether `pane`'s thread has a prompt starting with `start`: its text.
fn prompted(scratch: &Scratch, pane: &str, start: &str) -> Option<(String, String)> {
    let all = turns(scratch, pane);
    all.into_iter().find(|(k, t, _)| k == "Prompt" && t.starts_with(start)).map(|(_, t, f)| (t, f))
}

fn wait_for_prompt(scratch: &Scratch, pane: &str, start: &str) -> (String, String) {
    let mut found = None;
    wait_for(start, || {
        found = prompted(scratch, pane, start);
        found.is_some()
    });
    found.unwrap()
}

#[test]
fn an_agent_hands_work_on_and_hears_once_its_done() {
    let scratch = Scratch::new();
    let asker = scratch.agent("0.3");
    let other = scratch.agent("3:slow");
    for pane in [&asker, &other] {
        let out = scratch.ask(&["--tab", pane, "--timeout", "20", "warm up"]);
        assert_eq!(stdout(&out), "echo: warm up", "{}", stderr(&out));
    }
    // The asker runs `artty ask` (as from its shell tool): it doesn't wait.
    let run = |args: &str| {
        let command = format!("run: '{ARTTY}' ask --tab {other} {args}");
        let out = scratch.ask(&["--tab", &asker, "--timeout", "30", &command]);
        let said = stdout(&out);
        let id = said.strip_prefix("ran: ").and_then(|s| s.lines().next()).unwrap_or_default();
        assert!(id.parse::<u64>().is_ok(), "{said} {}", stderr(&out));
        (id.to_owned(), said)
    };

    // Said done by the agent asked: that's what the asker is given.
    let (id, said) = run("'finish: three tests cover login'");
    assert!(said.contains("handed on"), "{said}");
    let (text, from) = wait_for_prompt(&scratch, &asker, &format!("[artty ask {id} done by "));
    assert_eq!(from, other, "from the agent asked");
    assert!(text.contains("> finish: three tests cover login\n"), "{text}");
    assert!(text.ends_with("three tests cover login"), "{text}");
    assert!(!text.contains("When it's finished"), "the note isn't quoted back: {text}");
    // The agent asked was told how (the note), and only that once.
    let (asked, _) = wait_for_prompt(&scratch, &other, "finish: three tests");
    assert!(asked.contains(&format!("artty done {id} ")), "{asked}");
    let out = scratch.artty(&["ask", "--result", &id, "--timeout", "0"]);
    assert_eq!(stdout(&out), "three tests cover login", "{}", stderr(&out));

    // A turn ended without saying so: one reminder, then the asker's told
    // it's not done; said done later (here, by the user), that comes too.
    let (id, _) = run("'slow: and the logout ones?'");
    let reminder = format!("[artty: ask {id}, from ");
    wait_for_prompt(&scratch, &other, &reminder);
    let out = scratch.artty(&["ask", "--list"]);
    assert!(stdout(&out).contains("not done"), "{}", stdout(&out));
    let (text, _) = wait_for_prompt(&scratch, &asker, &format!("[artty ask {id} not done: "));
    assert!(text.contains(&format!("echo: {reminder}")), "its last reply: {text}");
    // The asker's card says so, till it's done.
    let card = |id: &str| {
        handoffs(&scratch, &asker)
            .into_iter()
            .find(|c| c["ask"].as_u64() == id.parse().ok())
            .unwrap()
    };
    assert_eq!(card(&id)["not_done"], true, "{}", card(&id));
    let out = scratch.artty(&["done", &id, "all of them, in logout_test.rs"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let (text, _) = wait_for_prompt(&scratch, &asker, &format!("[artty ask {id} done by "));
    assert!(text.ends_with("all of them, in logout_test.rs"), "{text}");
    let done = card(&id);
    assert!(done["not_done"].is_null(), "{done}");
    assert_eq!(done["reply"], "all of them, in logout_test.rs", "{done}");
    let again = scratch.artty(&["done", &id, "again"]);
    assert!(stderr(&again).contains("already said done"), "{}", stderr(&again));

    // --wait: the turn's reply; not in time, it comes as a message.
    let (id, said) = run("--wait --timeout 1 'slow: a quick one?'");
    assert!(said.contains("not answered in time"), "{said}");
    let (text, _) = wait_for_prompt(&scratch, &asker, &format!("[artty ask {id} answered by "));
    assert!(text.ends_with("echo: slow: a quick one?"), "{text}");

    // Its tab closed before it said it was done: the asker's told.
    let (id, _) = run("'slow: one more'");
    wait_for("it to be under way", || {
        let out = scratch.artty(&["ask", "--result", &id, "--timeout", "0", "--json"]);
        stdout(&out).contains("\"running\"")
    });
    assert!(scratch.artty(&["close", &other]).status.success());
    wait_for_prompt(&scratch, &asker, &format!("[artty ask {id} failed: "));

    // Only the agent asked (or the user) says done; --back needs an agent.
    let out = scratch.artty(&["ask", "--tab", &asker, "--back", "hi"]);
    assert!(stderr(&out).contains("for agents in artty's panes"), "{}", stderr(&out));
    let request = serde_json::json!({
        "cmd": "ask", "tab": asker.parse::<u64>().unwrap(), "text": "hi", "wait": false,
        "back": true,
    });
    assert!(scratch.control(&request.to_string()).contains("isn't one of artty's panes"));
}

#[test]
fn only_the_agent_asked_says_its_done() {
    let scratch = Scratch::new();
    let (asker, other) = (scratch.agent("0.3"), scratch.agent("20:slow"));
    for pane in [&asker, &other] {
        let out = scratch.ask(&["--tab", pane, "--timeout", "20", "warm up"]);
        assert_eq!(stdout(&out), "echo: warm up", "{}", stderr(&out));
    }
    let command = format!("run: '{ARTTY}' ask --tab {other} 'slow: take your time'");
    let out = scratch.ask(&["--tab", &asker, "--timeout", "30", &command]);
    let id = stdout(&out).strip_prefix("ran: ").and_then(|s| s.lines().next()).unwrap().to_owned();
    // A third pane (a script, not the agent asked) can't.
    let said =
        in_a_pane(&scratch, "meddler", "meddle.txt", &format!("'{ARTTY}' done {id} 'not mine'"));
    assert!(said.contains("only its agent says it's done"), "{said}");
    // A plain ask isn't waiting for it.
    let plain = scratch.ask(&["--tab", &asker, "--no-wait", "hello"]);
    let plain = stdout(&plain);
    let out = scratch.artty(&["done", &plain, "x"]);
    assert!(stderr(&out).contains("isn't waiting for artty done"), "{}", stderr(&out));
    // A script in a pane (no agent) asking waits, as from anywhere else.
    let reply = in_a_pane(
        &scratch,
        "script",
        "script.txt",
        &format!("'{ARTTY}' ask --tab {asker} --timeout 20 'from a script'"),
    );
    assert!(reply.ends_with("echo: from a script"), "{reply}");
}

#[test]
fn done_without_an_id_is_the_one_handed_over() {
    let scratch = Scratch::new();
    let (lead, worker) = (scratch.agent("0.3"), scratch.agent("0.3"));
    for pane in [&lead, &worker] {
        let out = scratch.ask(&["--tab", pane, "--timeout", "20", "warm up"]);
        assert_eq!(stdout(&out), "echo: warm up", "{}", stderr(&out));
    }
    let hand = |text: &str| {
        let command = format!("run: '{ARTTY}' ask --tab {worker} '{text}'");
        let out = scratch.ask(&["--tab", &lead, "--timeout", "30", &command]);
        let said = stdout(&out);
        said.strip_prefix("ran: ").and_then(|s| s.lines().next()).unwrap().to_owned()
    };
    let (first, second) = (hand("first job"), hand("second job"));
    // Both answered a turn, and reminded, without saying done.
    for id in [&first, &second] {
        wait_for_prompt(&scratch, &lead, &format!("[artty ask {id} not done: "));
    }
    // From the worker's pane, with no id: two are open, so it says which.
    let done = |args: &str| {
        let command = format!("run: '{ARTTY}' done {args}");
        stdout(&scratch.ask(&["--tab", &worker, "--timeout", "30", &command]))
    };
    let said = done("'both fine'");
    assert!(said.contains("several asks are; say which"), "{said}");
    assert!(said.contains(&format!("artty done {first} ...   (from ")), "{said}");
    assert!(said.contains("first job") && said.contains(&second), "{said}");
    // One by its id; then the other's the only one, no id needed.
    let said = done(&format!("{first} 'first is fine'"));
    assert!(said.contains(&format!("ask {first}: done")), "{said}");
    let said = done("'3 files changed'");
    assert!(said.contains(&format!("ask {second}: done")), "{said}");
    for (id, text) in [(&first, "first is fine"), (&second, "3 files changed")] {
        let (got, _) = wait_for_prompt(&scratch, &lead, &format!("[artty ask {id} done by "));
        assert!(got.ends_with(text), "{got}");
    }
    // Nothing open now: said so.
    let said = done("'more?'");
    assert!(said.contains("nothing handed to this pane"), "{said}");
}

#[test]
fn the_guide_and_its_skill() {
    let scratch = Scratch::new();
    let guide = stdout(&scratch.artty(&["guide"]));
    assert!(guide.contains("artty ask --tab N"), "{guide}");
    // The server wrote it beside the config file.
    let written = std::fs::read_to_string(scratch.dir.join("config/artty/AGENTS.md")).unwrap();
    assert_eq!(written.trim_end(), guide);

    let out = scratch.artty(&["guide", "install"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let skill = scratch.dir.join(".claude/skills/artty/SKILL.md");
    assert!(std::fs::read_to_string(&skill).unwrap().contains("Run `artty guide`"));
    scratch.artty(&["guide", "uninstall"]);
    assert!(!skill.exists());
}
