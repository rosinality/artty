//! A conversation as artty-code shows it: an agent run through its Agent
//! Client Protocol adapter (`artty acp`), told as data rather than drawn as
//! text. The host (`artty acp`, in the agent's pane) turns the adapter's
//! updates into [`Update`]s for the server; the server keeps each pane's in
//! order and sends them to apps that read them; an app sends [`Input`]
//! back, which the server passes to the host. See `docs/artty-code.md`.
//!
//! Nothing uses these yet: they are the shape the design settles on, ahead
//! of the protocol extension (`conversation.1`) that will carry them. Once
//! that is released they are frozen like any extension's payload.

use serde::{Deserialize, Serialize};

/// One change to a pane's conversation, numbered in order (`seq`), so an
/// app that comes back asks for what came after the last it saw.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Update {
    pub seq: u64,
    /// The conversation it belongs to: the pane's own, or a subagent's
    /// (see [`Change::Started`]).
    pub session: String,
    pub change: Change,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Change {
    /// A conversation is shown: the pane's, or a subagent's under the one
    /// that started it (`parent`).
    Started {
        agent: String,
        parent: Option<String>,
        title: Option<String>,
    },
    /// What the agent is doing as a whole.
    State(State),
    /// An item, new or changed: a later one with the same `id` replaces it.
    Item {
        id: String,
        item: Item,
    },
    /// Text added to an item already shown (a message as it streams).
    Chunk {
        id: String,
        text: String,
    },
    /// The agent's settings for this conversation, as it offers them
    /// (model, mode, effort, …): shown as offered, never invented.
    Options(Vec<ConfigOption>),
    /// It replayed the conversation so far; what follows is live.
    Replayed,
    /// The conversation went to the agent's terminal UI (^T), or came back.
    HandedOff(bool),
    Ended,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum State {
    Starting,
    Running,
    /// A permission request or a question waits for an answer.
    NeedsYou,
    /// Between turns; why the last one ended, if it said (`end_turn`,
    /// `cancelled`, `error`, …).
    Idle {
        stop: Option<String>,
    },
    /// The adapter can't tell any more.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    /// What it was given: typed, an `artty ask` (`from` the asking agent),
    /// or another session's message.
    User {
        text: String,
        from: Option<String>,
    },
    Agent {
        text: String,
    },
    Thought {
        text: String,
    },
    Tool {
        title: String,
        /// The adapter's kind (`read`, `edit`, `execute`, …), for an icon.
        kind: Option<String>,
        status: ToolStatus,
        content: Vec<ToolContent>,
        /// The subagent's conversation this call started, if it did.
        child: Option<String>,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    /// A permission request; `decided` is the option chosen, once it is.
    Permission {
        request: u64,
        title: String,
        options: Vec<Choice>,
        decided: Option<String>,
    },
    /// A question of the agent's (an ACP elicitation, AskUserQuestion);
    /// `answer` once it's answered.
    Question {
        request: u64,
        text: String,
        options: Vec<String>,
        answer: Option<String>,
    },
    /// Something the adapter said about the session (compacted, resumed, …).
    Notice {
        text: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolStatus {
    Pending,
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToolContent {
    Text(String),
    /// A file's change, as a git patch.
    Patch {
        path: String,
        patch: String,
    },
    /// A command's output, as the agent's terminal showed it.
    Output {
        terminal: String,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub text: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// `allow_once`, `allow_always`, `reject_once`, `reject_always`.
    pub kind: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub label: String,
    pub value: String,
    /// The values it takes (empty: on or off).
    pub values: Vec<(String, String)>,
}

/// What an app asks of a conversation, passed by the server to its host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Input {
    /// A message, sent now or held for the turn's end, as the agent does.
    Send {
        text: String,
    },
    /// Stop the turn (or one item of it).
    Cancel {
        item: Option<String>,
    },
    Decide {
        request: u64,
        choice: String,
    },
    Answer {
        request: u64,
        text: String,
    },
    SetOption {
        id: String,
        value: String,
    },
    /// To the agent's terminal UI in the same pane, or back.
    HandOff,
}
