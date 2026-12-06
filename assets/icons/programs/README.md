# Program icons

The sidebar's icons for what runs in a pane, in the brush style of artty's
app icon. Each `NAME.png` is a 48 px alpha mask (white = ink), tinted at
run time in the sidebar's ink color, so one file serves light and dark.

`art/` keeps the paintings they were cut from (512 px; made with Codex image
generation, the app icon's painting as the style reference). `shell` is the
app icon's own `>_` (`assets/icon/art/prompt/light.png`).

Which program gets which icon: `program_icon` in
`crates/artty-app/src/program_icons.rs`.
