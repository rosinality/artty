//! The agent's questions (ACP elicitations: a form to fill in, or a page to
//! open), answered in the conversation, and the answers being given.

use std::collections::HashMap;

use artty_core::conversation::Input;

use super::super::compose::selected_text;
use super::super::*;
use super::Draft;
use super::fs;
use super::words::*;

/// A question's answer, as it's being given: what's typed in its text (and
/// number) fields, picked in its choices, and set in its yes/no ones.
#[derive(Clone, Default)]
pub(super) struct Form {
    pub(super) texts: HashMap<String, Draft>,
    pub(super) picks: HashMap<String, Vec<String>>,
    pub(super) flags: HashMap<String, bool>,
    /// Required fields left empty, as last submitted.
    pub(super) missing: Vec<String>,
}

impl Form {
    /// One as its fields' defaults have it.
    pub(super) fn new(fields: &[artty_core::conversation::Field]) -> Form {
        use artty_core::conversation::FieldKind;
        let mut form = Form::default();
        for field in fields {
            match &field.kind {
                FieldKind::Text { default: Some(text) } => {
                    let mut draft = Draft::default();
                    draft.insert(text);
                    form.texts.insert(field.key.clone(), draft);
                },
                FieldKind::Number { default: Some(n), .. } => {
                    let mut draft = Draft::default();
                    draft.insert(&n.to_string());
                    form.texts.insert(field.key.clone(), draft);
                },
                FieldKind::Choice { default, .. } if !default.is_empty() => {
                    form.picks.insert(field.key.clone(), default.clone());
                },
                FieldKind::Boolean { default: Some(flag) } => {
                    form.flags.insert(field.key.clone(), *flag);
                },
                _ => {},
            }
        }
        form
    }

