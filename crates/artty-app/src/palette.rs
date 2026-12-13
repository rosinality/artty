//! The palette, as in IDEs: ⌘P goes anywhere — every pane on every server,
//! by its title, workspace, folder, program or agent (one out of sight is
//! brought into view) — and ⌘⇧P (or `>` first) runs any command, with its
//! keys shown. Matching is fuzzy (see `fuzzy`).
//!
//! It also picks where a message from a thread goes ("Send to…"): another
//! agent (an ask, saying where it's from), or a copy of the conversation it
//! came from, given what's typed as its task.
//!
//! And what a new session starts (⌥⌘T): a terminal, or an agent (Claude
//! Code, Codex, Antigravity) as a conversation or in its terminal UI, as it
//! can be on the focused pane's machine; one missing there, its install.

use std::collections::HashSet;

use gpui::Action;

use super::*;

/// The most rows shown.
const SHOWN: usize = 50;

pub(super) struct Palette {
    query: String,
    places: Vec<Place>,
    commands: Vec<Command>,
    selected: usize,
    sending: Option<Sending>,
    /// Sending, the agent chosen: a note is typed for it.
    chosen: Chosen,
    /// A pane's command, once it ends, handed to an agent (`artty when`):
    /// which, and whether only if it fails; a new agent chosen for it.
    watching: Option<Watching>,
    new_chosen: bool,
    /// A new session being chosen.
    starting: Option<Starting>,
}

/// A new session's choices: on which machine, and what can be started
/// there (none yet: still being asked; an error: it couldn't be).
pub(super) struct Starting {
    server: ServerId,
    offers: Result<Option<Vec<artty_core::launch::Offer>>, String>,
}

pub(super) struct Watching {
    pane: PaneId,
    failed: bool,
    title: String,
}

/// A message from an agent's thread, to send on.
pub(super) struct Sending {
    /// The agent whose thread it's from (none: a past conversation's), its
    /// machine, its title, and its conversation's id (a copy of it can be
    /// started).
    pub from: Option<PaneId>,
    pub server: ServerId,
    pub title: String,
    pub session: Option<String>,
    pub text: String,
}

/// The agent a message goes to, once chosen (its pane, its title): what's
/// typed then is a note to go with it.
type Chosen = Option<(PaneId, String)>;

/// A pane to go to.
struct Place {
    pane: PaneId,
    icon: String,
    title: String,
    detail: String,
    /// What a query is matched against.
    text: String,
    /// Shown in this window now.
    here: bool,
    attention: bool,
    /// An agent runs in it.
    agent: bool,
}

struct Command {
    action: Box<dyn Action>,
    name: String,
    keys: String,
}

