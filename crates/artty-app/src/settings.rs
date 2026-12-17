//! The Settings window: common options, written to the config file (which
//! every window reloads when it changes).

use artty_core::config_file::{ConfigFile, THEMES, ThemePreset};
use artty_core::{Config, CursorStyle};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, ElementId, FocusHandle, FontWeight, Hsla,
    SharedString, TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, div, point,
    prelude::*, px, size,
};

use crate::chrome::ui;
use crate::hooks::{self, Status};

#[path = "settings_colors.rs"]
mod colors;
#[path = "settings_keys.rs"]
mod keys;
#[path = "settings_servers.rs"]
mod servers;
#[path = "settings_themes.rs"]
mod themes;
use crate::terminal::hsla;

/// The page shown.
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Appearance,
    Behavior,
    Keys,
    Sessions,
    Machines,
    Agents,
}

impl Page {
    const ALL: [Page; 6] = [
        Page::Appearance,
        Page::Behavior,
        Page::Keys,
        Page::Sessions,
        Page::Machines,
        Page::Agents,
    ];

    fn name(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Behavior => "Behavior",
            Page::Keys => "Keys",
            Page::Sessions => "Sessions",
            Page::Machines => "Machines",
            Page::Agents => "Agents",
        }
    }
}

/// A text field being typed into.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Typing {
    ThemeFilter,
    ActionFilter,
    KeyText,
    Color(colors::Slot),
}

/// A number setting edited with `−` and `+`, or typed in.
#[derive(Clone, Copy)]
struct Number {
    key: &'static str,
    value: f64,
    step: f64,
    min: f64,
    max: f64,
    format: fn(f64) -> String,
    integer: bool,
    /// Typed values are shown values: 85 for 85% is 0.85 times 100.
    scale: f64,
}

/// A number being typed into a stepper.
struct Editing {
    key: &'static str,
    text: String,
    /// Just opened: the first keystroke replaces the text, as when selected.
    fresh: bool,
    step: f64,
    min: f64,
    max: f64,
    integer: bool,
    scale: f64,
}

/// Font families offered in the picker: installed families whose names look
/// monospaced, plus the system monospaced font.
const MONO_HINTS: &[&str] = &[
    "Mono",
    "Code",
    "Menlo",
    "Monaco",
    "Courier",
    "Consolas",
    "Hack",
    "Iosevka",
    "Fira",
    "Cascadia",
    "JetBrains",
    "Hasklig",
    "Inconsolata",
    "Terminus",
    "Victor",
];

pub struct Settings {
    config: Config,
    error: Option<String>,
    fonts: Vec<String>,
    /// The font menu open: the terminal's (`font-family`) or a
    /// conversation's (`conversation-font-family`).
    font_menu: Option<&'static str>,
    /// Every font, for a conversation's (not only monospaced ones).
    all_fonts: Vec<String>,
    status: Option<String>,
    editing: Option<Editing>,
    /// The form adding another machine's server, when open.
    adding: Option<servers::AddServer>,
    /// A server whose Remove was clicked once; a second click removes it.
    removing: Option<String>,
    page: Page,
    typing: Option<Typing>,
    theme_filter: String,
    /// Ghostty's themes, once read (empty while reading, or without it).
    ghostty: Option<Vec<artty_core::theme_import::ImportedTheme>>,
    /// A color being typed (`#rrggbb`), and whether it's untouched yet (the
    /// first key replaces it).
    color_text: String,
    color_fresh: bool,
    /// Ghostty's config (its theme, its key bindings), if it has one.
    ghostty_config: Option<artty_core::theme_import::GhosttyConfig>,
    /// The key binding being made, and its keys being recorded.
    adding_key: Option<keys::AddKey>,
    recording: Option<gpui::Subscription>,
    focus: FocusHandle,
}

/// Open the Settings window, or bring the open one forward.
pub fn open(
    existing: Option<WindowHandle<Settings>>,
    cx: &mut App,
) -> Option<WindowHandle<Settings>> {
    if let Some(handle) = existing
        && handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return Some(handle);
    }
    let bounds = Bounds::centered(None, size(px(560.), px(680.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Settings".into()),
            appears_transparent: true,
            // Where macOS itself puts them in a 40 pt titlebar.
            traffic_light_position: Some(point(px(12.), px(13.))),
        }),
        window_background: gpui::WindowBackgroundAppearance::Blurred,
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    cx.open_window(options, |window, cx| cx.new(|cx| Settings::new(window, cx)))
        .inspect_err(|err| log::error!("opening settings: {err}"))
        .ok()
}