    /// Its answer, as the agent takes it (each field answered, by its key),
    /// or the required fields left empty.
    pub(super) fn content(
        &self,
        fields: &[artty_core::conversation::Field],
    ) -> Result<serde_json::Value, Vec<String>> {
        use artty_core::conversation::FieldKind;
        let mut content = serde_json::Map::new();
        let mut missing = Vec::new();
        for field in fields {
            let value = match &field.kind {
                FieldKind::Text { .. } => self
                    .texts
                    .get(&field.key)
                    .map(|d| d.text.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .map(serde_json::Value::from),
                FieldKind::Number { integer, .. } => {
                    let text = self.texts.get(&field.key).map(|d| d.text.trim().to_owned());
                    match text.filter(|t| !t.is_empty()) {
                        Some(text) => match (integer, text.parse::<f64>()) {
                            (true, Ok(n)) if n.fract() == 0. => {
                                Some(serde_json::Value::from(n as i64))
                            },
                            (false, Ok(n)) => Some(serde_json::Value::from(n)),
                            // (Not a number: as if left empty, and said so.)
                            _ => {
                                missing.push(field.key.clone());
                                continue;
                            },
                        },
                        None => None,
                    }
                },
                FieldKind::Choice { multi: true, .. } => self
                    .picks
                    .get(&field.key)
                    .filter(|p| !p.is_empty())
                    .map(|p| serde_json::Value::from(p.clone())),
                FieldKind::Choice { multi: false, .. } => self
                    .picks
                    .get(&field.key)
                    .and_then(|p| p.first())
                    .map(|p| serde_json::Value::from(p.clone())),
                FieldKind::Boolean { .. } => self.flags.get(&field.key).map(|&f| f.into()),
            };
            match value {
                Some(value) => {
                    content.insert(field.key.clone(), value);
                },
                None if field.required => missing.push(field.key.clone()),
                None => {},
            }
        }
        if missing.is_empty() { Ok(content.into()) } else { Err(missing) }
    }
}

impl WindowView {
    /// A question of the agent's: its form (or the page it asks to open),
    /// answered with Submit, Decline or Dismiss; once answered, what was.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn question_view(
        &self,
        pane: PaneId,
        request: u64,
        message: &str,
        fields: &[artty_core::conversation::Field],
        url: Option<&str>,
        answered: Option<&(String, String)>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        use artty_core::conversation::FieldKind;
        let waiting = answered.is_none();
        let mut view = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(ui(if waiting { 0xe0af6899 } else { 0xffffff1a }))
            .text_size(fs(12.5))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(div().text_color(ui(0xe0af68ff)).child("?"))
                    .child(div().flex_1().min_w(px(0.)).child(message.to_owned())),
            );
        if let Some((action, said)) = answered {
            let color = match action.as_str() {
                "accept" | "completed" => 0x9ece6aff,
                _ => 0xffffff60,
            };
            let said = match action.as_str() {
                "decline" => "declined".to_owned(),
                "cancel" => "dismissed".to_owned(),
                _ => said.clone(),
            };
            return view.child(div().pl(px(18.)).text_color(ui(color)).child(said));
        }
        let key = (pane, request);
        let form = self.conversations.forms.get(&key).cloned().unwrap_or_else(|| Form::new(fields));
        let typing = self
            .conversations
            .typing_into
            .get(&pane)
            .filter(|(r, _)| *r == request)
            .map(|(_, k)| k.clone());
        let button = |name: String, label: String, ink: u32, edge: u32| {
            div()
                .id(SharedString::from(name))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(ui(edge))
                .text_color(ui(ink))
                .hover(|b| b.bg(ui(0xffffff14)))
                .cursor_pointer()
                .child(label)
        };
        // A page to open: its host first, then consent.
        if let Some(url) = url {
            let open = url.to_owned();
            return view
                .child(
                    div()
                        .pl(px(18.))
                        .flex()
                        .flex_col()
                        .child(div().child(format!("Opens {}", host(url))))
                        .child(div().text_color(ui(0xffffff60)).child(url.to_owned())),
                )
                .child(
                    div()
                        .pl(px(18.))
                        .flex()
                        .gap(px(6.))
                        .child(
                            button(
                                format!("q-open-{pane}-{request}"),
                                format!("Open {}", host(url)),
                                0xffffffe0,
                                0x9ece6a99,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.open_url(&open);
                                    let input = Input::Answer {
                                        request,
                                        action: "accept".into(),
                                        content: None,
                                    };
                                    crate::app_state::conversation_input(pane, input, cx);
                                    cx.stop_propagation();
                                },
                            )),
                        )
                        .child(
                            button(
                                format!("q-decline-{pane}-{request}"),
                                "Decline".into(),
                                0xffffffb0,
                                0xffffff30,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    let input = Input::Answer {
                                        request,
                                        action: "decline".into(),
                                        content: None,
                                    };
                                    crate::app_state::conversation_input(pane, input, cx);
                                    cx.stop_propagation();
                                },
                            )),
                        ),
                );
        }
        for field in fields {
            let field_key = field.key.clone();
            let missing = form.missing.contains(&field.key);
            let mut row = div().pl(px(18.)).flex().flex_col().gap(px(4.));
            let title =
                field.title.clone().or_else(|| (fields.len() > 1).then(|| field.key.clone()));
            if let Some(title) = title {
                let star = if field.required { " *" } else { "" };
                row = row.child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ui(if missing { 0xf7768eff } else { 0xffffffd0 }))
                        .child(format!("{title}{star}")),
                );
            }
            if let Some(description) = &field.description {
                row = row.child(div().text_color(ui(0xffffff70)).child(description.clone()));
            }
            match &field.kind {
                FieldKind::Choice { options, multi, .. } => {
                    let picked = form.picks.get(&field.key).cloned().unwrap_or_default();
                    let multi = *multi;
                    let choices = options.iter().map(|(value, title, description)| {
                        let on = picked.contains(value);
                        let value = value.clone();
                        let field_key = field_key.clone();
                        let fields = fields.to_vec();
                        div()
                            .id(SharedString::from(format!(
                                "q-{pane}-{request}-{}-{value}",
                                field.key
                            )))
                            .flex()
                            .flex_col()
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(ui(if on { 0x8fb4ffcc } else { 0xffffff30 }))
                            .when(on, |b| b.bg(ui(0x8fb4ff26)))
                            .hover(|b| b.bg(ui(0xffffff14)))
                            .cursor_pointer()
                            .child(format!(
                                "{} {title}",
                                if on {
                                    if multi { "☑" } else { "●" }
                                } else if multi {
                                    "☐"
                                } else {
                                    "○"
                                }
                            ))
                            .children(description.clone().map(|d| {
                                div().text_size(fs(11.5)).text_color(ui(0xffffff70)).child(d)
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let form = this
                                    .conversations
                                    .forms
                                    .entry(key)
                                    .or_insert_with(|| Form::new(&fields));
                                let picks = form.picks.entry(field_key.clone()).or_default();
                                match (multi, picks.contains(&value)) {
                                    (_, true) => picks.retain(|p| *p != value),
                                    (true, false) => picks.push(value.clone()),
                                    (false, false) => *picks = vec![value.clone()],
                                }
                                cx.notify();
                                cx.stop_propagation();
                            }))
                    });
                    row = row.child(div().flex().flex_wrap().gap(px(6.)).children(choices));
                },
                FieldKind::Boolean { .. } => {
                    let on = form.flags.get(&field.key).copied().unwrap_or(false);
                    let fields = fields.to_vec();
                    row = row.child(
                        button(
                            format!("q-flag-{pane}-{request}-{}", field.key),
                            format!(
                                "{} {}",
                                if on { "☑" } else { "☐" },
                                if on { "Yes" } else { "No" }
                            ),
                            0xffffffd0,
                            0xffffff30,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let form = this
                                .conversations
                                .forms
                                .entry(key)
                                .or_insert_with(|| Form::new(&fields));
                            let flag = form.flags.entry(field_key.clone()).or_insert(false);
                            *flag = !*flag;
                            cx.notify();
                            cx.stop_propagation();
                        })),
                    );
                },
                FieldKind::Text { .. } | FieldKind::Number { .. } => {
                    let draft = form.texts.get(&field.key).cloned().unwrap_or_default();
                    let active = typing.as_deref() == Some(field.key.as_str());
                    let marked = if active {
                        self.marked_text.clone().unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let (before, after) = draft.text.split_at(draft.cursor);
                    let shown = if draft.text.is_empty() && marked.is_empty() {
                        div().text_color(ui(0xffffff40)).child(if active {
                            "▏"
                        } else {
                            "type here…"
                        })
                    } else if active {
                        selected_text(
                            format!("{before}{marked}{after}"),
                            Some(before.len() + marked.len()),
                            draft.selection().filter(|_| marked.is_empty()),
                        )
                    } else {
                        div().child(draft.text.clone())
                    };
                    let fields = fields.to_vec();
                    row = row.child(
                        div()
                            .id(SharedString::from(format!(
                                "q-text-{pane}-{request}-{}",
                                field.key
                            )))
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(5.))
                            .bg(ui(0xffffff10))
                            .border_1()
                            .border_color(ui(if active { 0x8fb4ff99 } else { 0xffffff1a }))
                            .cursor_text()
                            .child(shown)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.conversations
                                    .forms
                                    .entry(key)
                                    .or_insert_with(|| Form::new(&fields));
                                this.conversations
                                    .typing_into
                                    .insert(pane, (request, field_key.clone()));
                                this.focus_pane(pane, cx);
                                cx.notify();
                                cx.stop_propagation();
                            })),
                    );
                },
            }
            view = view.child(row);
        }
        let fields_submit = fields.to_vec();
        let answer = |action: &'static str| {
            move |this: &mut WindowView,
                  _: &gpui::ClickEvent,
                  _: &mut Window,
                  cx: &mut Context<WindowView>| {
                this.conversations.forms.remove(&key);
                this.conversations.typing_into.remove(&pane);
                let input = Input::Answer { request, action: action.into(), content: None };
                crate::app_state::conversation_input(pane, input, cx);
                cx.stop_propagation();
            }
        };
        view.child(
            div()
                .pl(px(18.))
                .flex()
                .gap(px(6.))
                .child(
                    button(
                        format!("q-submit-{pane}-{request}"),
                        "Submit".into(),
                        0xffffffe0,
                        0x9ece6a99,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let form = this
                            .conversations
                            .forms
                            .entry(key)
                            .or_insert_with(|| Form::new(&fields_submit));
                        match form.content(&fields_submit) {
                            Ok(content) => {
                                this.conversations.forms.remove(&key);
                                this.conversations.typing_into.remove(&pane);
                                let content = Some(content.to_string());
                                let input =
                                    Input::Answer { request, action: "accept".into(), content };
                                crate::app_state::conversation_input(pane, input, cx);
                            },
                            Err(missing) => form.missing = missing,
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
                )
                .child(
                    button(
                        format!("q-decline-{pane}-{request}"),
                        "Decline".into(),
                        0xffffffb0,
                        0xffffff30,
                    )
                    .on_click(cx.listener(answer("decline"))),
                )
                .child(
                    button(
                        format!("q-cancel-{pane}-{request}"),
                        "Dismiss".into(),
                        0xffffff80,
                        0xffffff1a,
                    )
                    .on_click(cx.listener(answer("cancel"))),
                ),
        )
    }
}
