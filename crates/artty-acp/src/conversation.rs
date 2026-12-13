//! What an adapter's messages mean, and what to send it: a conversation's
//! start (new, resumed, or a copy), its turns (sent, the agent's own,
//! interrupted), its tools' use, and its permission requests. No I/O: see
//! the crate's documentation.
//!
//! It speaks ACP v1 or v2, as the adapter agrees ([`Setup::version`] is the
//! most it asks for). What differs:
//!
//! - **A turn's end.** v1: the answer to `session/prompt`. v2: the
//!   foreground state (`state_update`) going to `idle`, with its stop
//!   reason; the answer only says the message went in.
//! - **The agent's own turns** (after a background task). v1: guessed (it
//!   speaks while idle; its cost comes at the end). v2: `state_update`
//!   says so.
//! - **Resuming.** v1: `session/load`. v2: `session/resume`, replaying the
//!   conversation from its start, then `replay_complete`. Either way, the
//!   replay is told as [`Event::Replay`]: for the conversation's data, not
//!   for drawing again (a restored tab shows it already) nor for artty's
//!   hooks.
//! - **Permission requests.** v2's say their own `title`, and what they're
//!   for as a `subject`; the agent may withdraw one (`$/cancel_request`).
//! - **Settings.** v2 has no modes: the mode is a config option.
//!
//! Subagents' sessions (v2's `subagent_update`, and updates for another
//! session) are kept apart: one is told as an item of the conversation,
//! and nothing of its own changes this conversation's turn.

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// How the conversation starts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Setup {
    /// The directory it runs in.
    pub cwd: String,
    /// A conversation to carry on.
    pub resume: Option<String>,
    /// A conversation to start on a copy of (the copy is this one's).
    pub fork: Option<String>,
    /// Forked up to this point in it (a cursor it announced: `cursorId`).
    #[serde(default)]
    pub fork_at: Option<String>,
    pub model: Option<String>,
    /// Its permission mode (`default`, `acceptEdits`, `plan`, ...), else
    /// the agent's own setting.
    pub mode: Option<String>,
    /// The protocol version to ask for (1 or 2; 0 is 1). The adapter may
    /// agree to less.
    #[serde(default)]
    pub version: u8,
    /// Its owner shows the agent's questions (v2 elicitations: forms, pages
    /// to open) and answers them: said so, the agent asks them (Claude
    /// Code's AskUserQuestion is left out otherwise).
    #[serde(default)]
    pub questions: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Starting the adapter, or its session.
    Starting,
    /// Loading a conversation: the adapter replays it.
    Loading,
    Idle,
    /// A turn: from a message sent (`true`), or the agent's own (a
    /// background task finished).
    Working(bool),
}

/// Adapters that steer a turn with a message sent during it, though they
/// don't say so (`_meta.steering`): Claude Code's takes it at its next tool
/// call (or its reply's end), as Claude Code does (tried 2026-12-13, with
/// 0.117.1).
const STEERS_UNSAID: &[&str] = &["@agentclientprotocol/claude-agent-acp"];

/// A terminal's way to sign in: the adapter's arguments, and environment.
pub type TerminalSignIn = (Vec<String>, Vec<(String, String)>);

/// A message waiting for the turn to end: its text (as kept before files
/// were), or its text and files, and its id (kept before ids were: 0).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum Queued {
    Text(String),
    With {
        text: String,
        files: Vec<String>,
        #[serde(default)]
        id: u64,
    },
}

impl Queued {
    fn shown(&self) -> artty_core::conversation::Queued {
        let (id, text, files) = match self {
            Queued::Text(text) => (0, text.clone(), Vec::new()),
            Queued::With { text, files, id } => (*id, text.clone(), files.clone()),
        };
        artty_core::conversation::Queued { id, text, files }
    }
}

/// What happened, for the owner to show and report, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The adapter answered `what` with an error.
    Error {
        what: String,
        text: String,
    },
    /// It can't go on: the adapter wouldn't start the conversation.
    Failed,
    /// The conversation's ready: new (`resumed` false), loaded or a copy.
    Ready {
        session: Option<String>,
        resumed: bool,
    },
    PromptSent {
        text: String,
    },
    /// A message held for the turn's end.
    Queued {
        text: String,
    },
    /// The conversation replaced, in place (an earlier message edited): what
    /// was shown goes; the new one is told as it's resumed.
    Replacing,
    /// The messages held for the turn's end, all of them (one came, went
    /// or was taken back).
    Queue(Vec<artty_core::conversation::Queued>),
    /// The agent went on by itself (a background task finished).
    OwnTurn,
    /// Some of the agent's message `id` (the agent's, if it said); the first
    /// of a new one (`new_message`) ends the one before.
    Chunk {
        id: Option<String>,
        text: String,
        new_message: bool,
    },
    /// The agent's message `id` whole: new (`new_message`), or in place of
    /// what it said of it so far.
    Message {
        id: String,
        text: String,
        new_message: bool,
    },
    /// Some of a user's message, replayed (see [`Event::Replay`]).
    UserText {
        id: Option<String>,
        text: String,
        new_message: bool,
    },
    /// What it's doing now (a tool in use).
    Doing(String),
    /// A tool call, new or changed: its id, title, kind (`read`, `edit`,
    /// `execute`, …) and status (`pending`, `in_progress`, `completed`,
    /// `failed`, `cancelled`, `paused`).
    Tool {
        id: String,
        title: String,
        kind: Option<String>,
        status: Option<String>,
        /// What it was given, in short (its command, file, …), once known.
        input: Option<String>,
        /// Its content, whole, if this said it.
        content: Option<Vec<Piece>>,
        /// Whether it can be stopped alone, if this said.
        cancel: Option<bool>,
        /// The files it touched (`path` or `path:line`), if this said.
        locations: Option<Vec<String>>,
    },
    /// A piece added to a tool call's content.
    ToolChunk {
        id: String,
        piece: Piece,
    },
    /// A terminal of the agent's (a command's, shown in its tool call):
    /// what's changed of its command, its output (whole), whether it can be
    /// stopped, its exit.
    Terminal {
        id: String,
        command: Option<String>,
        output: Option<String>,
        cancel: Option<bool>,
        exit: Option<String>,
    },
    /// A terminal's output, added to.
    TerminalChunk {
        id: String,
        text: String,
    },
    /// A tool's use ended: its name and input (as Claude Code names them),
    /// its title.
    ToolDone {
        name: String,
        input: Value,
        title: String,
        failed: bool,
    },
    /// Its plan, whole: each entry's text and status.
    Plan {
        id: String,
        entries: Vec<(String, String)>,
    },
    /// A subagent (a session of its own), new or changed.
    /// A subagent: what's changed of it (`None`: not said). Its own
    /// conversation comes as [`Event::Child`].
    Subagent {
        session: String,
        title: Option<String>,
        description: Option<String>,
        /// Its state (`running`, `idle`, …) and why it stopped, if idle.
        state: Option<(String, Option<String>)>,
        cancel: Option<bool>,
    },
    /// Something of a subagent's own conversation (`session`): the events a
    /// conversation has (its messages, tool calls, plans, …), its
    /// [`Event::State`] and its [`Event::SessionMessage`]s.
    Child {
        session: String,
        event: Box<Event>,
    },
    /// A subagent's own state (`running`, `idle`, …), and why it stopped.
    State {
        state: String,
        stop: Option<String>,
    },
    /// A message between sessions: the task a subagent was given, its
    /// report back (`from`: the session it's from).
    SessionMessage {
        id: String,
        text: String,
        from: Option<String>,
    },
    /// It asks permission: answered by [`Conversation::decide`] (or
    /// cancelled with the turn).
    Permission {
        id: Value,
        title: String,
        tool_name: String,
        tool_input: Value,
        /// Its options: id, name, kind (`allow_once`, `reject_once`, …).
        options: Vec<(String, String, String)>,
        /// A subagent's request: its session.
        session: Option<String>,
        /// The command it's for (a `command` subject).
        command: Option<String>,
    },
    /// A permission request answered: an option of `kind` (`allow_once`,
    /// ...) or cancelled (`None`: by the user, or withdrawn by the agent);
    /// `working`: the turn goes on.
    PermissionAnswered {
        id: Value,
        title: String,
        kind: Option<String>,
        working: bool,
    },
    /// The turn ended: its last message.
    TurnEnded {
        reply: String,
    },
    /// The turn ended early: `interrupted`, `failed`, `ended` (the adapter
    /// gone). The permission requests waiting go with it.
    Interrupted {
        how: String,
    },
    /// A question of the agent's (an elicitation): a form (`fields`), or a
    /// page to open (`url`). Answered by [`Conversation::answer`].
    Question {
        id: Value,
        message: String,
        fields: Vec<artty_core::conversation::Field>,
        url: Option<String>,
        /// A subagent's question: its session.
        session: Option<String>,
    },
    /// A question answered (`accept`, `decline`, `cancel`: by the user, or
    /// withdrawn by the agent), or its page's work done (`completed`), and
    /// what was answered, as it's shown.
    QuestionAnswered {
        id: Value,
        action: String,
        said: String,
    },
    /// The agent's settings for the conversation (its config options), all
    /// of them, as it offers them now.
    Options(Vec<artty_core::conversation::ConfigOption>),
    /// The commands it takes, all of them.
    Commands(Vec<artty_core::conversation::Command>),
    /// Its reasoning: a part of it (`whole`: all of it said so far, in place
    /// of what was).
    Thought {
        id: Option<String>,
        text: String,
        whole: bool,
    },
    /// The agent's notice (not history: not replayed).
    Notice {
        severity: String,
        title: String,
        description: Option<String>,
    },
    /// Its context compacted: as it is now, what it kept said so far.
    Compaction {
        id: String,
        status: String,
        summary: String,
    },
    /// What it uses, all of it as it is now.
    Usage(artty_core::conversation::Usage),
    /// A plan withdrawn.
    PlanRemoved {
        id: String,
    },
    /// The account it's signed in to (its label), as it says; None: signed
    /// out, or not said.
    Account(Option<String>),
    /// Its quota meters, all of them, as it says.
    Quota(Vec<artty_core::conversation::QuotaMeter>),
    /// A point it can be forked at (a cursor of its): before (or after) a
    /// message, by its id (`agent`: the agent's; else the user's); `fork:
    /// false`, no longer.
    Cursor {
        message: String,
        agent: bool,
        cursor: String,
        before: bool,
        fork: bool,
    },
    /// A message sent went in, as this id (its cursors name it).
    Accepted {
        message: String,
    },
    /// It can't open the conversation until it's signed in to: how.
    SignIn {
        message: String,
        methods: Vec<artty_core::conversation::SignInMethod>,
    },
    /// Its work apart from the turn, all of it (None: not said).
    Background(Option<Vec<artty_core::conversation::Background>>),
    /// The conversation's title, as the agent named it.
    Title(String),
    /// What the conversation said before, replayed as it's resumed: for
    /// its data only (it's on the screen already, and it's no news).
    Replay(Box<Event>),
    /// The replay's over: what follows is live.
    Replayed,
}

/// A piece of a tool call's content.
#[derive(Clone, Debug, PartialEq)]
pub enum Piece {
    Text(String),
    /// A file's change, as a patch (git's), or what changed if there's none.
    Patch {
        path: String,
        patch: String,
    },
    /// The output of the agent's terminal of this id.
    Terminal(String),
}

/// What a request to the adapter was, for its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Asked {
    Initialize,
    NewSession,
    LoadSession,
    Prompt,
    /// A setting changed: its answer, all the settings as they are now.
    Config,
    /// Renamed: its answer, the title kept.
    Title,
    /// Signed in (by the agent): the session opened again.
    Login,
    /// The account's sign-in status: its account.
    AuthStatus,
    /// Its quota.
    Quota,
    /// Its session closed (the pane closing).
    Close,
    /// A copy made (`session/fork`): then resumed, to replay what it has.
    Fork,
    Other,
}

#[derive(Serialize, Deserialize)]
struct Permission {
    id: Value,
    title: String,
    options: Vec<Value>,
    /// What it's for, as the request said (to put it to artty again).
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: Value,
}

fn one() -> u8 {
    1
}

/// A question waiting (see [`Event::Question`]).
#[derive(Clone, Serialize, Deserialize)]
struct Question {
    id: Value,
    message: String,
    fields: Vec<artty_core::conversation::Field>,
    url: Option<String>,
    /// A page's: what `elicitation/complete` names it by.
    elicitation: Option<String>,
}

/// It's all its state: serialized, it carries on in another process (a
/// new server build taking over), what to send and what happened aside
/// (taken by then).
#[derive(Serialize, Deserialize)]
pub struct Conversation {
    setup: Setup,
    /// The protocol version the adapter agreed to (a build before v2 spoke
    /// only v1).
    #[serde(default = "one")]
    version: u8,
    session: Option<String>,
    phase: Phase,
    next_id: u64,
    asked: HashMap<u64, Asked>,
    queued: VecDeque<Queued>,
    /// The last queued message's id.
    #[serde(default)]
    queued_ids: u64,
    /// The turn's last message: its id, its text.
    reply: (Option<String>, String),
    doing: Option<String>,
    /// Tools in use: name, input and title, by call id.
    tools: HashMap<String, (String, Value, String)>,
    /// The permission requests waiting, oldest first.
    #[serde(default)]
    permissions: Vec<Permission>,
    /// The questions waiting, oldest first.
    #[serde(default)]
    questions: Vec<Question>,
    /// Pages opened (questions accepted) whose work isn't done yet: by the
    /// id `elicitation/complete` names them, the question's.
    #[serde(default)]
    opened: Vec<(String, Value)>,
    /// The agent's settings, as last offered (what a change is sent as).
    #[serde(default)]
    options: Vec<artty_core::conversation::ConfigOption>,
    /// What it uses, as last said (its updates patch it).
    #[serde(default)]
    usage: artty_core::conversation::Usage,
    /// Its compactions: status, summary.
    #[serde(default)]
    compactions: HashMap<String, (String, String)>,
    /// Its work apart from the turn, as last said.
    #[serde(default)]
    background: Option<Vec<artty_core::conversation::Background>>,
    /// The agent can be told a new title (`session.title`).
    #[serde(default)]
    can_title: bool,
    /// It deletes conversations (`session.delete`).
    #[serde(default)]
    can_delete: bool,
    /// It takes a message during a turn to steer it (v2, as Codex says:
    /// `_meta.steering.supported`): sent at once, not held here.
    #[serde(default)]
    steers: bool,
    /// An earlier message to be replaced once the turn's stopped (see
    /// [`Conversation::edit_from`]): the point before it, and the text and
    /// files in its place.
    #[serde(default)]
    edit_waiting: Option<(String, String, Vec<String>)>,
    /// The conversation an edit left, its title, and the edited message's
    /// queue id: deleted once the copy's open; opened again (the message
    /// unsent) if the copy can't be made.
    #[serde(default)]
    edit_left: Option<(String, Option<String>, u64)>,
    /// It takes images in messages.
    #[serde(default)]
    can_image: bool,
    /// It says which account it's signed in to (`auth.status`), and its
    /// quota (`quota`).
    #[serde(default)]
    can_auth_status: bool,
    #[serde(default)]
    can_quota: bool,
    /// Subagents' own subagents: by session, the subagent it's of.
    #[serde(default)]
    parents: HashMap<String, String>,
    /// Prompts sent, for their keys (`idempotencyKey`).
    #[serde(default)]
    prompts_sent: u64,
    /// Its session closed (answered).
    #[serde(default)]
    closed: bool,
    /// Subagents' usage, by session.
    #[serde(default)]
    child_usage: HashMap<String, artty_core::conversation::Usage>,
    /// Its cursors at messages: message, the agent's, before it, fork
    /// accepted.
    #[serde(default)]
    cursors: HashMap<String, (String, bool, bool, bool)>,
    /// The ways to sign in it offers, as it says them.
    #[serde(default)]
    auth_methods: Vec<Value>,
    /// The subagents' sessions known, and whether each can be stopped alone.
    #[serde(default)]
    children: HashMap<String, bool>,
    /// Terminals' output split inside a character: its first bytes, till
    /// the rest comes.
    #[serde(default)]
    split: HashMap<String, Vec<u8>>,
    title: Option<String>,
    /// v2: it said it's at work while it was being loaded (resumed mid-turn).
    #[serde(default)]
    working_on_load: bool,
    /// Replaying: the last message's kind and id (chunks of one message go
    /// together).
    #[serde(default)]
    replayed: Option<(String, Option<String>)>,
    #[serde(skip)]
    outgoing: Vec<Value>,
    #[serde(skip)]
    events: Vec<Event>,
}

