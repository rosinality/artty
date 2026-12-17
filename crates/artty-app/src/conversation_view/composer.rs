//! Where a message is written: the box (files attached in it), the lists
//! opened over it (commands matching what's typed, a setting's values), and
//! under it the agent's settings, its work in the background and what the
//! conversation uses.

use artty_core::conversation::{Input, Item, Shown, State};

use super::super::compose::{caret_text, selected_text};
use super::super::*;
use super::fs;

impl WindowView {
    /// The files attached to the next message: each, by name, to take off.
    pub(super) fn attachments_row(
        &self,
        pane: PaneId,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let attached = self.conversations.attachments.get(&pane).filter(|a| !a.is_empty())?;
        Some(div().flex().flex_wrap().gap(px(6.)).pb(px(6.)).children(attached.iter().map(
            |path| {
                let name = std::path::Path::new(path)
                    .file_name()
                    .map_or(path.clone(), |n| n.to_string_lossy().into_owned());
                let gone = path.clone();
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .bg(ui(0xffffff0c))
                    .border_1()
                    .border_color(ui(0xffffff1a))
                    .text_size(fs(12.))
                    .child(div().text_color(ui(0xffffff70)).child("📎"))
                    .child(div().text_color(ui(0xffffffd0)).child(name))
                    .child(
                        div()
                            .id(SharedString::from(format!("unattach-{pane}-{path}")))
                            .px(px(2.))
                            .text_color(ui(0xffffff60))
                            .hover(|d| d.text_color(ui(0xffffffd0)))
                            .cursor_pointer()
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(attached) =
                                    this.conversations.attachments.get_mut(&pane)
                                {
                                    attached.retain(|p| *p != gone);
                                }
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    )
            },
        )))
    }

