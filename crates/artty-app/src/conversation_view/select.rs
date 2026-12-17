//! Text selected in a conversation's messages: pressed and dragged in one
//! (a double click: a word; a triple: all of it), copied with ⌘C, as the
//! Agents view's are.

use std::rc::Rc;

use super::super::agents_view::{TextSel, word_at};
use super::super::*;

impl WindowView {
    /// A message (`doc`, read from `source`), its text selectable; `id`:
    /// its item's.
    pub(super) fn selectable(
        &self,
        pane: PaneId,
        id: &str,
        doc: &crate::markdown::Doc,
        source: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let look = crate::markdown::Look {
            text: ui(0xffffffe0).into(),
            dim: ui(0xffffff90).into(),
            link: ui(0x8fb4ffff).into(),
            code_bg: ui(0x00000040).into(),
            rule: ui(0xffffff22).into(),
            font: self.conversation_font(),
            mono: self.metrics.font.family.clone(),
            selection: ui(0x5c8ae6aa).into(),
            colors: agents_view::code_color,
        };
        let key = (pane, id.to_owned());
        let pieces = {
            let mut all = self.conversations.pieces.borrow_mut();
            // (A long-running window: start over now and then.)
            if all.len() > 4000 {
                all.clear();
            }
            all.entry(key.clone()).or_default().clone()
        };
        let sel =
            self.conversations.text_sel.as_ref().filter(|(p, s)| *p == pane && s.message == id);
        let selected = sel.map(|(_, s)| s.range()).filter(|r| !r.is_empty());
        let dragging = sel.is_some_and(|(_, s)| s.dragging);
        let view = crate::markdown::view(
            doc,
            source,
            &look,
            &format!("conv-{pane}-{id}"),
            &pieces,
            selected,
        );
        let down = pieces.clone();
        let message = id.to_owned();
        let entity = cx.entity();
        div()
            .id(SharedString::from(format!("sel-{pane}-{id}")))
            .cursor_text()
            .child(view)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let Some(at) = down.offset_at(event.position) else { return };
                    let (anchor, head) = match event.click_count {
                        1 => (at, at),
                        2 => word_at(&down.text(0..down.len()), at),
                        _ => (0, down.len()),
                    };
                    let message = message.clone();
                    this.conversations.text_sel =
                        Some((pane, TextSel { message, anchor, head, dragging: true }));
                    // (Its pane focused, as a press anywhere in it does.)
                    this.focus_pane(pane, cx);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            // While dragging in it: the pointer anywhere in the window moves
            // the selection's end, and letting go ends it.
            .when(dragging, |d| {
                d.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let (moved, up) = (entity.clone(), entity);
                            let pieces = Rc::new(pieces);
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if !phase.bubble() {
                                    return;
                                }
                                moved.update(cx, |this, cx| {
                                    let Some((_, sel)) = this
                                        .conversations
                                        .text_sel
                                        .as_mut()
                                        .filter(|(_, s)| s.dragging)
                                    else {
                                        return;
                                    };
                                    if let Some(at) = pieces.offset_at(event.position)
                                        && sel.head != at
                                    {
                                        sel.head = at;
                                        cx.notify();
                                    }
                                });
                            });
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                if !phase.bubble() {
                                    return;
                                }
                                up.update(cx, |this, cx| {
                                    if let Some((_, sel)) = this.conversations.text_sel.as_mut() {
                                        sel.dragging = false;
                                        cx.notify();
                                    }
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
    }

    /// What's selected in `pane`'s conversation: `as_shown`, as it reads;
    /// else as written (an agent's markdown).
    pub(crate) fn conversation_selection(&self, pane: PaneId, as_shown: bool) -> Option<String> {
        let (at, sel) = self.conversations.text_sel.as_ref().filter(|(p, _)| *p == pane)?;
        let pieces = self.conversations.pieces.borrow().get(&(*at, sel.message.clone()))?.clone();
        let text = match as_shown {
            true => pieces.text(sel.range()),
            false => pieces.markdown(sel.range()),
        };
        Some(text).filter(|t| !t.is_empty())
    }

    /// A press outside a message: what was selected isn't.
    pub(super) fn unselect(&mut self, cx: &mut Context<Self>) {
        if self.conversations.text_sel.take().is_some() {
            cx.notify();
        }
    }
}
