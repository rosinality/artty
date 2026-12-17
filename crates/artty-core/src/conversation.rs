//! A conversation as artty shows it: an agent run through its Agent
//! Client Protocol adapter (`artty acp`), told as data rather than drawn as
//! text. The host (`artty acp`, in the agent's pane) turns the adapter's
//! updates into [`Update`]s for the server; the server keeps each pane's in
//! order and sends them to apps that read them; an app sends [`Input`]
//! back, which the server passes to the host. See `docs/conversations.md`.
//!
//! They travel in a draft protocol extension
//! ([`crate::protocol::extension::CONVERSATIONS`]): not released, so they
//! may still change. Once released, they're frozen like any extension's
//! payload.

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
    /// The conversation's title, as the agent named it.
    Title(String),
    /// A change to a subagent's own conversation (`session`, its session's
    /// id), kept within this one's.
    Child {
        session: String,
        change: Box<Change>,
    },
    /// A terminal's output, in tool call `id`: added to what it showed, or in
    /// place of it (`whole`); and its exit, once it has.
    Output {
        id: String,
        terminal: String,
        text: String,
        whole: bool,
        exit: Option<String>,
    },
    /// The agent's settings for this conversation, as it offers them
    /// (model, mode, effort, …): shown as offered, never invented. Each
    /// time, all of them.
    Options(Vec<ConfigOption>),
    /// The commands it takes, all of them.
    Commands(Vec<Command>),
    /// What it uses, all of it as it is now.
    Usage(Usage),
    /// Its work apart from the turn, all of it (None: not said).
    Background(Option<Vec<Background>>),
    /// The account the agent's signed in to (its label; None: none).
    Account(Option<String>),
    /// The agent's quota meters, all of them.
    Quota(Vec<QuotaMeter>),
    /// A point the conversation can be forked at (a cursor the agent
    /// announced): before (or after) a message of the user's, by its item;
    /// `fork: false`, no longer.
    ForkPoint {
        item: String,
        cursor: String,
        before: bool,
        fork: bool,
    },
    /// It replayed the conversation so far; what follows is live.
    Replayed,
    /// The conversation went to the agent's terminal UI (^T), or came back.
    HandedOff(bool),
    Ended,
    /// The messages written during a turn, waiting for its end, all of
    /// them (oldest first).
    Queue(Vec<Queued>),
    /// The server has message `key` an app sent ([`Input::SendKeyed`]).
    Received(String),
    /// The turn's times, as the server saw its state change.
    Turn(Turn),
    // (New ones last: they're numbered in order on the wire, so a server
    // and an app of different builds would read each other's wrong.)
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
    /// Not started: a new session's tab, its agent and folder to be chosen
    /// (`Input::Begin` starts it).
    Draft,
    // (New ones last: numbered in order on the wire.)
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
        /// What it was given, in short (its command, its file, …).
        input: Option<String>,
        /// It (or its terminal) can be stopped alone (`Input::Cancel` with
        /// its id).
        cancel: bool,
        /// The files it touched (`path`, or `path:line`), as the agent says.
        #[serde(default)]
        locations: Vec<String>,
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
        /// A subagent's request: its title.
        #[serde(default)]
        from: Option<String>,
        /// The command it's for, if it says (a `command` subject).
        #[serde(default)]
        command: Option<String>,
    },
    /// A question of the agent's (an ACP elicitation: Claude Code's
    /// AskUserQuestion, an MCP server's form): a form to fill in, or a page to
    /// open (`url`). `answered` once it is: `accept`, `decline`, `cancel`, or
    /// `completed` (a page's work done), with what was answered.
    Question {
        request: u64,
        message: String,
        fields: Vec<Field>,
        url: Option<String>,
        answered: Option<(String, String)>,
        /// A subagent's question: its title.
        #[serde(default)]
        from: Option<String>,
    },
    /// Something the adapter said about the session (compacted, resumed, …),
    /// or the agent's notice (`severity`: `info`, `warning`, `error`, or
    /// another: a hint for how it's shown).
    Notice {
        text: String,
        #[serde(default)]
        severity: Option<String>,
    },
    /// The agent can't go on until it's signed in to: the ways it offers
    /// (`Input::SignIn`), then `Input::Restart`.
    SignIn {
        message: String,
        methods: Vec<SignInMethod>,
    },
    /// The agent's context compacted (`status`: `in_progress`,
    /// `completed`, `failed`, …), with what it kept, as said so far.
    Compaction {
        status: String,
        summary: String,
    },
}