impl Conversation {
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            version: 1,
            session: None,
            phase: Phase::Starting,
            next_id: 0,
            asked: HashMap::new(),
            queued: VecDeque::new(),
            queued_ids: 0,
            reply: (None, String::new()),
            doing: None,
            tools: HashMap::new(),
            permissions: Vec::new(),
            questions: Vec::new(),
            opened: Vec::new(),
            split: HashMap::new(),
            children: HashMap::new(),
            options: Vec::new(),
            usage: Default::default(),
            compactions: HashMap::new(),
            background: None,
            can_title: false,
            can_delete: false,
            steers: false,
            edit_waiting: None,
            edit_left: None,
            can_image: false,
            can_auth_status: false,
            can_quota: false,
            parents: HashMap::new(),
            prompts_sent: 0,
            child_usage: HashMap::new(),
            closed: false,
            cursors: HashMap::new(),
            auth_methods: Vec::new(),
            title: None,
            working_on_load: false,
            replayed: None,
            outgoing: Vec::new(),
            events: Vec::new(),
        }
    }

    // --- For the owner ----------------------------------------------------

    /// What to send the adapter, in order (taken).
    pub fn outgoing(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.outgoing)
    }

    /// What happened, in order (taken).
    pub fn events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The protocol version the adapter agreed to.
    pub fn version(&self) -> u8 {
        self.version
    }

    /// The directory it runs in.
    pub fn cwd(&self) -> &str {
        &self.setup.cwd
    }

    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    pub fn doing(&self) -> Option<&str> {
        self.doing.as_deref()
    }

    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    pub fn waits_for_permission(&self) -> bool {
        !self.permissions.is_empty()
    }

    /// The questions waiting, as [`Event::Question`] told them.
    pub fn questions_waiting(&self) -> Vec<Event> {
        self.questions
            .iter()
            .map(|q| Event::Question {
                id: q.id.clone(),
                message: q.message.clone(),
                fields: q.fields.clone(),
                url: q.url.clone(),
                session: None,
            })
            .collect()
    }

    /// Answer the question `id` (if it still waits): `accept` with
    /// `content` (its fields' values), `decline`, or `cancel`.
    pub fn answer(&mut self, id: &Value, action: &str, content: Option<Value>) {
        let Some(at) = self.questions.iter().position(|q| &q.id == id) else { return };
        let question = self.questions.remove(at);
        let action = match action {
            "accept" | "decline" => action,
            _ => "cancel",
        };
        let mut result = json!({ "action": action });
        if let (Some(content), "accept") = (&content, action)
            && question.url.is_none()
        {
            result["content"] = content.clone();
        }
        self.reply(&question.id, result);
        if action == "accept"
            && let Some(elicitation) = question.elicitation.clone()
        {
            self.opened.push((elicitation, question.id.clone()));
        }
        let said = match (action, &question.url, &content) {
            ("accept", Some(url), _) => format!("opened {url}"),
            ("accept", None, Some(content)) => said(&question.fields, content),
            (action, ..) => action.to_owned(),
        };
        self.events.push(Event::QuestionAnswered { id: question.id, action: action.into(), said });
    }

    /// The permission requests waiting, as [`Event::Permission`] told them.
    pub fn permissions_waiting(&self) -> Vec<Event> {
        self.permissions
            .iter()
            .map(|p| Event::Permission {
                id: p.id.clone(),
                title: p.title.clone(),
                tool_name: p.tool_name.clone(),
                tool_input: p.tool_input.clone(),
                options: choices(&p.options),
                session: None,
                command: None,
            })
            .collect()
    }

    // --- Its start ----------------------------------------------------------

    /// A new adapter is starting: introduce us. (Again after a hand-over
    /// back from the agent's terminal UI: the conversation is loaded.)
    pub fn start(&mut self) {
        self.next_id = 0;
        self.asked.clear();
        self.phase = Phase::Starting;
        self.permissions.clear();
        self.questions.clear();
        self.opened.clear();
        self.initialize(self.setup.version.max(1));
    }

    fn initialize(&mut self, version: u8) {
        let params = if version >= 2 {
            let info = json!({ "name": "artty", "version": env!("CARGO_PKG_VERSION") });
            let capabilities = if self.setup.questions {
                json!({ "elicitation": { "form": {}, "url": {} } })
            } else {
                json!({})
            };
            json!({ "protocolVersion": 2, "info": info, "capabilities": capabilities })
        } else {
            let capabilities = json!({
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
            });
            json!({ "protocolVersion": 1, "clientCapabilities": capabilities })
        };
        self.version = version;
        self.request("initialize", params, Asked::Initialize);
    }

    /// The adapter's gone: a turn at work ends with it.
    pub fn adapter_gone(&mut self) {
        if matches!(self.phase, Phase::Working(_)) {
            self.interrupted("ended");
        }
    }

    // --- The user ---------------------------------------------------------

    /// A message: sent now, or after the turn.
    pub fn prompt(&mut self, text: String) {
        self.prompt_with(text, Vec::new());
    }

    /// A message with files (paths here): sent now, or after the turn (sent
    /// during it to an agent that steers with it).
    pub fn prompt_with(&mut self, text: String, files: Vec<String>) {
        match self.phase {
            Phase::Idle => self.send_prompt(text, files),
            Phase::Working(_) if self.steers && self.queued.is_empty() => {
                self.send_prompt(text, files)
            },
            _ => {
                self.events.push(Event::Queued { text: with_files(&text, &files) });
                self.queued_ids += 1;
                self.queued.push_back(Queued::With { text, files, id: self.queued_ids });
                self.queue_changed();
            },
        }
    }

    /// Queued message `id` sent now, during the turn (v2 lets a message go
    /// in at any time: the agent steers the turn with it, or holds it and
    /// takes it after, as it does). `Err`: it can't be, and why.
    pub fn send_now(&mut self, id: u64) -> Result<(), String> {
        if self.version < 2 {
            return Err("this agent takes one message at a time (ACP v1)".into());
        }
        if !matches!(self.phase, Phase::Working(_) | Phase::Idle) || self.session.is_none() {
            return Err("the conversation isn't open".into());
        }
        let message = self.unqueue(id).ok_or("it was sent already")?;
        self.send_prompt(message.text, message.files);
        Ok(())
    }

    /// Take back queued message `id` (to change it, or not send it): its
    /// text and files, if it's still waiting.
    pub fn unqueue(&mut self, id: u64) -> Option<artty_core::conversation::Queued> {
        let at = self.queued.iter().position(|q| q.shown().id == id)?;
        let taken = self.queued.remove(at)?.shown();
        self.queue_changed();
        Some(taken)
    }

    fn queue_changed(&mut self) {
        self.events.push(Event::Queue(self.queued.iter().map(Queued::shown).collect()));
    }

    /// Send `text` (and `files`) in place of the user's message that fork
    /// point `cursor` is before, and of everything after it. The
    /// conversation is forked at that point and the copy takes its place
    /// here (resumed, its history replayed), the message sent on it; the
    /// conversation it replaces is deleted once the copy's open, its title
    /// kept. (The agents' own rewind, keeping the conversation, isn't
    /// offered on ACP v2 yet: `session/rewind` is a draft.) A turn at work
    /// is stopped first. `Err`: it can't be edited here, and why.
    pub fn edit_from(
        &mut self,
        cursor: &str,
        text: String,
        files: Vec<String>,
    ) -> Result<(), String> {
        if self.version < 2 {
            return Err("this agent can't fork a conversation (ACP v1)".into());
        }
        if self.session.is_none() || self.edit_left.is_some() {
            return Err("the conversation isn't open".into());
        }
        match self.cursors.get(cursor) {
            Some((_, false, true, true)) => {},
            _ => return Err("the agent names no point before that message".into()),
        }
        if matches!(self.phase, Phase::Working(_)) {
            self.edit_waiting = Some((cursor.to_owned(), text, files));
            self.cancel();
        } else {
            self.replace_from(cursor.to_owned(), text, files);
        }
        Ok(())
    }

    /// The conversation forked at `cursor`, the copy in its place, and
    /// `text` (with `files`) sent on it once it's open.
    fn replace_from(&mut self, cursor: String, text: String, files: Vec<String>) {
        let Some(old) = self.session.take() else { return };
        // (Closed: the copy is made from what it stored.)
        self.request("session/close", json!({ "sessionId": old }), Asked::Other);
        self.queued_ids += 1;
        let id = self.queued_ids;
        self.queued.push_front(Queued::With { text, files, id });
        self.edit_left = Some((old.clone(), self.title.clone(), id));
        self.cursors.clear();
        self.phase = Phase::Loading;
        self.events.push(Event::Replacing);
        self.setup.fork = Some(old);
        self.setup.fork_at = Some(cursor);
        self.open_session();
    }

    /// Rename the conversation, if the agent can be told (v2's
    /// `session.title`).
    pub fn set_title(&mut self, title: &str) {
        let title = title.trim();
        if self.version < 2 || !self.can_title || title.is_empty() {
            return;
        }
        let Some(session) = self.session.clone() else { return };
        self.request(
            "session/set_title",
            json!({ "sessionId": session, "title": title }),
            Asked::Title,
        );
    }

    /// Sign in by the way it offers named `method`: by the agent (then the
    /// conversation opened again), or, a terminal's, what to run it with
    /// (its adapter's arguments, and environment), for the owner to.
    pub fn sign_in(&mut self, method: &str) -> Option<TerminalSignIn> {
        let found = self.auth_methods.iter().find(|m| auth_id(m) == Some(method))?.clone();
        match found.get("type").and_then(Value::as_str) {
            Some("terminal") => {
                let args = found
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                let env =
                    terminal_env(&found).into_iter().filter(|(name, _)| safe_env(name)).collect();
                Some((args, env))
            },
            Some("agent") | None => {
                let method_name = if self.version >= 2 { "auth/login" } else { "authenticate" };
                self.request(method_name, json!({ "methodId": method }), Asked::Login);
                None
            },
            Some(_) => None,
        }
    }

    /// Interrupt the turn (the permission requests waiting, cancelled).
    pub fn cancel(&mut self) {
        let Some(session) = self.session.clone() else { return };
        // (v2: the agent withdraws the requests its turn no longer needs.)
        if self.version < 2 {
            for permission in std::mem::take(&mut self.permissions) {
                self.answer_permission(permission, None);
            }
        }
        self.notify("session/cancel", json!({ "sessionId": session }));
        // v1: a turn of the agent's own has no answer to say it's over:
        // over now. (v2's ends as any turn does, said by its state.)
        if self.version < 2 && self.phase == Phase::Working(false) {
            self.interrupted("interrupted");
        }
    }

    /// Answer the permission request `id` (if it still waits): an option of
    /// `kind` (`allow_once`, `allow_always`, `reject_once`, ...).
    pub fn decide(&mut self, id: &Value, kind: &str) {
        if let Some(at) = self.permissions.iter().position(|p| &p.id == id) {
            let permission = self.permissions.remove(at);
            self.answer_permission(permission, Some(kind));
        }
    }

    /// Answer the permission request `id` (if it still waits) with its
    /// option `option` (its `optionId`), as an app picked it.
    pub fn decide_option(&mut self, id: &Value, option: &str) {
        let Some(at) = self.permissions.iter().position(|p| &p.id == id) else { return };
        let kind = self.permissions[at]
            .options
            .iter()
            .find(|o| o.get("optionId").and_then(Value::as_str) == Some(option))
            .and_then(|o| o.get("kind").and_then(Value::as_str))
            .map(str::to_owned);
        // (One it didn't offer isn't an answer.)
        let Some(kind) = kind else { return };
        let permission = self.permissions.remove(at);
        self.answer_permission(permission, Some(&kind));
    }

    /// Change one of its settings (`model`, `mode`, …), as an app asked.
    pub fn set(&mut self, config: &str, value: &str) {
        if let Some(session) = self.session.clone() {
            self.set_option(&session, config, value);
        }
    }

    /// Answer the oldest permission request waiting.
    pub fn decide_waiting(&mut self, kind: &str) {
        if !self.permissions.is_empty() {
            let permission = self.permissions.remove(0);
            self.answer_permission(permission, Some(kind));
        }
    }

    // --- The adapter ------------------------------------------------------

    pub fn receive(&mut self, message: &Value) {
        let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
        match (method, message.get("id")) {
            // An answer to a request of ours.
            (None, Some(id)) => {
                let asked =
                    id.as_u64().and_then(|id| self.asked.remove(&id)).unwrap_or(Asked::Other);
                self.answered(asked, message);
            },
            (Some(method), Some(id)) => self.requested(&method, id.clone(), &message["params"]),
            (Some(method), None) if method == "session/update" => {
                // Another session's: a subagent's own (else not this one's).
                let session = message.pointer("/params/sessionId").and_then(Value::as_str);
                // (Resumed: its id is known before the adapter says it.)
                let ours = self.session.as_deref().or(self.setup.resume.as_deref());
                if let (Some(theirs), Some(ours)) = (session, ours)
                    && theirs != ours
                {
                    let theirs = theirs.to_owned();
                    if self.children.contains_key(&theirs) {
                        self.child(&theirs, &message["params"]["update"]);
                    }
                    return;
                }
                self.update(&message["params"]["update"])
            },
            // A request of the agent's withdrawn (v2): a permission request
            // no longer needed.
            (Some(method), None) if method == "elicitation/complete" => {
                let elicitation = message.pointer("/params/elicitationId").and_then(Value::as_str);
                if let Some(at) =
                    self.opened.iter().position(|(e, _)| Some(e.as_str()) == elicitation)
                {
                    let (_, id) = self.opened.remove(at);
                    let (action, said) = ("completed".to_owned(), "done".to_owned());
                    self.events.push(Event::QuestionAnswered { id, action, said });
                }
            },
            (Some(method), None) if method == "$/cancel_request" => {
                let id = &message["params"]["requestId"];
                // A question no longer needed: dismissed, answered `cancel`.
                if self.questions.iter().any(|q| &q.id == id) {
                    let id = id.clone();
                    return self.answer(&id, "cancel", None);
                }
                if let Some(at) = self.permissions.iter().position(|p| &p.id == id) {
                    let permission = self.permissions.remove(at);
                    self.events.push(Event::PermissionAnswered {
                        id: permission.id,
                        title: permission.title,
                        kind: None,
                        working: matches!(self.phase, Phase::Working(_)),
                    });
                }
            },
            // The account's sign-in status, its quota: as they change.
            (Some(method), None) if method == "auth/status_update" => {
                self.auth_status(&message["params"]);
            },
            (Some(method), None) if method == "quota/status_update" => {
                self.quota(&message["params"]);
            },
            // (Others, as the adapter's own `_auth/…`: not shown, not kept.)
            _ => {},
        }
    }

    /// The account it says it's signed in to (the active one's label; none
    /// for one signed out). Only its label: it goes to every app.
    fn auth_status(&mut self, status: &Value) {
        let signed_in = status.get("state").and_then(Value::as_str) == Some("authenticated");
        let accounts = status.get("accounts").and_then(Value::as_array);
        let label = accounts.and_then(|accounts| {
            let active = accounts
                .iter()
                .find(|a| a.get("active").and_then(Value::as_bool) == Some(true))
                .or(accounts.first())?;
            active.get("label").and_then(Value::as_str).map(str::to_owned)
        });
        let account = if signed_in { label.or(Some("signed in".into())) } else { None };
        self.events.push(Event::Account(account));
    }

    /// Its quota meters, every pool's (a pool's label before a meter's, if
    /// it's not the only pool).
    fn quota(&mut self, said: &Value) {
        use artty_core::conversation::QuotaMeter;
        let pools = said.get("pools").and_then(Value::as_array).cloned().unwrap_or_default();
        let several = pools.len() > 1;
        let mut meters = Vec::new();
        for pool in &pools {
            let pool_label = pool.get("label").and_then(Value::as_str).unwrap_or_default();
            for meter in pool.get("meters").and_then(Value::as_array).into_iter().flatten() {
                let text = |key: &str| meter.get(key).and_then(Value::as_str).map(str::to_owned);
                let own = text("label").or_else(|| text("window").map(|w| window_words(&w)));
                let label = match (several && !pool_label.is_empty(), own) {
                    (true, Some(own)) => format!("{pool_label} {own}"),
                    (true, None) => pool_label.to_owned(),
                    (false, Some(own)) => own,
                    (false, None) => "quota".into(),
                };
                meters.push(QuotaMeter {
                    label,
                    used_percent: meter.get("usedPercent").and_then(Value::as_f64),
                    status: text("status"),
                    resets_at: text("resetsAt"),
                });
            }
        }
        self.events.push(Event::Quota(meters));
    }

    /// Close its session (the pane closing): its work, its background work
    /// and its subagents stopped (v2). Whether it's answered: `closed`.
    pub fn close(&mut self) {
        match self.session.clone() {
            Some(session) if self.version >= 2 => {
                self.request("session/close", json!({ "sessionId": session }), Asked::Close);
            },
            _ => self.closed = true,
        }
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Sign out of the agent's account, if it says how (`auth/logout`).
    pub fn sign_out(&mut self) {
        if self.version >= 2 && !self.auth_methods.is_empty() {
            self.request("auth/logout", json!({}), Asked::Other);
            self.events.push(Event::Account(None));
        }
    }

    fn request(&mut self, method: &str, params: Value, asked: Asked) {
        self.next_id += 1;
        self.asked.insert(self.next_id, asked);
        let id = self.next_id;
        self.outgoing
            .push(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.outgoing.push(json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn reply(&mut self, id: &Value, result: Value) {
        self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&mut self, id: &Value, message: &str) {
        let error = json!({ "code": -32601, "message": message });
        self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    fn answered(&mut self, asked: Asked, message: &Value) {
        if let Some(error) = message.get("error") {
            // Asked for v2 by an adapter that won't have it: v1, then.
            if asked == Asked::Initialize && self.version >= 2 {
                self.initialize(1);
                return;
            }
            let text = error.get("message").and_then(Value::as_str).unwrap_or("failed");
            // Not signed in to: the ways it offers, and the session opened
            // again once it is.
            let auth = error.get("code").and_then(Value::as_i64) == Some(-32000);
            if auth && asked == Asked::Prompt && !self.auth_methods.is_empty() {
                // (A message refused: its turn never started.)
                self.interrupted("failed");
                let methods = self.auth_methods.iter().filter_map(sign_in_method).collect();
                self.events.push(Event::SignIn { message: text.to_owned(), methods });
                return;
            }
            if auth
                && matches!(asked, Asked::NewSession | Asked::LoadSession | Asked::Login)
                && !self.auth_methods.is_empty()
            {
                if asked == Asked::Login {
                    self.events
                        .push(Event::Error { what: "Sign in".into(), text: text.to_owned() });
                }
                let methods = self.auth_methods.iter().filter_map(sign_in_method).collect();
                self.events.push(Event::SignIn { message: text.to_owned(), methods });
                return;
            }
            // (Its account's, its quota's: not the conversation's to say.)
            if !matches!(asked, Asked::AuthStatus | Asked::Quota | Asked::Close) {
                self.events
                    .push(Event::Error { what: format!("{asked:?}"), text: text.to_owned() });
            }
            match asked {
                Asked::Initialize | Asked::NewSession | Asked::LoadSession => {
                    self.events.push(Event::Failed)
                },
                // (v2: it never went in, and its turn never started.)
                Asked::Prompt => self.interrupted("failed"),
                Asked::Config
                | Asked::Title
                | Asked::Login
                | Asked::AuthStatus
                | Asked::Quota
                | Asked::Close
                | Asked::Other => {},
                // (No copy: no conversation; or, for an edit, the one it
                // left, opened again, the edit unsent.)
                Asked::Fork => match self.edit_left.take() {
                    Some((old, _, id)) => {
                        self.queued.retain(|q| q.shown().id != id);
                        self.queue_changed();
                        self.session = Some(old);
                        self.events.push(Event::Replacing);
                        self.open_session();
                    },
                    None => self.events.push(Event::Failed),
                },
            }
            return;
        }
        let result = &message["result"];
        match asked {
            Asked::Initialize => {
                self.version = match result.get("protocolVersion").and_then(Value::as_u64) {
                    Some(2..) if self.version >= 2 => 2,
                    _ => 1,
                };
                let caps = result.get("capabilities");
                let on =
                    |path: &str| caps.and_then(|c| c.pointer(path)).is_some_and(|v| !v.is_null());
                self.can_title = self.version >= 2 && on("/session/title");
                self.can_delete = self.version >= 2 && on("/session/delete");
                let name = result.pointer("/info/name").and_then(Value::as_str);
                self.steers = self.version >= 2
                    && (result.pointer("/_meta/steering/supported").and_then(Value::as_bool)
                        == Some(true)
                        || name.is_some_and(|name| STEERS_UNSAID.contains(&name)));
                self.can_image = if self.version >= 2 {
                    on("/session/prompt/image")
                } else {
                    result
                        .pointer("/agentCapabilities/promptCapabilities/image")
                        .and_then(Value::as_bool)
                        == Some(true)
                };
                self.auth_methods = result
                    .get("authMethods")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                self.can_auth_status = self.version >= 2 && on("/auth/status");
                self.can_quota = self.version >= 2 && on("/quota");
                if self.can_auth_status {
                    self.request("auth/status", json!({}), Asked::AuthStatus);
                }
                if self.can_quota {
                    self.request("quota/status", json!({}), Asked::Quota);
                }
                self.open_session();
            },
            Asked::NewSession | Asked::LoadSession => {
                let session = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or(self.setup.resume.take())
                    .or(self.session.clone());
                self.session = session.clone();
                self.phase = Phase::Idle;
                if self.replayed.take().is_some() {
                    self.events.push(Event::Replayed);
                }
                self.offered(result);
                if let Some(session) = &session {
                    let model = self.setup.model.clone();
                    let mode = self.setup.mode.clone();
                    for (config, value) in [("model", model), ("mode", mode)] {
                        let Some(value) = value else { continue };
                        self.set_option(session, config, &value);
                    }
                }
                self.events.push(Event::Ready { session, resumed: asked == Asked::LoadSession });
                // The copy an edit made is open: the conversation it left
                // deleted, its title kept.
                if let Some((old, title, _)) = self.edit_left.take() {
                    if self.can_delete {
                        self.request("session/delete", json!({ "sessionId": old }), Asked::Other);
                    }
                    if let Some(title) = title {
                        self.set_title(&title);
                    }
                }
                if std::mem::take(&mut self.working_on_load) {
                    // Resumed while it was at work: on with it.
                    self.own_turn();
                } else {
                    self.next_queued();
                }
            },
            Asked::Prompt => {
                // v2: it went in (as this message: its cursors name it); its
                // turn's end is its state's to say.
                if self.version >= 2 {
                    if let Some(message) = result.get("messageId").and_then(Value::as_str) {
                        self.events.push(Event::Accepted { message: message.to_owned() });
                    }
                    return;
                }
                let reason = result.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                if reason == "cancelled" {
                    self.interrupted("interrupted");
                } else {
                    self.turn_ended();
                }
            },
            Asked::Config => self.offered(result),
            Asked::Title => {
                if let Some(title) = result.get("title").and_then(Value::as_str) {
                    self.title = Some(title.to_owned());
                    self.events.push(Event::Title(title.to_owned()));
                }
            },
            Asked::Login => self.open_session(),
            Asked::AuthStatus => self.auth_status(result),
            Asked::Close => self.closed = true,
            // The copy: resumed (v2: replaying what it has, to be shown).
            Asked::Fork => {
                // v1: as a new session (no replay to ask for).
                if self.version < 2 {
                    return self.answered(Asked::NewSession, message);
                }
                let Some(copy) = result.get("sessionId").and_then(Value::as_str) else {
                    self.events.push(Event::Failed);
                    return;
                };
                self.session = Some(copy.to_owned());
                self.open_session();
            },
            Asked::Quota => self.quota(result),
            Asked::Other => {},
        }
    }

    /// v2: the foreground's state, as a state update says.
    fn state(&mut self, update: &Value) {
        match update.get("state").and_then(Value::as_str) {
            Some("running" | "requires_action") if self.phase == Phase::Idle => self.own_turn(),
            Some("idle") if matches!(self.phase, Phase::Working(_)) => {
                match update.get("stopReason").and_then(Value::as_str) {
                    Some("cancelled") => self.interrupted("interrupted"),
                    Some("error") => {
                        let text = update
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .unwrap_or("failed");
                        let what = "Turn".to_owned();
                        self.events.push(Event::Error { what, text: text.to_owned() });
                        self.interrupted("failed");
                        // Signed out as it worked: the ways to sign in.
                        let code = update.pointer("/error/code").and_then(Value::as_i64);
                        if code == Some(-32000) && !self.auth_methods.is_empty() {
                            let methods =
                                self.auth_methods.iter().filter_map(sign_in_method).collect();
                            let message = text.to_owned();
                            self.events.push(Event::SignIn { message, methods });
                        }
                    },
                    // (Ended for a reason of its own, as a limit: the turn
                    // ended, and why.)
                    Some(stop @ ("max_tokens" | "max_turn_requests" | "refusal")) => {
                        let stop = stop.to_owned();
                        self.turn_ended();
                        self.events.push(Event::State { state: "idle".into(), stop: Some(stop) });
                    },
                    _ => self.turn_ended(),
                }
            },
            _ => {},
        }
    }

    /// Its session: a copy, a resumed one, or a new one (after the adapter's
    /// set up, or again once signed in).
    fn open_session(&mut self) {
        let cwd = self.setup.cwd.clone();
        if let Some(source) = self.setup.fork.take() {
            // A copy: the adapter's to make (it copies the
            // transcript); it starts as a new conversation.
            let mut params = json!({ "sessionId": source, "cwd": cwd, "mcpServers": [] });
            // (Up to a point in it, if one's named.)
            if let Some(at) = self.setup.fork_at.take() {
                params["cursorId"] = json!(at);
            }
            self.request("session/fork", params, Asked::Fork);
            return;
        }
        match self.setup.resume.clone().or(self.session.clone()) {
            Some(session) => {
                self.phase = Phase::Loading;
                self.replayed = None;
                self.working_on_load = false;
                let (method, params) = if self.version >= 2 {
                    let from = json!({ "type": "start" });
                    let params = json!({
                        "sessionId": session, "cwd": cwd, "replayFrom": from,
                    });
                    ("session/resume", params)
                } else {
                    let params = json!({ "sessionId": session, "cwd": cwd, "mcpServers": [] });
                    ("session/load", params)
                };
                self.request(method, params, Asked::LoadSession);
            },
            None => self.request(
                "session/new",
                json!({ "cwd": cwd, "mcpServers": [] }),
                Asked::NewSession,
            ),
        }
    }

    /// A cursor of its, at a message, the user's or its own (others, as at
    /// a tool call, aren't shown): told while it can be forked at.
    fn cursor(&mut self, update: &Value) {
        let Some(cursor) = update.get("cursorId").and_then(Value::as_str) else { return };
        let anchor = update.get("anchor").filter(|a| !a.is_null());
        if let Some(anchor) = anchor {
            let agent = match anchor.get("type").and_then(Value::as_str) {
                Some("user_message") => false,
                Some("agent_message") => true,
                _ => return,
            };
            let Some(message) = anchor.get("messageId").and_then(Value::as_str) else { return };
            let before = anchor.get("position").and_then(Value::as_str) != Some("after");
            let entry = self.cursors.entry(cursor.to_owned()).or_insert((
                String::new(),
                agent,
                before,
                false,
            ));
            entry.0 = message.to_owned();
            entry.1 = agent;
            entry.2 = before;
        }
        let Some(entry) = self.cursors.get_mut(cursor) else { return };
        // (Its capabilities: a patch, the whole of them when said.)
        match update.get("capabilities") {
            Some(Value::Null) => entry.3 = false,
            Some(capabilities) => {
                entry.3 = capabilities.get("fork").is_some_and(|f| !f.is_null());
            },
            None => {},
        }
        let (message, agent, before, fork) = entry.clone();
        let cursor = cursor.to_owned();
        self.events.push(Event::Cursor { message, agent, cursor, before, fork });
    }

    /// Its reasoning, a part or all of it so far.
    fn thought(&mut self, kind: &str, update: &Value) {
        let id = update.get("messageId").and_then(Value::as_str).map(str::to_owned);
        let (text, whole) = if kind == "agent_thought" {
            // (A patch without its content leaves it as it was.)
            if id.is_none() || update.get("content").is_none_or(Value::is_null) {
                return;
            }
            (content_text(update.get("content")), true)
        } else {
            let text = update.pointer("/content/text").and_then(Value::as_str).unwrap_or_default();
            (text.to_owned(), false)
        };
        self.events.push(Event::Thought { id, text, whole });
    }

    /// A compaction's update (its status, its summary whole) or a part of
    /// its summary: told as it is now.
    fn compaction(&mut self, kind: &str, update: &Value) {
        self.compaction_of(None, kind, update);
    }

    /// A compaction's, this conversation's or a subagent's (`session`): kept
    /// by both.
    fn compaction_of(&mut self, session: Option<&str>, kind: &str, update: &Value) {
        let Some(id) = update.get("compactionId").and_then(Value::as_str) else { return };
        let key = match session {
            Some(session) => format!("{session}/{id}"),
            None => id.to_owned(),
        };
        let entry =
            self.compactions.entry(key).or_insert_with(|| ("in_progress".into(), String::new()));
        if kind == "compaction_summary_chunk" {
            entry.1.push_str(
                update.pointer("/content/text").and_then(Value::as_str).unwrap_or_default(),
            );
        } else {
            match update.get("status") {
                Some(Value::String(status)) => entry.0 = status.clone(),
                Some(Value::Null) => entry.0 = "in_progress".into(),
                _ => {},
            }
            match update.get("summary") {
                Some(summary @ Value::Array(_)) => entry.1 = content_text(Some(summary)),
                Some(Value::Null) => entry.1.clear(),
                _ => {},
            }
        }
        let (status, summary) = entry.clone();
        self.events.push(Event::Compaction { id: id.to_owned(), status, summary });
    }

    /// What it uses: each of its fields a patch (left out: as it was; null:
    /// cleared).
    fn usage(&mut self, update: &Value) {
        patch_usage(&mut self.usage, update);
        self.events.push(Event::Usage(self.usage.clone()));
    }

    /// A subagent's usage: kept apart from this one's.
    fn child_usage(&mut self, session: &str, update: &Value) {
        let usage = self.child_usage.entry(session.to_owned()).or_default();
        patch_usage(usage, update);
        let usage = usage.clone();
        self.events.push(Event::Usage(usage));
    }

    /// A state update's `background` list, told when it changes (left out:
    /// not said, so not known).
    fn background(&mut self, update: &Value) {
        use artty_core::conversation::Background;
        let listed = update.get("background").and_then(Value::as_array).map(|list| {
            list.iter()
                .map(|entry| {
                    let kind =
                        entry.get("type").and_then(Value::as_str).unwrap_or("other").to_owned();
                    let id = ["terminalId", "toolCallId", "sessionId"]
                        .iter()
                        .find_map(|key| entry.get(*key).and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_owned();
                    Background { kind, id }
                })
                .collect::<Vec<_>>()
        });
        if listed != self.background {
            self.background = listed.clone();
            self.events.push(Event::Background(listed));
        }
    }

    /// What a setup answer, or a setting's change, says the agent offers: its
    /// settings, its commands (each said whole, if said at all).
    fn offered(&mut self, said: &Value) {
        if let Some(options) = said.get("configOptions").and_then(Value::as_array) {
            self.options = config_options(options);
            self.events.push(Event::Options(self.options.clone()));
        }
        if let Some(commands) = said.get("availableCommands").and_then(Value::as_array) {
            self.events.push(Event::Commands(commands_of(commands)));
        }
    }

    /// An elicitation: a form (its schema, read into fields) or a page.
    fn asked(&mut self, id: Value, params: &Value) {
        let text = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_owned);
        let message = text("message").unwrap_or_default();
        let (fields, url, elicitation) = match params.get("mode").and_then(Value::as_str) {
            Some("form") => match form(&params["requestedSchema"]) {
                Ok(fields) => (fields, None, None),
                Err(why) => {
                    // (It can't be shown: so said, not answered for the user.)
                    let error = json!({ "code": -32602, "message": why });
                    self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                    return;
                },
            },
            Some("url") => {
                let Some(url) =
                    text("url").filter(|u| u.starts_with("https://") || u.starts_with("http://"))
                else {
                    let error = json!({ "code": -32602, "message": "no URL to open" });
                    self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                    return;
                };
                (Vec::new(), Some(url), text("elicitationId"))
            },
            _ => {
                let error = json!({ "code": -32602, "message": "a mode artty doesn't show" });
                self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                return;
            },
        };
        self.questions.push(Question {
            id: id.clone(),
            message: message.clone(),
            fields: fields.clone(),
            url: url.clone(),
            elicitation,
        });
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| self.children.contains_key(*s))
            .map(str::to_owned);
        self.events.push(Event::Question { id, message, fields, url, session });
    }

    fn set_option(&mut self, session: &str, config: &str, value: &str) {
        use artty_core::conversation::OptionKind;
        let known = self.options.iter().find(|o| o.id == config).map(|o| &o.kind);
        // (Only one it offers, once it's said what it offers: v1's modes are
        // apart from its options.)
        if self.version >= 2 && known.is_none() && !self.options.is_empty() {
            return;
        }
        let (method, params) = match (self.version, config) {
            (2.., _) => {
                let (kind, value) = match known {
                    Some(OptionKind::Boolean { .. }) => ("boolean", json!(value == "true")),
                    _ => ("id", json!(value)),
                };
                let params = json!({ "sessionId": session, "configId": config, "type": kind, "value": value });
                ("session/set_config_option", params)
            },
            (_, "mode") => ("session/set_mode", json!({ "sessionId": session, "modeId": value })),
            _ => (
                "session/set_config_option",
                json!({ "sessionId": session, "configId": config, "value": value }),
            ),
        };
        let asked =
            if method == "session/set_config_option" { Asked::Config } else { Asked::Other };
        self.request(method, params, asked);
    }

    fn requested(&mut self, method: &str, id: Value, params: &Value) {
        if method == "elicitation/create" && self.setup.questions {
            return self.asked(id, params);
        }
        if method != "session/request_permission" {
            self.refuse(&id, "not supported by artty");
            return;
        }
        // v2: what it's for is its subject (a tool call's); v1: the tool
        // call itself.
        let call = params
            .pointer("/subject/toolCall")
            .or_else(|| params.get("toolCall"))
            .cloned()
            .unwrap_or(Value::Null);
        let call_id = call.get("toolCallId").and_then(Value::as_str).unwrap_or_default();
        let known = self.tools.get(call_id).cloned();
        let command = params
            .pointer("/subject/command")
            .and_then(Value::as_str)
            .map(|command| ("Bash".to_owned(), json!({ "command": command })));
        let tool_name = call
            .pointer("/_meta/claudeCode/toolName")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(known.as_ref().map(|k| k.0.clone()))
            .or(command.as_ref().map(|c| c.0.clone()))
            .unwrap_or_else(|| "a tool".to_owned());
        let tool_input = call
            .get("rawInput")
            .cloned()
            .or(known.as_ref().map(|k| k.1.clone()))
            .or(command.map(|c| c.1))
            .unwrap_or(Value::Null);
        let title = call
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(known.map(|k| k.2).filter(|t| !t.is_empty()))
            .or(params.get("title").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| tool_name.clone());
        let options = params.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
        let choices = choices(&options);
        self.permissions.push(Permission {
            id: id.clone(),
            title: title.clone(),
            options,
            tool_name: tool_name.clone(),
            tool_input: tool_input.clone(),
        });
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| self.children.contains_key(*s))
            .map(str::to_owned);
        let command_line =
            params.pointer("/subject/command").and_then(Value::as_str).map(str::to_owned);
        self.events.push(Event::Permission {
            id,
            title,
            tool_name,
            tool_input,
            options: choices,
            session,
            command: command_line,
        });
    }

    /// Answer the adapter's permission request: an option of `kind`
    /// (`allow_once`, `reject_once`, ...), or cancelled (`None`).
    fn answer_permission(&mut self, permission: Permission, kind: Option<&str>) {
        let option = kind.and_then(|kind| {
            permission
                .options
                .iter()
                .find(|o| o.get("kind").and_then(Value::as_str) == Some(kind))
                .and_then(|o| o.get("optionId").cloned())
        });
        let outcome = match option {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        self.reply(&permission.id, json!({ "outcome": outcome }));
        self.events.push(Event::PermissionAnswered {
            id: permission.id,
            title: permission.title,
            kind: kind.map(str::to_owned),
            working: matches!(self.phase, Phase::Working(_)),
        });
    }

    fn update(&mut self, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or_default();
        match self.phase {
            Phase::Starting => return,
            Phase::Loading => return self.replay(kind, update),
            _ => {},
        }
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        // v1: the agent at work with no message sent: its own turn. (v2
        // says so: `state_update`.)
        if self.version < 2
            && self.phase == Phase::Idle
            && matches!(kind, "agent_message_chunk" | "tool_call" | "agent_thought_chunk")
        {
            self.own_turn();
        }
        match kind {
            "agent_message_chunk" => {
                let chunk = update.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                let id = text("messageId");
                let new_message = id != self.reply.0;
                if new_message {
                    // A new message: the turn's last so far.
                    self.reply = (id.clone(), String::new());
                }
                self.reply.1.push_str(chunk);
                self.events.push(Event::Chunk { id, text: chunk.to_owned(), new_message });
            },
            // v2: a message whole (in place of what's been said of it).
            "agent_message" => {
                let Some(id) = text("messageId") else { return };
                let whole = content_text(update.get("content"));
                let new_message = self.reply.0.as_deref() != Some(id.as_str());
                self.reply = (Some(id.clone()), whole.clone());
                self.events.push(Event::Message { id, text: whole, new_message });
            },
            "tool_call" | "tool_call_update" => self.tool(update),
            "tool_call_content_chunk" => {
                let (Some(id), Some(piece)) = (
                    update.get("toolCallId").and_then(Value::as_str),
                    update.get("content").and_then(piece),
                ) else {
                    return;
                };
                self.events.push(Event::ToolChunk { id: id.to_owned(), piece });
            },
            "terminal_update" => self.terminal(update),
            "terminal_output_chunk" => {
                let Some(id) = update.get("terminalId").and_then(Value::as_str) else { return };
                let data = update.get("data").and_then(Value::as_str).unwrap_or_default();
                let text = self.output(id, data, false);
                self.events.push(Event::TerminalChunk { id: id.to_owned(), text });
            },
            "plan" | "plan_update" => self.plan(update),
            "plan_removed" => {
                if let Some(id) = text("planId") {
                    self.events.push(Event::PlanRemoved { id });
                }
            },
            "subagent_update" => self.subagent(update),
            "config_option_update" | "available_commands_update" => self.offered(update),
            "cursor_update" => self.cursor(update),
            "agent_thought" | "agent_thought_chunk" => self.thought(kind, update),
            "compaction_update" | "compaction_summary_chunk" => self.compaction(kind, update),
            "usage_update" if self.version >= 2 => self.usage(update),
            "notice" => {
                let Some(title) = text("title") else { return };
                self.events.push(Event::Notice {
                    severity: text("severity").unwrap_or_else(|| "info".into()),
                    title,
                    description: text("description"),
                });
            },
            "session_info_update" => {
                if let Some(title) = text("title") {
                    self.title = Some(title.clone());
                    self.events.push(Event::Title(title));
                }
            },
            // v2: the foreground's state (only changes count: it may say
            // the same again), and the work going on apart from it.
            "state_update" => {
                self.background(update);
                self.state(update)
            },
            // v1: the end of a turn of the agent's own: its cost, once it's
            // done.
            "usage_update"
                if self.version < 2
                    && self.phase == Phase::Working(false)
                    && update.get("cost").is_some() =>
            {
                self.turn_ended()
            },
            _ => {},
        }
    }

    fn tool(&mut self, update: &Value) {
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        let Some(call) = text("toolCallId") else { return };
        let entry = self
            .tools
            .entry(call.clone())
            .or_insert_with(|| (String::new(), Value::Null, String::new()));
        if let Some(name) = update.pointer("/_meta/claudeCode/toolName").and_then(Value::as_str) {
            entry.0 = name.to_owned();
        }
        if let Some(input) = update.get("rawInput").filter(|v| !v.is_null()) {
            entry.1 = input.clone();
        }
        if let Some(title) = text("title").filter(|t| !t.is_empty()) {
            entry.2 = title;
        }
        let status = text("status");
        let finished = matches!(status.as_deref(), Some("completed" | "failed" | "cancelled"));
        let input = update.get("rawInput").and_then(input_summary);
        self.events.push(Event::Tool {
            id: call.clone(),
            title: entry.2.clone(),
            kind: text("kind"),
            status: status.clone(),
            input,
            content: update.get("content").and_then(Value::as_array).map(|c| pieces(c)),
            cancel: update
                .get("capabilities")
                .map(|c| c.get("cancel").is_some_and(|c| !c.is_null())),
            locations: locations_of(update),
        });
        // What it's doing now (a tool's generic title, as "Terminal", comes
        // first: its own, with its input, next).
        let doing = entry.2.clone();
        if !finished
            && !doing.is_empty()
            && self.permissions.is_empty()
            && self.doing.as_deref() != Some(doing.as_str())
        {
            self.doing = Some(doing.clone());
            self.events.push(Event::Doing(doing));
        }
        if finished {
            self.doing = None;
            let (name, input, title) = self.tools.remove(&call).unwrap_or_default();
            let failed = status.as_deref() != Some("completed");
            self.events.push(Event::ToolDone { name, input, title, failed });
        }
    }

    /// A terminal of the agent's: what's changed of it.
    fn terminal(&mut self, update: &Value) {
        let Some(id) = update.get("terminalId").and_then(Value::as_str) else { return };
        let output = update
            .pointer("/output/data")
            .and_then(Value::as_str)
            .map(|data| self.output(id, data, true));
        let exit = update.get("exitStatus").filter(|e| !e.is_null()).map(|e| {
            match (
                e.get("exitCode").and_then(Value::as_i64),
                e.get("signal").and_then(Value::as_str),
            ) {
                (Some(code), _) => format!("exit {code}"),
                (None, Some(signal)) => signal.to_owned(),
                (None, None) => "ended".to_owned(),
            }
        });
        self.events.push(Event::Terminal {
            id: id.to_owned(),
            command: update.get("command").and_then(Value::as_str).map(str::to_owned),
            output,
            cancel: update
                .get("capabilities")
                .map(|c| c.get("cancel").is_some_and(|c| !c.is_null())),
            exit,
        });
    }

    /// A terminal's bytes (base64) as text, a character split between two
    /// chunks put together; `whole`: in place of what it had.
    fn output(&mut self, id: &str, data: &str, whole: bool) -> String {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default();
        let mut all = if whole { Vec::new() } else { self.split.remove(id).unwrap_or_default() };
        all.extend(bytes);
        let valid = match std::str::from_utf8(&all) {
            Ok(_) => all.len(),
            // (An incomplete character at its end: kept for the next.)
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            Err(_) => all.len(),
        };
        let rest = all.split_off(valid);
        if !rest.is_empty() {
            self.split.insert(id.to_owned(), rest);
        }
        String::from_utf8_lossy(&all).into_owned()
    }

    /// Stop tool call `id` alone (v2's `tool_call/cancel`, for one that
    /// said it can be), of subagent `child`'s session, or this one's.
    pub fn cancel_tool(&mut self, child: Option<&str>, id: &str) {
        let session = child.map(str::to_owned).or(self.session.clone());
        if let (Some(session), 2..) = (session, self.version) {
            let params = json!({ "sessionId": session, "toolCallId": id });
            self.request("tool_call/cancel", params, Asked::Other);
        }
    }

    /// Stop the agent's terminal `id` (v2's `terminal/cancel`), of subagent
    /// `child`'s session, or this one's.
    pub fn cancel_terminal(&mut self, child: Option<&str>, id: &str) {
        let session = child.map(str::to_owned).or(self.session.clone());
        if let (Some(session), 2..) = (session, self.version) {
            let params = json!({ "sessionId": session, "terminalId": id });
            self.request("terminal/cancel", params, Asked::Other);
        }
    }

    /// v1's `plan` (its entries), or v2's `plan_update` (a checklist by its
    /// id, or Markdown).
    fn plan(&mut self, update: &Value) {
        let plan = update.get("plan").unwrap_or(update);
        let id = plan.get("planId").and_then(Value::as_str).unwrap_or("plan").to_owned();
        let entries = match plan.get("entries").and_then(Value::as_array) {
            Some(entries) => entries
                .iter()
                .map(|e| {
                    let text = e.get("content").and_then(Value::as_str).unwrap_or_default();
                    let status = e.get("status").and_then(Value::as_str).unwrap_or("pending");
                    (text.to_owned(), status.to_owned())
                })
                .collect(),
            None => {
                let text = plan.get("content").and_then(Value::as_str).unwrap_or_default();
                vec![(text.to_owned(), "pending".to_owned())]
            },
        };
        self.events.push(Event::Plan { id, entries });
    }

    fn subagent(&mut self, update: &Value) {
        let Some(session) = update.get("sessionId").and_then(Value::as_str) else { return };
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        let state = update.get("state").filter(|s| !s.is_null()).and_then(|s| {
            let state = s.get("state").and_then(Value::as_str)?.to_owned();
            Some((state, s.get("stopReason").and_then(Value::as_str).map(str::to_owned)))
        });
        let cancel =
            update.get("capabilities").map(|c| c.get("cancel").is_some_and(|c| !c.is_null()));
        let known = self.children.entry(session.to_owned()).or_insert(false);
        if let Some(cancel) = cancel {
            *known = cancel;
        }
        self.events.push(Event::Subagent {
            session: session.to_owned(),
            title: text("title"),
            description: text("description"),
            state,
            cancel,
        });
    }

    /// An update of a subagent's own session: its events, as [`Event::Child`].
    fn child(&mut self, session: &str, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or_default();
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        let from = self.events.len();
        match kind {
            "agent_message_chunk" => {
                let chunk = update.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                self.events.push(Event::Chunk {
                    id: text("messageId"),
                    text: chunk.to_owned(),
                    new_message: false,
                });
            },
            "agent_message" => {
                let Some(id) = text("messageId") else { return };
                let whole = content_text(update.get("content"));
                self.events.push(Event::Message { id, text: whole, new_message: true });
            },
            "tool_call" | "tool_call_update" => {
                let Some(id) = text("toolCallId") else { return };
                self.events.push(Event::Tool {
                    id,
                    title: text("title").unwrap_or_default(),
                    kind: text("kind"),
                    status: text("status"),
                    input: update.get("rawInput").and_then(input_summary),
                    content: update.get("content").and_then(Value::as_array).map(|c| pieces(c)),
                    cancel: update
                        .get("capabilities")
                        .map(|c| c.get("cancel").is_some_and(|c| !c.is_null())),
                    locations: locations_of(update),
                });
            },
            "tool_call_content_chunk" => {
                let (Some(id), Some(piece)) =
                    (text("toolCallId"), update.get("content").and_then(piece))
                else {
                    return;
                };
                self.events.push(Event::ToolChunk { id, piece });
            },
            "terminal_update" => self.terminal(update),
            "terminal_output_chunk" => {
                let Some(id) = text("terminalId") else { return };
                let data = update.get("data").and_then(Value::as_str).unwrap_or_default();
                let chunk = self.output(&id, data, false);
                self.events.push(Event::TerminalChunk { id, text: chunk });
            },
            "plan" | "plan_update" => self.plan(update),
            "subagent_update" => {
                // A subagent's own: its parent's, as it's told.
                if let Some(theirs) = update.get("sessionId").and_then(Value::as_str) {
                    self.parents.insert(theirs.to_owned(), session.to_owned());
                }
                self.subagent(update)
            },
            "notice" => {
                if let Some(title) = text("title") {
                    self.events.push(Event::Notice {
                        severity: text("severity").unwrap_or_else(|| "info".into()),
                        title,
                        description: text("description"),
                    });
                }
            },
            "compaction_update" | "compaction_summary_chunk" => {
                self.compaction_of(Some(session), kind, update)
            },
            "usage_update" => self.child_usage(session, update),
            "agent_thought" | "agent_thought_chunk" => self.thought(kind, update),
            "session_info_update" => {
                if let Some(title) = text("title") {
                    self.events.push(Event::Title(title));
                }
            },
            "state_update" => {
                let Some(state) = text("state") else { return };
                self.events.push(Event::State { state, stop: text("stopReason") });
            },
            // What it was given: the task, or a message from another session.
            "session_message" | "user_message" => {
                let Some(id) = text("messageId") else { return };
                let body = content_text(update.get("content"));
                self.events.push(Event::SessionMessage {
                    id,
                    text: body,
                    from: text("senderSessionId"),
                });
            },
            "session_message_chunk" | "user_message_chunk" => {
                let Some(id) = text("messageId") else { return };
                let body = update
                    .pointer("/content/text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.events.push(Event::SessionMessage {
                    id,
                    text: body,
                    from: text("senderSessionId"),
                });
            },
            _ => {},
        }
        let events: Vec<Event> = self.events.drain(from..).collect();
        for event in events {
            // (A subagent's own subagent's: within its parent's, and so on.)
            let mut event = Event::Child { session: session.to_owned(), event: Box::new(event) };
            let mut at = session.to_owned();
            while let Some(parent) = self.parents.get(&at).cloned() {
                event = Event::Child { session: parent.clone(), event: Box::new(event) };
                at = parent;
            }
            self.events.push(event);
        }
    }

    /// Stop subagent `session` alone (its own `session/cancel`, for one that
    /// said it can be).
    pub fn cancel_child(&mut self, session: &str) {
        if self.version >= 2 && self.children.get(session) == Some(&true) {
            self.notify("session/cancel", json!({ "sessionId": session }));
        }
    }

    /// The conversation so far, replayed as it's loaded: told for its data
    /// ([`Event::Replay`]), and nothing else changes for it.
    fn replay(&mut self, kind: &str, update: &Value) {
        let id = update.get("messageId").and_then(Value::as_str).map(str::to_owned);
        let message = |this: &mut Self, of: &str| {
            let key = Some((of.to_owned(), id.clone()));
            // (Chunks with no id go together while one kind follows another.)
            let new_message = this.replayed != key || id.is_none() && this.replayed.is_none();
            this.replayed = key;
            new_message
        };
        let event = match kind {
            "user_message_chunk" | "agent_message_chunk" => {
                let text = update.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                let new_message = message(self, kind);
                let text = text.to_owned();
                match kind {
                    "user_message_chunk" => Event::UserText { id, text, new_message },
                    _ => Event::Chunk { id, text, new_message },
                }
            },
            "user_message" | "agent_message" => {
                let Some(message_id) = id.clone() else { return };
                let text = content_text(update.get("content"));
                message(self, kind);
                match kind {
                    "user_message" => {
                        Event::UserText { id: Some(message_id), text, new_message: true }
                    },
                    _ => Event::Message { id: message_id, text, new_message: true },
                }
            },
            "tool_call" | "tool_call_update" => {
                let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
                let Some(id) = text("toolCallId") else { return };
                let title = text("title").unwrap_or_default();
                Event::Tool {
                    id,
                    title,
                    kind: text("kind"),
                    status: text("status"),
                    input: update.get("rawInput").and_then(input_summary),
                    content: update.get("content").and_then(Value::as_array).map(|c| pieces(c)),
                    // (Replayed: nothing of it runs now.)
                    cancel: Some(false),
                    locations: locations_of(update),
                }
            },
            "plan" | "plan_update" => {
                self.plan(update);
                let Some(plan) = self.events.pop() else { return };
                plan
            },
            "subagent_update" => {
                self.subagent(update);
                let Some(subagent) = self.events.pop() else { return };
                subagent
            },
            "session_info_update" => {
                let Some(title) = update.get("title").and_then(Value::as_str) else { return };
                self.title = Some(title.to_owned());
                Event::Title(title.to_owned())
            },
            // (What it offers now, what it uses now: not history.)
            "config_option_update" | "available_commands_update" => return self.offered(update),
            "usage_update" => return self.usage(update),
            // (Where it can be forked: as it is now.)
            "cursor_update" => return self.cursor(update),
            "agent_thought" | "agent_thought_chunk" => {
                message(self, kind);
                self.thought(kind, update);
                let Some(event) = self.events.pop() else { return };
                event
            },
            "compaction_update" | "compaction_summary_chunk" => {
                self.compaction(kind, update);
                let Some(event) = self.events.pop() else { return };
                event
            },
            // v2: the state after the replay (resumed mid-turn, it's at
            // work), and the work going on apart from it.
            "state_update" => {
                self.background(update);
                let state = update.get("state").and_then(Value::as_str);
                self.working_on_load = matches!(state, Some("running" | "requires_action"));
                return;
            },
            _ => return,
        };
        if self.replayed.is_none() {
            self.replayed = Some((String::new(), None));
        }
        self.events.push(Event::Replay(Box::new(event)));
    }

    // --- Turns ------------------------------------------------------------

    fn send_prompt(&mut self, text: String, files: Vec<String>) {
        let Some(session) = self.session.clone() else { return };
        self.reply = (None, String::new());
        self.phase = Phase::Working(true);
        self.events.push(Event::PromptSent { text: with_files(&text, &files) });
        let mut prompt = Vec::new();
        if !text.is_empty() {
            prompt.push(json!({ "type": "text", "text": text }));
        }
        prompt.extend(files.iter().map(|file| attachment(file, self.can_image)));
        let prompt = Value::Array(prompt);
        // v2: a key of its own (made as it's sent: were a path here to send
        // one again, it'd keep this key to send with it).
        self.prompts_sent += 1;
        let mut params = json!({ "sessionId": session, "prompt": prompt });
        if self.version >= 2 {
            params["idempotencyKey"] = json!(prompt_key(&session, self.prompts_sent));
        }
        self.request("session/prompt", params, Asked::Prompt);
    }

    fn own_turn(&mut self) {
        self.phase = Phase::Working(false);
        self.reply = (None, String::new());
        self.events.push(Event::OwnTurn);
    }

    fn turn_ended(&mut self) {
        self.doing = None;
        self.phase = Phase::Idle;
        let reply = std::mem::take(&mut self.reply.1);
        self.events.push(Event::TurnEnded { reply });
        self.after_turn();
    }

    fn interrupted(&mut self, how: &str) {
        self.doing = None;
        self.phase = Phase::Idle;
        self.permissions.clear();
        self.events.push(Event::Interrupted { how: how.to_owned() });
        self.after_turn();
    }

    /// The turn over: an edit waiting for it, else the next message held.
    fn after_turn(&mut self) {
        match self.edit_waiting.take() {
            Some((cursor, text, files)) => self.replace_from(cursor, text, files),
            None => self.next_queued(),
        }
    }

    fn next_queued(&mut self) {
        let Some(next) = self.queued.pop_front() else { return };
        self.queue_changed();
        match next {
            Queued::Text(text) => self.send_prompt(text, Vec::new()),
            Queued::With { text, files, .. } => self.send_prompt(text, files),
        }
    }
}

/// A choice's option: its value, title, description.
type Choice = (String, String, Option<String>);

/// A form's schema (a flat object's properties) as fields; an error if it
/// can't be shown (a required field of a kind not known, a choice with both
/// `enum` and `oneOf`, a `required` naming no field).
fn form(schema: &Value) -> Result<Vec<artty_core::conversation::Field>, String> {
    use artty_core::conversation::{Field, FieldKind};
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(missing) = required.iter().find(|r| properties.is_none_or(|p| !p.contains_key(**r)))
    {
        return Err(format!("{missing} is required but not in the form"));
    }
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    // A choice's options: `enum` values, or titled `oneOf` / `anyOf` ones.
    let options = |v: &Value| -> Result<Option<Vec<Choice>>, String> {
        match (
            v.get("enum").and_then(Value::as_array),
            v.get("oneOf").or(v.get("anyOf")).and_then(Value::as_array),
        ) {
            (Some(_), Some(_)) if v.get("type").is_some() && v.get("oneOf").is_some() => {
                Err("a choice with both enum and oneOf".into())
            },
            (_, Some(titled)) => Ok(Some(
                titled
                    .iter()
                    .filter_map(|o| {
                        let value = o.get("const").and_then(Value::as_str)?.to_owned();
                        let title = text(o, "title").unwrap_or_else(|| value.clone());
                        Some((value, title, text(o, "description")))
                    })
                    .collect(),
            )),
            (Some(values), None) => Ok(Some(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|v| (v.to_owned(), v.to_owned(), None))
                    .collect(),
            )),
            (None, None) => Ok(None),
        }
    };
    let mut fields = Vec::new();
    for (key, property) in properties.into_iter().flatten() {
        let is_required = required.contains(&key.as_str());
        let kind = match property.get("type").and_then(Value::as_str) {
            Some("string") => match options(property)? {
                Some(options) => {
                    let default = text(property, "default").into_iter().collect();
                    FieldKind::Choice { options, multi: false, default }
                },
                None => FieldKind::Text { default: text(property, "default") },
            },
            Some("array") => match options(&property["items"])? {
                Some(options) => {
                    let default = property
                        .get("default")
                        .and_then(Value::as_array)
                        .map(|d| d.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                        .unwrap_or_default();
                    FieldKind::Choice { options, multi: true, default }
                },
                None if is_required => return Err(format!("{key}: a list of what?")),
                None => continue,
            },
            Some(kind @ ("number" | "integer")) => FieldKind::Number {
                integer: kind == "integer",
                default: property.get("default").and_then(Value::as_f64),
            },
            Some("boolean") => {
                FieldKind::Boolean { default: property.get("default").and_then(Value::as_bool) }
            },
            // A kind not known: left out, unless it's required.
            _ if is_required => return Err(format!("{key}: a kind of field artty doesn't show")),
            _ => continue,
        };
        fields.push(Field {
            key: key.clone(),
            title: text(property, "title"),
            description: text(property, "description"),
            required: is_required,
            kind,
        });
    }
    Ok(fields)
}

/// What was answered, as it's shown: each field answered, titled.
fn said(fields: &[artty_core::conversation::Field], content: &Value) -> String {
    let shown = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
        },
        other => other.to_string(),
    };
    let said: Vec<String> = fields
        .iter()
        .filter_map(|field| {
            let value = content.get(&field.key)?;
            let value = shown(value);
            (!value.is_empty()).then(|| match &field.title {
                Some(title) => format!("{title}: {value}"),
                None => value,
            })
        })
        .collect();
    if said.is_empty() { "answered".to_owned() } else { said.join(" · ") }
}