    /// The commands the draft names, to pick (Tab: the first).
    pub(super) fn command_list(
        &self,
        pane: PaneId,
        commands: &[artty_core::conversation::Command],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        div()
            .mx(px(10.))
            .mb(px(4.))
            .p(px(4.))
            .rounded(px(6.))
            .bg(ui(0x1e2430f8))
            .border_1()
            .border_color(ui(0xffffff1a))
            .flex()
            .flex_col()
            .text_size(fs(12.5))
            .children(commands.iter().enumerate().map(|(n, command)| {
                let name = command.name.clone();
                div()
                    .id(SharedString::from(format!("command-{pane}-{}", command.name)))
                    .flex()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(4.))
                    .when(n == 0, |d| d.bg(ui(0xffffff10)))
                    .hover(|d| d.bg(ui(0xffffff14)))
                    .cursor_pointer()
                    .child(
                        div()
                            .flex_none()
                            .text_color(ui(0x8fb4ffff))
                            .child(format!("/{}", command.name)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(ui(0xffffff90))
                            .child(command.description.clone()),
                    )
                    .children(command.hint.clone().map(|hint| {
                        div().flex_none().text_color(ui(0xffffff50)).child(format!("‹{hint}›"))
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let draft = this.conversations.drafts.entry(pane).or_default();
                        draft.text = format!("/{name} ");
                        draft.cursor = draft.text.len();
                        this.focus_pane(pane, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }))
            }))
    }

    /// The agent's settings, as it offers them: a select's value opens its
    /// list, a toggle turns on or off. None: none offered.
    pub(super) fn settings_row(
        &self,
        pane: PaneId,
        shown: &Shown,
        cx: &mut Context<Self>,
    ) -> (Option<gpui::Div>, Option<gpui::Div>) {
        use artty_core::conversation::OptionKind;
        let usage = usage_text(&shown.usage);
        let background = shown.background.clone().unwrap_or_default();
        if shown.options.is_empty()
            && usage.is_none()
            && background.is_empty()
            && shown.account.is_none()
            && shown.quota.is_empty()
        {
            return (None, None);
        }
        let mut options: Vec<&artty_core::conversation::ConfigOption> =
            shown.options.iter().collect();
        options.sort_by_key(|o| setting_order(o.category.as_deref()));
        let open = self.conversations.menu.get(&pane).cloned();
        let chip = |id: String, on: bool| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap(px(4.))
                .px(px(7.))
                .py(px(1.))
                .rounded(px(5.))
                .when(on, |d| d.bg(ui(0x8fb4ff1f)))
                .hover(|d| d.bg(ui(0xffffff12)))
                .cursor_pointer()
                .text_size(fs(11.5))
        };
        // Under the box: its settings at the left, what it uses at the right.
        let mut row =
            div().flex().flex_wrap().items_center().gap(px(2.)).px(px(14.)).pb(px(8.)).pt(px(1.));
        let mut list = None;
        for option in options {
            let config = option.id.clone();
            match &option.kind {
                OptionKind::Select { value, values } => {
                    let shown_value = values
                        .iter()
                        .find(|v| v.value == *value)
                        .map_or(value.as_str(), |v| v.name.as_str());
                    let is_open = open.as_deref() == Some(option.id.as_str());
                    let toggle = config.clone();
                    row = row.child(
                        chip(format!("setting-{pane}-{}", option.id), is_open)
                            .child(div().text_color(ui(0xffffff70)).child(option.name.clone()))
                            .child(div().text_color(ui(0xffffffd0)).child(shown_value.to_owned()))
                            .child(div().text_color(ui(0xffffff50)).child(if is_open {
                                "⌃"
                            } else {
                                "⌄"
                            }))
                            .when_some(option.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.conversations.menu.get(&pane) == Some(&toggle) {
                                    this.conversations.menu.remove(&pane);
                                } else {
                                    this.conversations.menu.insert(pane, toggle.clone());
                                }
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    );
                    if is_open {
                        let mut values_list = div()
                            .mx(px(10.))
                            .mt(px(4.))
                            .p(px(4.))
                            .rounded(px(6.))
                            .bg(ui(0x1e2430f8))
                            .border_1()
                            .border_color(ui(0xffffff1a))
                            .flex()
                            .flex_col()
                            .text_size(fs(12.5));
                        let mut group: Option<&str> = None;
                        for entry in values {
                            if entry.group.as_deref() != group {
                                group = entry.group.as_deref();
                                if let Some(name) = group {
                                    values_list = values_list.child(
                                        div()
                                            .px(px(8.))
                                            .pt(px(4.))
                                            .text_size(fs(11.))
                                            .text_color(ui(0xffffff50))
                                            .child(name.to_owned()),
                                    );
                                }
                            }
                            let current = entry.value == *value;
                            let (config, picked) = (config.clone(), entry.value.clone());
                            values_list = values_list.child(
                                div()
                                    .id(SharedString::from(format!(
                                        "setting-{pane}-{}-{}",
                                        option.id, entry.value
                                    )))
                                    .flex()
                                    .gap(px(8.))
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .hover(|d| d.bg(ui(0xffffff14)))
                                    .cursor_pointer()
                                    .child(
                                        div()
                                            .flex_none()
                                            .w(px(10.))
                                            .text_color(ui(0x8fb4ffff))
                                            .child(if current { "●" } else { "" }),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(ui(0xffffffd8))
                                            .child(entry.name.clone()),
                                    )
                                    .children(entry.description.clone().map(|d| {
                                        div()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_color(ui(0xffffff60))
                                            .child(d)
                                    }))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.conversations.menu.remove(&pane);
                                        let input = Input::SetOption {
                                            id: config.clone(),
                                            value: picked.clone(),
                                        };
                                        crate::app_state::conversation_input(pane, input, cx);
                                        cx.notify();
                                        cx.stop_propagation();
                                    })),
                            );
                        }
                        list = Some(values_list);
                    }
                },
                OptionKind::Boolean { value } => {
                    let to = (!*value).to_string();
                    row = row.child(
                        chip(format!("setting-{pane}-{}", option.id), *value)
                            .child(
                                div()
                                    .text_color(ui(if *value { 0x8fb4ffff } else { 0xffffff50 }))
                                    .child(if *value { "☑" } else { "☐" }),
                            )
                            .child(div().text_color(ui(0xffffffc0)).child(option.name.clone()))
                            .when_some(option.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input =
                                    Input::SetOption { id: config.clone(), value: to.clone() };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            })),
                    );
                },
            }
        }
        // The work going on apart from the turn: how much, and opened, what.
        if !background.is_empty() {
            let is_open = open.as_deref() == Some("\u{0}background");
            row = row.child(
                chip(format!("background-{pane}"), is_open)
                    .child(div().text_color(ui(0x8fb4ffff)).child("◌"))
                    .child(
                        div()
                            .text_color(ui(0xffffffc0))
                            .child(format!("{} in the background", background.len())),
                    )
                    .child(div().text_color(ui(0xffffff50)).child(if is_open {
                        "⌃"
                    } else {
                        "⌄"
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.conversations.menu.get(&pane).map(String::as_str)
                            == Some("\u{0}background")
                        {
                            this.conversations.menu.remove(&pane);
                        } else {
                            this.conversations.menu.insert(pane, "\u{0}background".into());
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
            if is_open {
                list = Some(
                    div()
                        .mx(px(10.))
                        .mt(px(4.))
                        .p(px(4.))
                        .rounded(px(6.))
                        .bg(ui(0x1e2430f8))
                        .border_1()
                        .border_color(ui(0xffffff1a))
                        .flex()
                        .flex_col()
                        .text_size(fs(12.5))
                        .children(background.iter().map(|work| {
                            let (mark, name) = background_name(shown, work);
                            div()
                                .flex()
                                .gap(px(8.))
                                .px(px(8.))
                                .py(px(3.))
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(14.))
                                        .text_color(ui(0xffffff60))
                                        .child(mark),
                                )
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_color(ui(0xffffffd0))
                                        .child(name),
                                )
                        })),
                );
            }
        }
        // At the right: its quota, what the conversation uses, its account.
        let quota = quota_text(&shown.quota);
        let account_open = open.as_deref() == Some("\u{0}account");
        let mut right = div()
            .flex_1()
            .flex()
            .justify_end()
            .items_center()
            .gap(px(10.))
            .text_size(fs(11.5))
            .text_color(ui(0xffffff58))
            .children(quota.into_iter().map(|(text, near)| {
                div().text_color(ui(if near { 0xe0af68ff } else { 0xffffff58 })).child(text)
            }))
            .children(usage);
        if let Some(account) = shown.account.clone() {
            right = right.child(
                chip(format!("account-{pane}"), account_open)
                    .child(div().text_color(ui(0xffffff70)).child("◉"))
                    .child(div().text_color(ui(0xffffffb0)).child(account.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let key = "\u{0}account".to_owned();
                        if this.conversations.menu.get(&pane) == Some(&key) {
                            this.conversations.menu.remove(&pane);
                        } else {
                            this.conversations.menu.insert(pane, key);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
            if account_open {
                // Signing out: every conversation of this agent's on its
                // machine with it, so said, and a second click.
                list = Some(
                    div()
                        .mx(px(10.))
                        .mt(px(4.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(ui(0x1e2430f8))
                        .border_1()
                        .border_color(ui(0xffffff1a))
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .text_size(fs(12.5))
                        .child(div().text_color(ui(0xffffffd0)).child(format!("Signed in as {account}")))
                        .child(div().text_color(ui(0xffffff60)).child(format!(
                            "Signing out signs out every {} on its machine, not only this conversation.",
                            if shown.agent.is_empty() { "agent" } else { &shown.agent }
                        )))
                        .child(
                            div().flex().child(
                                div()
                                    .id(SharedString::from(format!("sign-out-{pane}")))
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(ui(0xf7768e99))
                                    .text_color(ui(0xf7768eff))
                                    .hover(|d| d.bg(ui(0xffffff10)))
                                    .cursor_pointer()
                                    .child("Sign out")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.conversations.menu.remove(&pane);
                                        crate::app_state::conversation_input(pane, Input::SignOut, cx);
                                        cx.notify();
                                        cx.stop_propagation();
                                    })),
                            ),
                        ),
                );
            }
        }
        row = row.child(right);
        (list, Some(row))
    }

    /// Where a message is written, and Stop while it works.
    pub(super) fn conversation_box(
        &self,
        pane: PaneId,
        shown: &Shown,
        typing: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let draft = self.conversations.drafts.get(&pane).cloned().unwrap_or_default();
        let marked =
            if typing { self.marked_text.clone().unwrap_or_default() } else { String::new() };
        let (before, after) = draft.text.split_at(draft.cursor);
        let empty = draft.text.is_empty() && marked.is_empty();
        // (Asked to be signed in to: no turn to stop.)
        let signing_in = shown
            .items
            .iter()
            .any(|(id, item)| id == "sign-in" && matches!(item, Item::SignIn { .. }));
        let working = matches!(shown.state, Some(State::Running | State::NeedsYou)) && !signing_in;
        let commands = command_matches(&draft.text, &shown.commands);
        let (settings_list, settings) = self.settings_row(pane, shown, cx);
        let row = div()
            .flex()
            .flex_none()
            .items_end()
            .gap(px(8.))
            .px(px(10.))
            .pb(px(4.))
            .pt(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(7.))
                    .bg(ui(0xffffff10))
                    .border_1()
                    .border_color(ui(if typing { 0x8fb4ff66 } else { 0xffffff14 }))
                    // Files going with it, then what's written (a long one
                    // scrolls, at the cursor's end).
                    .children(self.attachments_row(pane, cx))
                    .child(
                        div()
                            .id(("conversation-draft", pane as usize))
                            .max_h(px(160.))
                            .overflow_y_scroll()
                            .child(if empty {
                                let draft = shown.state
                                    == Some(artty_core::conversation::State::Draft);
                                let hint = if draft {
                                    "The first message…  ⏎ starts the session · ⇧⏎ new line"
                                        .to_owned()
                                } else {
                                    format!(
                                        "Message {}…  ⏎ sends · ⇧⏎ new line · ⇧⌘V terminal",
                                        if shown.agent.is_empty() { "the agent" } else { &shown.agent }
                                    )
                                };
                                caret_text(hint, typing.then_some(0))
                                    .text_color(ui(0xffffff50))
                                    .truncate()
                            } else {
                                // (What's selected: none while an input method
                                // composes.)
                                let selected =
                                    draft.selection().filter(|_| typing && marked.is_empty());
                                selected_text(
                                    format!("{before}{marked}{after}"),
                                    typing.then_some(before.len() + marked.len()),
                                    selected,
                                )
                            }),
                    ),
            )
            .children(working.then(|| {
                div()
                    .id(("conversation-stop", pane as usize))
                    // A stop sign: a square in a circle, as tall as the box's
                    // line.
                    .flex_none()
                    .size(px(34.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .cursor_pointer()
                    .hover(|b| b.bg(ui(0xf7768e22)))
                    .tooltip(|_, cx| cx.new(|_| Tooltip("Stop the agent (esc)".into())).into())
                    .child(div().size(px(10.)).rounded(px(2.)).bg(ui(0xf7768eff)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.stop_conversation(pane, cx);
                        cx.stop_propagation();
                    }))
            }));
        div()
            .flex()
            .flex_none()
            .flex_col()
            // Lists opened over it: commands matching, a setting's values.
            .children((!commands.is_empty()).then(|| self.command_list(pane, &commands, cx)))
            .children(settings_list)
            .children(self.editing(pane).is_some().then(|| {
                div()
                    .mx(px(10.))
                    .mt(px(6.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(ui(0x8fb4ff1f))
                    .text_size(fs(12.5))
                    .text_color(ui(0xffffffc0))
                    .child("Editing an earlier message: sending it replaces it and everything after it · Esc leaves it as it was")
            }))
            .children(self.queued_rows(pane, shown, cx))
            .child(row)
            .children(settings)
    }

    /// Messages written during the turn, waiting for its end: each to take
    /// back into the box (to change it) or not send.
    fn queued_rows(
        &self,
        pane: PaneId,
        shown: &Shown,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        // (Shown once it's waited: on a near server, it's had at once.)
        let sending: Vec<crate::app_state::Sending> = cx
            .global::<Shared>()
            .sending
            .get(&pane)
            .into_iter()
            .flatten()
            .filter(|s| s.at.elapsed() >= crate::app_state::SENDING_SHOWN_AFTER)
            .cloned()
            .collect();
        if shown.queued.is_empty() && sending.is_empty() {
            return None;
        }
        // Sent, not yet had by its server: being sent, or (no connection)
        // to be when there's one again.
        let connected = crate::app_state::connected(crate::ids::server_of(pane), cx);
        let sending_rows = sending.into_iter().map(move |sending| {
            let first = sending.text.lines().next().unwrap_or_default().to_owned();
            let label = if connected { "Sending…" } else { "Sent when connected" };
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(ui(0xffffff08))
                .text_size(fs(12.5))
                .child(div().flex_none().text_color(ui(0x8fb4ffc0)).child(label))
                .child(
                    div().flex_1().min_w(px(0.)).truncate().text_color(ui(0xffffff90)).child(first),
                )
        });
        let link = |id: String, label: &'static str| {
            div()
                .id(SharedString::from(id))
                .flex_none()
                .px(px(6.))
                .rounded(px(4.))
                .text_color(ui(0xffffff70))
                .hover(|d| d.text_color(ui(0xffffffd0)).bg(ui(0xffffff10)))
                .cursor_pointer()
                .child(label)
        };
        Some(div().flex().flex_col().gap(px(2.)).px(px(10.)).pt(px(6.)).children(sending_rows).children(
            shown.queued.iter().map(|queued| {
                let first = queued.text.lines().next().unwrap_or_default().to_owned();
                let mut more =
                    if queued.text.lines().count() > 1 { " …".to_owned() } else { String::new() };
                match queued.files.len() {
                    0 => {},
                    1 => more.push_str(" · 1 file"),
                    n => more.push_str(&format!(" · {n} files")),
                }
                let (edited, dropped, now) = (queued.clone(), queued.id, queued.id);
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(ui(0xffffff08))
                    .text_size(fs(12.5))
                    .child(div().flex_none().text_color(ui(0xffffff60)).child("After this turn"))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(ui(0xffffffc0))
                            .child(format!("{first}{more}")),
                    )
                    .child(
                        link(format!("queued-now-{pane}-{}", queued.id), "Send now")
                            .tooltip(|_, cx| {
                                let tip = "Now, during this turn: the agent takes it as it works \
                                           (or after the turn, if it holds it)";
                                cx.new(|_| Tooltip(tip.into())).into()
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input = Input::SendNow { id: now };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            })),
                    )
                    .child(
                        link(format!("queued-edit-{pane}-{}", queued.id), "Edit")
                            .tooltip(|_, cx| {
                                let tip = "Back into the box, to change it (↑ with the box empty takes the last)";
                                cx.new(|_| Tooltip(tip.into())).into()
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.take_back_queued(pane, &edited, cx);
                                cx.stop_propagation();
                            })),
                    )
                    .child(
                        link(format!("queued-drop-{pane}-{}", queued.id), "✕")
                            .tooltip(|_, cx| cx.new(|_| Tooltip("Don't send it".into())).into())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input = Input::Unqueue { id: dropped };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            })),
                    )
            }),
        ))
    }
}