/// A way to sign in to the agent: by the agent itself, or in a terminal
/// (`terminal`: its adapter run to sign in, in a pane of its own).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignInMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub terminal: bool,
    /// A terminal's: what the adapter's run with (its arguments, its
    /// environment), shown before it is.
    #[serde(default)]
    pub runs: Option<String>,
}

/// One of the agent's quota meters (a 5-hour window, a weekly one, a
/// balance), as last said: how much of it's used, how close to its limit
/// (`status`), when it resets (RFC 3339).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaMeter {
    pub label: String,
    pub used_percent: Option<f64>,
    pub status: Option<String>,
    pub resets_at: Option<String>,
}

/// What the conversation uses, as the agent last said: tokens in its
/// context, its context's size, what it's cost (amount, unit).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub cost: Option<(f64, String)>,
}

/// Work going on apart from the turn (ACP's `background` list): a
/// `terminal`, a `tool_call` or a `subagent`, by its id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Background {
    pub kind: String,
    pub id: String,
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
    /// A command's output, as the agent's terminal showed it (its last
    /// [`OUTPUT_KEPT`] bytes), and how it exited, once it has.
    Output {
        exit: Option<String>,
        terminal: String,
        text: String,
    },
}

/// A question's field (a property of its form).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    /// Its name in the answer.
    pub key: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub required: bool,
    pub kind: FieldKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FieldKind {
    Text {
        default: Option<String>,
    },
    /// One of `options` (or several, `multi`): value, title, description.
    Choice {
        options: Vec<(String, String, Option<String>)>,
        multi: bool,
        default: Vec<String>,
    },
    Number {
        integer: bool,
        default: Option<f64>,
    },
    Boolean {
        default: Option<bool>,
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

/// One of the agent's settings for a conversation (an ACP config option:
/// its model, its mode, its effort, …), as the agent offers it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// What it's about (`model`, `model_config`, `thought_level`, `mode`,
    /// `speed`, or another), for where it's shown.
    pub category: Option<String>,
    pub kind: OptionKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OptionKind {
    /// One of `values` (value, name, description; `group`: the group it's
    /// listed under, if any), `value` the one in use.
    Select { value: String, values: Vec<OptionValue> },
    /// On or off.
    Boolean { value: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionValue {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub group: Option<String>,
}

/// A message written during a turn, waiting for its end: `id` names it
/// (to take it back), with its text and files (paths on the agent's
/// machine).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Queued {
    pub id: u64,
    pub text: String,
    #[serde(default)]
    pub files: Vec<String>,
}

/// A command the agent takes (a slash command: `/name`, then its input,
/// as a message).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    pub description: String,
    /// What its input is, if it takes some.
    pub hint: Option<String>,
}

/// What an app asks of a conversation, passed by the server to its host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Input {
    /// A message, sent now or held for the turn's end, as the agent does.
    Send {
        text: String,
        /// Files sent with it, by their paths on the agent's machine (an
        /// image, as one, if the agent takes images; else a link to it).
        #[serde(default)]
        files: Vec<String>,
    },
    /// Rename the conversation (if the agent can be told).
    SetTitle {
        title: String,
    },
    /// Sign in to the agent, by one of the ways it offers (`Item::SignIn`).
    SignIn {
        method: String,
    },
    /// Try again to open the conversation (after signing in).
    Restart,
    /// A new conversation (in a new tab) with what was said up to fork point
    /// `cursor` of this one's.
    Fork {
        cursor: String,
    },
    /// Sign out of the agent's account (every conversation of that agent's
    /// on its machine is signed out with it).
    SignOut,
    /// Stop the turn (or one item of it).
    Cancel {
        item: Option<String>,
    },
    /// Answer the permission request `request` with its option `choice`
    /// (a [`Choice`]'s `id`).
    Decide {
        request: u64,
        choice: String,
    },
    /// Answer the question `request`: `accept` (with `content`, its fields'
    /// values as a JSON object), `decline`, or `cancel`.
    Answer {
        request: u64,
        action: String,
        /// JSON (as text: what this is carried in doesn't take JSON values).
        content: Option<String>,
    },
    SetOption {
        id: String,
        value: String,
    },
    /// To the agent's terminal UI in the same pane, or back.
    HandOff,
    /// Take back message `id`, waiting for the turn's end (to change it,
    /// or not send it).
    Unqueue {
        id: u64,
    },
    /// As [`Input::Send`], named by the app: a `key` already had (sent again
    /// after a lost connection) isn't sent twice; the server says it has it
    /// ([`Change::Received`]). Only to a server offering
    /// [`crate::protocol::extension::CONVERSATIONS_RESUME`].
    SendKeyed {
        key: String,
        text: String,
        #[serde(default)]
        files: Vec<String>,
    },
    /// Send `text` (and `files`) in place of the user's message that fork
    /// point `cursor` is before (an [`Change::ForkPoint`] with `before`),
    /// and of everything after it: the conversation goes on from there, in
    /// the same pane.
    EditFrom {
        cursor: String,
        text: String,
        #[serde(default)]
        files: Vec<String>,
    },
    /// Send message `id`, waiting for the turn's end, now: during the turn
    /// (the agent steers with it, or holds it till the turn's done).
    SendNow {
        id: u64,
    },
    /// Start a new session's tab (a [`State::Draft`]): `agent` (its name,
    /// `claude`) in folder `cwd` of the pane's machine, or in a new git
    /// worktree of it on branch `worktree`; as a conversation with `text`
    /// (and `files`) its first message, keyed as [`Input::SendKeyed`] (sent
    /// again, it starts once and is sent once); or, `terminal`, in its
    /// terminal UI (no message). Failing, the tab stays a draft and says why
    /// (a notice), the message said to be had.
    Begin {
        agent: String,
        cwd: String,
        #[serde(default)]
        worktree: Option<String>,
        #[serde(default)]
        terminal: bool,
        key: String,
        text: String,
        #[serde(default)]
        files: Vec<String>,
    },
    // (New ones last: see `Change`.)
}

/// How much of a terminal's output a conversation keeps (its last bytes).
pub const OUTPUT_KEPT: usize = 64 << 10;

/// How many message keys a server keeps per conversation, so one sent
/// again ([`Input::SendKeyed`]) isn't sent twice.
pub const RECEIVED_KEPT: usize = 64;

impl Change {
    /// A turn's times, or a subagent's.
    pub fn is_turn(&self) -> bool {
        match self {
            Change::Turn(_) => true,
            Change::Child { change, .. } => change.is_turn(),
            _ => false,
        }
    }
}

/// How much of a terminal's output goes to an app at once (its last bytes):
/// more than it shows (its last 200 lines).
pub const OUTPUT_SENT: usize = 24 << 10;

/// A change that says all there is of its kind (the latest stands for those
/// before it), by its kind.
fn standing(change: &Change) -> Option<u8> {
    Some(match change {
        Change::State(_) => 0,
        Change::Title(_) => 1,
        Change::Options(_) => 2,
        Change::Commands(_) => 3,
        Change::Usage(_) => 4,
        Change::Background(_) => 5,
        Change::Account(_) => 6,
        Change::Quota(_) => 7,
        Change::Queue(_) => 8,
        Change::Turn(_) => 9,
        _ => return None,
    })
}

/// `change` added to `waiting` (changes not yet sent to an app), merged
/// with those there where that changes nothing an app would show:
/// appends to the same message or output joined, a standing change
/// replacing the one before it, output cut to its last [`OUTPUT_SENT`]
/// bytes; the conversation told again from its start, what was there
/// before dropped. Applied in order, `waiting` makes what the changes one
/// by one would (but outputs' earlier bytes).
pub fn merge_into(waiting: &mut Vec<Change>, change: Change) {
    match change {
        // (What an app sent and is waiting to hear was had stays: it's not
        // the conversation's.)
        Change::Started { .. } => {
            waiting.retain(|c| matches!(c, Change::Received(_)));
            waiting.push(change);
        },
        Change::Child { session, change } => {
            // (A subagent's: merged with the last of the same subagent's,
            // if nothing of anyone else's came between.)
            if let Some(Change::Child { session: last, change: inner }) = waiting.last_mut()
                && *last == session
            {
                let mut merged = vec![std::mem::replace(inner.as_mut(), Change::Replayed)];
                merge_into(&mut merged, *change);
                waiting.pop();
                for change in merged {
                    waiting
                        .push(Change::Child { session: session.clone(), change: Box::new(change) });
                }
            } else {
                waiting.push(Change::Child { session, change });
            }
        },
        change if standing(&change).is_some() => {
            let kind = standing(&change);
            waiting.retain(|c| standing(c) != kind);
            waiting.push(change);
        },
        Change::Chunk { id, text } => {
            if let Some(Change::Chunk { id: last, text: joined }) = last_appendable(waiting)
                && *last == id
            {
                joined.push_str(&text);
            } else {
                waiting.push(Change::Chunk { id, text });
            }
        },
        Change::Output { id, terminal, text, whole, exit } => {
            let merged = match last_appendable(waiting) {
                Some(Change::Output {
                    id: last,
                    terminal: last_terminal,
                    text: joined,
                    whole: joined_whole,
                    exit: joined_exit,
                }) if *last == id && *last_terminal == terminal => {
                    if whole {
                        *joined = text.clone();
                        *joined_whole = true;
                    } else {
                        joined.push_str(&text);
                    }
                    if exit.is_some() {
                        *joined_exit = exit.clone();
                    }
                    true
                },
                _ => false,
            };
            if !merged {
                waiting.push(Change::Output { id, terminal, text, whole, exit });
            }
            // (Cut: what's shown is its end, all of which this keeps.)
            if let Some(Change::Output { text, whole, .. }) = last_appendable(waiting)
                && keep_end(text)
            {
                *whole = true;
            }
        },
        // A tool's: its outputs as their ends too.
        Change::Item {
            id,
            item: Item::Tool { mut content, title, kind, status, input, cancel, child, locations },
        } => {
            for piece in &mut content {
                if let ToolContent::Output { text, .. } = piece {
                    keep_end(text);
                }
            }
            let item = Item::Tool { title, kind, status, content, input, cancel, child, locations };
            waiting.push(Change::Item { id, item });
        },
        change => waiting.push(change),
    }
}

/// `text` cut to its last [`OUTPUT_SENT`] bytes (at a character's start);
/// whether it was.
fn keep_end(text: &mut String) -> bool {
    if text.len() <= OUTPUT_SENT {
        return false;
    }
    let mut cut = text.len() - OUTPUT_SENT;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text.drain(..cut);
    true
}

/// The last waiting change that isn't a standing one (they're kept apart
/// from what's appended to, and may sit after it).
fn last_appendable(waiting: &mut [Change]) -> Option<&mut Change> {
    waiting.iter_mut().rev().find(|c| standing(c).is_none())
}

/// A conversation as it stands: what the server keeps of a pane's, and what
/// an app that asks for it is sent whole ([`Shown::replay`]), then its
/// changes as they come.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shown {
    pub agent: String,
    pub title: Option<String>,
    pub state: Option<State>,
    /// Its items in order, by id.
    pub items: Vec<(String, Item)>,
    /// Its subagents' own conversations, by their sessions' ids (each shown
    /// by the item that started it: a tool call naming it its `child`).
    #[serde(default)]
    pub children: Vec<(String, Shown)>,
    /// The agent's settings for it, as offered.
    #[serde(default)]
    pub options: Vec<ConfigOption>,
    /// The commands the agent takes.
    #[serde(default)]
    pub commands: Vec<Command>,
    /// Messages waiting for the turn's end.
    #[serde(default)]
    pub queued: Vec<Queued>,
    #[serde(default)]
    pub usage: Usage,
    /// Its work apart from the turn, if the agent says.
    #[serde(default)]
    pub background: Option<Vec<Background>>,
    /// The account the agent's signed in to: its label only.
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub quota: Vec<QuotaMeter>,
    /// The points it can be forked at.
    #[serde(default)]
    pub fork_points: Vec<ForkPoint>,
    /// The last turn's times.
    #[serde(default)]
    pub turn: Option<Turn>,
}