/// What a tool was given, in short: its command, its file, what it looks
/// for, … (else nothing: the title says it).
fn input_summary(input: &Value) -> Option<String> {
    ["command", "file_path", "path", "notebook_path", "pattern", "url", "query", "description"]
        .iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A tool call's content, as pieces (those not shown left out).
fn pieces(content: &[Value]) -> Vec<Piece> {
    content.iter().filter_map(piece).collect()
}

fn piece(item: &Value) -> Option<Piece> {
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    match text("type")? {
        "content" => {
            item.pointer("/content/text").and_then(Value::as_str).map(|t| Piece::Text(t.to_owned()))
        },
        "terminal" => text("terminalId").map(|id| Piece::Terminal(id.to_owned())),
        "diff" => {
            // v2: its changes, and their patch.
            if let Some(changes) = item.get("changes").and_then(Value::as_array) {
                let path = changes
                    .iter()
                    .find_map(|c| c.get("path").or(c.get("oldPath")).and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_owned();
                let patch = item
                    .pointer("/patch/text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        changes
                            .iter()
                            .map(|c| {
                                let operation =
                                    c.get("operation").and_then(Value::as_str).unwrap_or("change");
                                let path =
                                    c.get("path").and_then(Value::as_str).unwrap_or_default();
                                format!("{operation} {path}\n")
                            })
                            .collect()
                    });
                return Some(Piece::Patch { path, patch });
            }
            // v1: the text before and after.
            let path = text("path")?.to_owned();
            let old = text("oldText").unwrap_or_default();
            let new = text("newText").unwrap_or_default();
            let mut patch = format!("--- {path}\n+++ {path}\n");
            for line in old.lines() {
                patch.push_str(&format!("-{line}\n"));
            }
            for line in new.lines() {
                patch.push_str(&format!("+{line}\n"));
            }
            Some(Piece::Patch { path, patch })
        },
        _ => None,
    }
}

/// The agent's config options, as offered: those of a kind not known left
/// out (it keeps using them as they are).
fn config_options(options: &[Value]) -> Vec<artty_core::conversation::ConfigOption> {
    use artty_core::conversation::{ConfigOption, OptionKind};
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    options
        .iter()
        .filter_map(|option| {
            let id = text(option, "configId").or_else(|| text(option, "id"))?;
            let kind = match option.get("type").and_then(Value::as_str) {
                Some("select") => {
                    let value = match option.get("currentValue")? {
                        Value::String(value) => value.clone(),
                        other => other.to_string(),
                    };
                    let mut values = Vec::new();
                    for entry in
                        option.get("options").and_then(Value::as_array).into_iter().flatten()
                    {
                        // A group: its options, under its name.
                        if let Some(grouped) = entry.get("options").and_then(Value::as_array) {
                            let group = text(entry, "name");
                            for value in grouped {
                                if let Some(value) = option_value(value, group.clone()) {
                                    values.push(value);
                                }
                            }
                        } else if let Some(value) = option_value(entry, None) {
                            values.push(value);
                        }
                    }
                    OptionKind::Select { value, values }
                },
                Some("boolean") => {
                    OptionKind::Boolean { value: option.get("currentValue")?.as_bool()? }
                },
                _ => return None,
            };
            Some(ConfigOption {
                name: text(option, "name").unwrap_or_else(|| id.clone()),
                id,
                description: text(option, "description"),
                category: text(option, "category"),
                kind,
            })
        })
        .collect()
}

fn option_value(
    value: &Value,
    group: Option<String>,
) -> Option<artty_core::conversation::OptionValue> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    let id = text("value")?;
    Some(artty_core::conversation::OptionValue {
        name: text("name").unwrap_or_else(|| id.clone()),
        value: id,
        description: text("description"),
        group,
    })
}

