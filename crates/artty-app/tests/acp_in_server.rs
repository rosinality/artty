//! Agents run through their Agent Client Protocol adapter by the server
//! itself (`acp-in-server`), in a conversation pane: the same cases as
//! `acp.rs` (`acp/cases.rs`).

const IN_SERVER: bool = true;

mod common;

include!("acp/cases.rs");
