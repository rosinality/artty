//! A conversation-watching app for measuring links (not shipped): connects
//! through COMMAND (a link shaper in front of `artty server --stdio`), keeps
//! the conversations as the app does, and prints a JSON line per update it
//! gets, with when (seconds since start). Lines on stdin drive it:
//! `send PANE TEXT` (a message, as the box sends it), `reconnect` (the link
//! dropped and made again, the conversations kept), `quit`.
//!
//!   cargo run -p artty-client --example convbench -- COMMAND...

use std::collections::HashMap;
use std::io::BufRead;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use artty_client::{Client, Event, Link};
use artty_core::conversation::{Change, Changed, Input, Item, Shown, Since};
use artty_core::protocol::extension;

fn main() {
    let command: Vec<String> = std::env::args().skip(1).collect();
    let start = Instant::now();
    let (lines_tx, lines) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut shown: HashMap<u64, Shown> = HashMap::new();
    // Where each is (its server's run, its last change's number), to resume
    // from; unless `CONVBENCH_NO_RESUME` is set (as an older app).
    let resume = std::env::var_os("CONVBENCH_NO_RESUME").is_none();
    let mut at: HashMap<u64, (u64, u64)> = HashMap::new();
    let mut frames = 0u64;
    // As the app: the server told which panes are shown as conversations
    // (their screens not needed), unless `CONVBENCH_SCREENS` is set.
    let screens = std::env::var_os("CONVBENCH_SCREENS").is_some();
    let say = |what: serde_json::Value| {
        let mut what = what;
        what["t"] = serde_json::json!(start.elapsed().as_secs_f64());
        println!("{what}");
    };
    'connect: loop {
        let link = Link::command(&command).expect("link");
        let kinds: &[&str] = if resume {
            &[extension::CONVERSATIONS, extension::CONVERSATIONS_RESUME]
        } else {
            &[extension::CONVERSATIONS]
        };
        let (client, events) = Client::start_with(link, "convbench", kinds).expect("start");
        if resume {
            let since =
                at.iter().map(|(&pane, &(epoch, seq))| Since { pane, epoch, seq }).collect();
            client.watch_conversations_since(since).expect("watch");
            // (A new connection: told again, as the app does.)
            if !screens && !shown.is_empty() {
                let _ = client.shown_as_conversations(shown.keys().copied().collect());
            }
        } else {
            shown.clear();
            client.watch_conversations().expect("watch");
        }
        // As the app: a window attached, so its panes' screens come too
        // (`CONVBENCH_ATTACH`).
        if std::env::var_os("CONVBENCH_ATTACH").is_some() {
            let _ = client.list_windows();
        }
        say(serde_json::json!({ "event": "connected" }));
        loop {
            while let Ok(line) = lines.try_recv() {
                let mut words = line.splitn(3, ' ');
                match (words.next(), words.next(), words.next()) {
                    (Some("send"), Some(pane), Some(text)) => {
                        let pane = pane.parse().unwrap_or(0);
                        let input = Input::Send { text: text.to_owned(), files: Vec::new() };
                        let _ = client.conversation_input(pane, input);
                        say(serde_json::json!({ "event": "sent", "pane": pane, "text": text }));
                    },
                    // `edit PANE CURSOR TEXT`: TEXT in place of the message
                    // that fork point CURSOR is before.
                    (Some("edit"), Some(pane), Some(rest)) => {
                        let pane = pane.parse().unwrap_or(0);
                        let (cursor, text) = rest.split_once(' ').unwrap_or((rest, ""));
                        let input = Input::EditFrom {
                            cursor: cursor.to_owned(),
                            text: text.to_owned(),
                            files: Vec::new(),
                        };
                        let _ = client.conversation_input(pane, input);
                        say(serde_json::json!({ "event": "edited", "pane": pane, "text": text }));
                    },
                    // `now PANE ID`: held message ID sent now.
                    (Some("now"), Some(pane), Some(id)) => {
                        let pane = pane.parse().unwrap_or(0);
                        let input = Input::SendNow { id: id.parse().unwrap_or(0) };
                        let _ = client.conversation_input(pane, input);
                        say(serde_json::json!({ "event": "sent now", "pane": pane, "id": id }));
                    },
                    (Some("reconnect"), ..) => {
                        drop(client);
                        drop(events);
                        say(serde_json::json!({ "event": "dropped" }));
                        continue 'connect;
                    },
                    (Some("quit"), ..) => return,
                    _ => {},
                }
            }
            match events.recv_timeout(Duration::from_millis(20)) {
                Ok(event @ (Event::Conversation(_) | Event::ConversationAt(_))) => {
                    let changed: Changed = match event {
                        Event::ConversationAt(numbered) => {
                            at.insert(numbered.changed.pane, (numbered.epoch, numbered.seq));
                            numbered.changed
                        },
                        Event::Conversation(changed) => changed,
                        _ => unreachable!(),
                    };
                    let bytes = postcard::to_stdvec(&changed.changes).map_or(0, |b| b.len());
                    if !screens && resume && !shown.contains_key(&changed.pane) {
                        let mut panes: Vec<u64> = shown.keys().copied().collect();
                        panes.push(changed.pane);
                        let _ = client.shown_as_conversations(panes);
                    }
                    let conversation = shown.entry(changed.pane).or_default();
                    if changed.whole {
                        *conversation = Shown::default();
                    }
                    let mut users = Vec::new();
                    for change in &changed.changes {
                        conversation.apply(change);
                        if let Change::Item { item: Item::User { text, .. }, .. } = change {
                            users.push(text.clone());
                        }
                    }
                    let agent: usize = conversation
                        .items
                        .iter()
                        .map(|(_, item)| match item {
                            Item::Agent { text } => text.len(),
                            _ => 0,
                        })
                        .sum();
                    say(serde_json::json!({
                        "event": "changed",
                        "pane": changed.pane,
                        "whole": changed.whole,
                        "changes": changed.changes.len(),
                        "bytes": bytes,
                        "items": conversation.items.len(),
                        "agent_text": agent,
                        "users": users,
                        "state": format!("{:?}", conversation.state),
                        "frames": frames,
                        // (With CONVBENCH_DETAIL: what's shown, in short.)
                        "detail": std::env::var_os("CONVBENCH_DETAIL").map(|_| detail(conversation)),
                    }));
                },
                Ok(Event::Windows(windows)) => {
                    if let Some(first) = windows.first() {
                        let _ = client.attach(Some(first.window), true);
                    }
                },
                Ok(Event::Screen { .. }) => {
                    frames += 1;
                },
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {},
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    say(serde_json::json!({ "event": "link closed" }));
                    return;
                },
            }
        }
    }
}

/// A conversation in short: your messages (and the fork point before
/// each), the agent's last message's end, what's held, its state.
fn detail(shown: &Shown) -> serde_json::Value {
    let users: Vec<serde_json::Value> = shown
        .items
        .iter()
        .filter_map(|(id, item)| match item {
            Item::User { text, .. } => {
                let before = shown
                    .fork_points
                    .iter()
                    .find(|p| p.item == *id && p.before)
                    .map(|p| p.cursor.clone());
                Some(serde_json::json!({ "text": text, "before": before }))
            },
            _ => None,
        })
        .collect();
    let last = shown.items.iter().rev().find_map(|(_, item)| match item {
        Item::Agent { text } => Some(
            text.chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect::<String>(),
        ),
        _ => None,
    });
    let queued: Vec<(u64, String)> = shown.queued.iter().map(|q| (q.id, q.text.clone())).collect();
    let notices: Vec<String> = shown
        .items
        .iter()
        .filter_map(|(_, item)| match item {
            Item::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    serde_json::json!({ "users": users, "last_reply": last, "queued": queued, "notices": notices })
}
