//! An agent's conversation through its Agent Client Protocol adapter, for
//! whoever runs it: `artty acp` in a pane now, the server later (see
//! `docs/artty-code.md`).
//!
//! Two parts, apart:
//!
//! - [`Adapter`]: the adapter's process, and JSON-RPC lines to and from it.
//! - [`Conversation`]: what the messages mean. It does no I/O: its owner
//!   hands it what the adapter sent ([`Conversation::receive`]) and what
//!   the user did ([`Conversation::prompt`], [`Conversation::cancel`], …),
//!   then takes what to send the adapter ([`Conversation::outgoing`]) and
//!   what happened ([`Conversation::events`]), to show and to report.

mod adapter;
mod conversation;

pub use adapter::Adapter;
pub use conversation::{Conversation, Event, Phase, Setup};