impl Settings {
    fn new(window: &Window, cx: &mut Context<Self>) -> Self {
        let (config, error) = Config::load();
        let mut all_fonts: Vec<String> = window
            .text_system()
            .all_font_names()
            .into_iter()
            .filter(|name| !name.starts_with('.'))
            .collect();
        all_fonts.sort_by_key(|name| name.to_lowercase());
        all_fonts.dedup();
        let mut fonts: Vec<String> = all_fonts
            .iter()
            .filter(|name| MONO_HINTS.iter().any(|hint| name.contains(hint)))
            .cloned()
            .collect();
        fonts.push("SF Mono".to_owned());
        fonts.extend(config.font_family.iter().cloned());
        fonts.sort_by_key(|name| name.to_lowercase());
        fonts.dedup();
        Self {
            config,
            error,
            fonts,
            font_menu: None,
            all_fonts,
            status: None,
            editing: None,
            adding: None,
            removing: None,
            page: Page::Appearance,
            typing: None,
            theme_filter: String::new(),
            ghostty: None,
            color_text: String::new(),
            color_fresh: false,
            ghostty_config: artty_core::theme_import::ghostty_config(),
            adding_key: None,
            recording: None,
            focus: cx.focus_handle(),
        }
    }

    /// Change the config file, then reload it.
    fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut ConfigFile)) {
        let result = ConfigFile::open().and_then(|mut file| {
            change(&mut file);
            file.save()
        });
        self.status = result.err().map(|err| format!("Couldn't save: {err}"));
        let (config, error) = Config::load();
        self.config = config;
        self.error = error;
        cx.notify();
    }

    /// The theme in use: the built-in one (`Some(None)`), a preset, or
    /// neither (`None`: another terminal's, or edited).
    fn current_preset(&self) -> Option<Option<&'static ThemePreset>> {
        let current = self.config.theme();
        if current.same_colors(&artty_core::Theme::default()) {
            return Some(None);
        }
        THEMES.iter().find(|preset| preset.theme().same_colors(&current)).map(Some)
    }

    // Controls.

    fn toggle(
        &self,
        id: &'static str,
        on: bool,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .w(px(38.))
            .h(px(22.))
            .flex_none()
            .rounded_full()
            .p(px(2.))
            .bg(if on { ui(0x3478f6ff) } else { ui(0xffffff26) })
            .flex()
            .when(on, |d| d.justify_end())
            .child(div().size(px(18.)).rounded_full().bg(ui(0xffffffff)).shadow_sm())
            .on_click(
                cx.listener(move |this, _, _, cx| this.edit(cx, |file| file.set_bool(key, !on))),
            )
            .into_any_element()
    }

    /// Start typing a number in place of its stepper's value.
    fn start_editing(&mut self, number: &Number, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_editing(cx);
        // Shown units, without float noise: 85, 1.2, 14.
        let shown = (number.value * number.scale * 1000.).round() / 1000.;
        self.editing = Some(Editing {
            key: number.key,
            text: shown.to_string(),
            fresh: true,
            step: number.step,
            min: number.min,
            max: number.max,
            integer: number.integer,
            scale: number.scale,
        });
        window.focus(&self.focus);
        cx.notify();
    }

    /// Save the typed number (clamped to its range), if any.
    fn commit_editing(&mut self, cx: &mut Context<Self>) {
        self.commit_color(cx);
        let Some(editing) = self.editing.take() else { return };
        let Ok(typed) = editing.text.trim().parse::<f64>() else {
            self.status = Some(format!("“{}” isn't a number", editing.text.trim()));
            return cx.notify();
        };
        let value = (typed / editing.scale).clamp(editing.min, editing.max);
        let key = editing.key;
        self.edit(cx, |file| {
            if editing.integer {
                file.set_int(key, value.round() as i64)
            } else {
                file.set_float(key, value)
            }
        });
    }

    fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_form_key(event, cx)
            || self.theme_filter_key(event, cx)
            || self.key_form_key(event, cx)
            || self.color_key(event, cx)
        {
            return cx.stop_propagation();
        }
        let Some(editing) = self.editing.as_mut() else { return };
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "enter" | "tab" => return self.commit_editing(cx),
            "escape" => self.editing = None,
            "backspace" => {
                if editing.fresh {
                    editing.text.clear();
                } else {
                    editing.text.pop();
                }
                editing.fresh = false;
            },
            "up" | "down" => {
                // Step from what's typed, staying in range.
                let shown = editing.text.trim().parse::<f64>().unwrap_or(0.);
                let delta =
                    editing.step * editing.scale * if keystroke.key == "up" { 1. } else { -1. };
                let next =
                    (shown + delta).clamp(editing.min * editing.scale, editing.max * editing.scale);
                editing.text = ((next * 1000.).round() / 1000.).to_string();
                editing.fresh = false;
            },
            _ => match keystroke.key_char.as_deref() {
                Some(c)
                    if !keystroke.modifiers.platform
                        && c.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-') =>
                {
                    if editing.fresh {
                        editing.text.clear();
                        editing.fresh = false;
                    }
                    editing.text.push_str(c);
                },
                _ => return,
            },
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// `−  value  +` for a number setting; click the value to type one.
    fn stepper(&self, number: Number, cx: &mut Context<Self>) -> AnyElement {
        let Number { key, value, step, min, max, format, integer, .. } = number;
        let editing = self.editing.as_ref().filter(|e| e.key == key);
        let field = div()
            .id(ElementId::Name(format!("{key}-value").into()))
            .min_w(px(64.))
            .h(px(22.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .text_color(ui(0xffffffee))
            .map(|d| match editing {
                Some(editing) => {
                    d.bg(ui(0x0000004d)).border_1().border_color(ui(0x8fb4ffcc)).child(
                        if editing.fresh {
                            div()
                                .px(px(1.))
                                .rounded(px(2.))
                                .bg(ui(0x3478f6ff))
                                .child(editing.text.clone())
                        } else {
                            div().child(format!("{}▏", editing.text))
                        },
                    )
                },
                None => {
                    d.cursor_text().hover(|d| d.bg(ui(0xffffff12))).child(format(value)).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.start_editing(&number, window, cx)
                        }),
                    )
                },
            });
        let button = |label: &'static str, next: f64, cx: &mut Context<Self>| {
            let next = next.clamp(min, max);
            let enabled = (next - value).abs() > f64::EPSILON;
            div()
                .id(ElementId::Name(format!("{key}-{label}").into()))
                .w(px(26.))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_color(if enabled { ui(0xffffffdd) } else { ui(0xffffff40) })
                .when(enabled, |d| {
                    d.hover(|d| d.bg(ui(0xffffff1a))).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.editing = None;
                            this.edit(cx, |file| {
                                if integer {
                                    file.set_int(key, next.round() as i64)
                                } else {
                                    file.set_float(key, next)
                                }
                            })
                        },
                    ))
                })
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_1()
            .rounded(px(8.))
            .bg(ui(0xffffff12))
            .child(button("−", value - step, cx))
            .child(field)
            .child(button("+", value + step, cx))
            .into_any_element()
    }

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .px_3()
            .py(px(4.))
            .rounded(px(7.))
            .bg(ui(0xffffff1a))
            .hover(|d| d.bg(ui(0xffffff2a)))
            .text_color(ui(0xffffffee))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| action(this, cx)))
            .into_any_element()
    }

    /// List | Accordion | Switcher.
    fn sidebar_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.config.sidebar_style;
        let options = artty_core::SidebarStyle::ALL.map(|style| {
            let selected = style == current;
            let label = match style {
                artty_core::SidebarStyle::List => "List",
                artty_core::SidebarStyle::Accordion => "Accordion",
                artty_core::SidebarStyle::Switcher => "Switcher",
            };
            div()
                .id(ElementId::Name(format!("sidebar-{}", style.name()).into()))
                .px_2()
                .py(px(4.))
                .rounded(px(6.))
                .when(selected, |d| d.bg(ui(0x3478f6ff)))
                .when(!selected, |d| d.hover(|d| d.bg(ui(0xffffff1a))))
                .text_color(ui(0xffffffee))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |file| file.set_string("sidebar-style", style.name()))
                }))
        });
        div()
            .flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(ui(0xffffff12))
            .children(options)
            .into_any_element()
    }

    /// Block | Bar | Underline | Hollow, with a preview of each.
    fn cursor_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.config.cursor_style;
        let options = CursorStyle::ALL.map(|style| {
            let selected = style == current;
            let glyph = div().w(px(9.)).h(px(15.)).map(|d| match style {
                CursorStyle::Block => d.bg(ui(0xffffffdd)),
                CursorStyle::Bar => d.child(div().w(px(2.)).h_full().bg(ui(0xffffffdd))),
                CursorStyle::Underline => {
                    d.flex().items_end().child(div().w_full().h(px(2.)).bg(ui(0xffffffdd)))
                },
                CursorStyle::Hollow => d.border_1().border_color(ui(0xffffffdd)),
            });
            let label = match style {
                CursorStyle::Block => "Block",
                CursorStyle::Bar => "Bar",
                CursorStyle::Underline => "Underline",
                CursorStyle::Hollow => "Hollow",
            };
            div()
                .id(ElementId::Name(format!("cursor-{}", style.name()).into()))
                .flex()
                .items_center()
                .gap(px(6.))
                .px_2()
                .py(px(4.))
                .rounded(px(6.))
                .when(selected, |d| d.bg(ui(0x3478f6ff)))
                .when(!selected, |d| d.hover(|d| d.bg(ui(0xffffff1a))))
                .text_color(ui(0xffffffee))
                .child(glyph)
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.edit(cx, |file| file.set_string("cursor-style", style.name()))
                }))
        });
        div()
            .flex()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(8.))
            .bg(ui(0xffffff12))
            .children(options)
            .into_any_element()
    }

    /// One row per agent: whether artty's hooks are installed, and buttons
    /// to install, update or remove them.
    fn agent_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        hooks::AGENTS
            .iter()
            .map(|agent| {
                let status = agent.status();
                let (label, color) = match &status {
                    Status::Installed => ("Installed", ui(0x9ece6aff)),
                    Status::Outdated => ("Outdated", ui(0xe0af68ff)),
                    Status::NotInstalled => ("Not installed", ui(0xffffff80)),
                    Status::AgentNotFound => ("Agent not found", ui(0xffffff50)),
                    Status::Error(_) => ("Can't read settings", ui(0xf7768eff)),
                };
                let id = agent.id;
                let install = |label: &'static str, cx: &mut Context<Self>| {
                    self.button(
                        ElementId::Name(format!("install-{id}").into()),
                        label,
                        cx,
                        move |this, cx| {
                            let report = hooks::agent(id).and_then(|agent| agent.install());
                            this.status = Some(report.unwrap_or_else(|err| err));
                            cx.notify();
                        },
                    )
                };
                let uninstall = |cx: &mut Context<Self>| {
                    self.button(
                        ElementId::Name(format!("uninstall-{id}").into()),
                        "Uninstall",
                        cx,
                        move |this, cx| {
                            let report = hooks::agent(id).and_then(|agent| agent.uninstall());
                            this.status = Some(report.unwrap_or_else(|err| err));
                            cx.notify();
                        },
                    )
                };
                let buttons: Vec<AnyElement> = match status {
                    Status::Installed => vec![uninstall(cx)],
                    Status::Outdated => vec![install("Update", cx), uninstall(cx)],
                    Status::NotInstalled => vec![install("Install", cx)],
                    Status::AgentNotFound | Status::Error(_) => vec![],
                };
                let hint: &'static str = match agent.id {
                    "claude" => "~/.claude/settings.json",
                    "codex" => "~/.codex/hooks.json · approve with /hooks",
                    "agy" => "~/.gemini/config/hooks.json",
                    _ => "~/.gemini/settings.json",
                };
                Self::row(
                    agent.name,
                    Some(hint),
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_size(px(12.)).text_color(color).child(label))
                        .children(buttons)
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// The terminal's font, chosen from the monospaced ones.
    fn font_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let current =
            self.config.font_family.first().cloned().unwrap_or_else(|| "SF Mono".to_owned());
        let fonts: Vec<(String, String)> =
            self.fonts.iter().map(|f| (f.clone(), f.clone())).collect();
        self.font_menu_button("font-family", current, fonts, String::new(), cx, |file, name| {
            let mut families = vec![name.to_owned()];
            if name != "Menlo" {
                families.push("Menlo".to_owned());
            }
            file.set_strings("font-family", &families);
        })
    }

    /// A conversation's font: the system's, or any.
    fn conversation_font_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let set = self.config.conversation_font_family.trim();
        let current = if set.is_empty() { "System".to_owned() } else { set.to_owned() };
        let fonts = std::iter::once(("System".to_owned(), String::new()))
            .chain(self.all_fonts.iter().map(|f| (f.clone(), f.clone())))
            .collect();
        let system = ".SystemUIFont".to_owned();
        self.font_menu_button(
            "conversation-font-family",
            current,
            fonts,
            system,
            cx,
            |file, name| file.set_string("conversation-font-family", name),
        )
    }

    /// A conversation's monospaced font: the terminal's, or another
    /// monospaced one.
    fn conversation_mono_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let set = self.config.conversation_mono_font_family.trim();
        let current = if set.is_empty() { "The terminal's".to_owned() } else { set.to_owned() };
        let terminal = self.config.font_family.first().cloned().unwrap_or_default();
        let fonts = std::iter::once(("The terminal's".to_owned(), String::new()))
            .chain(self.fonts.iter().map(|f| (f.clone(), f.clone())))
            .collect();
        let menu = "conversation-mono-font-family";
        self.font_menu_button(menu, current, fonts, terminal, cx, |file, name| {
            file.set_string("conversation-mono-font-family", name)
        })
    }

    /// A button showing `current` that opens a list of `fonts` (each its
    /// label and the family it sets, each shown in itself; one setting none
    /// shown in `unset`); one chosen is written with `pick`.
    fn font_menu_button(
        &self,
        menu: &'static str,
        current: String,
        fonts: Vec<(String, String)>,
        unset: String,
        cx: &mut Context<Self>,
        pick: fn(&mut ConfigFile, &str),
    ) -> AnyElement {
        let list = (self.font_menu == Some(menu)).then(|| {
            div()
                .id(SharedString::from(format!("{menu}-list")))
                .absolute()
                .top(px(30.))
                .right_0()
                .w(px(240.))
                .max_h(px(260.))
                .overflow_y_scroll()
                .p(px(4.))
                .rounded(px(8.))
                .bg(ui(0x262a33ff))
                .border_1()
                .border_color(ui(0xffffff26))
                .shadow_lg()
                .occlude()
                .children(fonts.into_iter().enumerate().map(|(i, (label, family))| {
                    let selected = label == current;
                    let shown_in = if family.is_empty() { unset.clone() } else { family.clone() };
                    div()
                        .id((menu, i))
                        .px_2()
                        .py(px(3.))
                        .rounded(px(5.))
                        .font_family(SharedString::from(shown_in))
                        .text_color(if selected { ui(0x8fb4ffff) } else { ui(0xffffffdd) })
                        .hover(|d| d.bg(ui(0x3478f6ff)).text_color(ui(0xffffffff)))
                        .child(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.font_menu = None;
                            this.edit(cx, |file| pick(file, &family));
                        }))
                }))
        });
        div()
            .relative()
            .child(
                div()
                    .id(SharedString::from(format!("{menu}-button")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py(px(4.))
                    .rounded(px(7.))
                    .bg(ui(0xffffff1a))
                    .hover(|d| d.bg(ui(0xffffff2a)))
                    .text_color(ui(0xffffffee))
                    .child(current)
                    .child(div().text_color(ui(0xffffff80)).child("▾"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.font_menu =
                            if this.font_menu == Some(menu) { None } else { Some(menu) };
                        cx.notify();
                    })),
            )
            // Drawn after (over) the rows below it, which would show through.
            .children(list.map(|list| gpui::deferred(list).with_priority(1)))
            .into_any_element()
    }

    fn theme_chips(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.current_preset();
        let hex =
            |rgb: artty_core::vt::ansi::Rgb| format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b);
        let palette_of = |theme: &artty_core::Theme| theme.ansi.iter().map(|c| hex(*c)).collect();
        // `pick`: the theme to use on a click (none for the one in use).
        let chip = |id: usize,
                    name: SharedString,
                    background: String,
                    palette: Vec<String>,
                    selected: bool,
                    pick: Option<Option<&'static ThemePreset>>,
                    cx: &mut Context<Self>| {
            let color = |hex: &str| -> Hsla {
                let value = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0);
                gpui::rgb(value).into()
            };
            div()
                .id(("theme", id))
                .flex()
                .flex_col()
                .gap_1()
                .p(px(6.))
                .rounded(px(8.))
                .border_2()
                .border_color(if selected { ui(0x3478f6ff) } else { ui(0x00000000) })
                .hover(|d| d.bg(ui(0xffffff10)))
                .child(
                    div()
                        .w(px(84.))
                        .h(px(40.))
                        .rounded(px(5.))
                        .bg(color(&background))
                        .flex()
                        .items_end()
                        .gap(px(3.))
                        .p(px(5.))
                        .children(
                            [1, 2, 3, 4, 5, 6]
                                .map(|i| div().size(px(8.)).rounded_full().bg(color(&palette[i]))),
                        ),
                )
                .child(
                    div()
                        .w(px(84.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5))
                        .text_color(ui(0xffffffcc))
                        .child(name),
                )
                .when_some(pick, |d, preset| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        this.edit(cx, |file| file.set_theme(preset))
                    }))
                })
        };
        let mut chips = Vec::new();
        // Another terminal's theme, or one edited: first, as the one in use.
        if current.is_none() {
            let theme = self.config.theme();
            let name = self.config.colors.name.clone().unwrap_or_else(|| "Custom".to_owned());
            chips.push(chip(
                THEMES.len() + 1,
                name.into(),
                hex(theme.background),
                palette_of(&theme),
                true,
                None,
                cx,
            ));
        }
        let defaults = artty_core::Theme::default();
        chips.push(chip(
            0,
            "artty".into(),
            hex(defaults.background),
            palette_of(&defaults),
            matches!(current, Some(None)),
            Some(None),
            cx,
        ));
        for (i, theme) in THEMES.iter().enumerate() {
            let palette = theme.palette.iter().map(|s| s.to_string()).collect();
            chips.push(chip(
                i + 1,
                theme.name.into(),
                theme.background.to_owned(),
                palette,
                current.flatten().is_some_and(|c| std::ptr::eq(c, theme)),
                Some(Some(theme)),
                cx,
            ));
        }
        div().flex().flex_wrap().gap_1().children(chips).into_any_element()
    }

    // Layout.

    fn section(title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_1()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui(0xffffff70))
                    .child(title.to_uppercase()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .bg(ui(0xffffff0d))
                    .border_1()
                    .border_color(ui(0xffffff12))
                    .children(rows),
            )
            .into_any_element()
    }

    fn row(label: &'static str, hint: Option<&'static str>, control: AnyElement) -> AnyElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_3()
            .py(px(8.))
            .border_b_1()
            .border_color(ui(0xffffff0d))
            // The words give way (and wrap) to the control.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_color(ui(0xffffffee)).child(label))
                    .when_some(hint, |d, hint| {
                        d.child(div().text_size(px(11.)).text_color(ui(0xffffff70)).child(hint))
                    }),
            )
            .child(div().flex_none().child(control))
            .into_any_element()
    }
}

