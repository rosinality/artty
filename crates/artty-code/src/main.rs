//! artty-code: agents' conversations shown as conversations, not terminals.
//! A second app of the artty server, beside artty's own: it shows the
//! conversations of the server's conversation panes (agents run through
//! their ACP adapters), as the server sends them
//! (`extension::CONVERSATIONS`, a draft). See `docs/artty-code.md`.
//!
//! For now: this Mac's server only, read-only. The conversations on the
//! left, by what they're doing; the chosen one on the right.

#[cfg(target_os = "macos")]
mod app;

#[cfg(target_os = "macos")]
fn main() {
    app::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("artty-code runs on macOS.");
    std::process::exit(2);
}
