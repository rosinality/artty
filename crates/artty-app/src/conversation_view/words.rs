//! How things are put in words: a row's title, a path from home, a
//! command's output as a terminal shows it, a patch's size, a state.

use artty_core::conversation::{Item, State, ToolContent, ToolStatus, Turn};

/// A URL's host, as it's shown before it's opened.
pub(super) fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// A conversation's state, as a word and its color.
pub(super) fn state_mark(state: Option<&State>) -> (String, u32) {
    match state {
        Some(State::Running) => ("working…".into(), 0x8fb4ffff),
        Some(State::NeedsYou) => ("needs you".into(), 0xe0af68ff),
        Some(State::Idle { stop: Some(stop) }) if stop == "end_turn" => ("done".into(), 0x9ece6aff),
        Some(State::Idle { stop: Some(stop) }) => match stop.as_str() {
            "max_tokens" => ("stopped: its reply hit its length limit".into(), 0xe0af68ff),
            "max_turn_requests" => ("stopped: the turn hit its limit of steps".into(), 0xe0af68ff),
            "refusal" => ("it declined to go on".into(), 0xe0af68ff),
            "cancelled" | "interrupted" => ("stopped".into(), 0xffffff70),
            "error" | "failed" => ("failed".into(), 0xf7768eff),
            other => (other.to_owned(), 0xffffff70),
        },
        Some(State::Idle { stop: None }) => (String::new(), 0xffffff70),
        Some(State::Starting) => ("starting…".into(), 0xffffff70),
        Some(State::Unknown | State::Draft) | None => (String::new(), 0xffffff70),
    }
}

/// A length of time, shortly: "12s", "2m 13s", "1h 5m".
pub(super) fn took(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// The last turn, beside the conversation's state: how long it's been at
/// work, or how long it took and when it ended (`clock` for the time;
/// `now` in Unix milliseconds).
pub(super) fn turn_words(
    turn: Option<Turn>,
    state: Option<&State>,
    now: u64,
    clock: impl Fn(u64) -> String,
) -> Option<String> {
    let turn = turn?;
    match (state?, turn.ended) {
        (State::Running | State::NeedsYou, None) => Some(took(now.saturating_sub(turn.started))),
        (State::Idle { .. }, Some(ended)) => {
            Some(format!("{} · {}", took(ended.saturating_sub(turn.started)), clock(ended)))
        },
        _ => None,
    }
}

/// A tool call's row: its title (a path in it from the home folder), and
/// what it was given beside it (its first line), unless the title says it.
pub(super) fn row_words(title: &str, input: Option<&str>) -> (String, Option<String>) {
    let first = input.map(|i| i.lines().next().unwrap_or_default().trim().to_owned());
    match first.filter(|i| !i.is_empty()) {
        Some(input) if title.contains(input.as_str()) => {
            (title.replacen(input.as_str(), &short_home(&input), 1), None)
        },
        Some(input) if title.is_empty() => (short_home(&input), None),
        Some(input) => (title.to_owned(), Some(short_home(&input))),
        None => (title.to_owned(), None),
    }
}

/// A patch's size: lines added, removed (its headers not counted).
pub(super) fn patch_size(patch: &str) -> (usize, usize) {
    patch.lines().fold((0, 0), |(a, r), line| {
        if line.starts_with("+++") || line.starts_with("---") {
            (a, r)
        } else if line.starts_with('+') {
            (a + 1, r)
        } else if line.starts_with('-') {
            (a, r + 1)
        } else {
            (a, r)
        }
    })
}

/// A terminal's output as plain text: its escape sequences left out, and
/// each line as a terminal would end up showing it (what a carriage return
/// went back over, gone: a progress bar's last state).
pub(super) fn plain_output(output: &str) -> String {
    let mut plain = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.next() {
                // CSI: to its final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                },
                // OSC: to BEL or ST.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                            if c == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                },
                _ => {},
            },
            c if c.is_control() && c != '\n' && c != '\r' && c != '\t' => {},
            c => plain.push(c),
        }
    }
    plain
        .split('\n')
        .map(|line| line.trim_end_matches('\r').rsplit('\r').next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A path as it's shown: from the home folder (`~`) if it's in it.
pub(super) fn short_home(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path.starts_with(&format!("{home}/")) => {
            format!("~{}", &path[home.len()..])
        },
        _ => path.to_owned(),
    }
}

