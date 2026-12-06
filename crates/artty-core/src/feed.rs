//! The feed (`artty feed`): what agents on every server say (their
//! threads' entries) in one stream, each tagged with who said it and where;
//! and messages to agents addressed by `@name`.
//!
//! An agent's name is its tab's, if the tab was named (`artty rename`),
//! else its program's and its pane's (`claude-5`): not the title its
//! program keeps changing. Other machines' agents' names end with their
//! server's, after `@` (`claude-5@devpod`), whatever else is in view: a
//! name stays the same agent's however the feed is filtered and whoever
//! comes and goes. This machine's have none.
//!
//! Posts (`artty feed post`) come in among the entries: a source's (a
//! monitor's, a mail watcher's) named by it, the same way (`gpu`,
//! `gpu@devpod`), or an agent's own, by its name. A source isn't an agent:
//! `@name` finds agents only (one named like a source is the agent).

use serde::{Deserialize, Serialize};

use crate::SessionId;
use crate::control::{AgentInfo, ThreadEntry};

/// A thread entry in the feed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    /// The server's name (as in the config's `[[servers]]`); empty for
    /// this machine's.
    pub server: String,
    /// The tab it's from: none, a source's post's (or one whose tab is
    /// gone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab: Option<SessionId>,
    /// Its agent's name, to address it by (`@name`); or its source's.
    pub name: String,
    /// `claude`, `codex`, ... (if it's still there to ask).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(flatten)]
    pub entry: ThreadEntry,
}

/// An agent, as `artty feed agents` lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FeedAgent {
    pub name: String,
    pub server: String,
    #[serde(flatten)]
    pub info: AgentInfo,
}

/// How a message of sources' posts handed to an agent starts: a route's,
/// and posts handed to it one by one (`feed post --to`).
pub const ROUTED: &str = "[artty feed route ";
pub const HANDED: &str = "[artty feed post: ";

/// Whether an agent's prompt is sources' posts handed on (not anyone's
/// words to it).
pub fn handed_on(prompt: &str) -> bool {
    prompt.starts_with(ROUTED) || prompt.starts_with(HANDED)
}

/// A source's name, as its posts are shown (`server`: empty for this
/// machine's).
pub fn source_name(source: &str, server: &str) -> String {
    match server.is_empty() {
        true => slug(source),
        false => format!("{}@{}", slug(source), slug(server)),
    }
}

/// Every agent's name, in `agents`' order (each with its server's name,
/// empty for this machine's).
pub fn names(agents: &[(String, AgentInfo)]) -> Vec<String> {
    let base = |info: &AgentInfo| match info.named.as_deref().map(slug).filter(|s| !s.is_empty()) {
        Some(named) => named,
        None => format!("{}-{}", slug(&info.agent), info.pane),
    };
    let mut names: Vec<String> = agents.iter().map(|(_, info)| base(info)).collect();
    // Two tabs of a server named alike: each with its pane.
    let alike: Vec<bool> = (0..agents.len())
        .map(|i| {
            (0..agents.len()).any(|j| j != i && agents[j].0 == agents[i].0 && names[j] == names[i])
        })
        .collect();
    for (i, alike) in alike.into_iter().enumerate() {
        if alike {
            names[i] = format!("{}-{}", names[i], agents[i].1.pane);
        }
    }
    // Other machines': with their server's.
    for (i, (server, _)) in agents.iter().enumerate() {
        if !server.is_empty() {
            names[i] = format!("{}@{}", names[i], slug(server));
        }
    }
    names
}

/// The agent `name` is: the one named so (`@` and case aside), else the
/// one whose name before its server's is this, if there's only one (so
/// `@eval` is this machine's `eval`, or else the one `eval@...`).
pub fn find(name: &str, names: &[String]) -> Option<usize> {
    let name = name.trim_start_matches('@').to_lowercase();
    if let Some(at) = names.iter().position(|n| *n == name) {
        return Some(at);
    }
    let mut bare = names.iter().enumerate().filter(|(_, n)| n.split('@').next() == Some(&name));
    match (bare.next(), bare.next()) {
        (Some((at, _)), None) => Some(at),
        _ => None,
    }
}

/// Who a message is to (the `@name`s it starts with, lowercased, without
/// their `@`), and the message without them. Names later in the text are
/// the message's own (`compare it with @eval's`).
pub fn addressed(text: &str) -> (Vec<String>, &str) {
    let mut to = Vec::new();
    let mut rest = text.trim_start();
    while let Some(word) = rest.strip_prefix('@') {
        let end = word.find(char::is_whitespace).unwrap_or(word.len());
        let name = word[..end].trim_end_matches([',', ':', ';', '.']);
        if name.is_empty() {
            break;
        }
        to.push(name.to_lowercase());
        rest = word[end..].trim_start();
    }
    (to, rest)
}

/// A name as it's written after `@`: lowercase, letters (any script's),
/// digits, `-` and `_`; anything else a `-`.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() || c == '_' {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::AgentState;

    fn agent(pane: SessionId, named: Option<&str>) -> AgentInfo {
        AgentInfo {
            pane,
            agent: "claude".into(),
            title: "✳ Something it set".into(),
            workspace: String::new(),
            state: AgentState::Idle,
            message: None,
            cwd: None,
            last_ms: None,
            pending: 0,
            unread: 0,
            ask: None,
            session: None,
            parent: None,
            owes: false,
            named: named.map(str::to_owned),
        }
    }

    #[test]
    fn agents_named() {
        let agents = vec![
            (String::new(), agent(3, Some("Training run"))),
            (String::new(), agent(5, None)),
            ("DevPod".to_owned(), agent(5, None)),
            ("DevPod".to_owned(), agent(7, Some("eval"))),
            ("DevPod".to_owned(), agent(8, Some("eval"))),
            ("Big Box".to_owned(), agent(2, Some("Training run"))),
            ("Big Box".to_owned(), agent(4, Some("학습"))),
        ];
        assert_eq!(
            names(&agents),
            [
                "training-run",
                "claude-5",
                "claude-5@devpod",
                "eval-7@devpod",
                "eval-8@devpod",
                "training-run@big-box",
                "학습@big-box",
            ]
        );
    }

    #[test]
    fn sources_named() {
        assert_eq!(source_name("GPU.queue", ""), "gpu-queue");
        assert_eq!(source_name("gmail", "Big Box"), "gmail@big-box");
    }

    #[test]
    fn agents_found() {
        let names: Vec<String> = [
            "training",
            "claude-5",
            "claude-5@devpod",
            "eval@devpod",
            "eval@big-box",
            "lint@devpod",
        ]
        .map(str::to_owned)
        .into();
        assert_eq!(find("@Training", &names), Some(0));
        assert_eq!(find("claude-5", &names), Some(1));
        assert_eq!(find("claude-5@devpod", &names), Some(2));
        // Only one: found without its server's.
        assert_eq!(find("lint", &names), Some(5));
        // Two: not.
        assert_eq!(find("eval", &names), None);
        assert_eq!(find("eval@big-box", &names), Some(4));
        assert_eq!(find("nobody", &names), None);
    }

    #[test]
    fn whom_a_message_is_to() {
        assert_eq!(
            addressed("  @training @Eval, check the new loss curve against @baseline"),
            (vec!["training".into(), "eval".into()], "check the new loss curve against @baseline")
        );
        assert_eq!(
            addressed("@lint@devpod: run it\nagain"),
            (vec!["lint@devpod".into()], "run it\nagain")
        );
        assert_eq!(addressed("no one in particular"), (vec![], "no one in particular"));
        assert_eq!(addressed("@ alone"), (vec![], "@ alone"));
    }
}