/// A turn's times, in Unix milliseconds by the server's clock: when it
/// started (the conversation went to work), and when it ended (between
/// turns again), once it has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub started: u64,
    pub ended: Option<u64>,
}

impl Turn {
    /// The turn's times, `state` coming after `before`: a new turn when it
    /// goes to work, ended when it's between turns again.
    pub fn after(
        turn: Option<Turn>,
        before: Option<&State>,
        state: &State,
        now: u64,
    ) -> Option<Turn> {
        let working = |s: Option<&State>| matches!(s, Some(State::Running | State::NeedsYou));
        match state {
            _ if working(Some(state)) && !working(before) => {
                Some(Turn { started: now, ended: None })
            },
            State::Idle { .. } if working(before) => {
                turn.filter(|t| t.ended.is_none()).map(|t| Turn { ended: Some(now), ..t })
            },
            _ => None,
        }
    }
}

/// A point a conversation can be forked at: before (or after) item `item`
/// (a message of the user's), as cursor `cursor`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForkPoint {
    pub item: String,
    pub cursor: String,
    pub before: bool,
}

impl Shown {
    pub fn apply(&mut self, change: &Change) {
        match change {
            // (Told again from its start: what was shown goes.)
            Change::Started { agent, title, .. } => {
                *self = Shown { agent: agent.clone(), title: title.clone(), ..Shown::default() };
            },
            Change::State(state) => self.state = Some(state.clone()),
            Change::Item { id, item } => match self.items.iter_mut().find(|(i, _)| i == id) {
                Some((_, shown)) => *shown = item.clone(),
                None => self.items.push((id.clone(), item.clone())),
            },
            Change::Chunk { id, text } => {
                if let Some((
                    _,
                    Item::Agent { text: shown }
                    | Item::Thought { text: shown }
                    | Item::User { text: shown, .. },
                )) = self.items.iter_mut().find(|(i, _)| i == id)
                {
                    shown.push_str(text);
                }
            },
            Change::Title(title) => self.title = Some(title.clone()),
            Change::Child { session, change } => {
                let at = match self.children.iter().position(|(s, _)| s == session) {
                    Some(at) => at,
                    None => {
                        self.children.push((session.clone(), Shown::default()));
                        self.children.len() - 1
                    },
                };
                self.children[at].1.apply(change);
            },
            Change::Output { id, terminal, text, whole, exit } => {
                let Some((_, Item::Tool { content, .. })) =
                    self.items.iter_mut().find(|(i, _)| i == id)
                else {
                    return;
                };
                let output = content.iter_mut().find_map(|c| match c {
                    ToolContent::Output { terminal: t, text, exit } if t == terminal => {
                        Some((text, exit))
                    },
                    _ => None,
                });
                let (shown, ended) = match output {
                    Some(output) => output,
                    None => {
                        content.push(ToolContent::Output {
                            exit: None,
                            terminal: terminal.clone(),
                            text: String::new(),
                        });
                        let Some(ToolContent::Output { text, exit, .. }) = content.last_mut()
                        else {
                            return;
                        };
                        (text, exit)
                    },
                };
                if *whole {
                    shown.clear();
                }
                shown.push_str(text);
                // (Its last part: what a long build leaves in view.)
                if shown.len() > OUTPUT_KEPT {
                    let mut cut = shown.len() - OUTPUT_KEPT;
                    while !shown.is_char_boundary(cut) {
                        cut += 1;
                    }
                    shown.drain(..cut);
                }
                if exit.is_some() {
                    *ended = exit.clone();
                }
            },
            Change::Options(options) => self.options = options.clone(),
            Change::Commands(commands) => self.commands = commands.clone(),
            Change::Queue(queued) => self.queued = queued.clone(),
            // (For the app that sent it: nothing shown.)
            Change::Received(_) => {},
            Change::Usage(usage) => self.usage = usage.clone(),
            Change::Background(background) => self.background = background.clone(),
            Change::Account(account) => self.account = account.clone(),
            Change::Quota(quota) => self.quota = quota.clone(),
            Change::Turn(turn) => self.turn = Some(*turn),
            Change::ForkPoint { item, cursor, before, fork } => {
                self.fork_points.retain(|p| p.cursor != *cursor);
                if *fork {
                    let point =
                        ForkPoint { item: item.clone(), cursor: cursor.clone(), before: *before };
                    self.fork_points.push(point);
                }
            },
            Change::Replayed | Change::HandedOff(_) | Change::Ended => {},
        }
    }

