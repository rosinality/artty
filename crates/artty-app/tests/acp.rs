//! Agents run through their Agent Client Protocol adapter by `artty acp`,
//! in a terminal: the cases are `acp/cases.rs`.

const IN_SERVER: bool = false;

mod common;

include!("acp/cases.rs");