impl Render for Settings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.config.clone();
        crate::chrome::follow(c.theme().background);
        let tint = Hsla { a: 0.88, ..hsla(c.theme().background) };
        let page = self.page;
        let imports =
            if page == Page::Appearance { self.theme_import_rows(cx) } else { Vec::new() };
        let mut theme_rows = vec![
            Self::row("Theme", None, div().into_any_element()),
            div().px_3().pb_2().child(self.theme_chips(cx)).into_any_element(),
        ];
        theme_rows.extend(imports);
        let themes = Self::section("Theme", theme_rows);

        let appearance = Self::section(
            "Text and window",
            vec![
                Self::row("Font", None, self.font_picker(cx)),
                Self::row(
                    "Font size",
                    None,
                    self.stepper(
                        Number {
                            key: "font-size",
                            value: c.font_size.into(),
                            step: 1.,
                            min: 8.,
                            max: 32.,
                            format: |v| format!("{v:.0} pt"),
                            integer: false,
                            scale: 1.,
                        },
                        cx,
                    ),
                ),
                Self::row(
                    "Line height",
                    None,
                    self.stepper(
                        Number {
                            key: "line-height",
                            value: c.line_height.into(),
                            step: 0.05,
                            min: 1.,
                            max: 2.,
                            format: |v| format!("{v:.2}×"),
                            integer: false,
                            scale: 1.,
                        },
                        cx,
                    ),
                ),
                Self::row(
                    "Background opacity",
                    Some("100% is opaque"),
                    self.stepper(
                        Number {
                            key: "background-opacity",
                            value: c.background_opacity.into(),
                            step: 0.05,
                            min: 0.3,
                            max: 1.,
                            format: |v| format!("{:.0}%", v * 100.),
                            integer: false,
                            scale: 100.,
                        },
                        cx,
                    ),
                ),
                Self::row(
                    "Blur behind the window",
                    None,
                    self.toggle("blur", c.background_blur, "background-blur", cx),
                ),
                Self::row("Cursor", None, self.cursor_picker(cx)),
                Self::row(
                    "Blinking cursor",
                    None,
                    self.toggle("blink", c.cursor_blink, "cursor-blink", cx),
                ),
            ],
        );
        let behavior = Self::section(
            "Behavior",
            vec![
                Self::row(
                    "Option key acts as Meta",
                    Some("Off: Option types characters like å"),
                    self.toggle("meta", c.option_as_meta, "option-as-meta", cx),
                ),
                Self::row(
                    "Copy on select",
                    None,
                    self.toggle("copy", c.copy_on_select, "copy-on-select", cx),
                ),
                Self::row(
                    "Confirm pasting several lines",
                    Some("Into programs that would run them one by one"),
                    self.toggle(
                        "confirm-paste",
                        c.confirm_multiline_paste,
                        "confirm-multiline-paste",
                        cx,
                    ),
                ),
                Self::row(
                    "Show typing at once on other machines",
                    Some("Before the echo comes back, as mosh does"),
                    self.toggle("local-echo", c.local_echo, "local-echo", cx),
                ),
                Self::row(
                    "Secure keyboard entry",
                    Some("Other apps can't read what you type here"),
                    self.toggle(
                        "secure-input",
                        c.secure_keyboard_entry,
                        "secure-keyboard-entry",
                        cx,
                    ),
                ),
                Self::row(
                    "Workspaces in the sidebar",
                    Some("All, the current one open, or a switcher"),
                    self.sidebar_picker(cx),
                ),
                Self::row(
                    "Group the sidebar by agent",
                    Some("Agents (each with those it started), then the tabs with none"),
                    self.toggle("sidebar-by-agent", c.sidebar_by_agent, "sidebar-by-agent", cx),
                ),
                Self::row(
                    "Agents' tabs first",
                    Some("In each workspace, agents' tabs (with their workers) before the others"),
                    self.toggle(
                        "sidebar-agents-first",
                        c.sidebar_agents_first,
                        "sidebar-agents-first",
                        cx,
                    ),
                ),
                Self::row(
                    "Status icons in the sidebar",
                    Some("Working, needs you, done; off for a narrower line"),
                    self.toggle("sidebar-icons", c.sidebar_icons, "sidebar-icons", cx),
                ),
                Self::row(
                    "Sidebar width",
                    Some("Or drag its edge; a double click there resets it"),
                    self.stepper(
                        Number {
                            key: "sidebar-width",
                            value: c.sidebar_width.into(),
                            step: 8.,
                            min: 160.,
                            max: 480.,
                            format: |v| format!("{v:.0} pt"),
                            integer: true,
                            scale: 1.,
                        },
                        cx,
                    ),
                ),
                Self::row(
                    "List a split tab's panes",
                    Some("Off: one line, for the focused pane"),
                    self.toggle("list-panes", c.list_panes, "list-panes", cx),
                ),
                Self::row(
                    "Flash on bell",
                    None,
                    self.toggle("vbell", c.visual_bell, "visual-bell", cx),
                ),
                Self::row(
                    "Sound on bell",
                    None,
                    self.toggle("sbell", c.bell_sound, "bell-sound", cx),
                ),
                Self::row(
                    "Notifications",
                    Some("When a tab needs you while you're elsewhere"),
                    self.toggle("notify", c.notifications, "notifications", cx),
                ),
                Self::row(
                    "Shell integration",
                    Some("zsh and bash report commands; fish does natively"),
                    self.toggle("si", c.shell_integration, "shell-integration", cx),
                ),
            ],
        );
        let sessions = Self::section(
            "Sessions",
            vec![
                Self::row(
                    "Reopen tabs on launch",
                    None,
                    self.toggle("restore", c.restore_sessions, "restore-sessions", cx),
                ),
                Self::row(
                    "Resume coding agents",
                    None,
                    self.toggle("resume", c.resume_agents, "resume-agents", cx),
                ),
                Self::row(
                    "Resume programs",
                    Some("Those that say how (OSC 7577): editors, agents"),
                    self.toggle("resume-programs", c.resume_programs, "resume-programs", cx),
                ),
                Self::row(
                    "Output kept per pane",
                    Some("Saved for reopened tabs; 0 saves none"),
                    self.stepper(
                        Number {
                            key: "restore-scrollback",
                            value: c.restore_scrollback as f64,
                            step: 500.,
                            min: 0.,
                            max: 10_000.,
                            format: |v| format!("{v:.0} lines"),
                            integer: true,
                            scale: 1.,
                        },
                        cx,
                    ),
                ),
            ],
        );
        let mut agent_rows = vec![
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_size(px(11.5))
                .text_color(ui(0xffffff80))
                .child("Status hooks let agents tell artty when they're working, need you, or are done, and which conversation to resume.")
                .into_any_element(),
        ];
        agent_rows.push(Self::row(
            "Run delegated agents headless",
            Some("Agents started with a task run without their terminal UI (^T in the tab takes one over)"),
            self.toggle("headless", c.headless_tasks, "headless-tasks", cx),
        ));
        agent_rows.push(Self::row("Conversation font", None, self.conversation_font_picker(cx)));
        agent_rows.push(Self::row(
            "Conversation monospaced font",
            Some("Its code, commands and output"),
            self.conversation_mono_picker(cx),
        ));
        agent_rows.push(Self::row(
            "Conversation text size",
            Some("The rest of what it shows follows in proportion"),
            self.stepper(
                Number {
                    key: "conversation-font-size",
                    value: c.conversation_font_size.into(),
                    step: 0.5,
                    min: 9.,
                    max: 24.,
                    format: |v| format!("{v:.1} pt"),
                    integer: false,
                    scale: 1.,
                },
                cx,
            ),
        ));
        agent_rows.push(Self::row(
            "Conversation padding",
            Some("Space left and right of a conversation's messages and its box"),
            self.stepper(
                Number {
                    key: "conversation-padding",
                    value: c.conversation_padding.into(),
                    step: 8.,
                    min: 0.,
                    max: 240.,
                    format: |v| format!("{v:.0} pt"),
                    integer: true,
                    scale: 1.,
                },
                cx,
            ),
        ));
        agent_rows.extend(self.agent_rows(cx));
        agent_rows.push(Self::row(
            "Configuration file",
            Some("Every setting, including colors and agents"),
            self.button("open-config", "Open", cx, |_, _| {
                if let Some(path) = Config::path() {
                    if !path.exists() {
                        let _ = ConfigFile::open().and_then(|file| file.save());
                    }
                    let _ = std::process::Command::new("open").arg("-t").arg(path).spawn();
                }
            }),
        ));
        let agents = Self::section("Agents", agent_rows);
        let keys = Self::section("Your key bindings", self.keys_page(cx));
        let tabs = Page::ALL.map(|p| {
            div()
                .id(p.name())
                .px(px(10.))
                .py(px(4.))
                .rounded(px(6.))
                .when(p == page, |d| d.bg(ui(0xffffff26)).text_color(ui(0xffffffee)))
                .when(p != page, |d| d.text_color(ui(0xffffffa0)).hover(|d| d.bg(ui(0xffffff12))))
                .child(p.name())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.commit_editing(cx);
                    this.page = p;
                    this.typing = None;
                    cx.notify();
                }))
        });
        let content: Vec<AnyElement> = match page {
            Page::Appearance => vec![themes, self.colors_section(cx), appearance],
            Page::Behavior => vec![behavior],
            Page::Keys => vec![
                keys,
                div()
                    .text_size(px(11.5))
                    .text_color(ui(0xffffff70))
                    .child(
                        "Several keys pressed in turn make a sequence (⌘E then 1). They're \
                         saved in [keys] of the config file, which also takes Ghostty's way \
                         (cmd+e>1 = text:è).",
                    )
                    .into_any_element(),
            ],
            Page::Sessions => vec![sessions],
            Page::Machines => vec![self.servers_section(cx)],
            Page::Agents => vec![agents],
        };

        div()
            .id("settings")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            // Clicking elsewhere saves a number being typed.
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, _, cx| this.commit_editing(cx)))
            .size_full()
            .bg(tint)
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(40.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(ui(0xffffffb8))
                    .child("Settings"),
            )
            .child(div().flex_none().flex().justify_center().gap_1().pb_3().children(tabs))
            .child(
                div()
                    .id("settings-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px_5()
                    .pb_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .when_some(self.error.clone(), |d, error| {
                        d.child(div().text_size(px(12.)).text_color(ui(0xf7768eff)).child(format!("Config error: {error}")))
                    })
                    .when_some(self.status.clone(), |d, status| {
                        d.child(div().text_size(px(12.)).text_color(ui(0xffffffb0)).child(status))
                    })
                    .children(content),
            )
            // A theme file dropped here: imported.
            .on_drop(cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    this.import_theme(path, cx);
                }
            }))
    }
}