    /// The changes that make it, from nothing.
    pub fn replay(&self) -> Vec<Change> {
        let mut changes = vec![Change::Started {
            agent: self.agent.clone(),
            parent: None,
            title: self.title.clone(),
        }];
        changes.extend(
            self.items.iter().map(|(id, item)| Change::Item { id: id.clone(), item: item.clone() }),
        );
        changes.extend(self.state.clone().map(Change::State));
        if !self.options.is_empty() {
            changes.push(Change::Options(self.options.clone()));
        }
        if !self.commands.is_empty() {
            changes.push(Change::Commands(self.commands.clone()));
        }
        if !self.queued.is_empty() {
            changes.push(Change::Queue(self.queued.clone()));
        }
        if self.usage != Usage::default() {
            changes.push(Change::Usage(self.usage.clone()));
        }
        if self.background.is_some() {
            changes.push(Change::Background(self.background.clone()));
        }
        if self.account.is_some() {
            changes.push(Change::Account(self.account.clone()));
        }
        if !self.quota.is_empty() {
            changes.push(Change::Quota(self.quota.clone()));
        }
        changes.extend(self.turn.map(Change::Turn));
        changes.extend(self.fork_points.iter().map(|p| Change::ForkPoint {
            item: p.item.clone(),
            cursor: p.cursor.clone(),
            before: p.before,
            fork: true,
        }));
        for (session, child) in &self.children {
            changes.extend(child.replay().into_iter().map(|change| Change::Child {
                session: session.clone(),
                change: Box::new(change),
            }));
        }
        changes
    }
}

