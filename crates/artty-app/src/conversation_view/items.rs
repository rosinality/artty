//! The conversation's items: the user's and agent's messages, thoughts,
//! tool calls (with their diffs and output), subagents (their own
//! conversations, opened from their rows), plans, notices, compactions,
//! permission requests, and signing in.

use std::rc::Rc;

use artty_core::conversation::{Input, Item, Shown, ToolStatus};

use super::super::*;
use super::fs;
use super::words::*;

impl WindowView {
    pub(super) fn conversation_items(
        &self,
        pane: PaneId,
        shown: &Shown,
        list: gpui::ListState,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // A new session's tab: its choices, till it starts.
        if shown.state == Some(artty_core::conversation::State::Draft) {
            return self.draft_view(pane, shown, cx);
        }
        if shown.items.is_empty() {
            return div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(self.empty_view(shown))
                .into_any_element();
        }
        // Only what's in view drawn: each row as it comes into it.
        let rows = cx.processor(move |this, at: usize, _, cx| {
            let Some(shown) = cx.global::<Shared>().conversations.get(&pane).cloned() else {
                return div().into_any_element();
            };
            let row = div().px(this.conversation_padding()).pt(px(10.));
            match shown.items.get(at) {
                // (In a closed run of tool calls: nothing, its row says it.)
                Some(_) => match this.conversation_row(pane, &shown.items, at, "", &shown, cx) {
                    Some(item) => row.child(item).into_any_element(),
                    None => div().into_any_element(),
                },
                // Last, its state.
                // (And the last turn's times: how long it's been at work,
                // or how long it took and when it ended.)
                None => {
                    let (mark, color) = state_mark(shown.state.as_ref());
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as u64);
                    let times = turn_words(shown.turn, shown.state.as_ref(), now, |ms| {
                        agents_view::when(ms, now)
                    });
                    row.pb(px(10.))
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .text_size(fs(12.))
                                .child(div().text_color(ui(color)).child(mark.clone()))
                                .children(times.map(|times| {
                                    let times =
                                        if mark.is_empty() { times } else { format!("· {times}") };
                                    div().text_color(ui(0xffffff50)).child(times)
                                })),
                        )
                        .into_any_element()
                },
            }
        });
        let scrollbar = self.conversation_scrollbar(pane, list.clone(), cx);
        div()
            .relative()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(
                gpui::list(list, move |at, window, cx| rows(at, window, cx)).flex_1().min_h(px(0.)),
            )
            .child(scrollbar)
            .into_any_element()
    }

    /// Nothing said yet: the agent starting, or ready, and how it's used.
    fn empty_view(&self, shown: &Shown) -> gpui::Div {
        let agent =
            if shown.agent.is_empty() { "the agent".to_owned() } else { shown.agent.clone() };
        let starting =
            matches!(shown.state, None | Some(artty_core::conversation::State::Starting));
        let line = |text: String| div().text_size(fs(12.5)).text_color(ui(0xffffff60)).child(text);
        let view = div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .py(px(40.))
            .child(div().text_size(fs(15.)).text_color(ui(0xffffffc0)).child(if starting {
                format!("Starting {agent}…")
            } else {
                format!("{agent} is ready")
            }));
        if starting {
            return view.child(line("Its adapter is setting up the conversation.".into()));
        }
        let commands = match shown.commands.len() {
            0 => String::new(),
            1 => ", / its command".into(),
            n => format!(", / lists its {n} commands"),
        };
        view.child(line(format!("Write below: ⏎ sends it, ⇧⏎ starts a new line{commands}."))).child(
            line(
                "Drop files or paste an image to send them with it; ⇧⌘V shows its terminal.".into(),
            ),
        )
    }

    /// Item `at` of `items` as its row (its id after `prefix`: a
    /// subagent's, in the pane's conversation `root`): a run of tool calls
    /// one after another as one row, its calls under it once it's opened;
    /// nothing for one in a run that's closed.
    pub(super) fn conversation_row(
        &self,
        pane: PaneId,
        items: &[(String, Item)],
        at: usize,
        prefix: &str,
        root: &Shown,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (id, item) = &items[at];
        let id = format!("{prefix}{id}");
        let Some(run) = tool_run(items, at) else {
            return Some(self.conversation_item(pane, &id, item, root, cx));
        };
        let key = (pane, format!("run:{prefix}{}", items[run.start].0));
        let open = self.conversations.toggled.contains(&key);
        if at != run.start && !open {
            return None;
        }
        let own = open
            .then(|| div().pl(px(20.)).child(self.conversation_item(pane, &id, item, root, cx)));
        if at != run.start {
            return own.map(IntoElement::into_any_element);
        }
        let (words, failed) = run_words(&items[run.clone()]);
        // (The pane's own list: the run's rows measured again.)
        let rows = prefix.is_empty().then_some(run.start + 1..run.end);
        let head = div()
            .id(SharedString::from(format!("run-{pane}-{prefix}{}", items[run.start].0)))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(fs(12.5))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|r| r.bg(ui(0xffffff08)))
            .child(
                div()
                    .flex_none()
                    .text_color(ui(if failed > 0 { 0xe0af68ff } else { 0x9ece6aff }))
                    .child("⏺"),
            )
            .child(div().flex_1().min_w(px(0.)).truncate().text_color(ui(0xffffffb0)).child(words))
            .children((failed > 0).then(|| {
                div()
                    .flex_none()
                    .text_size(fs(11.5))
                    .text_color(ui(0xf7768eff))
                    .child(format!("{failed} failed"))
            }))
            .child(div().flex_none().text_color(ui(0xffffff50)).child(if open {
                "⌄"
            } else {
                "›"
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                if let (Some(rows), Some(list)) =
                    (rows.clone(), this.conversations.lists.get_mut(&pane))
                {
                    list.measure_again(rows);
                }
                cx.notify();
                cx.stop_propagation();
            }));
        Some(div().flex().flex_col().gap(px(10.)).child(head).children(own).into_any_element())
    }

    /// An item; `root`: the pane's conversation (its subagents' own are in
    /// it).
    pub(super) fn conversation_item(
        &self,
        pane: PaneId,
        id: &str,
        item: &Item,
        root: &Shown,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match item {
            Item::Tool { title, status, input, cancel, child: Some(session), .. } => self
                .subagent_view(
                    pane,
                    id,
                    title,
                    *status,
                    input.as_deref(),
                    *cancel,
                    session,
                    root,
                    cx,
                )
                .into_any_element(),
            Item::User { text, from } => {
                let who = from.as_ref().map_or("›".to_owned(), |from| format!("› {from}:"));
                // Where it can be forked: a new conversation with what came
                // before it (or with it), in a new tab.
                let group = SharedString::from(format!("message-{pane}-{id}"));
                let fork = root.fork_points.iter().find(|p| p.item == id).map(|point| {
                    let (cursor, before) = (point.cursor.clone(), point.before);
                    let tip = if before {
                        "A new conversation, in a new tab, with what was said before this message"
                    } else {
                        "A new conversation, in a new tab, with what was said up to this message"
                    };
                    message_link(format!("fork-{pane}-{id}"), "⑂ Fork here")
                        .tooltip(move |_, cx| cx.new(|_| Tooltip(tip.into())).into())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let input = Input::Fork { cursor: cursor.clone() };
                            crate::app_state::conversation_input(pane, input, cx);
                            cx.stop_propagation();
                        }))
                });
                // Edited in place (yours, with a point before it): the
                // conversation goes on from there instead.
                let edit = root
                    .fork_points
                    .iter()
                    .find(|p| p.item == id && p.before)
                    .filter(|_| from.is_none())
                    .map(|point| {
                        let (cursor, edited, item) =
                            (point.cursor.clone(), text.clone(), id.to_owned());
                        message_link(format!("edit-{pane}-{id}"), "✎ Edit")
                            .tooltip(|_, cx| {
                                let tip =
                                    "Edit it: sending it then replaces it and everything after it";
                                cx.new(|_| Tooltip(tip.into())).into()
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.edit_message(pane, &item, cursor.clone(), &edited, cx);
                                cx.stop_propagation();
                            }))
                    });
                let copied = text.clone();
                let copy = message_link(format!("copy-{pane}-{id}"), "⧉ Copy").on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied.clone()));
                        cx.stop_propagation();
                    }),
                );
                let hover = group.clone();
                let being_edited = self.editing(pane) == Some(id);
                div()
                    .group(group)
                    .flex()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(ui(0xffffff10))
                    // (The one being edited, marked.)
                    .border_1()
                    .border_color(ui(if being_edited { 0x8fb4ffaa } else { 0x00000000 }))
                    .child(div().text_color(ui(0xffffff60)).child(who))
                    .child(
                        div().flex_1().min_w(px(0.)).font_weight(FontWeight::MEDIUM).child(
                            self.selectable(
                                pane,
                                id,
                                &crate::markdown::plain_doc(text),
                                text,
                                cx,
                            ),
                        ),
                    )
                    // (Hidden, not only clear: nothing there to click.)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .invisible()
                            .group_hover(hover, |d| d.visible())
                            .children(edit)
                            .child(copy)
                            .children(fork),
                    )
                    .into_any_element()
            },
            Item::Agent { text } => {
                // Under it, seen while it's pointed at: copy it; a fork point
                // after it, a new conversation with it.
                let group = SharedString::from(format!("message-{pane}-{id}"));
                let copied = text.clone();
                let copy = message_link(format!("copy-{pane}-{id}"), "⧉ Copy").on_click(
                    cx.listener(move |_, _, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(copied.clone()));
                        cx.stop_propagation();
                    }),
                );
                let fork = root.fork_points.iter().find(|p| p.item == id).map(|point| {
                    let cursor = point.cursor.clone();
                    message_link(format!("fork-{pane}-{id}"), "⑂ Fork here")
                        .tooltip(|_, cx| {
                            let tip =
                                "A new conversation, in a new tab, with what was said up to here";
                            cx.new(|_| Tooltip(tip.into())).into()
                        })
                        .on_click(cx.listener(move |_, _, _, cx| {
                            let input = Input::Fork { cursor: cursor.clone() };
                            crate::app_state::conversation_input(pane, input, cx);
                            cx.stop_propagation();
                        }))
                });
                // (Over its top right, as it's pointed at: no room kept under
                // every reply for them.)
                let links = div()
                    .absolute()
                    .top(px(-8.))
                    .right(px(0.))
                    .flex()
                    .gap(px(2.))
                    .p(px(2.))
                    .rounded(px(6.))
                    .invisible()
                    .group_hover(group.clone(), |d| d.visible().bg(ui(0x1e2430f8)))
                    .child(copy)
                    .children(fork);
                div()
                    .group(group)
                    .relative()
                    .min_w(px(0.))
                    .child(self.conversation_markdown(pane, id, text, cx))
                    .child(links)
                    .into_any_element()
            },
            Item::Thought { text } => {
                self.fold_view(pane, id, "✻", "Thinking", 0xffffff70, text, cx).into_any_element()
            },
            Item::SignIn { message, methods } => {
                self.sign_in_view(pane, message, methods, cx).into_any_element()
            },
            Item::Compaction { status, summary } => {
                let (label, color) = match status.as_str() {
                    "in_progress" => ("Compacting the context…", 0x8fb4ffff),
                    "completed" => ("Context compacted", 0xffffff70),
                    "failed" => ("Compacting the context failed", 0xf7768eff),
                    _ => ("Context compaction", 0xffffff70),
                };
                self.fold_view(pane, id, "⇲", label, color, summary, cx).into_any_element()
            },
            Item::Tool { title, kind, status, content, input, cancel, locations, .. } => self
                .tool_view(
                    pane,
                    id,
                    title,
                    kind.as_deref(),
                    *status,
                    content,
                    input.as_deref(),
                    *cancel,
                    locations,
                    cx,
                )
                .into_any_element(),
            Item::Permission { request, title, options, decided, from, command } => {
                let (said, color) = match decided.as_deref() {
                    None => ("waits for an answer", 0xe0af68ff),
                    Some(kind) if kind.starts_with("allow") => ("allowed", 0x9ece6aff),
                    Some("cancelled") => ("cancelled", 0xffffff60),
                    Some(_) => ("denied", 0xf7768eff),
                };
                let request = *request;
                let buttons = decided.is_none().then(|| {
                    div().flex().gap(px(6.)).children(options.iter().map(|option| {
                        let choice = option.id.clone();
                        let allow = option.kind.starts_with("allow");
                        div()
                            .id(SharedString::from(format!("permission-{pane}-{id}-{}", option.id)))
                            .px(px(10.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(ui(if allow { 0x9ece6a99 } else { 0xffffff30 }))
                            .hover(|b| b.bg(ui(0xffffff14)))
                            .cursor_pointer()
                            .child(option.label.clone())
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let choice = choice.clone();
                                let input = Input::Decide { request, choice };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            }))
                    }))
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(ui(if decided.is_none() { 0xe0af6899 } else { 0xffffff1a }))
                    .text_size(fs(12.5))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(div().text_color(ui(0xe0af68ff)).child("?"))
                            .child(div().flex_1().min_w(px(0.)).child(match from {
                                Some(from) => format!("{from} asks: {title}"),
                                None => title.clone(),
                            }))
                            .child(div().text_color(ui(color)).child(said)),
                    )
                    .children(command.clone().map(|command| {
                        div()
                            .px(px(10.))
                            .py(px(5.))
                            .rounded(px(5.))
                            .bg(ui(0x00000033))
                            .font_family(self.metrics.font.family.clone())
                            .text_size(fs(11.5))
                            .text_color(ui(0xffffffb0))
                            .child(format!("$ {command}"))
                    }))
                    .children(buttons)
                    .into_any_element()
            },
            Item::Plan { entries } => self.plan_view(pane, id, entries, cx).into_any_element(),
            Item::Question { request, message, fields, url, answered, from } => {
                let question = self.question_view(
                    pane,
                    *request,
                    message,
                    fields,
                    url.as_deref(),
                    answered.as_ref(),
                    cx,
                );
                // A subagent's: said whose.
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .children(from.clone().map(|from| {
                        div()
                            .text_size(fs(11.5))
                            .text_color(ui(0xffffff70))
                            .child(format!("↳ {from} asks"))
                    }))
                    .child(question)
                    .into_any_element()
            },
            Item::Notice { text, severity } => {
                let (mark, color) = match severity.as_deref() {
                    Some("warning") => ("⚠", 0xe0af68ff),
                    Some("error") => ("✕", 0xf7768eff),
                    Some(_) => ("ⓘ", 0xffffff70),
                    None => ("", 0xffffff60),
                };
                let mut lines = text.lines();
                let first = lines.next().unwrap_or_default().to_owned();
                let rest = lines.collect::<Vec<_>>().join("\n");
                div()
                    .flex()
                    .gap(px(6.))
                    .text_size(fs(12.))
                    .children(
                        (!mark.is_empty())
                            .then(|| div().flex_none().text_color(ui(color)).child(mark)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(div().text_color(ui(color)).child(first))
                            .children(
                                (!rest.is_empty())
                                    .then(|| div().text_color(ui(0xffffff60)).child(rest)),
                            ),
                    )
                    .into_any_element()
            },
        }
    }

    /// A plan: its entries, each by its state (done ones dimmed, the one
    /// at work marked), or a plan written as markdown, as markdown.
    pub(super) fn plan_view(
        &self,
        pane: PaneId,
        id: &str,
        entries: &[artty_core::conversation::PlanEntry],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let done = entries.iter().filter(|e| e.status == "completed").count();
        let card = div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .px(px(10.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui(0xffffff14))
            .text_size(fs(12.5));
        // A markdown plan: one entry, its text the whole plan.
        if let [entry] = entries
            && entry.text.contains('\n')
        {
            return card
                .child(div().text_size(fs(11.5)).text_color(ui(0xffffff60)).child("Plan"))
                .child(self.conversation_markdown(pane, id, &entry.text, cx));
        }
        card.child(
            div()
                .text_size(fs(11.5))
                .text_color(ui(0xffffff60))
                .child(format!("Plan · {done} of {} done", entries.len())),
        )
        .children(entries.iter().map(|entry| {
            let (mark, ink, mark_ink) = match entry.status.as_str() {
                "completed" => ("✓", 0xffffff60, 0x9ece6aff),
                "in_progress" => ("▸", 0xffffffe0, 0x8fb4ffff),
                _ => ("○", 0xffffffa8, 0xffffff50),
            };
            div()
                .flex()
                .gap(px(8.))
                .child(div().flex_none().w(px(12.)).text_color(ui(mark_ink)).child(mark))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_color(ui(ink))
                        .when(entry.status == "completed", |d| d.line_through())
                        .child(entry.text.clone()),
                )
        }))
    }

    /// A row that opens to its text (the agent's reasoning, a compaction's
    /// summary): closed, the text's first line beside it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fold_view(
        &self,
        pane: PaneId,
        id: &str,
        mark: &'static str,
        label: &str,
        color: u32,
        text: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let key = (pane, id.to_owned());
        let open = self.conversations.toggled.contains(&key);
        let opens = !text.trim().is_empty();
        let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().to_owned();
        let row = div()
            .id(SharedString::from(format!("fold-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(fs(12.5))
            .rounded(px(4.))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .child(div().flex_none().text_color(ui(color)).child(mark))
            .child(div().flex_none().text_color(ui(color)).child(label.to_owned()))
            .child(
                div().flex_1().min_w(px(0.)).truncate().text_color(ui(0xffffff48)).child(if open {
                    String::new()
                } else {
                    first
                }),
            )
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        div().flex().flex_col().gap(px(4.)).child(row).children(open.then(|| {
            div()
                .ml(px(6.))
                .pl(px(12.))
                .border_l_1()
                .border_color(ui(0xffffff1a))
                .text_size(fs(12.5))
                .text_color(ui(0xffffff80))
                .child(text.to_owned())
        }))
    }

    /// A subagent: a row (its title, what it was asked to do, its state;
    /// Stop, if it can be stopped alone) that opens to its own conversation,
    /// shown as this one is. At work and closed, its last line.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn subagent_view(
        &self,
        pane: PaneId,
        id: &str,
        title: &str,
        status: ToolStatus,
        description: Option<&str>,
        cancel: bool,
        session: &str,
        root: &Shown,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let own = root.children.iter().find(|(s, _)| s == session).map(|(_, shown)| shown);
        let (word, color) = match status {
            ToolStatus::Running | ToolStatus::Pending | ToolStatus::Paused => {
                ("working…", 0x8fb4ffff)
            },
            ToolStatus::Done => ("done", 0x9ece6aff),
            ToolStatus::Failed => ("failed", 0xf7768eff),
            ToolStatus::Cancelled => ("stopped", 0xffffff60),
        };
        let key = (pane, id.to_owned());
        let open = self.conversations.toggled.contains(&key);
        let opens = own.is_some_and(|own| !own.items.is_empty());
        let last = own.filter(|_| !open && status == ToolStatus::Running).and_then(|own| {
            own.items.iter().rev().find_map(|(_, item)| match item {
                Item::Agent { text } => {
                    text.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_owned)
                },
                Item::Tool { title, .. } => Some(title.clone()),
                _ => None,
            })
        });
        let row = div()
            .id(SharedString::from(format!("subagent-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(fs(12.5))
            .rounded(px(4.))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .child(div().flex_none().text_color(ui(color)).child("↳"))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.5))
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ui(0xffffffd0))
                            .child(title.to_owned()),
                    )
                    .children(description.map(|d| {
                        let line = d.lines().next().unwrap_or_default().to_owned();
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_color(ui(0xffffff60))
                            .child(line)
                    })),
            )
            .child(div().flex_none().text_size(fs(11.5)).text_color(ui(color)).child(word))
            .children(cancel.then(|| {
                let item = id.to_owned();
                div()
                    .id(SharedString::from(format!("subagent-stop-{pane}-{id}")))
                    .flex_none()
                    .px(px(8.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .text_size(fs(11.5))
                    .text_color(ui(0xf7768eff))
                    .cursor_pointer()
                    .child("Stop")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let input = Input::Cancel { item: Some(item.clone()) };
                        crate::app_state::conversation_input(pane, input, cx);
                        cx.stop_propagation();
                    }))
            }))
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        let mut view = div().flex().flex_col().gap(px(4.)).child(row);
        if let Some(last) = last {
            view = view.child(
                div()
                    .pl(px(20.))
                    .truncate()
                    .text_size(fs(12.))
                    .text_color(ui(0xffffff60))
                    .child(last),
            );
        }
        let (Some(own), true) = (own, open) else { return view };
        // Its own conversation, indented under a line.
        view.child(
            div()
                .ml(px(5.))
                .pl(px(14.))
                .border_l_2()
                .border_color(ui(0x8fb4ff40))
                .flex()
                .flex_col()
                .gap(px(8.))
                .children((0..own.items.len()).filter_map(|at| {
                    // (Its own subagents: in its conversation.)
                    self.conversation_row(pane, &own.items, at, &format!("{session}/"), own, cx)
                }))
                .children(own.state.as_ref().map(|state| {
                    let (mark, color) = state_mark(Some(state));
                    div().text_size(fs(11.5)).text_color(ui(color)).child(mark)
                })),
        )
    }

    /// A tool call: a row (its title, what it was given, its edits' size,
    /// its exit; Stop, if it can be stopped alone) that opens to its content
    /// (its edits' diffs, its command's output, what it said).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tool_view(
        &self,
        pane: PaneId,
        id: &str,
        title: &str,
        kind: Option<&str>,
        status: ToolStatus,
        content: &[artty_core::conversation::ToolContent],
        input: Option<&str>,
        cancel: bool,
        locations: &[String],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use artty_core::conversation::ToolContent;
        let (mark, color) = match status {
            ToolStatus::Done => ("⏺", 0x9ece6aff),
            ToolStatus::Failed => ("✕", 0xf7768eff),
            ToolStatus::Cancelled => ("✕", 0xffffff60),
            ToolStatus::Running => ("⏺", 0x8fb4ffff),
            ToolStatus::Pending | ToolStatus::Paused => ("○", 0xffffff60),
        };
        let mark = if kind == Some("subagent") { "↳" } else { mark };
        let key = (pane, id.to_owned());
        // (An edit's diff starts open, as Claude Code's own UI shows it.)
        let edit = content.iter().any(|c| matches!(c, ToolContent::Patch { .. }));
        let open = edit != self.conversations.toggled.contains(&key);
        let opens = !content.is_empty()
            || !locations.is_empty()
            || input.is_some_and(|i| i.len() > 60 || i.contains('\n'));
        // The row's words: its title, a path in it from the home folder
        // (`~`); beside it, what it was given, unless the title says it.
        let (label, beside) = row_words(title, input);
        // Its edits' size, its command's exit.
        let (added, removed) = content.iter().fold((0, 0), |(a, r), c| match c {
            ToolContent::Patch { patch, .. } => {
                let (pa, pr) = patch_size(patch);
                (a + pa, r + pr)
            },
            _ => (a, r),
        });
        let exit = content.iter().find_map(|c| match c {
            ToolContent::Output { exit: Some(exit), .. } => Some(exit.clone()),
            _ => None,
        });
        // A command at work: its last line.
        let last = (status == ToolStatus::Running)
            .then(|| {
                content.iter().find_map(|c| match c {
                    ToolContent::Output { text, .. } => plain_output(text)
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .map(str::to_owned),
                    _ => None,
                })
            })
            .flatten();
        let mono = self.metrics.font.family.clone();
        let row = div()
            .id(SharedString::from(format!("tool-{pane}-{id}")))
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(fs(12.5))
            .when(opens, |row| row.cursor_pointer().hover(|r| r.bg(ui(0xffffff08))))
            .rounded(px(4.))
            .child(div().flex_none().text_color(ui(color)).child(mark))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .gap(px(8.))
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w(px(0.))
                            // (Alone, it fills the row: its width known before
                            // its text's laid out, to end in "…".)
                            .when(beside.is_none(), |d| d.flex_1())
                            .when(beside.is_some(), |d| d.flex_none().max_w(gpui::relative(0.6)))
                            .truncate()
                            .text_color(ui(0xffffffb0))
                            .child(label),
                    )
                    .children(beside.map(|beside| {
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(fs(11.5))
                            .text_color(ui(0xffffff60))
                            .child(beside)
                    })),
            )
            .children((added + removed > 0).then(|| {
                div()
                    .flex()
                    .flex_none()
                    .gap(px(4.))
                    .text_size(fs(11.5))
                    .child(div().text_color(ui(0x9ece6aff)).child(format!("+{added}")))
                    .child(div().text_color(ui(0xf7768eff)).child(format!("−{removed}")))
            }))
            .children(exit.clone().map(|exit| {
                let ok = exit == "exit 0";
                div()
                    .flex_none()
                    .text_size(fs(11.5))
                    .text_color(ui(if ok { 0xffffff60 } else { 0xf7768eff }))
                    .child(exit)
            }))
            .children(cancel.then(|| {
                let item = id.to_owned();
                div()
                    .id(SharedString::from(format!("tool-stop-{pane}-{id}")))
                    .flex_none()
                    .px(px(8.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(ui(0xf7768e99))
                    .text_size(fs(11.5))
                    .text_color(ui(0xf7768eff))
                    .cursor_pointer()
                    .child("Stop")
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let input = Input::Cancel { item: Some(item.clone()) };
                        crate::app_state::conversation_input(pane, input, cx);
                        cx.stop_propagation();
                    }))
            }))
            .children(opens.then(|| {
                div().flex_none().text_color(ui(0xffffff50)).child(if open { "⌄" } else { "›" })
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if !opens {
                    return;
                }
                if !this.conversations.toggled.remove(&key) {
                    this.conversations.toggled.insert(key.clone());
                }
                cx.notify();
                cx.stop_propagation();
            }));
        let mut view = div().flex().flex_col().gap(px(4.)).child(row);
        if let Some(last) = last.filter(|_| !open) {
            view = view.child(
                div()
                    .pl(px(20.))
                    .truncate()
                    .font_family(mono.clone())
                    .text_size(fs(11.5))
                    .text_color(ui(0xffffff60))
                    .child(last),
            );
        }
        if !open {
            return view;
        }
        let block = || {
            div()
                .ml(px(20.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(5.))
                .bg(ui(0x00000033))
                .font_family(mono.clone())
                .text_size(fs(11.5))
                .flex()
                .flex_col()
        };
        // (Its file's path: what its diff says already.)
        let a_path = content
            .iter()
            .any(|c| matches!(c, ToolContent::Patch { path, .. } if Some(path.as_str()) == input));
        if let Some(input) = input.filter(|i| (i.len() > 60 || i.contains('\n')) && !a_path) {
            // A command, as typed.
            let shown =
                if kind == Some("execute") { format!("$ {input}") } else { input.to_owned() };
            view = view.child(block().text_color(ui(0xffffffa0)).child(shown));
        }
        // A diff's path: shown when the row doesn't say which file it is.
        let patches = content.iter().filter(|c| matches!(c, ToolContent::Patch { .. })).count();
        for (n, piece) in content.iter().enumerate() {
            match piece {
                ToolContent::Text(text) => {
                    view = view.child(
                        div()
                            .ml(px(20.))
                            .text_size(fs(12.5))
                            .text_color(ui(0xffffffb0))
                            .child(text.clone()),
                    );
                },
                ToolContent::Patch { path, patch } => {
                    // Its head; the rest shown when asked (to 400 lines).
                    const HEAD: usize = 12;
                    const MOST: usize = 400;
                    let lines = patch_lines(patch);
                    let whole_key = (pane, format!("{id}:whole:{n}"));
                    let whole = self.conversations.toggled.contains(&whole_key);
                    let most = if whole { MOST } else { HEAD };
                    let named = patches == 1
                        && (Some(path.as_str()) == input || title.contains(path.as_str()));
                    let mut shown = block().when(!named, |d| {
                        d.child(div().text_color(ui(0xffffff60)).child(short_home(path)))
                    });
                    for line in lines.iter().take(most) {
                        let (ink, back) = if line.starts_with("+++")
                            || line.starts_with("---")
                            || line.starts_with("diff ")
                            || line.starts_with("index ")
                        {
                            (0xffffff50, None)
                        } else if line.starts_with('+') {
                            (0x9ece6aff, Some(0x9ece6a1a))
                        } else if line.starts_with('-') {
                            (0xf7768eff, Some(0xf7768e1a))
                        } else if line.starts_with("@@") {
                            (0x7aa2f7ff, None)
                        } else {
                            (0xffffff90, None)
                        };
                        let text =
                            if line.is_empty() { " ".to_owned() } else { (*line).to_owned() };
                        shown = shown.child(
                            div()
                                .text_color(ui(ink))
                                .when_some(back, |d, b| d.bg(ui(b)))
                                .child(text),
                        );
                    }
                    // (Past its head: the rest, by a click; past 400, said.)
                    let more = lines.len().saturating_sub(most);
                    if whole && more > 0 {
                        shown = shown.child(
                            div().text_color(ui(0xffffff50)).child(format!("… {more} more lines")),
                        );
                    }
                    if lines.len() > HEAD {
                        let label = if whole {
                            "Show less".to_owned()
                        } else {
                            format!("… {more} more lines: show them")
                        };
                        let key = whole_key.clone();
                        shown = shown.child(
                            div()
                                .id(SharedString::from(format!("whole-{pane}-{id}-{n}")))
                                .pt(px(2.))
                                .text_color(ui(0x8fb4ffd0))
                                .cursor_pointer()
                                .hover(|d| d.underline())
                                .child(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.conversations.toggled.remove(&key) {
                                        this.conversations.toggled.insert(key.clone());
                                    }
                                    cx.notify();
                                    cx.stop_propagation();
                                })),
                        );
                    }
                    view = view.child(shown);
                },
                ToolContent::Output { text, exit, .. } => {
                    const MOST: usize = 200;
                    let output = plain_output(text);
                    let lines: Vec<&str> = output.lines().collect();
                    let from = lines.len().saturating_sub(MOST);
                    let mut shown = block().text_color(ui(0xffffffc0));
                    if from > 0 {
                        shown = shown.child(
                            div()
                                .text_color(ui(0xffffff50))
                                .child(format!("… {from} lines before")),
                        );
                    }
                    for line in &lines[from..] {
                        shown = shown.child(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            (*line).to_owned()
                        });
                    }
                    if let Some(exit) = exit {
                        shown = shown
                            .child(div().text_color(ui(0xffffff60)).child(format!("— {exit}")));
                    }
                    view = view.child(shown);
                },
            }
        }
        // The files it touched: each opened by a click (a line's, at its
        // file).
        if !locations.is_empty() {
            let mut files = div()
                .ml(px(20.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .text_size(fs(12.))
                .child(div().text_size(fs(11.)).text_color(ui(0xffffff58)).child("Files"));
            for (n, location) in locations.iter().enumerate() {
                let path =
                    location.rsplit_once(':').filter(|(_, line)| line.parse::<u32>().is_ok());
                let file = path.map_or(location.as_str(), |(file, _)| file).to_owned();
                files = files.child(
                    div()
                        .id(SharedString::from(format!("file-{pane}-{id}-{n}")))
                        .min_w(px(0.))
                        .truncate()
                        .font_family(mono.clone())
                        .text_color(ui(0x8fb4ffff))
                        .hover(|d| d.underline())
                        .cursor_pointer()
                        .child(short_home(location))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // (This Mac's: the path as it is; another's,
                            // fetched first.)
                            if crate::ids::server_of(pane) == crate::ids::LOCAL {
                                let _ = std::process::Command::new("open").arg(&file).spawn();
                            } else {
                                this.open_link(pane, format!("file://{file}"), cx);
                            }
                            cx.stop_propagation();
                        })),
                );
            }
            view = view.child(files);
        }
        view
    }

    /// An agent's message, as markdown (parsed once per length it's had),
    /// its text selectable.
    pub(super) fn conversation_markdown(
        &self,
        pane: PaneId,
        id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let key = (pane, id.to_owned());
        let doc = {
            let mut parsed = self.conversations.parsed.borrow_mut();
            // (A long-running window: start over now and then.)
            if parsed.len() > 4000 {
                parsed.clear();
            }
            match parsed.get(&key).filter(|(len, _)| *len == text.len()) {
                Some((_, doc)) => doc.clone(),
                None => {
                    let doc = Rc::new(crate::markdown::parse_doc(text));
                    parsed.insert(key, (text.len(), doc.clone()));
                    doc
                },
            }
        };
        self.selectable(pane, id, &doc, text, cx)
    }

    /// The agent asks to be signed in to: its ways, then to start again.
    pub(super) fn sign_in_view(
        &self,
        pane: PaneId,
        message: &str,
        methods: &[artty_core::conversation::SignInMethod],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let button = |id: String, label: String, accent: bool| {
            div()
                .id(SharedString::from(id))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(ui(if accent { 0x8fb4ff99 } else { 0xffffff26 }))
                .text_size(fs(12.5))
                .text_color(ui(if accent { 0x8fb4ffff } else { 0xffffffc0 }))
                .hover(|d| d.bg(ui(0xffffff10)))
                .cursor_pointer()
                .child(label)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui(0xe0af6866))
            .bg(ui(0xe0af680d))
            .child(div().text_size(fs(13.)).text_color(ui(0xe0af68ff)).child("Sign in to go on"))
            .child(div().text_size(fs(12.5)).text_color(ui(0xffffffa0)).child(message.to_owned()))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(methods.iter().map(|method| {
                        let id = method.id.clone();
                        let label = if method.terminal {
                            format!("{} ↗", method.name)
                        } else {
                            method.name.clone()
                        };
                        button(format!("sign-in-{pane}-{}", method.id), label, true)
                            .when_some(method.description.clone(), |d, tip| {
                                d.tooltip(move |_, cx| {
                                    cx.new(|_| Tooltip(tip.clone().into())).into()
                                })
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let input = Input::SignIn { method: id.clone() };
                                crate::app_state::conversation_input(pane, input, cx);
                                cx.stop_propagation();
                            }))
                    }))
                    .child(
                        button(
                            format!("sign-in-again-{pane}"),
                            "Signed in: start again".into(),
                            false,
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            crate::app_state::conversation_input(pane, Input::Restart, cx);
                            cx.stop_propagation();
                        })),
                    ),
            )
            .children(methods.iter().filter_map(|method| {
                let runs = method.runs.as_ref()?;
                Some(div().text_size(fs(11.5)).text_color(ui(0xffffff58)).child(format!(
                    "{} ↗ opens a terminal below, the agent's adapter run with: {runs}",
                    method.name
                )))
            }))
    }
}

/// A link of a message's (Copy, Fork here): in a row shown while the
/// message (its group) is pointed at.
fn message_link(id: String, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .flex_none()
        .px(px(6.))
        .rounded(px(4.))
        .text_size(fs(11.5))
        .text_color(ui(0xffffff60))
        .hover(|d| d.text_color(ui(0xffffffc0)).bg(ui(0xffffff10)))
        .cursor_pointer()
        .child(label)
}
