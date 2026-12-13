//! What an adapter's messages mean, and what to send it: a conversation's
//! start (new, loaded, or a copy), its turns (sent, the agent's own,
//! interrupted), its tools' use, and its permission requests. No I/O: see
//! the crate's documentation.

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
    pub model: Option<String>,
    /// Its permission mode (`default`, `acceptEdits`, `plan`, ...), else
    /// the agent's own setting.
    pub mode: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Starting the adapter, or its session.
    Starting,
    /// Loading a conversation: the adapter replays it, already shown.
    Loading,
    Idle,
    /// A turn: from a message sent (`true`), or the agent's own (a
    /// background task finished).
    Working(bool),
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
    /// The agent went on by itself (a background task finished).
    OwnTurn,
    /// Some of the agent's message; the first of a new one (`new_message`)
    /// ends the one before.
    Chunk {
        text: String,
        new_message: bool,
    },
    /// What it's doing now (a tool in use).
    Doing(String),
    /// A tool call, new or changed: its id, title, kind (`read`, `edit`,
    /// `execute`, …) and status (`pending`, `in_progress`, `completed`,
    /// `failed`).
    Tool {
        id: String,
        title: String,
        kind: Option<String>,
        status: Option<String>,
    },
    /// A tool's use ended: its name and input (as Claude Code names them),
    /// its title.
    ToolDone {
        name: String,
        input: Value,
        title: String,
        failed: bool,
    },
    /// It asks permission: answered by [`Conversation::decide`] (or
    /// cancelled with the turn).
    Permission {
        id: Value,
        title: String,
        tool_name: String,
        tool_input: Value,
    },
    /// A permission request answered: an option of `kind` (`allow_once`,
    /// ...) or cancelled (`None`); `working`: the turn goes on.
    PermissionAnswered {
        title: String,
        kind: Option<String>,
        working: bool,
    },
    /// The turn ended: its last message.
    TurnEnded {
        reply: String,
    },
    /// The turn ended early: `interrupted`, `failed`, `ended` (the adapter
    /// gone). A permission request waiting goes with it.
    Interrupted {
        how: String,
    },
    /// The conversation's title, as the agent named it.
    Title(String),
}

/// What a request to the adapter was, for its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Asked {
    Initialize,
    NewSession,
    LoadSession,
    Prompt,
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

/// It's all its state: serialized, it carries on in another process (a
/// new server build taking over), what to send and what happened aside
/// (taken by then).
#[derive(Serialize, Deserialize)]
pub struct Conversation {
    setup: Setup,
    session: Option<String>,
    phase: Phase,
    next_id: u64,
    asked: HashMap<u64, Asked>,
    queued: VecDeque<String>,
    /// The turn's last message: its id, its text.
    reply: (Option<String>, String),
    doing: Option<String>,
    /// Tools in use: name, input and title, by call id.
    tools: HashMap<String, (String, Value, String)>,
    permission: Option<Permission>,
    title: Option<String>,
    #[serde(skip)]
    outgoing: Vec<Value>,
    #[serde(skip)]
    events: Vec<Event>,
}