/// The agent's mode after the one it's in (⇧Tab): its mode setting's id,
/// and the next value, round to the first.
pub(super) fn next_mode(
    options: &[artty_core::conversation::ConfigOption],
) -> Option<(String, String)> {
    use artty_core::conversation::OptionKind;
    options.iter().find_map(|option| match &option.kind {
        OptionKind::Select { value, values }
            if option.category.as_deref() == Some("mode") && !values.is_empty() =>
        {
            // (Not to one that skips asking: that's picked, never passed
            // through.)
            let cycle: Vec<&str> = values
                .iter()
                .map(|v| v.value.as_str())
                .filter(|v| *v != "bypassPermissions" || *v == value.as_str())
                .collect();
            let at = cycle.iter().position(|v| *v == value.as_str()).unwrap_or(0);
            let next = cycle[(at + 1) % cycle.len()];
            (next != value.as_str()).then(|| (option.id.clone(), next.to_owned()))
        },
        _ => None,
    })
}

/// Whether a tool call folds into a run of them: one that's ended and
/// whose row says little alone (a read, a search, a command, …); not an
/// edit (its diff is shown), a subagent, or one at work.
fn folds(item: &Item) -> bool {
    match item {
        Item::Tool { kind, status, content, child, .. } => {
            child.is_none()
                && matches!(status, ToolStatus::Done | ToolStatus::Failed | ToolStatus::Cancelled)
                && !matches!(
                    kind.as_deref(),
                    Some("edit" | "delete" | "move" | "subagent" | "switch_mode")
                )
                && !content.iter().any(|c| matches!(c, ToolContent::Patch { .. }))
        },
        _ => false,
    }
}

/// The run of tool calls `at` is in, shown as one row ("Ran 3 shell
/// commands, read 2 files"): two or more that fold, one after another
/// (the agent's reasoning between them in it too, not at its ends).
pub(super) fn tool_run<T>(items: &[(T, Item)], at: usize) -> Option<std::ops::Range<usize>> {
    let joins = |i: usize| folds(&items[i].1) || matches!(items[i].1, Item::Thought { .. });
    if at >= items.len() || !joins(at) {
        return None;
    }
    let (mut start, mut end) = (at, at + 1);
    while start > 0 && joins(start - 1) {
        start -= 1;
    }
    while end < items.len() && joins(end) {
        end += 1;
    }
    // (Reasoning at its ends: shown as it is.)
    while start < end && !folds(&items[start].1) {
        start += 1;
    }
    while end > start && !folds(&items[end - 1].1) {
        end -= 1;
    }
    let tools = (start..end).filter(|&i| folds(&items[i].1)).count();
    (tools >= 2 && (start..end).contains(&at)).then_some(start..end)
}

/// A run's row: what its calls did, in the order they first came ("Ran 3
/// shell commands, read 2 files"), and how many failed.
pub(super) fn run_words<T>(run: &[(T, Item)]) -> (String, usize) {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut failed = 0;
    for (_, item) in run {
        let Item::Tool { kind, status, content, .. } = item else { continue };
        // (A command that exited other than 0: failed, whatever its status.)
        let exited_badly = content
            .iter()
            .any(|c| matches!(c, ToolContent::Output { exit: Some(exit), .. } if exit != "exit 0"));
        if *status == ToolStatus::Failed || exited_badly {
            failed += 1;
        }
        let kind = kind
            .as_deref()
            .filter(|k| matches!(*k, "execute" | "read" | "search" | "fetch"))
            .unwrap_or("other");
        match counts.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((kind, 1)),
        }
    }
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let parts: Vec<String> = counts
        .iter()
        .map(|&(kind, n)| match kind {
            "execute" => format!("ran {}", plural(n, "shell command", "shell commands")),
            "read" => format!("read {}", plural(n, "file", "files")),
            "search" => format!("searched for {}", plural(n, "pattern", "patterns")),
            "fetch" => format!("fetched {}", plural(n, "page", "pages")),
            _ => format!("used {}", plural(n, "tool", "tools")),
        })
        .collect();
    let mut words = parts.join(", ");
    if let Some(first) = words.get(..1) {
        words = first.to_uppercase() + &words[1..];
    }
    (words, failed)
}