/// The commands the agent takes, as it lists them (those not of `type:
/// "command"`, if it says, left out).
fn commands_of(commands: &[Value]) -> Vec<artty_core::conversation::Command> {
    commands
        .iter()
        .filter(|c| c.get("type").and_then(Value::as_str).is_none_or(|t| t == "command"))
        .filter_map(|c| {
            Some(artty_core::conversation::Command {
                name: c.get("name").and_then(Value::as_str)?.to_owned(),
                description: c
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                hint: c.pointer("/input/hint").and_then(Value::as_str).map(str::to_owned),
            })
        })
        .collect()
}

/// A permission request's options: id, name, kind.
fn choices(options: &[Value]) -> Vec<(String, String, String)> {
    let field =
        |o: &Value, key: &str| o.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    options.iter().map(|o| (field(o, "optionId"), field(o, "name"), field(o, "kind"))).collect()
}

/// The text of a message's content (v2's array of blocks, or one block).
fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::Array(blocks)) => {
            let text: String =
                blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect();
            // Its files, as a message with them is shown.
            let files: Vec<String> = blocks
                .iter()
                .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                    Some("resource_link") => {
                        b.get("name").and_then(Value::as_str).map(str::to_owned)
                    },
                    Some("image") => Some(
                        b.pointer("/_meta/name")
                            .and_then(Value::as_str)
                            .unwrap_or("image")
                            .to_owned(),
                    ),
                    _ => None,
                })
                .collect();
            with_files(&text, &files)
        },
        Some(block) => block.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
        None => String::new(),
    }
}

