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

/// A child stopped when it goes (a test failing midway included: else it
/// holds the test's output open).
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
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
    let mut feed = Killed(feed.stdout(std::process::Stdio::piped()).spawn().unwrap());
    let (tx, lines) = mpsc::channel();
    let reader = std::io::BufReader::new(feed.0.stdout.take().unwrap());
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
    let why = stderr(&out);
    assert!(why.contains("no agent @nobody, nor a source listened for (there are @fake-"), "{why}");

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
    drop(feed);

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
    let mut feed = Killed(feed.stdout(std::process::Stdio::piped()).spawn().unwrap());
    let mut line = String::new();
    std::io::BufReader::new(feed.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    assert!(line.contains("\"server\":\"\""), "{line}");
    drop(feed);

    let out = first.artty(&["feed", "--server", "Nowhere"]);
    assert!(stderr(&out).contains("no server named Nowhere"), "{}", stderr(&out));
}

/// `artty feed` in a terminal of its own (artty's, on a PTY here).
struct Tui(artty_core::Session);

impl Tui {
    fn start(scratch: &Scratch) -> Tui {
        use std::sync::Arc;
        let mut arguments = Vec::new();
        for name in ["ARTTY_SOCKET", "ARTTY_SESSION_ID"] {
            arguments.extend(["-u".to_owned(), name.to_owned()]);
        }
        arguments.extend([ARTTY.to_owned(), "feed".to_owned()]);
        let options = artty_core::SessionOptions {
            command: Some(("env".to_owned(), arguments)),
            working_directory: Some(scratch.dir.clone()),
            env: env(&scratch.dir).into_iter().collect(),
            ..Default::default()
        };
        let size =
            artty_core::TerminalSize { columns: 90, lines: 24, cell_width: 8, cell_height: 16 };
        let theme = Arc::new(artty_core::Theme::default());
        Tui(artty_core::Session::spawn(1, options, size, theme, Arc::new(|_, _| {})).unwrap())
    }

    fn screen(&self) -> String {
        self.0.screen_text()
    }