/// A patch's lines as shown (git's headers left out: its path is said
/// once, above it).
pub(super) fn patch_lines(patch: &str) -> Vec<&str> {
    patch
        .lines()
        .filter(|l| {
            !(l.starts_with("diff --git")
                || l.starts_with("--- ")
                || l.starts_with("+++ ")
                || l.starts_with("index "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_as_shown() {
        let output =
            "\x1b[1;32mok\x1b[0m line\r\nprogress 10%\rprogress 100%\n\x1b]0;title\x07done\n";
        assert_eq!(plain_output(output), "ok line\nprogress 100%\ndone\n");
    }

    #[test]
    fn a_rows_words() {
        let home = std::env::var("HOME").unwrap();
        let path = format!("{home}/x/a.rs");
        // A path the title says: shortened there, not said again.
        assert_eq!(row_words(&format!("Edit {path}"), Some(&path)), ("Edit ~/x/a.rs".into(), None));
        // A command that is its title: once.
        assert_eq!(row_words("make all", Some("make all")), ("make all".into(), None));
        // Else beside it, its first line.
        assert_eq!(row_words("Search", Some("foo\nbar")), ("Search".into(), Some("foo".into())));
    }

    fn tool(kind: &str, status: ToolStatus) -> (String, Item) {
        (
            kind.into(),
            Item::Tool {
                title: kind.into(),
                kind: Some(kind.into()),
                status,
                content: Vec::new(),
                child: None,
                input: None,
                cancel: false,
                locations: Vec::new(),
            },
        )
    }

    #[test]
    fn calls_one_after_another_shown_as_one_row() {
        use ToolStatus::*;
        let thought = || ("t".to_owned(), Item::Thought { text: "hm".into() });
        let said = || ("a".to_owned(), Item::Agent { text: "so".into() });
        let items = vec![
            thought(),
            tool("execute", Done),
            thought(),
            tool("read", Failed),
            tool("execute", Done),
            thought(),
            said(),
            tool("read", Done),
            tool("edit", Done),
            tool("read", Done),
            tool("execute", Done),
            tool("execute", Running),
        ];
        // Reasoning between them in it, not before or after.
        assert_eq!(tool_run(&items, 0), None);
        assert_eq!(tool_run(&items, 1), Some(1..5));
        assert_eq!(tool_run(&items, 2), Some(1..5));
        assert_eq!(tool_run(&items, 5), None);
        // One alone; an edit and one at work not in one.
        assert_eq!(tool_run(&items, 7), None);
        assert_eq!(tool_run(&items, 8), None);
        assert_eq!(tool_run(&items, 9), Some(9..11));
        assert_eq!(tool_run(&items, 11), None);
        assert_eq!(run_words(&items[1..5]), ("Ran 2 shell commands, read 1 file".into(), 1));
        // A command that exited badly: failed.
        let mut exited = tool("execute", Done);
        if let Item::Tool { content, .. } = &mut exited.1 {
            content.push(ToolContent::Output {
                exit: Some("exit 1".into()),
                terminal: "t".into(),
                text: String::new(),
            });
        }
        assert_eq!(run_words(&[exited, tool("execute", Done)]).1, 1);
        let others = vec![tool("search", Done), tool("mcp", Done), tool("fetch", Done)];
        assert_eq!(
            run_words(&others),
            ("Searched for 1 pattern, used 1 tool, fetched 1 page".into(), 0)
        );
    }

    #[test]
    fn a_turns_times() {
        let clock = |ms: u64| format!("at {}", ms / 1000);
        let running = Turn { started: 1_000, ended: None };
        let words = |turn, state: &State, now| turn_words(Some(turn), Some(state), now, clock);
        // At work: for how long.
        assert_eq!(words(running, &State::Running, 13_500), Some("12s".into()));
        // Ended: how long it took, and when.
        let ended = Turn { started: 1_000, ended: Some(134_000) };
        let idle = State::Idle { stop: Some("end_turn".into()) };
        assert_eq!(words(ended, &idle, 999_999), Some("2m 13s · at 134".into()));
        assert_eq!(took(3_900_000), "1h 5m");
        // Nothing to say: no turn, or starting.
        assert_eq!(turn_words(None, Some(&idle), 0, clock), None);
        assert_eq!(words(running, &State::Starting, 0), None);
    }

    #[test]
    fn a_patchs_size() {
        assert_eq!(patch_size("--- a\n+++ a\n@@ -1 +1 @@\n-x\n+y\n+z\n"), (2, 1));
    }

    #[test]
    fn the_next_mode() {
        use artty_core::conversation::{ConfigOption, OptionKind, OptionValue};
        let value = |v: &str| OptionValue {
            value: v.into(),
            name: v.into(),
            description: None,
            group: None,
        };
        let mode = |now: &str| ConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            description: None,
            category: Some("mode".into()),
            kind: OptionKind::Select {
                value: now.into(),
                values: vec![value("default"), value("plan")],
            },
        };
        assert_eq!(next_mode(&[mode("default")]), Some(("mode".into(), "plan".into())));
        assert_eq!(next_mode(&[mode("plan")]), Some(("mode".into(), "default".into())));
        assert_eq!(next_mode(&[]), None);
        // Never on to the mode that skips asking.
        let mut claude = mode("plan");
        if let OptionKind::Select { values, .. } = &mut claude.kind {
            values.push(value("bypassPermissions"));
        }
        assert_eq!(next_mode(&[claude]), Some(("mode".into(), "default".into())));
    }
}
