//! `artty send` against a scratch server: into a program that takes pastes
//! (bracketed paste), and named keys.

mod common;

use std::time::{Duration, Instant};

use common::{Scratch, stderr, stdout};

/// A program in the pane that asks for pastes and writes every byte it
/// reads to `log`.
const RECORDER: &str = r#"
import os, sys, termios, tty
log = open(sys.argv[1], "wb", buffering=0)
tty.setraw(0)
sys.stdout.write("\x1b[?2004hready")
sys.stdout.flush()
while True:
    data = os.read(0, 4096)
    if not data:
        break
    log.write(data)
"#;

/// What the recorder got, once it holds `want` (or the time's up).
fn got(log: &std::path::Path, want: &[u8]) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let bytes = std::fs::read(log).unwrap_or_default();
        if bytes.ends_with(want) || Instant::now() > deadline {
            return bytes;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn lines_are_pasted_whole_and_keys_pressed() {
    let scratch = Scratch::new();
    let log = scratch.dir.join("got");
    let log_arg = log.display().to_string();
    let out = scratch.artty(&["new", "--background", "--", "python3", "-c", RECORDER, &log_arg]);
    assert!(out.status.success(), "{}", stderr(&out));
    let pane = stdout(&out);
    // Ready: it asked for pastes.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !stdout(&scratch.artty(&["read", "--tab", &pane, "--screen"])).contains("ready") {
        assert!(Instant::now() < deadline, "the recorder didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }

    // Lines: one paste, the Enter after it (a trailing newline dropped).
    let out = scratch.artty(&["send", "--tab", &pane, "echo a\necho b\n"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let want = b"\x1b[200~echo a\necho b\x1b[201~\r";
    assert_eq!(got(&log, want), want);

    // One line: typed, as by hand.
    scratch.artty(&["send", "--tab", &pane, "dd"]);
    let want: &[u8] = b"\x1b[200~echo a\necho b\x1b[201~\rdd\r";
    assert_eq!(got(&log, want), want);

    // Keys.
    let out = scratch.artty(&["send", "--tab", &pane, "--keys", "ctrl-c", "up", "esc"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let want: &[u8] = b"\x1b[200~echo a\necho b\x1b[201~\rdd\r\x03\x1b[A\x1b";
    assert_eq!(got(&log, want), want);
    let out = scratch.artty(&["send", "--tab", &pane, "--keys", "nokey"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no key \"nokey\""), "{}", stderr(&out));
}