/// What a row is.
enum Row<'a> {
    Place(&'a Place),
    Command(&'a Command),
    /// A copy of the conversation a message is sent from.
    Copy,
    /// The agent chosen: send to it (with the note typed).
    Note,
    /// A new agent, to hand a command's end to.
    NewAgent,
    /// A new session: a terminal.
    Terminal,
    /// A new session: an agent.
    Start(&'a artty_core::launch::Offer),
    /// A new session: what's there still being asked, or why it couldn't be.
    Looking(String),
}

/// "artty::ToggleFiles" as "Toggle Files".
fn command_name(action: &str) -> String {
    let name = action.rsplit("::").next().unwrap_or(action);
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if i > 0 && c.is_uppercase() {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

impl Palette {
    fn commanding(&self) -> bool {
        self.sending.is_none() && self.query.starts_with('>')
    }

    /// The rows matching the query, best first.
    fn rows(&self) -> Vec<Row<'_>> {
        if let Some(starting) = &self.starting {
            let query = self.query.trim();
            let matches = |name: &str| crate::fuzzy::score(query, name).is_some();
            let mut rows = Vec::new();
            if matches("Terminal") {
                rows.push(Row::Terminal);
            }
            match &starting.offers {
                Ok(Some(offers)) => {
                    rows.extend(offers.iter().filter(|o| matches(&o.name)).map(Row::Start))
                },
                Ok(None) => rows.push(Row::Looking("Looking for agents…".into())),
                Err(err) => rows.push(Row::Looking(format!("Couldn't ask for agents: {err}"))),
            }
            return rows;
        }
        if self.chosen.is_some() || self.new_chosen {
            return vec![Row::Note];
        }
        if self.commanding() {
            let query = self.query[1..].trim();
            let mut scored: Vec<(i32, &Command)> = self
                .commands
                .iter()
                .filter_map(|c| Some((crate::fuzzy::score(query, &c.name)?, c)))
                .collect();
            if !query.is_empty() {
                scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
            }
            return scored.into_iter().take(SHOWN).map(|(_, c)| Row::Command(c)).collect();
        }
        let query = self.query.trim();
        let mut scored: Vec<(i32, &Place)> = self
            .places
            .iter()
            .filter_map(|p| Some((crate::fuzzy::score(query, &p.text)?, p)))
            .collect();
        if query.is_empty() {
            // Nothing typed: what needs you, then this window's, then the rest.
            scored.sort_by_key(|(_, p)| (!p.attention, !p.here));
        } else {
            scored.sort_by_key(|(score, p)| (std::cmp::Reverse(*score), !p.here));
        }
        let mut rows: Vec<Row> =
            scored.into_iter().take(SHOWN).map(|(_, p)| Row::Place(p)).collect();
        if self.sending.as_ref().is_some_and(|s| s.session.is_some()) {
            rows.push(Row::Copy);
        }
        if self.watching.is_some() {
            rows.push(Row::NewAgent);
        }
        rows
    }
}

/// What an agent is given, sent on from another's thread: where from, and
/// how to ask there for more.
fn sent(sending: &Sending, note: &str) -> String {
    let (title, text) = (&sending.title, sending.text.trim());
    // The user's own word first, if any.
    let note = match note.trim() {
        "" => String::new(),
        note => format!("{note}\n\n"),
    };
    let mut out = note
        + &match sending.from.map(ids::local_id) {
            Some(from) => format!(
                "From {title} (pane {from}), sent on by the user:\n\n{text}\n\n(To ask it more: \
             `artty ask --tab {from} \"...\"`"
            ),
            None => format!(
                "From a past conversation, {title}, sent on by the user:\n\n{text}\n\n(It's over"
            ),
        };
    if let Some(session) = &sending.session {
        out.push_str(&format!(
            "; to ask a copy of its conversation, which leaves it as it is: `artty new \
             --background --agent claude --fork {session} --task \"...\"`"
        ));
    }
    out.push_str(".)");
    out
}

impl WindowView {
    /// ⌘P (`commands`: ⌘⇧P, starting at `>`).
    pub(super) fn open_palette(
        &mut self,
        commanding: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.renaming.is_some() {
            self.finish_rename(true, cx);
        }
        self.picker = None;
        let places = self.palette_places(cx);
        let mut commands: Vec<Command> = window
            .available_actions(cx)
            .into_iter()
            .filter(|action| {
                action.name().starts_with("artty::") && action.name() != "artty::SendText"
            })
            .map(|action| {
                let keys = window
                    .highest_precedence_binding_for_action(action.as_ref())
                    .map(|binding| binding.keystrokes().iter().map(|k| k.to_string()).collect())
                    .unwrap_or_default();
                Command { name: command_name(action.name()), action, keys }
            })
            .collect();
        commands.sort_by(|a, b| a.name.cmp(&b.name));
        commands.dedup_by(|a, b| a.name == b.name);
        self.marked_text = None;
        self.palette = Some(Palette {
            query: if commanding { ">".to_owned() } else { String::new() },
            places,
            commands,
            selected: 0,
            sending: None,
            chosen: None,
            watching: None,
            new_chosen: false,
            starting: None,
        });
        cx.notify();
    }

    /// "Send to…": the palette, listing the agents `sending` can go to (on
    /// its machine: an ask is), and a copy of its conversation.
    pub(super) fn open_send(&mut self, sending: Sending, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.finish_rename(true, cx);
        }
        self.picker = None;
        let places = self
            .palette_places(cx)
            .into_iter()
            // (Nothing to send: only a copy.)
            .filter(|p| {
                p.agent
                    && Some(p.pane) != sending.from
                    && ids::server_of(p.pane) == sending.server
                    && !sending.text.trim().is_empty()
            })
            .collect();
        self.marked_text = None;
        self.palette = Some(Palette {
            query: String::new(),
            places,
            commands: Vec::new(),
            selected: 0,
            sending: Some(sending),
            chosen: None,
            watching: None,
            new_chosen: false,
            starting: None,
        });
        cx.notify();
    }

    /// "When This Finishes…": the palette, listing the agents the command
    /// in `pane` can go to once it ends (`failed`: only if it fails), on its
    /// machine, and a new one.
    pub(super) fn open_when(&mut self, pane: PaneId, failed: bool, cx: &mut Context<Self>) {
        if self.renaming.is_some() {
            self.finish_rename(true, cx);
        }
        self.picker = None;
        let server = ids::server_of(pane);
        let places: Vec<Place> = self
            .palette_places(cx)
            .into_iter()
            .filter(|p| p.agent && p.pane != pane && ids::server_of(p.pane) == server)
            .collect();
        let title = self.pane_state(pane, cx).map(|s| s.info.title.clone()).unwrap_or_default();
        self.marked_text = None;
        self.palette = Some(Palette {
            query: String::new(),
            places,
            commands: Vec::new(),
            selected: 0,
            sending: None,
            chosen: None,
            watching: Some(Watching { pane, failed, title }),
            new_chosen: false,
            starting: None,
        });
        cx.notify();
    }

    /// The agent chosen for a command's end (or, chosen, the note typed:
    /// set).
    fn choose_when(&mut self, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_mut() else { return };
        match palette.rows().get(palette.selected) {
            Some(Row::Place(place)) => {
                palette.chosen = Some((place.pane, place.title.clone()));
            },
            Some(Row::NewAgent) => palette.new_chosen = true,
            Some(Row::Note) => return self.set_when(cx),
            _ => return,
        }
        palette.query.clear();
        palette.selected = 0;
        cx.notify();
    }

    fn set_when(&mut self, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.take() else { return };
        let Some(watching) = palette.watching else { return };
        let to = match &palette.chosen {
            Some((_, title)) => title.clone(),
            None => "a new agent".to_owned(),
        };
        let note = palette.query.trim().to_owned();
        let request = Request::When {
            tab: ids::local_id(watching.pane),
            failed: watching.failed,
            every: false,
            ask: palette.chosen.as_ref().map(|(p, _)| ids::local_id(*p)),
            agent: palette.new_chosen.then(|| "claude".to_owned()),
            note: Some(note).filter(|n| !n.is_empty()),
        };
        let answer = app_state::control_on(ids::server_of(watching.pane), request, cx);
        let on = if watching.failed { "If it fails" } else { "When it finishes" };
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Response::Error { message }) => {
                        this.show_toast(format!("Not set: {message}"), cx)
                    },
                    Err(_) => this.show_toast("Not set: no answer from its server", cx),
                    Ok(_) => this.show_toast(format!("{on}, {to} gets it"), cx),
                }
                this.refresh_known(cx);
            });
        })
        .detach();
        cx.notify();
    }

    /// Every pane, as the palette lists them.
    fn palette_places(&self, cx: &mut Context<Self>) -> Vec<Place> {
        let here: HashSet<PaneId> = self.tabs.iter().flat_map(|t| t.root.panes()).collect();
        let names: HashMap<ServerId, String> =
            app_state::servers(cx).into_iter().map(|(id, name, _)| (id, name)).collect();
        let several = names.len() > 1;
        let home = std::env::var("HOME").ok();
        let mut places: Vec<Place> = cx
            .global::<Shared>()
            .panes
            .iter()
            .map(|(&pane, state)| {
                let info = &state.info;
                let server = ids::server_of(pane);
                let cwd = info.cwd.as_ref().map(|cwd| {
                    let cwd = cwd.display().to_string();
                    match home.as_deref().filter(|_| server == LOCAL) {
                        Some(home) if cwd.starts_with(home) => format!("~{}", &cwd[home.len()..]),
                        _ => cwd,
                    }
                });
                let mut detail: Vec<String> = Vec::new();
                if several {
                    detail.extend(names.get(&server).cloned());
                }
                detail.extend(info.workspace_name.clone());
                detail.extend(cwd);
                if let Some(agent) = &state.agent {
                    detail.push(agent.clone());
                } else if let Some(process) = &info.process {
                    detail.push(process.clone());
                }
                let detail = detail.join(" · ");
                Place {
                    pane,
                    icon: state.icon.clone(),
                    text: format!("{} {detail}", info.title),
                    title: info.title.clone(),
                    detail,
                    here: here.contains(&pane),
                    attention: matches!(state.icon.as_str(), "waiting" | "attention")
                        || info.needs_attention,
                    agent: state.agent.is_some(),
                }
            })
            .collect();
        places.sort_by_key(|p| p.pane);
        places
    }

    pub(super) fn palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(palette) = self.palette.as_mut() else { return };
        let count = palette.rows().len();
        match event.keystroke.key.as_str() {
            "escape" => self.palette = None,
            // (A new session's agent: ⌥↩ in its terminal UI.)
            "enter" if palette.starting.is_some() => {
                cx.stop_propagation();
                return self.choose_start(event.keystroke.modifiers.alt, cx);
            },
            "enter" => return self.choose_palette(window, cx),
            "up" => palette.selected = palette.selected.saturating_sub(1),
            "down" => palette.selected = (palette.selected + 1).min(count.saturating_sub(1)),
            // (A note empty: back to choosing the agent.)
            "backspace"
                if (palette.chosen.is_some() || palette.new_chosen) && palette.query.is_empty() =>
            {
                palette.chosen = None;
                palette.new_chosen = false;
                palette.selected = 0;
            },
            "backspace" => {
                palette.query.pop();
                palette.selected = 0;
            },
            // Text arrives through the input handler.
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn palette_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(palette) = self.palette.as_mut() {
            palette.query.push_str(text);
            palette.selected = 0;
            cx.notify();
        }
    }

    fn choose_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.as_ref().is_some_and(|p| p.starting.is_some()) {
            return self.choose_start(false, cx);
        }
        if self.palette.as_ref().is_some_and(|p| p.sending.is_some()) {
            return self.choose_send(cx);
        }
        if self.palette.as_ref().is_some_and(|p| p.watching.is_some()) {
            return self.choose_when(cx);
        }
        let Some(palette) = self.palette.take() else { return };
        cx.notify();
        match palette.rows().get(palette.selected) {
            Some(Row::Command(command)) => {
                let action = command.action.boxed_clone();
                // After this: the action may need this view.
                window.defer(cx, move |window, cx| window.dispatch_action(action, cx));
            },
            Some(Row::Place(place)) if place.here => self.focus_pane(place.pane, cx),
            // Out of sight: its server brings it into view (and its window
            // forward).
            Some(Row::Place(place)) => {
                let server = ids::server_of(place.pane);
                let request = Request::Focus { tab: ids::local_id(place.pane) };
                // (Sent now; no need of the answer.)
                drop(app_state::control_on(server, request, cx));
            },
            Some(
                Row::Copy
                | Row::Note
                | Row::NewAgent
                | Row::Terminal
                | Row::Start(_)
                | Row::Looking(_),
            )
            | None => {},
        }
    }

    /// The message sent to the agent chosen, or a copy of its conversation
    /// started with the task typed.
    fn choose_send(&mut self, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_ref() else { return };
        let Some(sending) = palette.sending.as_ref() else { return };
        let server = sending.server;
        let from = sending.from.map(ids::local_id);
        let task = palette.query.trim().to_owned();
        let (request, to) = match palette.rows().get(palette.selected) {
            // The agent chosen: now a note for it, if any (Enter sends).
            Some(Row::Place(place)) => {
                let chosen = Some((place.pane, place.title.clone()));
                if let Some(palette) = self.palette.as_mut() {
                    palette.chosen = chosen;
                    palette.query.clear();
                    palette.selected = 0;
                }
                return cx.notify();
            },
            Some(Row::Note) => {
                let Some((pane, title)) = palette.chosen.clone() else { return };
                let ask = Request::Ask {
                    tab: ids::local_id(pane),
                    text: sent(sending, &task),
                    raw: false,
                    wait: false,
                    timeout_secs: None,
                    thread: from,
                    back: false,
                    auto: false,
                };
                (ask, title)
            },
            Some(Row::Copy) if task.is_empty() => {
                return self.show_toast("Type the copy's task first", cx);
            },
            Some(Row::Copy) => (
                Request::New {
                    cwd: None,
                    command: vec!["claude".into()],
                    title: None,
                    focus: false,
                    split: None,
                    target: None,
                    workspace: None,
                    worktree: None,
                    task: Some(task),
                    thread: from,
                    back: false,
                    fork: sending.session.clone(),
                },
                format!("a copy of {}", sending.title),
            ),
            _ => return,
        };
        self.palette = None;
        cx.notify();
        let answer = app_state::control_on(server, request, cx);
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Response::Error { message }) => {
                        this.show_toast(format!("Not sent: {message}"), cx)
                    },
                    Err(_) => this.show_toast("Not sent: no answer from its server", cx),
                    Ok(Response::Started { id, .. }) | Ok(Response::Tab { id }) => {
                        this.show_toast(format!("Started {to}"), cx);
                        // Shown (once listed: the next refresh).
                        this.select_agent(ids::tag(server, id), cx);
                    },
                    Ok(_) => this.show_toast(format!("Sent to {to}"), cx),
                }
                this.refresh_agents(cx);
            });
        })
        .detach();
    }

    pub(super) fn palette_overlay(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let palette = self.palette.as_ref()?;
        let rows = palette.rows();
        let marked = self.marked_text.as_deref().unwrap_or_default();
        let items: Vec<gpui::AnyElement> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let (_icon, title, detail, here) = match row {
                    Row::Place(p) => (p.icon.as_str(), p.title.clone(), p.detail.clone(), p.here),
                    Row::Command(c) => ("", c.name.clone(), c.keys.clone(), true),
                    Row::Note => {
                        let to = match &palette.chosen {
                            Some((_, title)) => title.clone(),
                            None => "a new agent".to_owned(),
                        };
                        let detail = match palette.query.trim() {
                            "" => "no note".to_owned(),
                            note => format!("with: {note}"),
                        };
                        let what =
                            if palette.watching.is_some() { "Hand it to" } else { "Send to" };
                        ("", format!("{what} {to}"), detail, true)
                    },
                    Row::NewAgent => (
                        "",
                        "A new agent".to_owned(),
                        "Claude Code, started with it, in that tab's folder".to_owned(),
                        true,
                    ),
                    Row::Terminal => ("", "Terminal".to_owned(), "A shell  ⌘T".to_owned(), true),
                    Row::Start(offer) => {
                        let (detail, ready) = start_detail(offer);
                        ("", offer.name.clone(), detail, ready)
                    },
                    Row::Looking(text) => ("", text.clone(), String::new(), false),
                    Row::Copy => {
                        let from = palette.sending.as_ref().map_or("", |s| s.title.as_str());
                        let detail = match palette.query.trim() {
                            "" => "type its task: the conversation comes with it".to_owned(),
                            task => format!("task: {task}"),
                        };
                        ("", format!("A copy of {from}"), detail, true)
                    },
                };
                let place_pane = match &row {
                    Row::Place(place) => Some(place.pane),
                    _ => None,
                };
                // A new session's: its program's icon.
                let start_icon = match &row {
                    Row::Terminal => Some("shell"),
                    Row::Start(offer) => {
                        Some(crate::program_icons::program_icon(Some(&offer.id), None))
                    },
                    _ => None,
                };
                div()
                    .id(("palette-item", i))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(30.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .when(i == palette.selected, |d| d.bg(ui(0x8fb4ff2e)))
                    .when(i != palette.selected, |d| d.hover(|d| d.bg(ui(0xffffff10))))
                    // A pane: its program's icon, as in the sidebar.
                    .when_some(place_pane, |d, pane| d.child(self.icon_cell(self.pane_state(pane, cx))))
                    .when_some(start_icon, |d, icon| {
                        let ink = crate::program_icons::color(icon, crate::chrome::light());
                        d.child(
                            div()
                                .flex_none()
                                .w(px(16.))
                                .children(Self::ui_icon(icon, ink << 8 | 0xff, 14.)),
                        )
                    })
                    .child(
                        Self::one_line(title).flex_shrink_0().max_w(px(260.)).text_color(if here {
                            ui(0xffffffee)
                        } else {
                            ui(0xffffffb0)
                        }),
                    )
                    .child(
                        Self::one_line(detail)
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.5))
                            .text_color(ui(0xffffff80))
                            .when(matches!(row, Row::Command(_)), |d| d.flex().justify_end()),
                    )
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                        if let Some(palette) = this.palette.as_mut() {
                            palette.selected = i;
                        }
                        if this.palette.as_ref().is_some_and(|p| p.starting.is_some()) {
                            return this.choose_start(event.modifiers().alt, cx);
                        }
                        this.choose_palette(window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        let empty = items.is_empty();
        let watched = palette.watching.as_ref().map(|w| {
            let on = if w.failed { "fails" } else { "finishes" };
            format!("When “{}” {on}, hand it to… (an agent, or a new one)", w.title)
        });
        let note_for = match (&palette.chosen, palette.new_chosen, &palette.watching) {
            (_, _, Some(_)) if palette.chosen.is_some() || palette.new_chosen => Some(
                "A note to go with it, if you like (↩ sets it · ⌫ back to the agents)".to_owned(),
            ),
            (Some((_, title)), _, None) => {
                Some(format!("A note for {title}, if you like (↩ sends · ⌫ back to the agents)"))
            },
            _ => watched,
        };
        let hint = if palette.starting.is_some() {
            "New session… (↩ starts · ⌥↩ an agent in its terminal UI)"
        } else if let Some(hint) = note_for.as_deref() {
            hint
        } else if palette.sending.as_ref().is_some_and(|s| s.text.trim().is_empty()) {
            "What should the copy do? (Enter starts it)"
        } else if palette.sending.is_some() {
            "Send to an agent… (or type a task for a copy)"
        } else if palette.commanding() {
            "Run a command…"
        } else {
            "Go to a pane: title, workspace, folder, program… (> for commands)"
        };
        let panel = div()
            .id("palette")
            .absolute()
            .top(px(48.))
            .left_0()
            .right_0()
            .mx_auto()
            .w(px(600.))
            .max_h(px(480.))
            .occlude()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(6.))
            .rounded(px(10.))
            .bg(ui(0x262a33f8))
            .border_1()
            .border_color(ui(0xffffff26))
            .shadow_lg()
            .text_size(px(13.))
            .child(
                div()
                    .px(px(10.))
                    .py(px(7.))
                    .mb(px(4.))
                    .rounded(px(6.))
                    .bg(ui(0x0000004d))
                    .text_color(if palette.query.is_empty() && marked.is_empty() {
                        ui(0xffffff60)
                    } else {
                        ui(0xffffffee)
                    })
                    .child(if palette.query.is_empty() && marked.is_empty() {
                        hint.to_owned()
                    } else {
                        format!("{}{marked}▏", palette.query)
                    }),
            )
            .when_some(
                palette.sending.as_ref().filter(|s| !s.text.trim().is_empty()),
                |d, sending| {
                    let text: String =
                        sending.text.split_whitespace().collect::<Vec<_>>().join(" ");
                    let text = match text.char_indices().nth(160) {
                        Some((at, _)) => format!("{}…", &text[..at]),
                        None => text,
                    };
                    d.child(
                        Self::one_line(format!("From {}: {text}", sending.title))
                            .px(px(10.))
                            .pb(px(4.))
                            .text_size(px(11.5))
                            .text_color(ui(0xffffff80)),
                    )
                },
            )
            .child(
                div()
                    .id("palette-rows")
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .overflow_y_scroll()
                    .children(items),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .px(px(10.))
                        .py(px(6.))
                        .text_color(ui(0xffffff70))
                        .child("Nothing matches"),
                )
            });
        let backdrop =
            div().id("palette-backdrop").absolute().top_0().left_0().size_full().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.palette = None;
                    cx.notify();
                }),
            );
        Some(div().absolute().top_0().left_0().size_full().child(backdrop).child(panel))
    }
}

