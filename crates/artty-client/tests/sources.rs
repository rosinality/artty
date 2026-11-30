//! The `sources` extension against a scratch server: what an app taking it
//! is sent as sources post what needs the user, and it's put away. (A file
//! of its own, as `queue.rs` is.)

use std::path::PathBuf;
use std::time::{Duration, Instant};

use artty_client::{Client, Event, Link};

/// A scratch server's home: the server stops (and it goes) when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let exe = std::env::current_exe().unwrap();
        let artty = exe.parent().unwrap().parent().unwrap().join("artty");
        let d = self.0.display();
        let _ = std::process::Command::new(artty)
            .args(["server", "stop"])
            .env("HOME", &self.0)
            .env("XDG_STATE_HOME", format!("{d}/state"))
            .env("TMPDIR", format!("{d}/t/"))
            .env_remove("ARTTY_SOCKET")
            .output();
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `artty server --stdio` with a home of its own; `None` without the binary.
fn scratch() -> Option<(Link, Scratch)> {
    let exe = std::env::current_exe().ok()?;
    let artty = exe.parent()?.parent()?.join("artty");
    if !artty.exists() {
        return None;
    }
    let dir = std::env::temp_dir().join(format!("artty-sources-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("t")).unwrap();
    let d = dir.display();
    let command = [
        "env".to_owned(),
        "-u".to_owned(),
        "ARTTY_SOCKET".to_owned(),
        "-u".to_owned(),
        "ARTTY_SESSION_ID".to_owned(),
        format!("HOME={d}"),
        format!("XDG_STATE_HOME={d}/state"),
        format!("TMPDIR={d}/t/"),
        artty.display().to_string(),
        "server".to_owned(),
        "--stdio".to_owned(),
    ];
    Some((Link::command(&command).unwrap(), Scratch(dir)))
}

/// Events until `want` takes one; panics after a while.
fn until<T>(
    events: &std::sync::mpsc::Receiver<Event>,
    mut want: impl FnMut(&Event) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else { break };
        if let Some(found) = want(&event) {
            return found;
        }
    }
    panic!("not in time");
}

/// A source's posts that need the user come to an app as one card, which
/// goes once put away (the posts stay in the feed).
#[test]
fn a_sources_card_follows_its_posts() {
    use artty_core::control::{Request, Response};
    let Some((link, _scratch)) = scratch() else { return };
    let (client, events) = Client::start(link, "test").unwrap();
    assert!(client.supports("sources"));
    let post = |text: &str| Request::Post {
        source: Some("gpu".into()),
        text: text.into(),
        needs_you: true,
        token: None,
        to: None,
        about: None,
    };
    assert!(matches!(client.control(&post("node-3 down")), Ok(Response::Posted { .. })));
    assert!(matches!(client.control(&post("node-4 down")), Ok(Response::Posted { .. })));
    let card = until(&events, |e| match e {
        Event::Sources(update) => update.cards.first().filter(|c| c.count == 2).cloned(),
        _ => None,
    });
    assert_eq!((card.source.as_str(), card.text.as_str()), ("gpu", "node-4 down"));
    let dismiss = Request::QueueDismiss { id: card.id };
    assert!(matches!(client.control(&dismiss), Ok(Response::Ok)));
    until(&events, |e| match e {
        Event::Sources(update) if update.cards.is_empty() => Some(()),
        _ => None,
    });
}
