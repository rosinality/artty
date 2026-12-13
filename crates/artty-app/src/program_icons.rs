//! Icons for what runs in a pane (`assets/icons/programs`): brush glyphs
//! kept as alpha masks, tinted in the ink color they're drawn in.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{RenderImage, Rgba};

macro_rules! masks {
    ($dir:literal: $($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("../../../assets/icons/", $dir, "/", $name, ".png")))),*]
    };
}

const MASKS: &[(&str, &[u8])] = masks!["programs":
    "shell", "claude", "codex", "gemini", "agent", "git", "editor", "node", "python", "remote",
    "build", "program",
];

/// The interface's own (`assets/icons/ui`, drawn by its `make.py`).
const UI_MASKS: &[(&str, &[u8])] = masks!["ui":
    "sidebar", "drawer", "activity", "thread", "plus", "workspace", "group", "sessions",
    "split-right", "split-down", "zoom", "close",
];

/// The icon for a pane: its agent's, else its foreground program's.
pub fn program_icon(agent: Option<&str>, process: Option<&str>) -> &'static str {
    if let Some(agent) = agent {
        return match agent {
            "claude" | "claude-acp" => "claude",
            "codex" | "codex-acp" => "codex",
            "gemini" | "agy" | "agy-acp" => "gemini",
            _ => "agent",
        };
    }
    let Some(process) = process else { return "shell" };
    // `python3.12`, `-fish` (a login shell), `/usr/bin/git`.
    let name =
        process.rsplit('/').next().unwrap_or(process).trim_start_matches('-').to_ascii_lowercase();
    match name.as_str() {
        "fish" | "zsh" | "bash" | "sh" | "dash" | "ksh" | "tcsh" | "csh" | "nu" | "elvish"
        | "xonsh" | "login" => "shell",
        "git" | "lazygit" | "tig" | "gitui" | "jj" | "lazyjj" | "gh" => "git",
        "vim" | "nvim" | "vi" | "hx" | "helix" | "emacs" | "nano" | "micro" | "kak" => "editor",
        "node" | "npm" | "npx" | "pnpm" | "yarn" | "bun" | "deno" | "vite" | "tsx" => "node",
        "uv" | "ipython" | "pip" | "pip3" | "pytest" | "jupyter" => "python",
        name if name.starts_with("python") => "python",
        "ssh" | "mosh" | "mosh-client" | "autossh" | "et" => "remote",
        "cargo" | "make" | "cmake" | "ninja" | "go" | "rustc" | "gcc" | "clang" | "bazel"
        | "gradle" | "mvn" | "swift" | "xcodebuild" | "just" => "build",
        _ => "program",
    }
}

/// `name`'s ink: its own color, muted to sit on the theme (deeper on a
/// light one), as `0xRRGGBB`.
pub fn color(name: &str, light: bool) -> u32 {
    let (dark, on_light) = match name {
        "claude" => (0xe08a63, 0xb85a33),
        "codex" => (0x9fd8c8, 0x2f7f6c),
        "gemini" => (0x8fa8ff, 0x3f5fd6),
        "agent" => (0xc4a6ff, 0x7350c8),
        "shell" => (0x9ece6a, 0x3f7f2a),
        "git" => (0xf0835a, 0xc0482a),
        "editor" => (0x7dcf8e, 0x2f8a46),
        "node" => (0x8fd16a, 0x4a8a24),
        "python" => (0xf2cc60, 0x9a7400),
        "remote" => (0x7dcfff, 0x1f7fae),
        "build" => (0xe0af68, 0x9a6400),
        _ => (0xb4bac6, 0x5b6170),
    };
    if light { on_light } else { dark }
}

thread_local! {
    static TINTED: RefCell<HashMap<(&'static str, u32), Arc<RenderImage>>> =
        RefCell::new(HashMap::new());
}

/// `name`'s glyph in `ink` (decoded and tinted once for each color).
pub fn image(name: &'static str, ink: Rgba) -> Option<Arc<RenderImage>> {
    let key = (name, u32::from(ink));
    TINTED.with(|cache| {
        if let Some(image) = cache.borrow().get(&key) {
            return Some(image.clone());
        }
        let (_, bytes) = MASKS.iter().chain(UI_MASKS).find(|(n, _)| *n == name)?;
        let mask = ::image::load_from_memory(bytes).ok()?.into_luma8();
        let [r, g, b] = [ink.r, ink.g, ink.b].map(|c| (c * 255.).round() as u8);
        // BGRA, as GPUI draws.
        let pixels = ::image::RgbaImage::from_fn(mask.width(), mask.height(), |x, y| {
            let alpha = mask.get_pixel(x, y).0[0] as f32 * ink.a;
            ::image::Rgba([b, g, r, alpha.round() as u8])
        });
        let image = Arc::new(RenderImage::new(vec![::image::Frame::new(pixels)]));
        cache.borrow_mut().insert(key, image.clone());
        Some(image)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_get_their_programs_icons() {
        assert_eq!(program_icon(Some("claude"), Some("node")), "claude");
        assert_eq!(program_icon(Some("agy"), None), "gemini");
        assert_eq!(program_icon(Some("aider"), None), "agent");
        assert_eq!(program_icon(None, Some("-fish")), "shell");
        assert_eq!(program_icon(None, Some("/usr/bin/git")), "git");
        assert_eq!(program_icon(None, Some("python3.12")), "python");
        // (Xcode's, as macOS names it.)
        assert_eq!(program_icon(None, Some("Python")), "python");
        assert_eq!(program_icon(None, Some("nvim")), "editor");
        assert_eq!(program_icon(None, Some("htop")), "program");
        assert_eq!(program_icon(None, None), "shell");
    }

    #[test]
    fn every_icon_decodes() {
        for (name, _) in MASKS.iter().chain(UI_MASKS) {
            let image = image(name, gpui::rgba(0xffffffcc)).unwrap();
            assert_eq!(image.size(0).width.0, 48, "{name}");
        }
    }
}