/// A new session's agent, said: how it starts here (and whether it can).
fn start_detail(offer: &artty_core::launch::Offer) -> (String, bool) {
    match (offer.conversation, offer.terminal, &offer.install) {
        (Some(true), true, _) => ("A conversation  ·  ⌥↩ its terminal UI".to_owned(), true),
        (Some(true), false, _) => ("A conversation".to_owned(), true),
        (_, true, _) => ("In its terminal UI".to_owned(), true),
        (_, false, Some(install)) => {
            (format!("Not installed  ·  ↩ installs it, once you say so: {install}"), false)
        },
        (_, false, None) => {
            let missing = offer.missing.as_deref().unwrap_or("it");
            (format!("Not installed here ({missing}), and no installer for this machine"), false)
        },
    }
}

/// A shell command line installing `name` by `command`: shown first, run
/// only once the user says so.
pub(super) fn install_argv(name: &str, command: &str) -> Vec<String> {
    const SCRIPT: &str = r#"printf '\nTo install %s, artty would run:\n\n    %s\n\nRun it now? [y/N] ' "$1" "$2"
read answer
case "$answer" in
  [yY]*) sh -c "$2" && printf '\n%s is installed: start it from New Session (⌥⌘T).\n' "$1" ;;
  *) echo "Not run." ;;
