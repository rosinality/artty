//! Terminal sessions for artty.
//!
//! A [`Session`] owns a shell running on a PTY and the terminal state it drives.
//! Rendering code never touches the terminal directly: it asks for a [`Frame`],
//! a renderer-independent snapshot of the visible screen.

mod config;
pub mod config_file;
pub mod control;
pub mod conversation;
pub mod feed;
mod frame;
pub mod guide;
pub mod integration;
pub mod keys;
pub mod launch;
pub mod layout;
mod locale;
pub mod logging;
pub mod mouse;
pub mod pane;
mod process;
pub mod protocol;
pub mod remote;
pub mod resume;
mod session;
mod shell;
pub mod socket;
mod state;
pub mod status;
mod theme;
pub mod theme_import;

pub use artty_vt as vt;
pub use config::{
    Colors, Config, CursorStyle, KeyAction, ResumeCommand, ServerConfig, SidebarStyle,
    StatusCommand, StatusConfig, parse_duration,
};
pub use frame::{
    Frame, FrameCursor, FrameImage, FrameLine, FrameRect, FrameRun, FrameUnderline, UnderlineStyle,
};
pub use process::{
    ProcessInfo, ProcessSample, descends_from, find_program, listening_ports, path_from_file_url,
    process_tree, processes, tool_path, warm_tool_path,
};
pub use session::{Notice, Session, SessionHandover, SessionId, SessionOptions, TerminalSize};
pub use shell::{CommandRecord, ShellPhase};
pub use state::{
    SavedAgent, SavedLayout, SavedPane, SavedState, SavedTab, SavedWindow, SavedWindowState,
    SavedWorkspace,
};
pub use theme::Theme;

/// The locale panes are given (see `locale`).
pub fn pane_locale() -> Option<(&'static str, String)> {
    locale::pane_env()
}
