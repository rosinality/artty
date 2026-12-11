//! A program's queries are answered in the order it asked them, against a
//! scratch server. gh asks the background color, then the device
//! attributes, and reads up to the latter's answer: one after it was left as
//! typed input ("could not prompt: unexpected escape sequence").

mod common;

use std::time::{Duration, Instant};

use common::{Scratch, stderr};

const PROBE: &str = r#"
import os, select, sys, termios, tty, time
fd = sys.stdin.fileno()
saved = termios.tcgetattr(fd)
tty.setraw(fd)
os.write(1, b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b[c")
got, deadline = b"", time.time() + 5
while not got.endswith(b"c") and time.time() < deadline:
    if select.select([fd], [], [], 0.1)[0]:
        got += os.read(fd, 1024)
termios.tcsetattr(fd, termios.TCSADRAIN, saved)
open(sys.argv[1], "w").write(repr(got))
"#;

#[test]
fn colors_then_device_attributes_in_order() {
    let scratch = Scratch::new();
    let out_file = scratch.dir.join("replies");
    let out = scratch.artty(&[
        "new",
        "--background",
        "--",
        "python3",
        "-c",
        PROBE,
        out_file.to_str().unwrap(),
    ]);
    assert!(out.status.success(), "{}", stderr(&out));
    let deadline = Instant::now() + Duration::from_secs(15);
    let got = loop {
        let got = std::fs::read_to_string(&out_file).unwrap_or_default();
        if !got.is_empty() {
            break got;
        }
        assert!(Instant::now() < deadline, "no replies");
        std::thread::sleep(Duration::from_millis(100));
    };
    let (fg, bg, da) = (got.find("]10;rgb:"), got.find("]11;rgb:"), got.find("[?62;"));
    assert!(fg.is_some() && bg.is_some() && da.is_some(), "{got}");
    assert!(fg < bg && bg < da, "out of order: {got}");
}
