//! Tabs put under others (groups in the sidebar), against a scratch server:
//! `Nest`, what `Agents` says is under what, and a group moving with its
//! tab. (A file of its own, as `sources.rs` is.)

use std::path::PathBuf;
use std::time::{Duration, Instant};

use artty_client::{Client, Link};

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
    let dir = std::env::temp_dir().join(format!("artty-groups-{}", std::process::id()));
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

use artty_core::control::{Request, Response, TabInfo};

/// A tab running `sleep` in workspace `workspace`: its pane.
fn open(client: &Client, workspace: &str, title: &str) -> u64 {
    let new = Request::New {
        cwd: None,
        command: vec!["sleep".into(), "600".into()],
        title: Some(title.into()),
        focus: false,
        split: None,
        target: None,
        workspace: Some(workspace.into()),
        worktree: None,
        task: None,
        thread: None,
        back: false,
        fork: None,
    };
    match client.control(&new) {
        Ok(Response::Tab { id }) => id,
        other => panic!("{other:?}"),
    }
}

fn nest(client: &Client, tab: u64, under: Option<u64>) -> Response {
    client.control(&Request::Nest { tab: Some(tab), under }).unwrap()
}

fn under(client: &Client) -> Vec<(u64, u64)> {
    match client.control(&Request::Agents) {
        Ok(Response::Agents { under, .. }) => under,
        other => panic!("{other:?}"),
    }
}

fn tabs(client: &Client) -> Vec<TabInfo> {
    match client.control(&Request::List) {
        Ok(Response::Tabs { tabs }) => tabs,
        other => panic!("{other:?}"),
    }
}

#[test]
fn tabs_put_under_others_and_moved_with_them() {
    let Some((link, _scratch)) = scratch() else { return };
    let (client, _events) = Client::start(link, "test").unwrap();
    let a = open(&client, "w", "a");
    let b = open(&client, "w", "b");
    let c = open(&client, "w", "c");
    let e = open(&client, "w", "e");
    let x = open(&client, "x", "x");
    assert!(matches!(nest(&client, b, Some(a)), Response::Ok));
    assert!(matches!(nest(&client, c, Some(b)), Response::Ok));
    assert_eq!(under(&client), vec![(b, a), (c, b)]);

    // Not under one of its own, itself, or another workspace's.
    let error = |r: Response| match r {
        Response::Error { message } => message,
        other => panic!("{other:?}"),
    };
    assert!(error(nest(&client, a, Some(c))).contains("take it out first"));
    assert!(error(nest(&client, a, Some(a))).contains("under itself"));
    assert!(error(nest(&client, x, Some(a))).contains("another workspace"));
    // Out, and back.
    assert!(matches!(nest(&client, c, None), Response::Ok));
    assert_eq!(under(&client), vec![(b, a)]);
    assert!(matches!(nest(&client, c, Some(b)), Response::Ok));

    // a, to a workspace of its own: b and c come with it, e stays.
    let workspace = match client.control(&Request::Workspaces) {
        Ok(Response::Workspaces { workspaces }) => {
            workspaces.into_iter().find(|w| w.name.as_deref() == Some("w")).unwrap().id
        },
        other => panic!("{other:?}"),
    };
    // (Listed counting from 1.)
    let index = tabs(&client).into_iter().find(|t| t.id == a).unwrap().tab - 1;
    client.tab_to_new_workspace(workspace, index).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let all = tabs(&client);
        let at = |pane: u64| all.iter().find(|t| t.id == pane).map(|t| (t.workspace, t.tab));
        let (wa, ta) = at(a).unwrap();
        if wa != at(e).unwrap().0 {
            assert_eq!([at(b), at(c)], [Some((wa, ta + 1)), Some((wa, ta + 2))], "{all:?}");
            break;
        }
        assert!(Instant::now() < deadline, "not moved: {all:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    // Still under it there.
    assert_eq!(under(&client), vec![(b, a), (c, b)]);
}
