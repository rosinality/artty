//! artty-code: agents' conversations shown as conversations, not terminals.
//! A second app of the artty server, beside artty's own: it shows the
//! conversations of agents run through their ACP adapters (`artty acp`),
//! and what needs you, from every connected server. See
//! `docs/artty-code.md`.
//!
//! For now, a window and nothing else.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{App, Application, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};

    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(960.), px(640.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        if let Err(err) = cx.open_window(options, |_, cx| cx.new(|_| Empty)) {
            eprintln!("artty-code: {err}");
            cx.quit();
        }
        cx.activate(true);
    });
}

#[cfg(target_os = "macos")]
struct Empty;

#[cfg(target_os = "macos")]
impl gpui::Render for Empty {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement, Styled, div, rgb};
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgb(0x1a1b26))
            .text_color(rgb(0xa9b1d6))
            .child("artty-code: no conversations yet")
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("artty-code runs on macOS.");
    std::process::exit(2);
}