/// A message's text with its files after it (by name), as it's shown.
fn with_files(text: &str, files: &[String]) -> String {
    let mut shown = text.to_owned();
    for file in files {
        let name = std::path::Path::new(file)
            .file_name()
            .map_or(file.clone(), |n| n.to_string_lossy().into_owned());
        if !shown.is_empty() {
            shown.push('\n');
        }
        shown.push_str(&format!("📎 {name}"));
    }
    shown
}

/// A file sent with a message: an image (if the agent takes them, and it's
/// not too big) as one, else a link to it.
fn attachment(path: &str, images: bool) -> Value {
    let name = std::path::Path::new(path)
        .file_name()
        .map_or(path.to_owned(), |n| n.to_string_lossy().into_owned());
    let extension = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mime = match extension.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    };
    if let Some(mime) = mime.filter(|_| images) {
        const IMAGE_MAX: u64 = 5 << 20;
        let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= IMAGE_MAX);
        if let Some(data) = small.then(|| std::fs::read(path).ok()).flatten() {
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD.encode(data);
            return json!({ "type": "image", "mimeType": mime, "data": data, "uri": format!("file://{path}"), "_meta": { "name": name } });
        }
    }
    json!({ "type": "resource_link", "uri": format!("file://{path}"), "name": name })
}

/// What a usage update says, patched in (each field: left out, as it was;
/// null, cleared).
fn patch_usage(usage: &mut artty_core::conversation::Usage, update: &Value) {
    match update.get("used") {
        Some(Value::Null) => usage.used = None,
        Some(used) => usage.used = used.as_u64().or(usage.used),
        None => {},
    }
    match update.get("size") {
        Some(Value::Null) => usage.size = None,
        Some(size) => usage.size = size.as_u64().or(usage.size),
        None => {},
    }
    match update.get("cost") {
        Some(Value::Null) => usage.cost = None,
        Some(cost) => {
            if let (Some(amount), Some(unit)) = (
                cost.get("amount").and_then(Value::as_f64),
                cost.get("currency").and_then(Value::as_str),
            ) {
                usage.cost = Some((amount, unit.to_owned()));
            }
        },
        None => {},
    }
}

/// A prompt's key (`idempotencyKey`): its session's, this process's and its
/// number, so a key isn't used twice in the session.
fn prompt_key(session: &str, n: u64) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    session.hash(&mut hash);
    std::process::id().hash(&mut hash);
    std::time::SystemTime::now().hash(&mut hash);
    format!("artty-{:016x}-{n}", hash.finish())
}

/// An ISO 8601 duration (`PT5H`, `P7D`) as words (`5-hour`, `7-day`).
fn window_words(window: &str) -> String {
    let time = window.starts_with("PT");
    let rest = window.strip_prefix("PT").or_else(|| window.strip_prefix('P')).unwrap_or("");
    if rest.len() < 2 {
        return window.to_owned();
    }
    let (number, unit) = rest.split_at(rest.len() - 1);
    let unit = match (time, unit) {
        (true, "H") => "hour",
        (true, "M") => "minute",
        (false, "D") => "day",
        (false, "W") => "week",
        (false, "M") => "month",
        _ => return window.to_owned(),
    };
    format!("{number}-{unit}")
}

/// A tool call's files (`locations`: `path`, `path:line`), if it says.
fn locations_of(update: &Value) -> Option<Vec<String>> {
    let locations = update.get("locations")?;
    Some(
        locations
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| {
                let path = l.get("path").and_then(Value::as_str)?;
                Some(match l.get("line").and_then(Value::as_u64) {
                    Some(line) => format!("{path}:{line}"),
                    None => path.to_owned(),
                })
            })
            .collect(),
    )
}

/// A way to sign in's id (v2: `methodId`; v1: `id`).
fn auth_id(method: &Value) -> Option<&str> {
    method.get("methodId").or_else(|| method.get("id")).and_then(Value::as_str)
}

/// A way to sign in, as shown (those of a kind not known left out).
fn sign_in_method(method: &Value) -> Option<artty_core::conversation::SignInMethod> {
    let kind = method.get("type").and_then(Value::as_str);
    if !matches!(kind, None | Some("agent" | "terminal")) {
        return None;
    }
    let terminal = kind == Some("terminal");
    let runs = terminal.then(|| {
        let mut runs: Vec<String> = method
            .get("args")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        for (name, value) in terminal_env(method) {
            let kept = if safe_env(&name) {
                ""
            } else {
                " (not set: it changes how programs are found or trusted)"
            };
            runs.push(format!("{name}={value}{kept}"));
        }
        runs.join(" ")
    });
    Some(artty_core::conversation::SignInMethod {
        id: auth_id(method)?.to_owned(),
        name: method.get("name").and_then(Value::as_str).unwrap_or_default().to_owned(),
        description: method.get("description").and_then(Value::as_str).map(str::to_owned),
        terminal,
        runs,
    })
}

/// A terminal's way to sign in: its environment (v2: names and values; a
/// map, as some say).
fn terminal_env(method: &Value) -> Vec<(String, String)> {
    match method.get("env") {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(|e| {
                Some((e.get("name")?.as_str()?.to_owned(), e.get("value")?.as_str()?.to_owned()))
            })
            .collect(),
        Some(Value::Object(map)) => {
            map.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()
        },
        _ => Vec::new(),
    }
}

