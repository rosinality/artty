//! How things are put in words: a row's title, a path from home, a
//! command's output as a terminal shows it, a patch's size, a state.

use artty_core::conversation::State;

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