esac"#;
    ["sh", "-c", SCRIPT, "sh", name, command].map(str::to_owned).to_vec()
}

impl WindowView {
    /// New Session (⌥⌘T): the palette, choosing what a new tab starts, on
    /// the focused pane's machine (asked what's there).
    pub(super) fn open_new_session(&mut self, cx: &mut Context<Self>) {
        // A new session's tab, where its server makes them.
        if self.open_draft(cx) {
            return;
        }
        if self.renaming.is_some() {
            self.finish_rename(true, cx);
        }
        self.picker = None;
        self.marked_text = None;
        let server = self.focused_id().map_or(LOCAL, ids::server_of);
        self.palette = Some(Palette {
            query: String::new(),
            places: Vec::new(),
            commands: Vec::new(),
            selected: 0,
            sending: None,
            chosen: None,
            watching: None,
            new_chosen: false,
            starting: Some(Starting { server, offers: Ok(None) }),
        });
        let answer = app_state::control_on(server, Request::Startable, cx);
        cx.spawn(async move |this, cx| {
            let offers = match answer.await {
                Ok(Response::Startable { agents }) => Ok(Some(agents)),
                Ok(Response::Error { message }) => Err(message),
                Ok(_) => Err("its server is older: restart it".to_owned()),
                Err(err) => Err(err.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                let last = this.last_started.clone();
                let Some(palette) = this.palette.as_mut() else { return };
                let Some(starting) = palette.starting.as_mut().filter(|s| s.server == server)
                else {
                    return;
                };
                starting.offers = offers;
                // The agent last started, chosen again.
                let again = last.and_then(|last| {
                    palette.rows().iter().position(|r| matches!(r, Row::Start(o) if o.id == last))
                });
                if let Some(at) = again.filter(|_| palette.query.is_empty()) {
                    palette.selected = at;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The new session chosen, started (`terminal_ui`: an agent in its
    /// terminal UI, though it has a conversation); or, missing, installed.
    fn choose_start(&mut self, terminal_ui: bool, cx: &mut Context<Self>) {
        let Some(palette) = self.palette.as_ref() else { return };
        let Some(server) = palette.starting.as_ref().map(|s| s.server) else { return };
        let offer = match palette.rows().get(palette.selected) {
            Some(Row::Terminal) => None,
            Some(Row::Start(offer)) => Some((*offer).clone()),
            _ => return,
        };
        self.palette = None;
        cx.notify();
        let Some(window) = self.window_on(server) else { return };
        let Some(offer) = offer else {
            let spec = PaneSpec::default();
            return self.send(ClientMessage::NewTab { window, workspace: None, spec }, cx);
        };
        let program = artty_core::launch::KINDS
            .iter()
            .find(|k| k.id == offer.id)
            .map_or_else(|| offer.id.clone(), |k| k.program.to_owned());
        let running = |argv| ClientMessage::NewTabRunning { window, workspace: None, argv };
        if offer.conversation == Some(true) && !(terminal_ui && offer.terminal) {
            self.last_started = Some(offer.id.clone());
            let command = Some(vec![format!("{}-acp", offer.id)]);
            let spec = PaneSpec { command, ..Default::default() };
            self.send(ClientMessage::NewTab { window, workspace: None, spec }, cx);
        } else if offer.terminal {
            self.last_started = Some(offer.id.clone());
            self.send(running(vec![program]), cx);
        } else if let Some(install) = &offer.install {
            self.send(running(install_argv(&offer.name, install)), cx);
        } else {
            let missing = offer.missing.as_deref().unwrap_or(&program);
            let message = format!(
                "{} isn't installed there ({missing}), and artty knows no installer for that machine",
                offer.name
            );
            self.show_toast(message, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_sent_says_where_from() {
        let mut sending = super::Sending {
            from: Some(7),
            server: 0,
            title: "parser".into(),
            session: Some("abc-1".into()),
            text: "  the method  ".into(),
        };
        let text = super::sent(&sending, "");
        assert!(text.starts_with("From parser (pane 7), sent on by the user:\n\nthe method\n\n"));
        assert!(text.contains("artty ask --tab 7"), "{text}");
        assert!(text.contains("--fork abc-1"), "{text}");
        sending.session = None;
        assert!(!super::sent(&sending, "").contains("--fork"));
        // A note goes first.
        let noted = super::sent(&sending, "  Use this for the lexer.  ");
        assert!(noted.starts_with("Use this for the lexer.\n\nFrom parser (pane 7)"), "{noted}");
        sending.from = None;
        assert!(super::sent(&sending, "").starts_with("From a past conversation, parser,"));
    }

    #[test]
    fn command_names_read_as_words() {
        assert_eq!(super::command_name("artty::ToggleFiles"), "Toggle Files");
        assert_eq!(super::command_name("artty::NewTab"), "New Tab");
    }
}