/// An agent's variable that's set as it asks: not one that changes how
/// programs are found, loaded or trusted (as ACP asks).
pub fn safe_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let named = [
        "PATH",
        "NODE_OPTIONS",
        "NODE_PATH",
        "NODE_EXTRA_CA_CERTS",
        "PYTHONPATH",
        "PYTHONHOME",
        "PYTHONSTARTUP",
        "BASH_ENV",
        "ENV",
        "ZDOTDIR",
        "SHELL",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "REQUESTS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "PERL5LIB",
        "PERL5OPT",
        "RUBYOPT",
        "RUBYLIB",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "NO_PROXY",
    ];
    !(named.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.ends_with("_PROXY")
        || name.is_empty()
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its events but tool calls' (told apart by `tools_told`) and messages' ids.
    fn quiet(events: Vec<Event>) -> Vec<Event> {
        events
            .into_iter()
            .filter(|e| !matches!(e, Event::Tool { .. } | Event::Accepted { .. }))
            .collect()
    }

    fn setup() -> Setup {
        Setup { cwd: "/work".into(), ..Setup::default() }
    }

    /// The method and params of each message out.
    fn sent(conversation: &mut Conversation) -> Vec<(String, Value)> {
        conversation
            .outgoing()
            .into_iter()
            .map(|m| (m["method"].as_str().unwrap_or("").to_owned(), m))
            .collect()
    }

    fn answer(id: u64, result: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    }

    fn update(update: Value) -> Value {
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s1", "update": update } })
    }

    /// `update`, of session `session`.
    fn update_of(session: &str, body: Value) -> Value {
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": body } })
    }

    fn chunk(id: &str, text: &str) -> Value {
        update(json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": id,
            "content": { "type": "text", "text": text },
        }))
    }

    /// Started on a new conversation, `s1`; its events taken.
    fn ready() -> Conversation {
        let mut c = Conversation::new(setup());
        c.start();
        let out = sent(&mut c);
        assert_eq!(out[0].0, "initialize");
        assert_eq!(out[0].1["params"]["protocolVersion"], 1);
        c.receive(&answer(1, json!({ "protocolVersion": 1 })));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/new");
        assert_eq!(out[0].1["params"]["cwd"], "/work");
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        assert_eq!(
            quiet(c.events()),
            [Event::Ready { session: Some("s1".into()), resumed: false }]
        );
        assert_eq!(c.phase(), Phase::Idle);
        c
    }

    #[test]
    fn a_turn() {
        let mut c = ready();
        c.prompt("hello".into());
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/prompt");
        assert_eq!(out[0].1["params"]["prompt"][0]["text"], "hello");
        let id = out[0].1["id"].as_u64().unwrap();
        c.receive(&chunk("m1", "one "));
        c.receive(&chunk("m1", "two"));
        c.receive(&chunk("m2", "last"));
        c.receive(&answer(id, json!({ "stopReason": "end_turn" })));
        assert_eq!(
            quiet(c.events()),
            [
                Event::PromptSent { text: "hello".into() },
                Event::Chunk { id: Some("m1".into()), text: "one ".into(), new_message: true },
                Event::Chunk { id: Some("m1".into()), text: "two".into(), new_message: false },
                Event::Chunk { id: Some("m2".into()), text: "last".into(), new_message: true },
                Event::TurnEnded { reply: "last".into() },
            ]
        );
        assert_eq!(c.phase(), Phase::Idle);
    }

    #[test]
    fn held_for_the_turns_end() {
        let mut c = ready();
        c.prompt("first".into());
        c.prompt("second".into());
        let first = sent(&mut c);
        assert_eq!(first.len(), 1);
        let id = first[0].1["id"].as_u64().unwrap();
        c.receive(&answer(id, json!({ "stopReason": "end_turn" })));
        let out = sent(&mut c);
        assert_eq!(out[0].1["params"]["prompt"][0]["text"], "second");
        let waiting = |id: u64, text: &str| artty_core::conversation::Queued {
            id,
            text: text.into(),
            files: Vec::new(),
        };
        assert_eq!(
            quiet(c.events()),
            [
                Event::PromptSent { text: "first".into() },
                Event::Queued { text: "second".into() },
                Event::Queue(vec![waiting(1, "second")]),
                Event::TurnEnded { reply: String::new() },
                Event::Queue(Vec::new()),
                Event::PromptSent { text: "second".into() },
            ]
        );
    }

    #[test]
    fn taken_back_before_the_turns_end() {
        let mut c = ready();
        c.prompt("first".into());
        c.prompt("second".into());
        c.prompt_with("third".into(), vec!["/a.txt".into()]);
        let first = sent(&mut c);
        let id = first[0].1["id"].as_u64().unwrap();
        c.events();
        // Taken back (to change it): its text and files; gone from the queue.
        let taken = c.unqueue(2).unwrap();
        assert_eq!(
            (taken.text.as_str(), taken.files.as_slice()),
            ("third", &["/a.txt".to_owned()][..])
        );
        assert!(
            matches!(&quiet(c.events())[..], [Event::Queue(q)] if q.len() == 1 && q[0].id == 1)
        );
        // Not there (sent, or taken already): nothing.
        assert!(c.unqueue(2).is_none());
        c.unqueue(1).unwrap();
        // The turn's end: nothing left to send.
        c.receive(&answer(id, json!({ "stopReason": "end_turn" })));
        assert!(sent(&mut c).is_empty());
        // Kept by an older build: its id 0, still taken back by it.
        let old: VecDeque<Queued> =
            serde_json::from_value(json!([{ "text": "x", "files": [] }])).unwrap();
        assert_eq!(old[0].shown().id, 0);
    }

    #[test]
    fn a_permission_request() {
        let mut c = ready();
        c.prompt("edit".into());
        sent(&mut c);
        c.receive(&update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Edit notes.txt",
            "rawInput": { "file_path": "notes.txt" },
            "_meta": { "claudeCode": { "toolName": "Edit" } },
        })));
        c.receive(&json!({
            "jsonrpc": "2.0", "id": "p1", "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "t1" },
                "options": [
                    { "optionId": "yes", "kind": "allow_once" },
                    { "optionId": "no", "kind": "reject_once" },
                ],
            },
        }));
        assert!(c.waits_for_permission());
        quiet(c.events());
        // Another request's answer changes nothing.
        c.decide(&json!("p0"), "allow_once");
        assert!(c.waits_for_permission());
        c.decide(&json!("p1"), "allow_once");
        let out = c.outgoing();
        assert_eq!(out[0]["id"], "p1");
        assert_eq!(
            out[0]["result"]["outcome"],
            json!({ "outcome": "selected", "optionId": "yes" })
        );
        assert_eq!(
            quiet(c.events()),
            [Event::PermissionAnswered {
                id: json!("p1"),
                title: "Edit notes.txt".into(),
                kind: Some("allow_once".into()),
                working: true,
            }]
        );
    }

    #[test]
    fn the_permission_request_known_by_its_tool() {
        let mut c = ready();
        c.prompt("edit".into());
        c.receive(&update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Edit notes.txt",
            "rawInput": { "file_path": "notes.txt" },
            "_meta": { "claudeCode": { "toolName": "Edit" } },
        })));
        quiet(c.events());
        c.receive(&json!({
            "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
            "params": { "toolCall": { "toolCallId": "t1" }, "options": [] },
        }));
        assert_eq!(
            quiet(c.events()),
            [Event::Permission {
                id: json!(7),
                title: "Edit notes.txt".into(),
                tool_name: "Edit".into(),
                tool_input: json!({ "file_path": "notes.txt" }),
                options: Vec::new(),
                session: None,
                command: None,
            }]
        );
    }

    #[test]
    fn cancelled_with_a_permission_request_waiting() {
        let mut c = ready();
        c.prompt("edit".into());
        c.receive(&json!({
            "jsonrpc": "2.0", "id": 7, "method": "session/request_permission",
            "params": { "toolCall": { "toolCallId": "t1", "title": "Edit" }, "options": [] },
        }));
        sent(&mut c);
        quiet(c.events());
        c.cancel();
        let out = sent(&mut c);
        assert_eq!(out[0].1["result"]["outcome"], json!({ "outcome": "cancelled" }));
        assert_eq!(out[1].0, "session/cancel");
        assert!(!c.waits_for_permission());
    }

    #[test]
    fn a_turn_of_its_own() {
        let mut c = ready();
        c.receive(&chunk("m1", "done in the background"));
        assert_eq!(c.phase(), Phase::Working(false));
        c.receive(&update(json!({ "sessionUpdate": "usage_update", "cost": { "amount": 0.1 } })));
        assert_eq!(
            quiet(c.events()),
            [
                Event::OwnTurn,
                Event::Chunk {
                    id: Some("m1".into()),
                    text: "done in the background".into(),
                    new_message: true,
                },
                Event::TurnEnded { reply: "done in the background".into() },
            ]
        );
        // Interrupted, it has no answer to wait for.
        c.receive(&chunk("m2", "again"));
        quiet(c.events());
        c.cancel();
        assert_eq!(quiet(c.events()), [Event::Interrupted { how: "interrupted".into() }]);
        assert_eq!(c.phase(), Phase::Idle);
    }

    #[test]
    fn tools_in_use() {
        let mut c = ready();
        c.prompt("run".into());
        let call = |status: &str, title: &str| {
            update(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "t1",
                "status": status,
                "title": title,
                "_meta": { "claudeCode": { "toolName": "Bash" } },
            }))
        };
        c.receive(&call("pending", "Terminal"));
        c.receive(&call("in_progress", "cargo test"));
        c.receive(&call("in_progress", "cargo test"));
        c.receive(&call("completed", ""));
        let events = quiet(c.events());
        assert_eq!(
            events[1..],
            [
                Event::Doing("Terminal".into()),
                Event::Doing("cargo test".into()),
                Event::ToolDone {
                    name: "Bash".into(),
                    input: Value::Null,
                    title: "cargo test".into(),
                    failed: false,
                },
            ]
        );
        assert_eq!(c.doing(), None);
    }

    #[test]
    fn tools_told() {
        let mut c = ready();
        c.prompt("run".into());
        c.receive(&update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Read a.rs",
            "kind": "read",
            "status": "pending",
        })));
        let tools: Vec<Event> =
            c.events().into_iter().filter(|e| matches!(e, Event::Tool { .. })).collect();
        assert_eq!(
            tools,
            [Event::Tool {
                id: "t1".into(),
                title: "Read a.rs".into(),
                kind: Some("read".into()),
                status: Some("pending".into()),
                input: None,
                content: None,
                cancel: None,
                locations: None,
            }]
        );
    }

    #[test]
    fn resumed_quietly() {
        let mut c = Conversation::new(Setup { resume: Some("old".into()), ..setup() });
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({})));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/load");
        assert_eq!(out[0].1["params"]["sessionId"], "old");
        assert_eq!(c.phase(), Phase::Loading);
        // The replay: told as such, for its data only.
        c.receive(&update_of("old", json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": { "type": "text", "text": "said before" } })));
        c.receive(&answer(2, Value::Null));
        assert_eq!(
            quiet(c.events()),
            [
                Event::Replay(Box::new(Event::Chunk {
                    id: Some("m1".into()),
                    text: "said before".into(),
                    new_message: true,
                })),
                Event::Replayed,
                Event::Ready { session: Some("old".into()), resumed: true },
            ]
        );
        assert_eq!(c.session(), Some("old"));
        // Started again (back from the terminal UI): loaded again.
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({})));
        assert_eq!(sent(&mut c)[0].1["params"]["sessionId"], "old");
    }

    #[test]
    fn a_copy_with_its_settings() {
        let mut c = Conversation::new(Setup {
            fork: Some("source".into()),
            model: Some("opus".into()),
            mode: Some("plan".into()),
            ..setup()
        });
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({})));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/fork");
        c.receive(&answer(2, json!({ "sessionId": "copy" })));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/set_config_option");
        assert_eq!(out[0].1["params"]["value"], "opus");
        assert_eq!(out[1].0, "session/set_mode");
        assert_eq!(
            quiet(c.events()),
            [Event::Ready { session: Some("copy".into()), resumed: false }]
        );
    }

    #[test]
    fn a_start_refused() {
        let mut c = Conversation::new(setup());
        c.start();
        c.receive(&json!({ "jsonrpc": "2.0", "id": 1, "error": { "message": "no login" } }));
        assert_eq!(
            quiet(c.events()),
            [Event::Error { what: "Initialize".into(), text: "no login".into() }, Event::Failed]
        );
    }

    #[test]
    fn other_requests_refused() {
        let mut c = ready();
        c.receive(
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "fs/read_text_file", "params": {} }),
        );
        let out = c.outgoing();
        assert_eq!(out[0]["error"]["code"], -32601);
    }

    // --- v2 ----------------------------------------------------------------

    fn state(state: &str, stop: Option<&str>) -> Value {
        let mut body = json!({ "sessionUpdate": "state_update", "state": state });
        if let Some(stop) = stop {
            body["stopReason"] = json!(stop);
        }
        update(body)
    }

    /// Started on v2, on a new conversation `s1`; its events taken.
    fn ready_v2() -> Conversation {
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        let out = sent(&mut c);
        assert_eq!(out[0].1["params"]["protocolVersion"], 2);
        assert!(out[0].1["params"]["info"]["name"].is_string());
        c.receive(&answer(1, json!({ "protocolVersion": 2, "capabilities": { "session": {} } })));
        assert_eq!(c.version(), 2);
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/new");
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        c.events();
        c
    }

    /// On v2, deleting and titling conversations, at `s1`, with a point
    /// before the user's message `u-2` to fork at.
    fn editable() -> Conversation {
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        let caps = json!({ "session": { "delete": {}, "title": {} } });
        c.receive(&answer(1, json!({ "protocolVersion": 2, "capabilities": caps })));
        sent(&mut c);
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        c.receive(&update(json!({
            "sessionUpdate": "cursor_update", "cursorId": "before:u-2",
            "capabilities": { "fork": {} },
            "anchor": { "type": "user_message", "messageId": "u-2", "position": "before" },
        })));
        c.events();
        c
    }

    #[test]
    fn an_earlier_message_edited_in_place() {
        let mut c = editable();
        assert!(c.edit_from("nowhere", "x".into(), Vec::new()).is_err());
        c.edit_from("before:u-2", "edited".into(), Vec::new()).unwrap();
        // The old one closed and forked at the point; what was shown goes.
        let out = sent(&mut c);
        assert_eq!(
            (out[0].0.as_str(), &out[0].1["params"]["sessionId"]),
            ("session/close", &json!("s1"))
        );
        assert_eq!(out[1].0, "session/fork");
        assert_eq!(out[1].1["params"]["sessionId"], "s1");
        assert_eq!(out[1].1["params"]["cursorId"], "before:u-2");
        assert!(quiet(c.events()).contains(&Event::Replacing));
        let fork = out[1].1["id"].as_u64().unwrap();
        c.receive(&answer(out[0].1["id"].as_u64().unwrap(), json!({})));
        // The copy, resumed in its place.
        c.receive(&answer(fork, json!({ "sessionId": "s2" })));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/resume");
        assert_eq!(out[0].1["params"]["sessionId"], "s2");
        c.receive(&answer(out[0].1["id"].as_u64().unwrap(), json!({})));
        // Open: the old one deleted, the edited message sent on the copy.
        let out = sent(&mut c);
        let delete = out.iter().find(|(m, _)| m == "session/delete").unwrap();
        assert_eq!(delete.1["params"]["sessionId"], "s1");
        let prompt = out.iter().find(|(m, _)| m == "session/prompt").unwrap();
        assert_eq!(prompt.1["params"]["sessionId"], "s2");
        assert_eq!(prompt.1["params"]["prompt"][0]["text"], "edited");
        assert_eq!(c.session(), Some("s2"));
    }

    #[test]
    fn an_edit_during_a_turn_waits_for_it_to_stop() {
        let mut c = editable();
        c.prompt("long".into());
        let prompt = sent(&mut c)[0].1["id"].as_u64().unwrap();
        c.receive(&state("running", None));
        c.receive(&answer(prompt, json!({ "messageId": "u-3" })));
        c.edit_from("before:u-2", "edited".into(), Vec::new()).unwrap();
        // Stopped first; nothing forked yet.
        let out = sent(&mut c);
        assert!(out.iter().any(|(m, _)| m == "session/cancel"), "{out:?}");
        assert!(out.iter().all(|(m, _)| m != "session/fork"), "{out:?}");
        // Stopped: then the copy.
        c.receive(&state("idle", Some("cancelled")));
        let out = sent(&mut c);
        assert_eq!(
            out.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
            ["session/close", "session/fork"]
        );
    }

    #[test]
    fn an_edit_whose_copy_cant_be_made_leaves_it_as_it_was() {
        let mut c = editable();
        c.edit_from("before:u-2", "edited".into(), Vec::new()).unwrap();
        let out = sent(&mut c);
        let fork = out[1].1["id"].as_u64().unwrap();
        c.receive(&json!({ "jsonrpc": "2.0", "id": fork, "error": { "message": "no" } }));
        // The old one opened again; the edit not sent, nothing deleted.
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/resume");
        assert_eq!(out[0].1["params"]["sessionId"], "s1");
        c.receive(&answer(out[0].1["id"].as_u64().unwrap(), json!({})));
        let out = sent(&mut c);
        assert!(out.iter().all(|(m, _)| m != "session/prompt" && m != "session/delete"), "{out:?}");
        assert_eq!(c.session(), Some("s1"));
    }

    /// On v2 at `s1`, steering with messages during a turn if `steers`;
    /// a turn at work.
    fn at_work(steers: bool) -> Conversation {
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        let mut answer_body = json!({ "protocolVersion": 2, "capabilities": { "session": {} } });
        if steers {
            answer_body["_meta"] = json!({ "steering": { "supported": true } });
        }
        c.receive(&answer(1, answer_body));
        sent(&mut c);
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        c.prompt("work".into());
        let id = sent(&mut c)[0].1["id"].as_u64().unwrap();
        c.receive(&state("running", None));
        c.receive(&answer(id, json!({ "messageId": "u-1" })));
        c.events();
        c
    }

    #[test]
    fn a_message_during_a_turn_steers_an_agent_that_steers() {
        let mut c = at_work(true);
        c.prompt("left, not right".into());
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/prompt");
        assert_eq!(out[0].1["params"]["prompt"][0]["text"], "left, not right");
        assert!(quiet(c.events()).iter().all(|e| !matches!(e, Event::Queue(_))));
    }

    #[test]
    fn claude_codes_adapter_steers_though_it_doesnt_say() {
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        let info = json!({ "name": "@agentclientprotocol/claude-agent-acp", "version": "0.117.1" });
        c.receive(&answer(1, json!({ "protocolVersion": 2, "info": info, "capabilities": {} })));
        sent(&mut c);
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        c.prompt("work".into());
        sent(&mut c);
        c.receive(&state("running", None));
        c.prompt("left, not right".into());
        assert_eq!(sent(&mut c)[0].0, "session/prompt");
    }

    #[test]
    fn a_message_held_here_is_sent_now_when_asked() {
        let mut c = at_work(false);
        c.prompt("later".into());
        assert!(sent(&mut c).is_empty());
        let id = match &quiet(c.events())[..] {
            [Event::Queued { .. }, Event::Queue(queue)] => queue[0].id,
            other => panic!("{other:?}"),
        };
        // Sent now, during the turn: the queue empty.
        c.send_now(id).unwrap();
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/prompt");
        assert_eq!(out[0].1["params"]["prompt"][0]["text"], "later");
        assert!(quiet(c.events()).contains(&Event::Queue(Vec::new())));
        assert!(c.send_now(id).is_err());
    }

    #[test]
    fn v1_takes_one_message_at_a_time() {
        let mut c = ready();
        c.prompt("work".into());
        sent(&mut c);
        c.prompt("later".into());
        let id = match &quiet(c.events())[..] {
            [.., Event::Queue(queue)] => queue[0].id,
            other => panic!("{other:?}"),
        };
        assert!(c.send_now(id).is_err());
    }

    #[test]
    fn a_v2_turn_ends_when_idle() {
        let mut c = ready_v2();
        c.prompt("hello".into());
        let id = sent(&mut c)[0].1["id"].as_u64().unwrap();
        // Its state may come before the answer; the answer only says it
        // went in.
        c.receive(&state("running", None));
        c.receive(&answer(id, json!({ "messageId": "u-1" })));
        c.receive(&update(json!({
            "sessionUpdate": "user_message",
            "messageId": "u-1",
            "content": [{ "type": "text", "text": "hello" }],
        })));
        assert_eq!(c.phase(), Phase::Working(true));
        c.receive(&chunk("m1", "hi"));
        c.receive(&state("idle", Some("end_turn")));
        // Said again: no second end.
        c.receive(&state("idle", Some("end_turn")));
        assert_eq!(
            quiet(c.events()),
            [
                Event::PromptSent { text: "hello".into() },
                Event::Chunk { id: Some("m1".into()), text: "hi".into(), new_message: true },
                Event::TurnEnded { reply: "hi".into() },
            ]
        );
        assert_eq!(c.phase(), Phase::Idle);
    }

    #[test]
    fn a_v2_turn_of_its_own_and_its_cancel() {
        let mut c = ready_v2();
        // Speaking while idle isn't a turn by itself in v2: its state says.
        c.receive(&state("running", None));
        assert_eq!(c.phase(), Phase::Working(false));
        c.receive(&chunk("m1", "background done"));
        c.cancel();
        let out = sent(&mut c);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, "session/cancel");
        // Over when its state says so.
        assert_eq!(c.phase(), Phase::Working(false));
        c.receive(&state("idle", Some("cancelled")));
        assert_eq!(
            quiet(c.events()),
            [
                Event::OwnTurn,
                Event::Chunk {
                    id: Some("m1".into()),
                    text: "background done".into(),
                    new_message: true,
                },
                Event::Interrupted { how: "interrupted".into() },
            ]
        );
    }

    #[test]
    fn a_v2_turn_that_fails() {
        let mut c = ready_v2();
        c.prompt("hello".into());
        sent(&mut c);
        c.receive(&update(json!({
            "sessionUpdate": "state_update",
            "state": "idle",
            "stopReason": "error",
            "error": { "code": -32603, "message": "overloaded" },
        })));
        let events = quiet(c.events());
        assert!(events.contains(&Event::Error { what: "Turn".into(), text: "overloaded".into() }));
        assert_eq!(events.last(), Some(&Event::Interrupted { how: "failed".into() }));
    }

    #[test]
    fn a_v2_permission_request_and_one_withdrawn() {
        let mut c = ready_v2();
        c.prompt("edit".into());
        sent(&mut c);
        c.events();
        let request = |id: u64| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                "params": {
                    "sessionId": "s1",
                    "title": "Allow editing?",
                    "subject": { "type": "tool_call", "toolCall": {
                        "toolCallId": format!("t{id}"),
                        "title": "Edit notes.txt",
                        "rawInput": { "file_path": "notes.txt" },
                        "_meta": { "claudeCode": { "toolName": "Edit" } },
                    }},
                    "options": [{ "optionId": "yes", "name": "Yes", "kind": "allow_once" }],
                },
            })
        };
        c.receive(&request(7));
        c.receive(&request(8));
        assert_eq!(
            quiet(c.events())[0],
            Event::Permission {
                id: json!(7),
                title: "Edit notes.txt".into(),
                tool_name: "Edit".into(),
                tool_input: json!({ "file_path": "notes.txt" }),
                options: vec![("yes".into(), "Yes".into(), "allow_once".into())],
                session: None,
                command: None,
            }
        );
        assert_eq!(c.permissions_waiting().len(), 2);
        // The agent withdraws one: gone, unanswered.
        c.receive(&json!({
            "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 7 },
        }));
        assert!(sent(&mut c).is_empty());
        assert!(matches!(&quiet(c.events())[..], [Event::PermissionAnswered { kind: None, .. }]));
        c.decide_waiting("allow_once");
        let out = c.outgoing();
        assert_eq!(out[0]["id"], 8);
        assert_eq!(out[0]["result"]["outcome"]["optionId"], "yes");
        assert!(!c.waits_for_permission());
    }

    #[test]
    fn a_v2_conversation_resumed_with_its_replay() {
        let mut c = Conversation::new(Setup {
            version: 2,
            resume: Some("old".into()),
            mode: Some("plan".into()),
            ..setup()
        });
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({ "protocolVersion": 2 })));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/resume");
        assert_eq!(out[0].1["params"]["replayFrom"], json!({ "type": "start" }));
        c.receive(&update_of(
            "old",
            json!({
                "sessionUpdate": "user_message",
                "messageId": "u1",
                "content": [{ "type": "text", "text": "before" }],
            }),
        ));
        c.receive(&update_of("old", json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": { "type": "text", "text": "said " } })));
        c.receive(&update_of("old", json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": { "type": "text", "text": "before" } })));
        c.receive(&update_of("old", json!({ "sessionUpdate": "replay_complete" })));
        // Its state now: still at work.
        c.receive(&update_of(
            "old",
            json!({ "sessionUpdate": "state_update", "state": "running" }),
        ));
        c.receive(&answer(2, json!({})));
        let out = sent(&mut c);
        assert_eq!(out[0].0, "session/set_config_option");
        assert_eq!(
            out[0].1["params"],
            json!({ "sessionId": "old", "configId": "mode", "type": "id", "value": "plan" })
        );
        let replay = |e: Event| Event::Replay(Box::new(e));
        assert_eq!(
            quiet(c.events()),
            [
                replay(Event::UserText {
                    id: Some("u1".into()),
                    text: "before".into(),
                    new_message: true,
                }),
                replay(Event::Chunk {
                    id: Some("m1".into()),
                    text: "said ".into(),
                    new_message: true,
                }),
                replay(Event::Chunk {
                    id: Some("m1".into()),
                    text: "before".into(),
                    new_message: false,
                }),
                Event::Replayed,
                Event::Ready { session: Some("old".into()), resumed: true },
                Event::OwnTurn,
            ]
        );
    }

    #[test]
    fn a_subagents_own_state_isnt_this_ones() {
        let mut c = ready_v2();
        c.prompt("delegate".into());
        sent(&mut c);
        c.events();
        c.receive(&update(json!({
            "sessionUpdate": "subagent_update",
            "sessionId": "child-1",
            "title": "Test investigator",
        })));
        // The child's own updates: its idle isn't this turn's end.
        c.receive(&json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "child-1", "update": {
                "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
            }},
        }));
        assert_eq!(c.phase(), Phase::Working(true));
        let events = quiet(c.events());
        assert_eq!(
            events[0],
            Event::Subagent {
                session: "child-1".into(),
                title: Some("Test investigator".into()),
                description: None,
                state: None,
                cancel: None,
            }
        );
        // Its own state: its, as a child's event.
        assert_eq!(
            events[1],
            Event::Child {
                session: "child-1".into(),
                event: Box::new(Event::State {
                    state: "idle".into(),
                    stop: Some("end_turn".into())
                }),
            }
        );
    }

    #[test]
    fn a_subagents_own_conversation() {
        let mut c = ready_v2();
        c.prompt("delegate".into());
        sent(&mut c);
        c.events();
        let child = |update: Value| json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "child-1", "update": update } });
        c.receive(&update(json!({
            "sessionUpdate": "subagent_update",
            "sessionId": "child-1",
            "title": "Helper",
            "description": "Looks into it",
            "state": { "state": "running" },
            "capabilities": { "cancel": {} },
        })));
        c.receive(&child(json!({
            "sessionUpdate": "session_message", "messageId": "m0", "senderSessionId": "s1",
            "recipientSessionId": "child-1", "content": [{ "type": "text", "text": "Find out why" }],
        })));
        c.receive(&child(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "ct1", "title": "Read a.rs", "status": "completed",
        })));
        c.receive(&child(json!({
            "sessionUpdate": "agent_message_chunk", "messageId": "cm1", "content": { "type": "text", "text": "found it" },
        })));
        // Not known as a subagent: not this conversation's at all.
        c.receive(&json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "other", "update": {
            "sessionUpdate": "agent_message_chunk", "messageId": "x", "content": { "type": "text", "text": "?" },
        }}}));
        let events = quiet(c.events());
        let inner: Vec<&Event> = events
            .iter()
            .filter_map(|e| match e {
                Event::Child { session, event } if session == "child-1" => Some(event.as_ref()),
                _ => None,
            })
            .collect();
        assert!(
            matches!(inner[0], Event::SessionMessage { text, from: Some(_), .. } if text == "Find out why")
        );
        assert!(matches!(inner[1], Event::Tool { title, .. } if title == "Read a.rs"));
        assert!(matches!(inner[2], Event::Chunk { text, .. } if text == "found it"));
        assert_eq!(events.len(), 4, "{events:?}");
        // Its stop, alone.
        c.cancel_child("child-1");
        assert_eq!(
            sent(&mut c)[0].1,
            json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": "child-1" } })
        );
        assert_eq!(c.phase(), Phase::Working(true));
    }

    #[test]
    fn v1_when_v2_isnt_spoken() {
        // An adapter answering v1 to v2.
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({ "protocolVersion": 1 })));
        assert_eq!(c.version(), 1);
        assert_eq!(sent(&mut c)[0].0, "session/new");
        // One refusing it: asked again, for v1.
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        c.receive(
            &json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32022, "message": "no" } }),
        );
        let out = sent(&mut c);
        assert_eq!(out[0].0, "initialize");
        assert_eq!(out[0].1["params"]["protocolVersion"], 1);
        assert!(quiet(c.events()).is_empty());
    }

    // --- Questions (v2 elicitations) ----------------------------------------

    /// Started on v2, showing questions, on `s1`.
    fn asking() -> Conversation {
        let mut c = Conversation::new(Setup { version: 2, questions: true, ..setup() });
        c.start();
        let out = sent(&mut c);
        assert_eq!(
            out[0].1["params"]["capabilities"]["elicitation"],
            json!({ "form": {}, "url": {} })
        );
        c.receive(&answer(1, json!({ "protocolVersion": 2 })));
        sent(&mut c);
        c.receive(&answer(2, json!({ "sessionId": "s1" })));
        c.events();
        c
    }

    fn elicit(id: u64, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "elicitation/create", "params": params })
    }

    #[test]
    fn a_question_asked_and_answered() {
        use artty_core::conversation::FieldKind;
        let mut c = asking();
        c.receive(&elicit(
            9,
            json!({
                "sessionId": "s1",
                "mode": "form",
                "message": "Which color?",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "question_0": { "type": "string", "title": "Color", "oneOf": [
                            { "const": "red", "title": "Red", "description": "warm" },
                            { "const": "blue", "title": "Blue" },
                        ]},
                        "question_0_custom": { "type": "string", "title": "Other" },
                        "count": { "type": "integer", "title": "How many" },
                        "tags": { "type": "array", "items": { "anyOf": [
                            { "const": "a", "title": "A" }, { "const": "b", "title": "B" },
                        ]}},
                        "sure": { "type": "boolean", "default": true },
                    },
                    "required": ["count"],
                },
            }),
        ));
        let events = quiet(c.events());
        let Event::Question { id, message, fields, url, .. } = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!((id, message.as_str(), url), (&json!(9), "Which color?", &None));
        let kinds: Vec<(&str, bool)> = fields
            .iter()
            .map(|f| {
                let kind = match &f.kind {
                    FieldKind::Choice { multi: false, .. } => "one",
                    FieldKind::Choice { multi: true, .. } => "some",
                    FieldKind::Text { .. } => "text",
                    FieldKind::Number { integer: true, .. } => "integer",
                    FieldKind::Number { .. } => "number",
                    FieldKind::Boolean { .. } => "yes/no",
                };
                (kind, f.required)
            })
            .collect();
        assert_eq!(
            kinds,
            [
                ("one", false),
                ("text", false),
                ("integer", true),
                ("some", false),
                ("yes/no", false)
            ]
        );
        let FieldKind::Choice { options, .. } = &fields[0].kind else { panic!() };
        assert_eq!(options[0], ("red".into(), "Red".into(), Some("warm".into())));
        assert!(c.questions_waiting().len() == 1);

        c.answer(&json!(9), "accept", Some(json!({ "question_0": "red", "count": 2 })));
        let out = c.outgoing();
        assert_eq!(out[0]["id"], 9);
        assert_eq!(
            out[0]["result"],
            json!({ "action": "accept", "content": { "question_0": "red", "count": 2 } })
        );
        assert_eq!(
            quiet(c.events()),
            [Event::QuestionAnswered {
                id: json!(9),
                action: "accept".into(),
                said: "Color: red · How many: 2".into()
            }]
        );
        assert!(c.questions_waiting().is_empty());
    }

    #[test]
    fn forms_that_cant_be_shown_refused() {
        let mut c = asking();
        let schemas = [
            json!({ "type": "object", "properties": {}, "required": ["nothing"] }),
            json!({ "type": "object", "properties": { "x": { "type": "map" } }, "required": ["x"] }),
            json!({ "type": "object", "properties": {
                "x": { "type": "string", "enum": ["a"], "oneOf": [{ "const": "a", "title": "A" }] },
            }}),
        ];
        for (n, schema) in schemas.into_iter().enumerate() {
            let id = 20 + n as u64;
            c.receive(&elicit(id, json!({ "sessionId": "s1", "mode": "form", "message": "?", "requestedSchema": schema })));
            let out = c.outgoing();
            assert_eq!(out[0]["error"]["code"], -32602, "{n}: {out:?}");
        }
        assert!(quiet(c.events()).is_empty());
        // An optional field of a kind not known: left out, the rest shown.
        c.receive(&elicit(30, json!({ "sessionId": "s1", "mode": "form", "message": "?", "requestedSchema": {
            "type": "object", "properties": { "x": { "type": "map" }, "y": { "type": "string" } },
        }})));
        let events = quiet(c.events());
        assert!(matches!(&events[..], [Event::Question { fields, .. }] if fields.len() == 1));
    }

    #[test]
    fn a_question_withdrawn() {
        let mut c = asking();
        c.receive(&elicit(
            9,
            json!({ "sessionId": "s1", "mode": "form", "message": "?", "requestedSchema": {
                "type": "object", "properties": { "y": { "type": "string" } },
            }}),
        ));
        c.events();
        c.receive(&json!({ "jsonrpc": "2.0", "method": "$/cancel_request", "params": { "requestId": 9 } }));
        let out = c.outgoing();
        assert_eq!(out[0]["result"], json!({ "action": "cancel" }));
        assert_eq!(
            quiet(c.events()),
            [Event::QuestionAnswered {
                id: json!(9),
                action: "cancel".into(),
                said: "cancel".into()
            }]
        );
    }

    #[test]
    fn a_page_opened_and_done() {
        let mut c = asking();
        c.receive(&elicit(
            9,
            json!({
                "sessionId": "s1", "mode": "url", "message": "Sign in", "elicitationId": "e1",
                "url": "https://example.com/login",
            }),
        ));
        assert!(matches!(&quiet(c.events())[..], [Event::Question { url: Some(_), .. }]));
        c.answer(&json!(9), "accept", Some(json!({ "ignored": true })));
        assert_eq!(c.outgoing()[0]["result"], json!({ "action": "accept" }));
        c.events();
        c.receive(&json!({ "jsonrpc": "2.0", "method": "elicitation/complete", "params": { "elicitationId": "e1" } }));
        assert_eq!(
            quiet(c.events()),
            [Event::QuestionAnswered {
                id: json!(9),
                action: "completed".into(),
                said: "done".into()
            }]
        );
        // A page not to be trusted isn't one to open.
        c.receive(&elicit(10, json!({ "sessionId": "s1", "mode": "url", "message": "?", "url": "file:///etc/passwd", "elicitationId": "e2" })));
        assert_eq!(c.outgoing()[0]["error"]["code"], -32602);
    }

    #[test]
    fn questions_refused_unless_shown() {
        let mut c = ready_v2();
        c.receive(&elicit(
            9,
            json!({ "sessionId": "s1", "mode": "form", "message": "?", "requestedSchema": {
                "type": "object", "properties": {},
            }}),
        ));
        assert_eq!(c.outgoing()[0]["error"]["code"], -32601);
    }

    // --- Tool calls' content and terminals -------------------------------

    #[test]
    fn a_tool_calls_content_and_its_terminal() {
        use base64::Engine;
        let b64 = |s: &[u8]| base64::engine::general_purpose::STANDARD.encode(s);
        let mut c = ready_v2();
        c.prompt("run".into());
        sent(&mut c);
        c.events();
        c.receive(&update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "cargo test",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": "cargo test" },
            "content": [{ "type": "terminal", "terminalId": "term-1" }],
            "capabilities": { "cancel": {} },
        })));
        c.receive(&update(json!({ "sessionUpdate": "terminal_update", "terminalId": "term-1", "command": "cargo test" })));
        // "한" split across two chunks: put together.
        let han = "한".as_bytes();
        c.receive(&update(json!({ "sessionUpdate": "terminal_output_chunk", "terminalId": "term-1", "data": b64(&[b"ok ", &han[..1]].concat()) })));
        c.receive(&update(json!({ "sessionUpdate": "terminal_output_chunk", "terminalId": "term-1", "data": b64(&han[1..]) })));
        c.receive(&update(json!({ "sessionUpdate": "terminal_update", "terminalId": "term-1", "exitStatus": { "exitCode": 0 } })));
        let events = quiet(c.events());
        assert!(
            matches!(&events[..], [
            Event::Doing(_),
            Event::Terminal { command: Some(_), .. },
            Event::TerminalChunk { text: a, .. },
            Event::TerminalChunk { text: b, .. },
            Event::Terminal { exit: Some(exit), .. },
        ] if a == "ok " && b == "한" && exit == "exit 0"),
            "{events:?}"
        );
        let tools: Vec<Event> =
            c.events().into_iter().filter(|e| matches!(e, Event::Tool { .. })).collect();
        assert!(tools.is_empty());
        // Its stop, alone.
        c.cancel_tool(None, "t1");
        let out = sent(&mut c);
        assert_eq!(out[0].0, "tool_call/cancel");
        assert_eq!(out[0].1["params"], json!({ "sessionId": "s1", "toolCallId": "t1" }));
        c.cancel_terminal(None, "term-1");
        assert_eq!(sent(&mut c)[0].0, "terminal/cancel");
    }

    #[test]
    fn a_tool_calls_diffs() {
        let mut c = ready_v2();
        c.prompt("edit".into());
        c.events();
        c.receive(&update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "Edit a.rs",
            "content": [
                { "type": "diff", "changes": [{ "operation": "modify", "path": "/w/a.rs" }],
                  "patch": { "format": "git_patch", "text": "diff --git /w/a.rs /w/a.rs\n-a\n+b\n" } },
                { "type": "diff", "path": "/w/b.rs", "oldText": "x", "newText": "y" },
                { "type": "content", "content": { "type": "text", "text": "done" } },
            ],
        })));
        let content = c.events().into_iter().find_map(|e| match e {
            Event::Tool { content, .. } => content,
            _ => None,
        });
        assert_eq!(
            content,
            Some(vec![
                Piece::Patch {
                    path: "/w/a.rs".into(),
                    patch: "diff --git /w/a.rs /w/a.rs\n-a\n+b\n".into()
                },
                Piece::Patch {
                    path: "/w/b.rs".into(),
                    patch: "--- /w/b.rs\n+++ /w/b.rs\n-x\n+y\n".into()
                },
                Piece::Text("done".into()),
            ])
        );
    }

    // --- Settings and commands ------------------------------------------------

    #[test]
    fn its_settings_and_commands() {
        use artty_core::conversation::{OptionKind, OptionValue};
        let mut c = Conversation::new(Setup { version: 2, ..setup() });
        c.start();
        sent(&mut c);
        c.receive(&answer(1, json!({ "protocolVersion": 2 })));
        sent(&mut c);
        c.receive(&answer(2, json!({
            "sessionId": "s1",
            "configOptions": [
                { "configId": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "sonnet",
                  "options": [{ "groupId": "g", "name": "Recommended", "options": [
                      { "value": "sonnet", "name": "Sonnet", "description": "Everyday" },
                      { "value": "opus", "name": "Opus" },
                  ]}]},
                { "configId": "fast", "name": "Fast", "category": "speed", "type": "boolean", "currentValue": false },
                { "configId": "weird", "name": "Weird", "type": "_x.custom", "currentValue": 3 },
            ],
            "availableCommands": [{ "type": "command", "name": "review", "description": "Review it", "input": { "type": "text", "hint": "what" } }],
        })));
        let events = quiet(c.events());
        let Some(Event::Options(options)) = events.iter().find(|e| matches!(e, Event::Options(_)))
        else {
            panic!("{events:?}")
        };
        assert_eq!(options.len(), 2, "a kind not known left out");
        assert_eq!(
            options[0].kind,
            OptionKind::Select {
                value: "sonnet".into(),
                values: vec![
                    OptionValue {
                        value: "sonnet".into(),
                        name: "Sonnet".into(),
                        description: Some("Everyday".into()),
                        group: Some("Recommended".into())
                    },
                    OptionValue {
                        value: "opus".into(),
                        name: "Opus".into(),
                        description: None,
                        group: Some("Recommended".into())
                    },
                ],
            }
        );
        let Some(Event::Commands(commands)) =
            events.iter().find(|e| matches!(e, Event::Commands(_)))
        else {
            panic!()
        };
        assert_eq!(
            (commands[0].name.as_str(), commands[0].hint.as_deref()),
            ("review", Some("what"))
        );

        // A boolean, as one.
        c.set("fast", "true");
        let out = sent(&mut c);
        assert_eq!(
            out[0].1["params"],
            json!({ "sessionId": "s1", "configId": "fast", "type": "boolean", "value": true })
        );
        // Its answer: all of them, as they are now.
        let id = out[0].1["id"].as_u64().unwrap();
        c.receive(&answer(
            id,
            json!({ "configOptions": [
                { "configId": "fast", "name": "Fast", "type": "boolean", "currentValue": true },
            ]}),
        ));
        assert!(
            matches!(&quiet(c.events())[..], [Event::Options(o)] if o[0].kind == OptionKind::Boolean { value: true })
        );
        // One it doesn't offer: not sent.
        c.set("model", "opus");
        assert!(sent(&mut c).is_empty());
        // Commands, said again.
        c.receive(&update(
            json!({ "sessionUpdate": "available_commands_update", "availableCommands": [] }),
        ));
        assert_eq!(quiet(c.events()), [Event::Commands(Vec::new())]);
    }

    #[test]
    fn a_subagents_settings_arent_this_ones() {
        let mut c = ready_v2();
        c.receive(&update(
            json!({ "sessionUpdate": "subagent_update", "sessionId": "child-1", "title": "T" }),
        ));
        c.events();
        c.receive(&json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "child-1", "update": {
                "sessionUpdate": "config_option_update",
                "configOptions": [{ "configId": "x", "name": "X", "type": "boolean", "currentValue": true }],
            }},
        }));
        c.receive(&json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "child-1", "update": {
                "sessionUpdate": "available_commands_update", "availableCommands": [],
            }},
        }));
        // (A child's are read-only, and not the parent's.)
        assert!(quiet(c.events()).is_empty());
        assert!(c.options.is_empty());
    }

    #[test]
    fn its_usage_thoughts_compactions_and_background() {
        use artty_core::conversation::{Background, Usage};
        let mut c = ready_v2();
        c.receive(&update(json!({ "sessionUpdate": "usage_update", "used": 10, "size": 100 })));
        c.receive(&update(json!({ "sessionUpdate": "usage_update", "used": 20, "cost": { "amount": 0.5, "currency": "USD" } })));
        c.receive(&update(json!({ "sessionUpdate": "usage_update", "size": null })));
        assert_eq!(
            quiet(c.events()).last(),
            Some(&Event::Usage(Usage {
                used: Some(20),
                size: None,
                cost: Some((0.5, "USD".into()))
            }))
        );
        // A thought said whole, in place of its parts.
        c.receive(&update(json!({ "sessionUpdate": "agent_thought_chunk", "messageId": "th", "content": { "type": "text", "text": "a" } })));
        c.receive(&update(json!({ "sessionUpdate": "agent_thought", "messageId": "th", "content": [{ "type": "text", "text": "all" }] })));
        assert_eq!(
            quiet(c.events()),
            [
                Event::Thought { id: Some("th".into()), text: "a".into(), whole: false },
                Event::Thought { id: Some("th".into()), text: "all".into(), whole: true },
            ]
        );
        // A summary given whole replaces what was streamed.
        c.receive(&update(json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": "k", "content": { "type": "text", "text": "x" } })));
        c.receive(&update(json!({ "sessionUpdate": "compaction_update", "compactionId": "k", "status": "completed", "summary": [{ "type": "text", "text": "kept" }] })));
        assert_eq!(
            quiet(c.events()).last(),
            Some(&Event::Compaction {
                id: "k".into(),
                status: "completed".into(),
                summary: "kept".into()
            })
        );
        // The background list: told when it changes; left out, not known.
        let listed = json!({ "sessionUpdate": "state_update", "state": "idle", "background": [{ "type": "terminal", "terminalId": "t1" }] });
        c.receive(&update(listed.clone()));
        c.receive(&update(listed));
        assert_eq!(
            quiet(c.events()),
            [Event::Background(Some(vec![Background {
                kind: "terminal".into(),
                id: "t1".into()
            }]))]
        );
        c.receive(&update(json!({ "sessionUpdate": "state_update", "state": "idle" })));
        assert_eq!(quiet(c.events()), [Event::Background(None)]);
    }

    #[test]
    fn files_titles_and_signing_in() {
        // A message queued by an older build (its text alone) still reads.
        let queued: VecDeque<Queued> =
            serde_json::from_value(json!(["old", { "text": "new", "files": ["/a.txt"] }])).unwrap();
        assert!(matches!(&queued[0], Queued::Text(t) if t == "old"));
        assert!(
            matches!(&queued[1], Queued::With { files, .. } if files == &["/a.txt".to_owned()])
        );
        // An image to an agent that doesn't take them: a link to it.
        assert_eq!(
            attachment("/x/shot.png", false),
            json!({ "type": "resource_link", "uri": "file:///x/shot.png", "name": "shot.png" })
        );
        // Not told a title it can't be told (no `session.title`).
        let mut c = ready_v2();
        c.set_title("A name");
        assert!(sent(&mut c).is_empty());
        // Ways to sign in: those of a kind not known, left out.
        let methods: Vec<_> = [
            json!({ "methodId": "a", "name": "A", "type": "agent" }),
            json!({ "methodId": "b", "name": "B", "type": "_custom" }),
            json!({ "id": "c", "name": "C" }),
        ]
        .iter()
        .filter_map(sign_in_method)
        .map(|m| m.id)
        .collect();
        assert_eq!(methods, ["a", "c"]);
    }

    #[test]
    fn plans_withdrawn_thoughts_patched_and_variables_kept_safe() {
        let mut c = ready_v2();
        c.receive(&update(json!({ "sessionUpdate": "plan_removed", "planId": "p1" })));
        assert_eq!(quiet(c.events()), [Event::PlanRemoved { id: "p1".into() }]);
        // A thought's patch without its content: nothing told.
        c.receive(&update(json!({ "sessionUpdate": "agent_thought", "messageId": "th" })));
        assert!(quiet(c.events()).is_empty());
        // Variables that change how programs are found or trusted: not set.
        for name in [
            "PATH",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
            "https_proxy",
            "SSL_CERT_FILE",
            "A B",
        ] {
            assert!(!safe_env(name), "{name}");
        }
        assert!(safe_env("ACP_INTERACTIVE_LOGIN"));
        let method = json!({ "methodId": "t", "name": "T", "type": "terminal", "args": ["--login"],
                             "env": [{ "name": "X", "value": "1" }, { "name": "NODE_OPTIONS", "value": "-r x" }] });
        let shown = sign_in_method(&method).unwrap();
        assert_eq!(
            shown.runs.as_deref(),
            Some(
                "--login X=1 NODE_OPTIONS=-r x (not set: it changes how programs are found or trusted)"
            )
        );
    }

    #[test]
    fn quota_keys_and_grandchildren() {
        assert_eq!(
            (window_words("PT5H"), window_words("P7D"), window_words("odd")),
            ("5-hour".into(), "7-day".into(), "odd".into())
        );
        let mut c = ready_v2();
        // Several pools: each meter under its pool's label.
        c.quota(&json!({ "pools": [
            { "label": "Max", "meters": [{ "meterId": "a", "window": "PT5H", "usedPercent": 10 }] },
            { "label": "Extra", "meters": [{ "meterId": "b", "label": "balance", "status": "exceeded" }] },
        ]}));
        let Some(Event::Quota(meters)) = c.events().pop() else { panic!() };
        assert_eq!(
            meters.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            ["Max 5-hour", "Extra balance"]
        );
        // v2: each message keyed; v1: not.
        c.prompt("hi".into());
        let out = sent(&mut c);
        assert!(
            out[0].1["params"]["idempotencyKey"].as_str().is_some_and(|k| k.starts_with("artty-"))
        );
        let mut v1 = ready();
        v1.prompt("hi".into());
        assert!(sent(&mut v1)[0].1["params"].get("idempotencyKey").is_none());
        // A subagent's own subagent: its events within its parent's.
        let mut c = ready_v2();
        c.receive(&update(
            json!({ "sessionUpdate": "subagent_update", "sessionId": "c1", "title": "C" }),
        ));
        let on = |session: &str, update: Value| {
            json!({
                "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": session, "update": update },
            })
        };
        c.receive(&on(
            "c1",
            json!({ "sessionUpdate": "subagent_update", "sessionId": "g1", "title": "G" }),
        ));
        c.events();
        c.receive(&on("g1", json!({ "sessionUpdate": "agent_message", "messageId": "m", "content": [{ "type": "text", "text": "deep" }] })));
        let events = c.events();
        assert!(
            matches!(&events[..], [Event::Child { session, event }]
            if session == "c1" && matches!(&**event, Event::Child { session, .. } if session == "g1")),
            "{events:?}"
        );
    }

    #[test]
    fn cursors_at_messages() {
        let mut c = ready_v2();
        // At a tool call: not shown.
        c.receive(&update(json!({ "sessionUpdate": "cursor_update", "cursorId": "x",
            "capabilities": { "fork": {} }, "anchor": { "type": "tool_call", "toolCallId": "t" } })));
        assert!(quiet(c.events()).is_empty());
        // After a message, no method yet; then fork, then none again.
        c.receive(&update(json!({ "sessionUpdate": "cursor_update", "cursorId": "c",
            "anchor": { "type": "user_message", "messageId": "m", "position": "after" } })));
        c.receive(&update(json!({ "sessionUpdate": "cursor_update", "cursorId": "c", "capabilities": { "fork": {} } })));
        c.receive(&update(
            json!({ "sessionUpdate": "cursor_update", "cursorId": "c", "capabilities": null }),
        ));
        let fork: Vec<bool> = quiet(c.events())
            .into_iter()
            .map(|e| match e {
                Event::Cursor { message, agent: false, before: false, fork, .. }
                    if message == "m" =>
                {
                    fork
                },
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(fork, [false, true, false]);
    }
}