impl Conversation {
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            session: None,
            phase: Phase::Starting,
            next_id: 0,
            asked: HashMap::new(),
            queued: VecDeque::new(),
            reply: (None, String::new()),
            doing: None,
            tools: HashMap::new(),
            permission: None,
            title: None,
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
        self.permission.is_some()
    }

    /// The permission request waiting, as [`Event::Permission`] told it.
    pub fn permission_waiting(&self) -> Option<Event> {
        let p = self.permission.as_ref()?;
        Some(Event::Permission {
            id: p.id.clone(),
            title: p.title.clone(),
            tool_name: p.tool_name.clone(),
            tool_input: p.tool_input.clone(),
        })
    }

    // --- Its start ----------------------------------------------------------

    /// A new adapter is starting: introduce us. (Again after a hand-over
    /// back from the agent's terminal UI: the conversation is loaded.)
    pub fn start(&mut self) {
        self.next_id = 0;
        self.asked.clear();
        self.phase = Phase::Starting;
        let capabilities =
            json!({ "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false });
        self.request(
            "initialize",
            json!({ "protocolVersion": 1, "clientCapabilities": capabilities }),
            Asked::Initialize,
        );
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
        match self.phase {
            Phase::Idle => self.send_prompt(text),
            _ => {
                self.events.push(Event::Queued { text: text.clone() });
                self.queued.push_back(text);
            },
        }
    }

    /// Interrupt the turn (a permission request waiting, cancelled).
    pub fn cancel(&mut self) {
        let Some(session) = self.session.clone() else { return };
        if let Some(permission) = self.permission.take() {
            self.answer_permission(permission, None);
        }
        self.notify("session/cancel", json!({ "sessionId": session }));
        // A turn of the agent's own has no answer to say it's over: over now.
        if self.phase == Phase::Working(false) {
            self.interrupted("interrupted");
        }
    }

    /// Answer the permission request `id` (if it still waits): an option of
    /// `kind` (`allow_once`, `allow_always`, `reject_once`, ...).
    pub fn decide(&mut self, id: &Value, kind: &str) {
        if self.permission.as_ref().is_some_and(|p| &p.id == id) {
            let permission = self.permission.take().unwrap();
            self.answer_permission(permission, Some(kind));
        }
    }

    /// Answer the permission request waiting, whichever it is.
    pub fn decide_waiting(&mut self, kind: &str) {
        if let Some(permission) = self.permission.take() {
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
                self.update(&message["params"]["update"])
            },
            // (Others, as the account's sign-in status: not shown, not kept.)
            _ => {},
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

    fn answer(&mut self, id: &Value, result: Value) {
        self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn refuse(&mut self, id: &Value, message: &str) {
        let error = json!({ "code": -32601, "message": message });
        self.outgoing.push(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
    }

    fn answered(&mut self, asked: Asked, message: &Value) {
        if let Some(error) = message.get("error") {
            let text = error.get("message").and_then(Value::as_str).unwrap_or("failed");
            self.events.push(Event::Error { what: format!("{asked:?}"), text: text.to_owned() });
            match asked {
                Asked::Initialize | Asked::NewSession | Asked::LoadSession => {
                    self.events.push(Event::Failed)
                },
                Asked::Prompt => self.interrupted("failed"),
                Asked::Other => {},
            }
            return;
        }
        let result = &message["result"];
        let cwd = self.setup.cwd.clone();
        match asked {
            Asked::Initialize => {
                if let Some(source) = self.setup.fork.take() {
                    // A copy: the adapter's to make (it copies the
                    // transcript); it starts as a new conversation.
                    self.request(
                        "session/fork",
                        json!({ "sessionId": source, "cwd": cwd, "mcpServers": [] }),
                        Asked::NewSession,
                    );
                    return;
                }
                match self.setup.resume.clone().or(self.session.clone()) {
                    Some(session) => {
                        self.phase = Phase::Loading;
                        self.request(
                            "session/load",
                            json!({ "sessionId": session, "cwd": cwd, "mcpServers": [] }),
                            Asked::LoadSession,
                        );
                    },
                    None => self.request(
                        "session/new",
                        json!({ "cwd": cwd, "mcpServers": [] }),
                        Asked::NewSession,
                    ),
                }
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
                if let (Some(model), Some(session)) = (self.setup.model.clone(), &session) {
                    self.request(
                        "session/set_config_option",
                        json!({ "sessionId": session, "configId": "model", "value": model }),
                        Asked::Other,
                    );
                }
                if let (Some(mode), Some(session)) = (self.setup.mode.clone(), &session) {
                    self.request(
                        "session/set_mode",
                        json!({ "sessionId": session, "modeId": mode }),
                        Asked::Other,
                    );
                }
                self.events.push(Event::Ready { session, resumed: asked == Asked::LoadSession });
                self.next_queued();
            },
            Asked::Prompt => {
                let reason = result.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                if reason == "cancelled" {
                    self.interrupted("interrupted");
                } else {
                    self.turn_ended();
                }
            },
            Asked::Other => {},
        }
    }

    fn requested(&mut self, method: &str, id: Value, params: &Value) {
        if method != "session/request_permission" {
            self.refuse(&id, "not supported by artty acp");
            return;
        }
        let call = &params["toolCall"];
        let call_id = call.get("toolCallId").and_then(Value::as_str).unwrap_or_default();
        let known = self.tools.get(call_id).cloned();
        let tool_name = call
            .pointer("/_meta/claudeCode/toolName")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(known.as_ref().map(|k| k.0.clone()))
            .unwrap_or_else(|| "a tool".to_owned());
        let tool_input = call
            .get("rawInput")
            .cloned()
            .or(known.as_ref().map(|k| k.1.clone()))
            .unwrap_or(Value::Null);
        let title = call
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(known.map(|k| k.2))
            .unwrap_or_else(|| tool_name.clone());
        let options = params.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
        self.permission = Some(Permission {
            id: id.clone(),
            title: title.clone(),
            options,
            tool_name: tool_name.clone(),
            tool_input: tool_input.clone(),
        });
        self.events.push(Event::Permission { id, title, tool_name, tool_input });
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
        self.answer(&permission.id, json!({ "outcome": outcome }));
        self.events.push(Event::PermissionAnswered {
            title: permission.title,
            kind: kind.map(str::to_owned),
            working: matches!(self.phase, Phase::Working(_)),
        });
    }

    fn update(&mut self, update: &Value) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or_default();
        // A conversation loading is replayed: shown already, or before.
        if self.phase == Phase::Loading || self.phase == Phase::Starting {
            return;
        }
        let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
        // The agent at work with no message sent: its own turn.
        if self.phase == Phase::Idle
            && matches!(kind, "agent_message_chunk" | "tool_call" | "agent_thought_chunk")
        {
            self.phase = Phase::Working(false);
            self.reply = (None, String::new());
            self.events.push(Event::OwnTurn);
        }
        match kind {
            "agent_message_chunk" => {
                let chunk = update.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                let id = text("messageId");
                let new_message = id != self.reply.0;
                if new_message {
                    // A new message: the turn's last so far.
                    self.reply = (id, String::new());
                }
                self.reply.1.push_str(chunk);
                self.events.push(Event::Chunk { text: chunk.to_owned(), new_message });
            },
            "tool_call" | "tool_call_update" => {
                let Some(call) = text("toolCallId") else { return };
                let entry = self
                    .tools
                    .entry(call.clone())
                    .or_insert_with(|| (String::new(), Value::Null, String::new()));
                if let Some(name) =
                    update.pointer("/_meta/claudeCode/toolName").and_then(Value::as_str)
                {
                    entry.0 = name.to_owned();
                }
                if let Some(input) = update.get("rawInput").filter(|v| !v.is_null()) {
                    entry.1 = input.clone();
                }
                if let Some(title) = text("title").filter(|t| !t.is_empty()) {
                    entry.2 = title;
                }
                let status = text("status");
                let finished = matches!(status.as_deref(), Some("completed" | "failed"));
                self.events.push(Event::Tool {
                    id: call.clone(),
                    title: entry.2.clone(),
                    kind: text("kind"),
                    status: status.clone(),
                });
                // What it's doing now (a tool's generic title, as
                // "Terminal", comes first: its own, with its input, next).
                let doing = entry.2.clone();
                if !finished
                    && !doing.is_empty()
                    && self.permission.is_none()
                    && self.doing.as_deref() != Some(doing.as_str())
                {
                    self.doing = Some(doing.clone());
                    self.events.push(Event::Doing(doing));
                }
                if finished {
                    self.doing = None;
                    let (name, input, title) = self.tools.remove(&call).unwrap_or_default();
                    let failed = status.as_deref() == Some("failed");
                    self.events.push(Event::ToolDone { name, input, title, failed });
                }
            },
            "session_info_update" => {
                if let Some(title) = text("title") {
                    self.title = Some(title.clone());
                    self.events.push(Event::Title(title));
                }
            },
            // The end of a turn of the agent's own: its cost, once it's done.
            "usage_update"
                if self.phase == Phase::Working(false) && update.get("cost").is_some() =>
            {
                self.turn_ended()
            },
            _ => {},
        }
    }

    // --- Turns ------------------------------------------------------------

    fn send_prompt(&mut self, text: String) {
        let Some(session) = self.session.clone() else { return };
        self.reply = (None, String::new());
        self.phase = Phase::Working(true);
        self.events.push(Event::PromptSent { text: text.clone() });
        let prompt = json!([{ "type": "text", "text": text }]);
        self.request(
            "session/prompt",
            json!({ "sessionId": session, "prompt": prompt }),
            Asked::Prompt,
        );
    }

    fn turn_ended(&mut self) {
        self.doing = None;
        self.phase = Phase::Idle;
        let reply = std::mem::take(&mut self.reply.1);
        self.events.push(Event::TurnEnded { reply });
        self.next_queued();
    }

    fn interrupted(&mut self, how: &str) {
        self.doing = None;
        self.phase = Phase::Idle;
        self.permission = None;
        self.events.push(Event::Interrupted { how: how.to_owned() });
        self.next_queued();
    }

    fn next_queued(&mut self) {
        if let Some(text) = self.queued.pop_front() {
            self.send_prompt(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Its events but tool calls' (told apart by `tools_told`).
    fn quiet(events: Vec<Event>) -> Vec<Event> {
        events.into_iter().filter(|e| !matches!(e, Event::Tool { .. })).collect()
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
                Event::Chunk { text: "one ".into(), new_message: true },
                Event::Chunk { text: "two".into(), new_message: false },
                Event::Chunk { text: "last".into(), new_message: true },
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
        assert_eq!(
            quiet(c.events()),
            [
                Event::PromptSent { text: "first".into() },
                Event::Queued { text: "second".into() },
                Event::TurnEnded { reply: String::new() },
                Event::PromptSent { text: "second".into() },
            ]
        );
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
                Event::Chunk { text: "done in the background".into(), new_message: true },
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
        // The replay isn't news.
        c.receive(&chunk("m1", "said before"));
        c.receive(&answer(2, Value::Null));
        assert_eq!(
            quiet(c.events()),
            [Event::Ready { session: Some("old".into()), resumed: true }]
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
}