/// [`crate::protocol::extension::CONVERSATIONS`], app to server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToServer {
    /// Send me conversations (every conversation pane's, whole, then their
    /// changes), or no longer.
    Watch(bool),
    /// Do this in `pane`'s conversation.
    Input { pane: u64, input: Input },
    /// As `Watch(true)`, for an app that kept conversations from an earlier
    /// connection (each as of `Since`): what came after, where it can be
    /// had, else the conversation whole; one gone meanwhile, ended. Only to
    /// a server offering [`crate::protocol::extension::CONVERSATIONS_RESUME`],
    /// which then sends [`ChangedAt`]s.
    WatchSince(Vec<Since>),
    /// The conversation panes this app shows as conversations, all of them:
    /// their screens (the conversation drawn as text) aren't sent it.
    ShownAsConversations(Vec<u64>),
    // (New ones last: they're numbered in order on the wire.)
}

/// A conversation an app has, as of change `seq` of the server's run
/// `epoch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Since {
    pub pane: u64,
    pub epoch: u64,
    pub seq: u64,
}

impl ToServer {
    pub fn message(&self) -> crate::protocol::ClientMessage {
        let data = postcard::to_stdvec(self).unwrap_or_default();
        crate::protocol::ClientMessage::Extension {
            kind: crate::protocol::extension::CONVERSATIONS.to_owned(),
            data,
        }
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        postcard::from_bytes(data).ok()
    }
}

