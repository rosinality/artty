//! A conversation's scrollbar: a thin thumb over the list's right edge,
//! where what's in view is in all that's been measured; dragged, or a press
//! in its track to put it there.

use super::super::*;

/// The thumb's least height.
const LEAST: f32 = 24.;

/// Where the thumb is in a track `track` high: its top (from the track's)
/// and its height, for a view `view` high scrolled `offset` of `max`.
pub(super) fn thumb(track: f32, view: f32, offset: f32, max: f32) -> Option<(f32, f32)> {
    if max <= 1. || track <= 0. {
        return None;
    }
    let height = (track * view / (view + max)).clamp(LEAST.min(track), track);
    let top = (track - height) * (offset / max).clamp(0., 1.);
    Some((top, height))
}

/// The offset for the thumb's top at `top` (as `thumb` puts it).
pub(super) fn offset_at(track: f32, height: f32, max: f32, top: f32) -> f32 {
    let room = track - height;
    if room <= 0. { 0. } else { (top / room).clamp(0., 1.) * max }
}

impl WindowView {
    pub(super) fn conversation_scrollbar(
        &self,
        pane: PaneId,
        list: gpui::ListState,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity();
        let grabbed =
            self.conversations.scroll_drag.filter(|(p, _)| *p == pane).map(|(_, grab)| grab);
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let max = f32::from(list.max_offset_for_scrollbar().height);
                let view = f32::from(list.viewport_bounds().size.height);
                let offset = -f32::from(list.scroll_px_offset_for_scrollbar().y);
                let track = f32::from(bounds.size.height);
                let Some((top, height)) = thumb(track, view, offset, max) else { return };
                let color = if grabbed.is_some() { 0xffffff70 } else { 0xffffff30 };
                let at = Bounds::new(
                    point(bounds.right() - px(8.), bounds.top() + px(top)),
                    size(px(5.), px(height)),
                );
                window.paint_quad(gpui::fill(at, ui(color)).corner_radii(px(2.5)));
                // Its top for the pointer at `y`, held `grab` below it.
                let place = {
                    let list = list.clone();
                    move |y: Pixels, grab: f32| {
                        let top = f32::from(y - bounds.top()) - grab;
                        let offset = offset_at(track, height, max, top);
                        list.set_offset_from_scrollbar(point(px(0.), px(-offset)));
                    }
                };
                let (down, moved, up) = (entity.clone(), entity.clone(), entity);
                let (place_down, place_moved) = (place.clone(), place);
                let list_down = list.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
                    if !phase.bubble()
                        || event.button != MouseButton::Left
                        || !bounds.contains(&event.position)
                    {
                        return;
                    }
                    let y = f32::from(event.position.y - bounds.top());
                    // On the thumb: held where it was pressed; else its middle.
                    let grab = if (top..top + height).contains(&y) { y - top } else { height / 2. };
                    down.update(cx, |this, cx| {
                        list_down.scrollbar_drag_started();
                        place_down(event.position.y, grab);
                        this.conversations.scroll_drag = Some((pane, grab));
                        this.conversation_scrolled(pane);
                        cx.notify();
                    });
                    cx.stop_propagation();
                });
                let Some(grab) = grabbed else { return };
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    moved.update(cx, |this, cx| {
                        place_moved(event.position.y, grab);
                        this.conversation_scrolled(pane);
                        cx.notify();
                    });
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    up.update(cx, |this, cx| {
                        if this.conversations.scroll_drag.take().is_some() {
                            list.scrollbar_drag_ended();
                            cx.notify();
                        }
                    });
                });
            },
        )
        .absolute()
        .top_0()
        .bottom_0()
        .right_0()
        .w(px(12.))
    }

    /// Scrolled by its scrollbar: following its end again only if it's there.
    fn conversation_scrolled(&self, pane: PaneId) {
        if let Some(list) = self.conversations.lists.get(&pane) {
            list.scrolled.set(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumb_where_the_view_is() {
        // All in view: none.
        assert_eq!(thumb(500., 500., 0., 0.), None);
        // A view of a fifth: a fifth of the track, at its top, then its end.
        assert_eq!(thumb(500., 500., 0., 2000.), Some((0., 100.)));
        assert_eq!(thumb(500., 500., 2000., 2000.), Some((400., 100.)));
        // Very long: never thinner than it can be grabbed.
        assert_eq!(thumb(500., 500., 0., 1e6).map(|t| t.1), Some(LEAST));
        // And back: the thumb's top to the offset.
        assert_eq!(offset_at(500., 100., 2000., 200.), 1000.);
        assert_eq!(offset_at(500., 100., 2000., -5.), 0.);
    }
}