/// The commands a draft's start names (`/na…`): those whose name starts so,
/// while no space is typed after it.
pub(super) fn command_matches(
    draft: &str,
    commands: &[artty_core::conversation::Command],
) -> Vec<artty_core::conversation::Command> {
    let Some(typed) = draft.strip_prefix('/').filter(|t| !t.contains(char::is_whitespace)) else {
        return Vec::new();
    };
    commands.iter().filter(|c| c.name.starts_with(typed)).take(8).cloned().collect()
}

/// The agent's quota meters in short (`5-hour 42%`), each with whether
/// it's near its limit (`warning`, `exceeded`, or 80% used).
pub(super) fn quota_text(quota: &[artty_core::conversation::QuotaMeter]) -> Vec<(String, bool)> {
    quota
        .iter()
        .filter_map(|m| {
            let used = m.used_percent?;
            let near = used >= 80. || matches!(m.status.as_deref(), Some("warning" | "exceeded"));
            Some((format!("{} {}%", m.label, used.round() as i64), near))
        })
        .collect()
}

/// What the conversation uses, in short (`53k / 200k context · $0.05`).
pub(super) fn usage_text(usage: &artty_core::conversation::Usage) -> Option<String> {
    let tokens = |n: u64| {
        if n >= 1_000_000 {
            format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M")
        } else if n >= 1_000 {
            format!("{}k", (n + 500) / 1_000)
        } else {
            n.to_string()
        }
    };
    let context = match (usage.used, usage.size) {
        (Some(used), Some(size)) if size > 0 => {
            Some(format!("{} / {} context ({}%)", tokens(used), tokens(size), used * 100 / size))
        },
        (Some(used), _) => Some(format!("{} context", tokens(used))),
        _ => None,
    };
    let cost = usage.cost.as_ref().map(|(amount, unit)| match unit.as_str() {
        "USD" => format!("${amount:.2}"),
        unit => format!("{amount:.2} {unit}"),
    });
    let parts: Vec<String> = context.into_iter().chain(cost).collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// A piece of background work, named by what the conversation shows of it:
/// its tool call's title, its terminal's (the tool call showing it), its
/// subagent's.
pub(super) fn background_name(
    shown: &Shown,
    work: &artty_core::conversation::Background,
) -> (&'static str, String) {
    let tool = |id: &str| {
        shown.items.iter().find_map(|(item, it)| match it {
            Item::Tool { title, .. } if item == id => Some(title.clone()),
            _ => None,
        })
    };
    match work.kind.as_str() {
        "terminal" => {
            let name = shown.items.iter().find_map(|(_, it)| match it {
                Item::Tool { title, content, input, .. }
                    if content.iter().any(|c| matches!(c, artty_core::conversation::ToolContent::Output { terminal, .. } if *terminal == work.id)) =>
                {
                    Some(input.clone().unwrap_or_else(|| title.clone()))
                },
                _ => None,
            });
            ("$", name.unwrap_or_else(|| format!("terminal {}", work.id)))
        },
        "tool_call" => ("⚙", tool(&format!("t:{}", work.id)).unwrap_or_else(|| work.id.clone())),
        "subagent" => ("↳", tool(&format!("s:{}", work.id)).unwrap_or_else(|| work.id.clone())),
        _ => ("·", work.id.clone()),
    }
}

/// Where a setting's shown: by what it's about (the model first).
pub(super) fn setting_order(category: Option<&str>) -> u8 {
    match category {
        Some("model") => 0,
        Some("model_config") => 1,
        Some("thought_level") => 2,
        Some("mode") => 3,
        Some("speed") => 4,
        _ => 5,
    }
}