/// [`crate::protocol::extension::CONVERSATIONS`], server to app: a pane's
/// conversation changed (`whole`: these make it from nothing, in place of
/// what the app had).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Changed {
    pub pane: u64,
    pub whole: bool,
    pub changes: Vec<Change>,
}

/// [`crate::protocol::extension::CONVERSATIONS_RESUME`], server to app: a
/// [`Changed`], and where the conversation is after it (the server's run,
/// and its change's number), to resume from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangedAt {
    pub changed: Changed,
    pub epoch: u64,
    pub seq: u64,
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_turns_times_by_its_states() {
        let idle = State::Idle { stop: Some("end_turn".into()) };
        // To work: a turn starts; still at work (asking you): no new one.
        let turn = Turn::after(None, Some(&idle), &State::Running, 10).unwrap();
        assert_eq!(turn, Turn { started: 10, ended: None });
        assert_eq!(Turn::after(Some(turn), Some(&State::Running), &State::NeedsYou, 20), None);
        // Between turns again: it ends, once.
        let ended = Turn::after(Some(turn), Some(&State::NeedsYou), &idle, 30).unwrap();
        assert_eq!(ended, Turn { started: 10, ended: Some(30) });
        assert_eq!(Turn::after(Some(ended), Some(&idle), &idle, 40), None);
        // Started (a resume's replay), then idle: no turn.
        assert_eq!(Turn::after(None, Some(&State::Starting), &idle, 50), None);
    }

    use super::*;

    /// What `changes` make, applied one by one, and merged first.
    fn both(changes: &[Change]) -> (Shown, Shown, usize) {
        let mut one_by_one = Shown::default();
        let mut waiting = Vec::new();
        for change in changes {
            one_by_one.apply(change);
            merge_into(&mut waiting, change.clone());
        }
        let mut merged = Shown::default();
        for change in &waiting {
            merged.apply(change);
        }
        (one_by_one, merged, waiting.len())
    }

    #[test]
    fn merged_while_waiting_shows_the_same() {
        let chunk = |id: &str, text: &str| Change::Chunk { id: id.into(), text: text.into() };
        let output = |text: &str, whole: bool, exit: Option<&str>| Change::Output {
            id: "t".into(),
            terminal: "term".into(),
            text: text.into(),
            whole,
            exit: exit.map(str::to_owned),
        };
        let tool = Item::Tool {
            title: "make".into(),
            kind: None,
            status: ToolStatus::Running,
            content: Vec::new(),
            input: None,
            cancel: false,
            child: None,
            locations: Vec::new(),
        };
        let usage = |used: u64| Change::Usage(Usage { used: Some(used), ..Usage::default() });
        let changes = vec![
            Change::Started { agent: "claude".into(), parent: None, title: None },
            Change::Item { id: "a".into(), item: Item::Agent { text: String::new() } },
            Change::State(State::Running),
            chunk("a", "one "),
            usage(1),
            chunk("a", "two "),
            Change::State(State::NeedsYou),
            chunk("a", "three"),
            Change::Item { id: "t".into(), item: tool },
            output("x\n", false, None),
            output("y\n", false, None),
            usage(2),
            output("z\n", false, Some("0")),
            Change::Child {
                session: "s".into(),
                change: Box::new(Change::Item {
                    id: "c".into(),
                    item: Item::Agent { text: String::new() },
                }),
            },
            Change::Child { session: "s".into(), change: Box::new(chunk("c", "sub ")) },
            Change::Child { session: "s".into(), change: Box::new(chunk("c", "agent")) },
            Change::State(State::Idle { stop: None }),
        ];
        let (one_by_one, merged, waiting) = both(&changes);
        assert_eq!(merged, one_by_one);
        // The chunks joined, the outputs joined, the standing ones once.
        assert!(waiting < changes.len() - 6, "{waiting}");
        // Told again from its start: what was waiting goes.
        let (one_by_one, merged, waiting) = both(&[
            chunk("a", "gone"),
            Change::Started { agent: "codex".into(), parent: None, title: None },
            Change::State(State::Idle { stop: None }),
        ]);
        assert_eq!((merged, waiting), (one_by_one, 2));
    }

    #[test]
    fn what_an_app_was_said_to_have_outlasts_a_new_start() {
        let mut waiting = Vec::new();
        merge_into(&mut waiting, Change::Received("k".into()));
        merge_into(&mut waiting, Change::Title("old".into()));
        let started = Change::Started { agent: "claude".into(), parent: None, title: None };
        merge_into(&mut waiting, started.clone());
        assert_eq!(waiting, [Change::Received("k".into()), started]);
    }

    #[test]
    fn a_flood_waits_as_its_end() {
        let mut waiting = Vec::new();
        for i in 0..10_000 {
            let text = format!("{i:6} a line of a build's output\n");
            let change = Change::Output {
                id: "t".into(),
                terminal: "term".into(),
                text,
                whole: false,
                exit: None,
            };
            merge_into(&mut waiting, change);
        }
        let [Change::Output { text, whole: true, .. }] = &waiting[..] else {
            panic!("{waiting:?}")
        };
        assert!(text.len() <= OUTPUT_SENT);
        assert!(text.ends_with("  9999 a line of a build's output\n"));
    }

    #[test]
    fn shown_and_replayed() {
        let mut shown = Shown::default();
        let changes = [
            Change::Started { agent: "claude".into(), parent: None, title: None },
            Change::Item { id: "u1".into(), item: Item::User { text: "hi".into(), from: None } },
            Change::State(State::Running),
            Change::Item { id: "a1".into(), item: Item::Agent { text: "he".into() } },
            Change::Chunk { id: "a1".into(), text: "llo".into() },
            Change::Title("Greeting".into()),
            Change::State(State::Idle { stop: Some("end_turn".into()) }),
        ];
        for change in &changes {
            shown.apply(change);
        }
        assert_eq!(shown.items[1].1, Item::Agent { text: "hello".into() });
        let mut again = Shown::default();
        for change in shown.replay() {
            again.apply(&change);
        }
        assert_eq!(again, shown);
        let roundtrip: Changed = postcard::from_bytes(
            &postcard::to_stdvec(&Changed { pane: 3, whole: true, changes: shown.replay() })
                .unwrap(),
        )
        .unwrap();
        assert_eq!(roundtrip.pane, 3);
    }
}
