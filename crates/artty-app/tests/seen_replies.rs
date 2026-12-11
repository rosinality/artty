//! Replies in the queue are read once their tab is seen by someone at an
//! app: only that tab's, not others'.

mod common;

use std::time::{Duration, Instant};

use artty_core::protocol::{ClientMessage, PaneSpec, ServerMessage, read_message, write_message};
use common::{ARTTY, Scratch, stderr, stdout};

fn replies(scratch: &Scratch) -> Vec<String> {
    let out = scratch.artty(&["queue", "--json"]);
    let items: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    items
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "Reply")
        .map(|i| i["pane"].to_string())
        .collect()
}

#[test]
fn seeing_one_tab_reads_only_its_replies() {
    let scratch = Scratch::new();
    // An app, its window focused.
    let mut command = vec!["env".to_owned()];
    command.extend(
        ["ARTTY_SOCKET", "ARTTY_SESSION_ID"].iter().flat_map(|n| ["-u".to_owned(), n.to_string()]),
    );
    command.extend(common::env(&scratch.dir).into_iter().map(|(k, v)| format!("{k}={v}")));
    command.extend([ARTTY.to_owned(), "server".to_owned(), "--stdio".to_owned()]);
    let config = artty_core::ServerConfig { name: "test".into(), command, ..Default::default() };
    let opened = artty_core::remote::open(&config, artty_core::remote::Prompts::Never).unwrap();
    let mut relay = opened.child;
    let mut writer = opened.writer;
    let mut reader = opened.reader;
    let attach = ClientMessage::AttachWindow {
        window: None,
        spec: PaneSpec::default(),
        bounds: None,
        share: false,
    };
    write_message(&mut writer, &attach).unwrap();
    let window = loop {
        if let ServerMessage::Attached { window, .. } = read_message(&mut reader).unwrap() {
            break window;
        }
    };
    std::thread::spawn(move || while read_message::<ServerMessage>(&mut reader).is_ok() {});
    let agents: Vec<String> = (0..3).map(|_| scratch.agent("0.1")).collect();
    for pane in &agents {
        let out = scratch.ask(&["--tab", pane, "--timeout", "20", "hi"]);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    assert_eq!(replies(&scratch).len(), 3);
    // Its user is at it, and goes to the second (as a card's click does).
    write_message(&mut writer, &ClientMessage::WindowFocused { window, focused: true }).unwrap();
    let pane = agents[1].parse().unwrap();
    write_message(&mut writer, &ClientMessage::FocusPane { pane }).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while replies(&scratch).contains(&agents[1]) {
        assert!(Instant::now() < deadline, "never read");
        std::thread::sleep(Duration::from_millis(100));
    }
    // (A while longer: nothing else goes.)
    std::thread::sleep(Duration::from_millis(500));
    let mut left = replies(&scratch);
    left.sort();
    assert_eq!(left, [agents[0].clone(), agents[2].clone()]);
    let _ = relay.kill();
}
