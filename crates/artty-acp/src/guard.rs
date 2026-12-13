//! `artty acp-guard -- COMMAND...`: an adapter's process group's leader,
//! for the server (see `Adapter`, `guard`). It runs COMMAND and stays while
//! it runs. When COMMAND ends, or the server goes first (a crash: this is
//! handed to another parent), it ends the rest of the group, as a terminal
//! hanging up would end a PTY's. Nothing else would: an adapter ends when
//! its stdin closes (as it does when the server crashes), but what it
//! started (an agent's own processes) needn't.
//!
//! A server build taking over keeps its process (`exec`): the parent stays
//! the same, and the guard with it.

use std::process::Command;
use std::time::Duration;

/// How often it looks whether its parent is still there.
const LOOK: Duration = Duration::from_millis(500);

pub fn run(args: &[String]) -> i32 {
    let command = match args {
        [dashes, command @ ..] if dashes == "--" && !command.is_empty() => command,
        _ => {
            eprintln!("acp-guard: -- COMMAND...");
            return 2;
        },
    };
    // SAFETY: plain syscall.
    let parent = unsafe { libc::getppid() };
    // Its stdin and stdout are the adapter's: given to it, and let go of
    // here (the server must see the adapter's output end when it does).
    let mut child = match Command::new(&command[0]).args(&command[1..]).spawn() {
        Ok(child) => child,
        Err(err) => {
            eprintln!("acp-guard: {}: {err}", command[0]);
            return 127;
        },
    };
    let null = std::fs::File::open("/dev/null").ok();
    if let Some(null) = &null {
        use std::os::fd::AsRawFd;
        // SAFETY: plain syscalls on descriptors of this process.
        unsafe {
            libc::dup2(null.as_raw_fd(), 0);
            libc::dup2(null.as_raw_fd(), 1);
        }
    }
    // Its group's ending is the server's to say (SIGKILL): a SIGTERM to the
    // group is for the adapter, which this then follows out.
    // SAFETY: plain syscall.
    unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                end_group();
                return status.code().unwrap_or(1);
            },
            Ok(None) => {},
            Err(_) => {
                end_group();
                return 1;
            },
        }
        // SAFETY: plain syscall.
        if unsafe { libc::getppid() } != parent {
            end_group();
            return 1;
        }
        std::thread::sleep(LOOK);
    }
}

/// End every other process in this one's group: told to (SIGTERM, which
/// this one ignores), then made to (SIGKILL, which ends this one too).
fn end_group() {
    // SAFETY: plain syscalls, on this process's own group.
    let group = unsafe { libc::getpgrp() };
    // (Not leading a group of its own: it's no one's to end.)
    if group != unsafe { libc::getpid() } {
        return;
    }
    // SAFETY: as above.
    unsafe { libc::killpg(group, libc::SIGTERM) };
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: as above.
    unsafe { libc::killpg(group, libc::SIGKILL) };
}
