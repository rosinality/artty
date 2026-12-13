//! The coding agents artty starts by name (a new session's choices): each
//! in its terminal UI, or as a conversation (through its Agent Client
//! Protocol adapter, the `acp` setting), and how to install it where it's
//! missing.

use serde::{Deserialize, Serialize};

/// An agent artty knows how to start.
pub struct Kind {
    /// Its name in artty (`artty new --agent ID`; `ID-acp`: its
    /// conversation) and its `acp` setting's key.
    pub id: &'static str,
    /// As people call it.
    pub name: &'static str,
    /// Its terminal UI's program.
    pub program: &'static str,
    /// Ways to install that program, best first: each needs a program
    /// (`curl`, `brew`, `npm`) and is a shell command.
    pub install: &'static [(&'static str, &'static str)],
}

/// The agents a new session offers, in order.
pub const KINDS: &[Kind] = &[
    Kind {
        id: "claude",
        name: "Claude Code",
        program: "claude",
        install: &[("curl", "curl -fsSL https://claude.ai/install.sh | bash")],
    },
    Kind {
        id: "codex",
        name: "Codex",
        program: "codex",
        install: &[("npm", "npm install -g @openai/codex"), ("brew", "brew install --cask codex")],
    },
    Kind {
        id: "agy",
        name: "Antigravity",
        program: "agy",
        install: &[
            ("curl", "curl -fsSL https://antigravity.google/cli/install.sh | bash"),
            ("brew", "brew install --cask antigravity-cli"),
        ],
    },
];

/// Node.js, which adapters started with `npx` need.
const NODE_INSTALL: &[(&str, &str)] = &[("brew", "brew install node")];

/// What an agent offers on a machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub id: String,
    pub name: String,
    /// Its terminal UI is there.
    pub terminal: bool,
    /// Its conversation: `None` if it has no adapter set (`acp`), else
    /// whether what the adapter's command runs is there.
    pub conversation: Option<bool>,
    /// What's missing, as a program's name (`agy`, `npx`), when nothing
    /// can be started yet; and the command that would install it, if
    /// one's known that can run here.
    #[serde(default)]
    pub missing: Option<String>,
    #[serde(default)]
    pub install: Option<String>,
}

/// The program a shell command line runs first (past `VAR=value`s and
/// `env`): `npx -y pkg` → `npx`.
pub fn first_program(command: &str) -> Option<&str> {
    command.split_whitespace().find(|word| !word.contains('=') && *word != "env")
}

/// What each agent offers, `found` saying whether a program is there, and
/// `adapters` the `acp` setting.
pub fn offers(
    adapters: &std::collections::BTreeMap<String, String>,
    found: impl Fn(&str) -> bool,
) -> Vec<Offer> {
    let install = |ways: &[(&str, &str)]| {
        ways.iter().find(|(needs, _)| found(needs)).map(|(_, command)| (*command).to_owned())
    };
    KINDS
        .iter()
        .map(|kind| {
            let terminal = found(kind.program);
            let adapter = adapters.get(kind.id).map(|command| first_program(command));
            let conversation = adapter.map(|program| program.is_some_and(&found));
            let startable = terminal || conversation == Some(true);
            let program = kind.program.to_owned();
            let (missing, how) = if startable {
                (None, None)
            } else if let Some(command) = install(kind.install) {
                (Some(program), Some(command))
            } else if adapter == Some(Some("npx"))
                && let Some(command) = install(NODE_INSTALL)
            {
                // No way to its terminal UI here, but npx is all its
                // adapter needs: Node.js's.
                (Some("npx".to_owned()), Some(command))
            } else {
                (Some(program), None)
            };
            Offer {
                id: kind.id.to_owned(),
                name: kind.name.to_owned(),
                terminal,
                conversation,
                missing,
                install: how,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn what_runs_first() {
        assert_eq!(first_program("npx -y @x/y@1"), Some("npx"));
        assert_eq!(first_program("ARTTY_BIN=/a python3 /b.py"), Some("python3"));
        assert_eq!(first_program("env A=1 agy acp"), Some("agy"));
        assert_eq!(first_program("  "), None);
    }

    #[test]
    fn each_as_it_can_be_started_here() {
        let adapters = BTreeMap::from([("claude".to_owned(), "npx -y adapter".to_owned())]);
        let on = |names: &'static [&'static str]| move |p: &str| names.contains(&p);
        let by = |offers: Vec<Offer>, id: &str| offers.into_iter().find(|o| o.id == id).unwrap();
        // Node and curl, no agents: Claude Code's conversation; Codex
        // missing, with no way here (no npm, no brew); Antigravity by curl.
        let offers = offers(&adapters, on(&["npx", "curl"]));
        let claude = by(offers.clone(), "claude");
        assert_eq!(
            (claude.terminal, claude.conversation, claude.missing),
            (false, Some(true), None)
        );
        let codex = by(offers.clone(), "codex");
        assert_eq!(
            (codex.conversation, codex.missing.as_deref(), codex.install),
            (None, Some("codex"), None)
        );
        let agy = by(offers, "agy");
        assert_eq!(agy.missing.as_deref(), Some("agy"));
        assert!(agy.install.unwrap().starts_with("curl -fsSL https://antigravity.google/"));
        // Nothing but brew: Claude Code needs Node.js (its adapter's npx)
        // when its own install can't run here.
        let claude = by(super::offers(&adapters, on(&["brew"])), "claude");
        assert_eq!(claude.missing.as_deref(), Some("npx"));
        assert_eq!(claude.install.as_deref(), Some("brew install node"));
        // Codex's terminal UI there: started in it.
        let codex = by(super::offers(&adapters, on(&["codex"])), "codex");
        assert_eq!((codex.terminal, codex.missing), (true, None));
    }
}
