//! `artty feed`: two scratch servers, the second reached as another
//! machine's is (a `[[servers]]` command running `artty server --stdio`),
//! each with a stand-in agent: what they say, in one stream, tagged with
//! their names and servers; and a message to one by `@name`.

mod common;

use std::io::BufRead;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::{ARTTY, Scratch, env, stderr, stdout};
use serde_json::Value;

/// `first` with a config naming `second` as server "Second".
fn two() -> (Scratch, Scratch) {
    let second = Scratch::new();
    let mut command: Vec<String> = vec!["env".into()];
    command.extend(env(&second.dir).into_iter().map(|(k, v)| format!("{k}={v}")));
    command.extend([ARTTY.into(), "server".into(), "--stdio".into()]);
    let command: Vec<String> = command.iter().map(|c| format!("{c:?}")).collect();
    let first = Scratch::with_config(&format!(
        "[[servers]]\nname = \"Second\"\ncommand = [{}]\n",
        command.join(", ")
    ));
    (first, second)
}

/// An agent asked `text`, its reply waited for.
fn asked(scratch: &Scratch, pane: &str, text: &str) {
    let out = scratch.ask(&["--tab", pane, "--timeout", "20", text]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), format!("echo: {text}"));
}

fn items(out: &str) -> Vec<Value> {
    out.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not JSON: {l}")))
        .collect()
}

/// An item's kind (`Prompt`, `Reply`, ...) and text.
fn said(item: &Value) -> (String, String) {
    let (kind, body) = item["item"].as_object().unwrap().iter().next().unwrap();
    (kind.clone(), body["text"].as_str().unwrap_or_default().to_owned())
}

#[test]
fn every_servers_agents_in_one_stream() {
    let (first, second) = two();
    let here = first.agent("0.2");
    let there = second.agent("0.2");
    let out = second.artty(&["rename", "--tab", &there, "Eval run"]);
    assert!(out.status.success(), "{}", stderr(&out));
    asked(&first, &here, "hello here");
    asked(&second, &there, "hello there");

    // By name, with their servers.
    let out = first.artty(&["feed", "agents", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let agents: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let names: Vec<(String, String)> = agents
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["name"].as_str().unwrap().into(), a["server"].as_str().unwrap().into()))
        .collect();
    assert_eq!(
        names,
        [(format!("fake-{here}"), String::new()), ("eval-run@second".into(), "Second".into())]
    );

    // What they said: both servers', in time order.
    let out = first.artty(&["feed", "--once", "--since", "10m", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let found = items(&stdout(&out));
    let talk: Vec<(String, String, String)> = found
        .iter()
        .filter(|i| ["Prompt", "Reply"].contains(&said(i).0.as_str()))
        .map(|i| (i["name"].as_str().unwrap().into(), said(i).0, said(i).1))
        .collect();
    let here_name = format!("fake-{here}");
    assert_eq!(
        talk,
        [
            (here_name.clone(), "Prompt".into(), "hello here".into()),
            (here_name.clone(), "Reply".into(), "echo: hello here".into()),
            ("eval-run@second".into(), "Prompt".into(), "hello there".into()),
            ("eval-run@second".into(), "Reply".into(), "echo: hello there".into()),
        ],
        "{found:#?}"
    );
    let at: Vec<u64> = found.iter().map(|i| i["at_ms"].as_u64().unwrap()).collect();
    assert!(at.is_sorted(), "{at:?}");
    assert!(
        found
            .iter()
            .all(|i| i["server"] == if i["name"] == "eval-run@second" { "Second" } else { "" })
    );

    // As it comes: a message by name, to the other server's agent.
    let mut feed = first.command(&["feed", "--since", "10m", "--json"]);
    let mut feed = feed.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let (tx, lines) = mpsc::channel();
    let reader = std::io::BufReader::new(feed.stdout.take().unwrap());
    std::thread::spawn(move || {
        for line in reader.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    // Once it's following (what was said lately shown: its connections
    // are up), and only the new from then on.
    let mut heard: Vec<Value> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !heard.iter().any(|i| said(i) == ("Reply".into(), "echo: hello there".into())) {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = lines.recv_timeout(left).unwrap_or_else(|_| panic!("not heard: {heard:#?}"));
        heard.push(serde_json::from_str(&line).unwrap());
    }
    heard.clear();
    // Without its server's: only one is named so.
    let out = first.artty(&["feed", "send", "@eval-run, once more"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("@eval-run@second: ask "), "{}", stdout(&out));
    let out = first.artty(&["feed", "send", "@nobody hi"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no agent @nobody (there are @fake-"), "{}", stderr(&out));

    while !heard.iter().any(|i: &Value| said(i) == ("Reply".into(), "echo: once more".into())) {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = lines.recv_timeout(left).unwrap_or_else(|_| panic!("not heard: {heard:#?}"));
        heard.push(serde_json::from_str(&line).unwrap());
    }
    let prompt = heard.iter().find(|i| said(i).0 == "Prompt").expect("the message");
    assert_eq!(said(prompt).1, "once more");
    assert_eq!(
        (prompt["name"].as_str(), prompt["server"].as_str()),
        (Some("eval-run@second"), Some("Second"))
    );
    let _ = feed.kill();
    let _ = feed.wait();

    // Text: who, where, what.
    let out = first.artty(&["feed", "--once", "--since", "10m"]);
    let text = stdout(&out);
    assert!(text.contains("@eval-run@second  ›"), "{text}");

    // The same names however it's filtered.
    let out = first.artty(&["feed", "agents", "--server", "Second"]);
    assert!(stdout(&out).starts_with("@eval-run@second "), "{}", stdout(&out));
    assert!(text.contains(&format!("@{here_name}  ‹ fake: echo: hello here")), "{text}");
}

#[test]
fn a_server_out_of_reach_is_said_and_left_out() {
    let first = Scratch::with_config("[[servers]]\nname = \"Gone\"\ncommand = [\"false\"]\n");
    let here = first.agent("0.2");
    asked(&first, &here, "still here");
    let out = first.artty(&["feed", "--once", "--since", "10m", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("couldn't reach Gone"), "{}", stderr(&out));
    assert!(items(&stdout(&out)).iter().any(|i| said(i) == ("Prompt".into(), "still here".into())));

    // Following: this machine's shown at once, not held for it.
    let started = Instant::now();
    let mut feed = first.command(&["feed", "--since", "10m", "--json"]);
    let mut feed = feed.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    std::io::BufReader::new(feed.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert!(line.contains("\"server\":\"\""), "{line}");
    let _ = feed.kill();
    let _ = feed.wait();

    let out = first.artty(&["feed", "--server", "Nowhere"]);
    assert!(stderr(&out).contains("no server named Nowhere"), "{}", stderr(&out));
}