    fn until(&self, what: &str, want: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let screen = self.screen();
            if want(&screen) {
                return screen;
            }
            assert!(Instant::now() < deadline, "not in time: {what}; the screen:\n{screen}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn type_text(&self, text: &str) {
        self.0.write(text.as_bytes().to_vec());
    }

    /// The line written on (the one before the last).
    fn written(&self) -> String {
        let screen = self.screen();
        let lines: Vec<&str> = screen.lines().collect();
        lines.get(22).unwrap_or(&"").trim_end().to_owned()
    }
}

#[test]
fn written_to_in_a_terminal() {
    let scratch = Scratch::new();
    let pane = scratch.agent("0.2");
    asked(&scratch, &pane, "before it opened");
    let name = format!("fake-{pane}");

    let tui = Tui::start(&scratch);
    // What was said lately, under its agent's name.
    tui.until("the agent's reply", |s| {
        s.contains("artty feed  1 agent")
            && s.contains(&format!("@{name}"))
            && s.contains("echo: before it opened")
    });

    // A name completed.
    tui.type_text("@fa");
    tui.until("the name offered", |s| {
        s.lines().filter(|l| l.contains(&format!("@{name}"))).count() >= 2
    });
    tui.type_text("\t");
    tui.until("the name written", |_| tui.written() == format!("› @{name}"));
    tui.type_text("from the feed\r");
    let screen = tui.until("the agent's answer", |s| s.contains("echo: from the feed"));
    assert!(screen.contains("› you"), "{screen}");
    assert_eq!(tui.written(), "›");

    tui.until("it said as sent", |s| s.contains("sent (given once"));
    // A message picked, and answered.
    tui.type_text("\x1b[A");
    tui.until("the keys for it", |s| s.contains("r or Tab: answer"));
    tui.type_text("r");
    tui.until("its agent's name written", |_| tui.written() == format!("› @{name}"));

    // Not to anyone: said so, not sent.
    tui.type_text("\x15no one\r");
    tui.until("whom it's to asked for", |s| s.contains("Start with whom it's to"));

    tui.type_text("\x03");
    tui.until("it to quit", |s| !s.contains("artty feed  1 agent"));
}

#[test]
fn written_to_from_one_of_its_tabs_as_the_user() {
    let scratch = Scratch::new();
    let agent = scratch.agent("0.2");
    let name = format!("fake-{agent}");
    let out = scratch.artty(&["new", "--background", "--", ARTTY, "feed"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let feed = stdout(&out);
    let screen = || stdout(&scratch.artty(&["read", "--tab", &feed, "--screen"]));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !screen().contains("artty feed  1 agent") {
        assert!(Instant::now() < deadline, "the feed didn't show: {}", screen());
        std::thread::sleep(Duration::from_millis(100));
    }
    let out = scratch.artty(&["send", "--tab", &feed, &format!("@{name} from a tab")]);
    assert!(out.status.success(), "{}", stderr(&out));
    while !screen().contains("echo: from a tab") {
        assert!(Instant::now() < deadline, "no answer: {}", screen());
        std::thread::sleep(Duration::from_millis(100));
    }
    // Named as the feed's tab by the server (as a program there is), but
    // shown as the user's, once: not again for the feed tab's own card.
    let thread: Value =
        serde_json::from_str(&stdout(&scratch.artty(&["thread", "--tab", &agent, "--json"])))
            .unwrap();
    let prompt = thread
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["item"]["Prompt"]["text"] == "from a tab")
        .expect("the message");
    assert_eq!(prompt["item"]["Prompt"]["from"]["pane"].to_string(), feed, "{prompt}");
    let shown = screen();
    assert!(shown.contains("› you"), "{shown}");
    assert!(!shown.contains("› from"), "{shown}");
    assert_eq!(shown.matches("from a tab").count(), 2, "{shown}");
}

/// The items `artty feed --once` shows (since 10m), as JSON.
fn feed_now(scratch: &Scratch) -> Vec<Value> {
    let out = scratch.artty(&["feed", "--once", "--since", "10m", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    items(&stdout(&out))
}

fn posts(items: &[Value]) -> Vec<&Value> {
    items.iter().filter(|i| i["item"].get("Posted").is_some()).collect()
}

#[test]
fn a_source_posts_to_the_feed() {
    let (mut first, second) = two();
    let out = first.artty(&[
        "feed",
        "post",
        "--source",
        "gpu",
        "--needs-you",
        "node-12: 3 jobs pending 2h\n\x1b[2Jcleared?",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = second.artty(&["feed", "post", "--source", "gpu", "queue empty"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // Outside a tab, whose it is must be said.
    let out = first.artty(&["feed", "post", "no one's"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--source NAME"), "{}", stderr(&out));
    let out = first.artty(&["feed", "post", "--source", "two words", "x"]);
    assert!(stderr(&out).contains("letters, digits"), "{}", stderr(&out));

    let found = feed_now(&first);
    let posted = posts(&found);
    assert_eq!(posted.len(), 2, "{found:?}");
    let gpu = posted.iter().find(|p| p["name"] == "gpu").expect("this machine's");
    assert_eq!(gpu["item"]["Posted"]["source"], "gpu");
    assert_eq!(gpu["item"]["Posted"]["needs_you"], true);
    // Terminal controls taken out.
    assert_eq!(gpu["item"]["Posted"]["text"], "node-12: 3 jobs pending 2h\n�[2Jcleared?");
    assert!(gpu.get("tab").is_none(), "{gpu}");
    let there = posted.iter().find(|p| p["name"] == "gpu@second").expect("the other's");
    assert_eq!(there["server"], "Second");

    // A source isn't an agent to send to.
    let out = first.artty(&["feed", "send", "@gpu", "hello"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no agent @gpu"), "{}", stderr(&out));

    // As a line.
    let out = first.artty(&["feed", "--once", "--since", "10m", "--server", "local"]);
    assert!(stdout(&out).contains("@gpu  ! needs you"), "{}", stdout(&out));

    // A reader from before posts (not asking for them) gets none.
    let old = first.control(r#"{"cmd":"events","since_ms":0}"#);
    assert!(!old.contains("Posted") && !old.contains("node-12"), "{old}");
    let new = first.control(r#"{"cmd":"events","since_ms":0,"posts":true}"#);
    assert!(new.contains("node-12"), "{new}");

    // On its source's card in what needs the user (one a source).
    let out = first.artty(&["feed", "post", "--source", "gpu", "--needs-you", "node-4 too"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let card = |scratch: &Scratch| -> Option<Value> {
        let out = scratch.artty(&["queue", "--json"]);
        let queue: Value = serde_json::from_str(&stdout(&out)).unwrap();
        queue.as_array().unwrap().iter().find(|i| i["kind"] == "Source").cloned()
    };
    let shown = card(&first).expect("a card");
    assert_eq!((shown["source"].as_str(), shown["count"].as_u64()), (Some("gpu"), Some(2)));
    assert_eq!(shown["text"], "node-4 too");

    // Kept through a restart; then put away.
    first.restart();
    let found = feed_now(&first);
    assert!(posts(&found).iter().any(|p| p["name"] == "gpu"), "{found:?}");
    let shown = card(&first).expect("the card, still");
    let id = shown["id"].to_string();
    let out = first.artty(&["queue", "--dismiss", &id]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(card(&first).is_none());
    // (The posts stay in the feed.)
    assert_eq!(posts(&feed_now(&first)).len(), 3);
}

#[test]
fn an_agents_tab_posts_and_needs_the_user() {
    let scratch = Scratch::new();
    // Twice (the second's text starting with a dash, after `--`).
    let script = format!(
        "{ARTTY:?} feed post --needs-you 'look at the loss' && \
         {ARTTY:?} feed post --needs-you -- '-0.3 since' && sleep 120"
    );
    let out = scratch.artty(&["new", "--background", "--", "sh", "-c", &script]);
    assert!(out.status.success(), "{}", stderr(&out));
    let tab = stdout(&out);
    let deadline = Instant::now() + Duration::from_secs(20);
    let post = loop {
        let found = feed_now(&scratch);
        if let [post, _] = posts(&found)[..] {
            break post.clone();
        }
        assert!(Instant::now() < deadline, "no post: {found:?}");
        std::thread::sleep(Duration::from_millis(100));
    };
    // From its tab (named for it: no agent there), which it can be opened by.
    assert_eq!(post["tab"].to_string(), tab, "{post}");
    assert!(post["item"]["Posted"].get("source").is_none(), "{post}");
    assert_eq!(post["item"]["Posted"]["text"], "look at the loss");
    // In the queue as its tab waiting (one card, the newest post's), till
    // it's looked at; through a hand-over too.
    let card = |scratch: &Scratch| {
        let out = scratch.artty(&["queue", "--json"]);
        let queue: Value = serde_json::from_str(&stdout(&out)).unwrap();
        let cards: Vec<Value> = queue
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["pane"] == tab.parse::<u64>().unwrap())
            .cloned()
            .collect();
        assert_eq!(cards.len(), 1, "{queue}");
        cards[0].clone()
    };
    let waiting = card(&scratch);
    assert_eq!(waiting["kind"], "Waiting");
    assert_eq!(waiting["id"].to_string(), tab);
    assert_eq!(waiting["text"], "-0.3 since");
    scratch.hand_over();
    assert_eq!(card(&scratch)["text"], "-0.3 since");

    // A source posted from a tab says so.
    let script = format!("{ARTTY:?} feed post --source gmail 'mail'; sleep 120");
    let out = scratch.artty(&["new", "--background", "--", "sh", "-c", &script]);
    let other = stdout(&out);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = feed_now(&scratch);
        if let Some(post) = posts(&found).iter().find(|p| p["name"] == "gmail") {
            assert_eq!(post["tab"].to_string(), other, "{post}");
            assert!(post["title"].is_string(), "{post}");
            let out = scratch.artty(&["feed", "--once", "--since", "10m"]);
            assert!(stdout(&out).contains("@gmail (via "), "{}", stdout(&out));
            break;
        }
        assert!(Instant::now() < deadline, "no post: {found:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_sources_post_in_a_terminal() {
    let scratch = Scratch::new();
    let tui = Tui::start(&scratch);
    tui.until("the feed", |s| s.contains("artty feed"));
    let out = scratch.artty(&["feed", "post", "--source", "gpu", "--needs-you", "node-12 down"]);
    assert!(out.status.success(), "{}", stderr(&out));
    tui.until("the post", |s| {
        s.contains("@gpu") && s.contains("needs you") && s.contains("node-12 down")
    });
    tui.type_text("\x1b[A");
    tui.until("the keys for it", |s| s.contains("r or Tab: answer"));
    tui.type_text("r");
    tui.until("it said a source can't be answered", |s| s.contains("Nothing listens for @gpu"));
    tui.type_text("\x0f");
    tui.until("it said it has no tab", |s| s.contains("it has no tab"));
    tui.type_text("\x03");
}

/// `artty feed listen`, as a child: its lines as they come.
struct Listener {
    child: std::process::Child,
    lines: mpsc::Receiver<Value>,
}

impl Listener {
    fn start(scratch: &Scratch, source: &str) -> Listener {
        let mut child = scratch
            .command(&["feed", "listen", "--source", source])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).unwrap());
            }
        });
        Listener { child, lines }
    }

    fn next(&self, what: &str) -> Value {
        let line = self.lines.recv_timeout(Duration::from_secs(20));
        line.unwrap_or_else(|_| panic!("not from the listener in time: {what}"))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_source_listened_for_is_written_to() {
    let scratch = Scratch::new();
    let listener = Listener::start(&scratch, "slack");
    let first = listener.next("its token");
    assert_eq!(first["source"], "slack");
    let token = first["token"].as_str().unwrap().to_owned();

    // Its own: posted as by it only, listened for by it only.
    let out = scratch.artty(&["feed", "post", "--source", "slack", "Alice: Thursday?"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("only it posts as it"), "{}", stderr(&out));
    let out =
        scratch.artty(&["feed", "post", "--source", "slack", "--token", &token, "Alice: Thu?"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = scratch
        .command(&["feed", "post", "--source", "slack", "Bob: hi"])
        .env("ARTTY_FEED_TOKEN", &token)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let taken = scratch.control(r#"{"cmd":"listen","source":"slack"}"#);
    assert!(taken.contains("another program listens"), "{taken}");

    // Written to by @name: the user's (sent from outside artty's tabs).
    let out = scratch.artty(&["feed", "send", "@slack", "reply to Alice: Thursday works"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "@slack: sent");
    let message = listener.next("the user's message");
    assert_eq!(message["text"], "reply to Alice: Thursday works");
    assert!(message.get("from").is_none(), "{message}");

    // From a tab: which, said.
    let script = format!("{ARTTY:?} feed send '@slack from a tab'; sleep 120");
    let out = scratch.artty(&["new", "--background", "--", "sh", "-c", &script]);
    let tab = stdout(&out);
    let message = listener.next("the tab's message");
    assert_eq!(message["text"], "from a tab");
    assert_eq!(message["from"]["pane"].to_string(), tab, "{message}");

    // Not listened for: refused.
    let out = scratch.artty(&["feed", "send", "@gmail", "hi"]);
    assert!(!out.status.success());

    // In a terminal: completed, written to.
    let tui = Tui::start(&scratch);
    tui.until("the feed", |s| s.contains("Alice: Thu?"));
    tui.type_text("@sl");
    tui.until("the source offered", |s| s.contains("source · listening"));
    tui.type_text("\tfrom the feed\r");
    tui.until("it said as sent", |s| s.contains("@slack: sent to its listener"));
    assert_eq!(listener.next("the feed's message")["text"], "from the feed");
    tui.type_text("\x03");

    // Killed: a new one takes over once it's known to be gone, and gets
    // what was sent meanwhile.
    drop(listener);
    let out = scratch.artty(&["feed", "send", "@slack", "while it was away"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let started = Instant::now();
    let again = Listener::start(&scratch, "slack");
    let first = again.next("the new one's token");
    assert!(first["token"].is_string() && first["token"] != token.as_str(), "{first}");
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    assert_eq!(again.next("what was sent meanwhile")["text"], "while it was away");
}

/// The prompts an agent was given, from its thread.
fn prompts(scratch: &Scratch, pane: &str) -> Vec<String> {
    let out = scratch.artty(&["thread", "--tab", pane, "--json"]);
    let thread: Value = serde_json::from_str(&stdout(&out)).unwrap_or(Value::Null);
    thread
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|e| e["item"]["Prompt"]["text"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn sources_posts_routed_to_an_agent_a_batch_a_turn() {
    let mut scratch = Scratch::new();
    // A turn takes 3 s: posts meanwhile wait, together.
    let agent = scratch.agent("3");
    // (Started, its hooks reporting, before it's routed to.)
    asked(&scratch, &agent, "ready");
    let name = format!("@fake-{agent}");
    let out = scratch.artty(&[
        "feed",
        "route",
        "--source",
        "gmail",
        "--source",
        "slack",
        "--note",
        "Drafts only.",
        "--to",
        &name,
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).parse::<u64>().is_ok(), "{}", stdout(&out));
    let out = scratch.artty(&["feed", "routes"]);
    assert!(stdout(&out).contains("@gmail @slack → tab"), "{}", stdout(&out));

    let post = |source: &str, text: &str| {
        let out = scratch.artty(&["feed", "post", "--source", source, text]);
        assert!(out.status.success(), "{}", stderr(&out));
    };
    post("gmail", "Alice: Thursday?");
    post("gpu", "not routed");
    // (The first being taken: the rest wait for its turn.)
    let deadline = Instant::now() + Duration::from_secs(20);
    while !prompts(&scratch, &agent).iter().any(|p| p.contains("Alice: Thursday?")) {
        assert!(Instant::now() < deadline, "not handed on: {:?}", prompts(&scratch, &agent));
        std::thread::sleep(Duration::from_millis(100));
    }
    post("slack", "Bob: build broke");
    post("gmail", "Carol: invoice");
    let deadline = Instant::now() + Duration::from_secs(30);
    let routed = loop {
        let routed: Vec<String> = prompts(&scratch, &agent)
            .into_iter()
            .filter(|p| p.contains("artty feed route"))
            .collect();
        if routed.len() >= 2 {
            break routed;
        }
        assert!(Instant::now() < deadline, "the second batch: {routed:?}");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(routed.len(), 2, "{routed:?}");
    assert!(routed[0].contains("a post from @gmail, @slack"), "{}", routed[0]);
    assert!(routed[0].contains("not the user's") && routed[0].contains("Drafts only."));
    assert!(routed[1].contains("2 posts") && routed[1].contains("Bob: build broke"));
    assert!(routed[1].contains("Carol: invoice"), "{}", routed[1]);
    assert!(!routed.iter().any(|p| p.contains("not routed")));

    // Kept through a restart; then ended.
    scratch.restart();
    let out = scratch.artty(&["feed", "routes", "--json"]);
    let routes: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(routes.as_array().map(Vec::len), Some(1), "{routes}");
    let id = routes[0]["id"].to_string();
    let out = scratch.artty(&["feed", "route", "--cancel", &id]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&scratch.artty(&["feed", "routes"])).contains("No routes."));
}

#[test]
fn a_route_held_up_till_its_agent_is_there() {
    use common::AGENT;
    let scratch = Scratch::new();
    let out = scratch.artty(&["new", "--background"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let tab = stdout(&out);
    let out = scratch.artty(&["feed", "route", "--source", "gpu", "--to", &tab]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = scratch.artty(&["feed", "post", "--source", "gpu", "node-3 down"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // No agent there: said, and kept.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let shown = stdout(&scratch.artty(&["feed", "routes"]));
        if shown.contains("held up: no agent is running") {
            assert!(shown.contains("1 waiting"), "{shown}");
            break;
        }
        assert!(Instant::now() < deadline, "not held up: {shown}");
        std::thread::sleep(Duration::from_millis(200));
    }

    // An agent started there: handed on, and its answer isn't a card for
    // the user (it says what needs them with posts).
    let start = format!("python3 {AGENT:?} {ARTTY:?} 0.2");
    let out = scratch.artty(&["send", "--tab", &tab, &start]);
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !prompts(&scratch, &tab).iter().any(|p| p.contains("> node-3 down")) {
        assert!(Instant::now() < deadline, "not handed on: {:?}", prompts(&scratch, &tab));
        std::thread::sleep(Duration::from_millis(200));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let out = scratch.artty(&["thread", "--tab", &tab, "--json"]);
        if stdout(&out).contains("echo: [artty feed route") {
            break;
        }
        assert!(Instant::now() < deadline, "no answer: {}", stdout(&out));
        std::thread::sleep(Duration::from_millis(200));
    }
    let queue = stdout(&scratch.artty(&["queue", "--json"]));
    assert!(!queue.contains("\"Reply\""), "{queue}");
    let shown = stdout(&scratch.artty(&["feed", "routes"]));
    assert!(!shown.contains("held up") && !shown.contains("waiting"), "{shown}");
}

#[test]
fn a_post_handed_to_an_agent_and_one_about_it() {
    let scratch = Scratch::new();
    let agent = scratch.agent("0.2");
    asked(&scratch, &agent, "ready");
    let name = format!("@fake-{agent}");
    // A route for the source too: it doesn't take one handed on.
    let out = scratch.artty(&["feed", "route", "--source", "gpu", "--to", &name]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = scratch.artty(&["feed", "post", "--source", "gpu", "--to", &name, "job 12 failed"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(20);
    let handed = loop {
        let handed: Vec<String> =
            prompts(&scratch, &agent).into_iter().filter(|p| p.contains("job 12 failed")).collect();
        if !handed.is_empty() {
            break handed;
        }
        assert!(Instant::now() < deadline, "not handed on: {:?}", prompts(&scratch, &agent));
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        handed[0].starts_with("[artty feed post: a post from @gpu, handed to you."),
        "{handed:?}"
    );
    assert!(handed[0].contains("> job 12 failed"), "{handed:?}");
    std::thread::sleep(Duration::from_millis(1500));
    let twice = prompts(&scratch, &agent).iter().filter(|p| p.contains("job 12 failed")).count();
    assert_eq!(twice, 1, "taken by the route too");

    // About it: in its thread and with its tab, its tab in Needs you.
    let out = scratch.artty(&[
        "feed",
        "post",
        "--source",
        "gpu",
        "--about",
        &name,
        "--needs-you",
        "job 13 done: loss 0.21",
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = scratch.artty(&["thread", "--tab", &agent, "--json"]);
    let thread = stdout(&out);
    assert!(thread.contains("job 13 done: loss 0.21") && thread.contains("\"about\""), "{thread}");
    let found = feed_now(&scratch);
    let about = posts(&found)
        .into_iter()
        .find(|p| p["item"]["Posted"]["text"] == "job 13 done: loss 0.21")
        .expect("in the feed")
        .clone();
    assert_eq!(about["tab"].to_string(), agent, "{about}");
    let out = scratch.artty(&["feed", "--once", "--since", "10m"]);
    assert!(stdout(&out).contains("@gpu (about "), "{}", stdout(&out));
    let queue = stdout(&scratch.artty(&["queue", "--json"]));
    assert!(queue.contains("job 13 done") && !queue.contains("\"Source\""), "{queue}");
    // (Not handed to it: only in its thread.)
    assert!(!prompts(&scratch, &agent).iter().any(|p| p.contains("job 13")));

    let out = scratch.artty(&["feed", "post", "--source", "gpu", "--about", "@nobody", "x"]);
    assert!(stderr(&out).contains("no agent @nobody here"), "{}", stderr(&out));
    let out = scratch.artty(&["feed", "post", "--to", &name, "whose?"]);
    assert!(stderr(&out).contains("--to needs --source"), "{}", stderr(&out));

    // From a tab (a hub run in one): which, said to the agent.
    let script =
        format!("{ARTTY:?} feed post --source gpu --to {name} 'job 14 queued' 2>err; sleep 120");
    let out = scratch.artty(&["new", "--background", "--title", "hub", "--", "sh", "-c", &script]);
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(20);
    let handed = loop {
        if let Some(p) = prompts(&scratch, &agent).into_iter().find(|p| p.contains("job 14")) {
            break p;
        }
        assert!(Instant::now() < deadline, "not handed on: {:?}", prompts(&scratch, &agent));
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(handed.contains("(posted from the tab "), "{handed}");
    // Shown as handed on, not as the user's.
    let shown = stdout(&scratch.artty(&["thread", "--tab", &agent]));
    assert!(shown.contains("handed on (ask "), "{shown}");
}
