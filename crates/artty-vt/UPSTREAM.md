# Upstream

`artty-vt` is a fork of two Apache-2.0 sources (see LICENSE-APACHE). Record
every upstream sync here so fixes can be cherry-picked.

| Source | Upstream | Commit |
|---|---|---|
| `src/` (except `ansi.rs`, `vte/`), `tests/` | [alacritty/alacritty](https://github.com/alacritty/alacritty) `alacritty_terminal/`, tag `alacritty_terminal_v0.26.0` | `94e7c8874e526b1e67b349d9ba30ddf81669119e` |
| `src/ansi.rs` | [alacritty/vte](https://github.com/alacritty/vte) `src/ansi.rs`, tag `v0.15.0` | see tag |
| `src/vte/` | [alacritty/vte](https://github.com/alacritty/vte) `src/lib.rs`, `src/params.rs`, tag `v0.15.0` | see tag |

Both `vte`'s `ansi` layer (so OSC sequences it ignores can be handled here)
and its parser (so APC strings — kitty graphics — are passed on instead of
dropped) are vendored; only the parser's std build is kept.

## Local changes

- `ansi.rs`: made std-only (removed the `no_std` variants) and switched to the
  external `vte` parser types.
- `term/mod.rs`: the secondary device attributes reply reports artty's version,
  so the test asserting an Alacritty-era version number was removed.
- `tty/unix.rs`: children get `ARTTY_SESSION_ID` instead of `ALACRITTY_WINDOW_ID`.
- `tty/unix.rs`: the login shell from the account database wins over `$SHELL`.
- `lib.rs`: dropped `cfg_attr(clippy, deny(warnings))` so newer clippy lints in upstream code are warnings, not errors.
- Shell integration and agent support: `ansi.rs` parses OSC 133 (marks), OSC 7
  (working directory), OSC 9 (notification, `9;4` progress), OSC 777 `notify`
  and single-part OSC 99; `Term` forwards them as new `Event` variants.
  `Grid::lines_scrolled` counts lines scrolled into history so marks have
  stable line numbers. Tests: `tests/artty.rs`.
- `ansi.rs`, `term/mod.rs`, `program_status.rs`: OSC 7501 (a program's
  status: working, blocked, done, idle; its query answered) and OSC 7577 (the
  Program Resume Protocol: a resume report's body, forwarded unchecked as
  `Event::ProgramResume`; artty-core verifies it with the pane's token).
- `term/mod.rs`: emoji after a zero-width joiner, and skin-tone modifiers, join the previous cell (grapheme clusters take one emoji's width, as in Ghostty and kitty). Test: `tests/artty.rs`.
- `ansi.rs`: `CursorShape` is serializable (screen snapshots sent from the artty server).
- `term/mod.rs`: fixes, each with a test in `tests/artty.rs`:
  - `push_keyboard_mode` removed the oldest entry from `title_stack` instead
    of `keyboard_mode_stack`; once that was empty it panicked (about 20KB of
    `CSI > 1 u`). Also fixed in [tty7's fork](https://github.com/l0ng-ai/tty7).
  - VS16 (U+FE0F) widens a one-cell base with an emoji presentation (❤️, ⚠️)
    to two cells, as in kitty and Ghostty.
  - `Term::resize` and `Term::new` enforce `MIN_COLUMNS`/`MIN_SCREEN_LINES`
    themselves (upstream leaves it to its window code): reflowing a wide
    character into one column looped forever, allocating a row each time.
  - `Term::reset_keyboard_modes` clears both screens' kitty keyboard stacks
    and flags; an OSC 133 prompt mark calls it, so a program killed without
    popping its modes can't garble the shell (idea from tty7).
- `event_loop.rs`: a panic while parsing output resets the terminal and says
  so on screen, instead of ending the reader thread (which froze the pane).
- `tests/artty.rs`: `random_input_never_panics` feeds seeded random bytes and
  escape sequences, in uneven chunks with resizes, and checks nothing panics
  or runs away (it found the one-column reflow loop).
- Server hand-over (a new artty server build takes over running sessions in
  place):
  - `term/snapshot.rs`, `grid/snapshot.rs`: `Term::snapshot`/`from_snapshot`
    carry a terminal's state as data (both screens and scrollback, trimmed of
    trailing blanks; cursors, modes, colors, titles, tab stops, keyboard
    modes). Cursor and charset types derive serde for it. Test:
    `tests/artty.rs`.
  - `tty/unix.rs`: `Pty::adopt` takes over a running child's PTY by
    descriptor and pid (waited for with `waitpid`; the hand-over `exec`s in
    place, so it's still our child). `Pty::child()` became `Pty::pid()`.
  - `event_loop.rs`: `Msg::Freeze` stops the reader with everything read
    parsed, until resumed or the process is replaced; a failed PTY read now
    reports `Event::Exit` instead of ending the reader silently.
- Images (artty), `term/image.rs`: iTerm2 inline images (`OSC 1337;File=`,
  and `MultipartFile`/`FilePart`/`FileEnd`), sized from `width`/`height`
  (cells, `px`, `%`, `auto`) and the cell size (`Term::set_cell_size`). An
  image lives in the cells it covers: `CellExtra` holds an `ImageTile` (an
  `Arc<Image>` and which cell of it), so scrolling, clearing, overwriting and
  the scrollback limit handle images like text, and the data goes with the
  last cell showing it. `Term::place_image` puts one at the cursor.
  Snapshots carry each image once (tiles serialize as ids). Tests:
  `tests/artty.rs`, `term::image`.
- `src/vte/`: vte's parser (`src/lib.rs`, `src/params.rs`, v0.15.0) is
  vendored, std build only (no 1KB OSC cap, no const generic), so that APC
  strings (`ESC _ ... ESC \`) are collected and passed to the new
  `Perform::apc_dispatch` instead of dropped (SOS and PM still are). The
  `vte` dependency is gone.
- `term/kitty.rs`: kitty's graphics protocol on top of the image cells:
  transmit (direct base64 in chunks, or a file; PNG, RGBA, RGB; zlib), show
  at the cursor (now or by id; size in cells; `C=1`), delete (on screen, by
  id, at the cursor; upper case frees), query, and replies honoring `q`.
  Images kept for later display are capped (oldest go first); a reset
  forgets them. Test: `tests/artty.rs`.
- `term/sixel.rs`: sixel images (DCS `q`), collected through `hook`/`put`/
  `unhook` and decoded to RGBA (color registers in RGB and HLS, VT340
  default palette, repeats, raster attributes, transparent or register-0
  background), then placed like other images. Primary device attributes
  now answer `CSI ? 62 ; 4 ; 22 c` (sixel included) instead of `CSI ? 6 c`.
- `ansi.rs`, `term/mod.rs`: XTGETTCAP (`DCS + q`) is answered (`TN`, `Co`,
  `RGB`; "unknown" for the rest) — `kitten icat` waited forever without an
  answer — and XTVERSION (`CSI > q`) reports `artty <version>`. A shell
  prompt mark also forgets a cursor shape a program chose
  (`Term::reset_cursor_style`), as with keyboard modes.
- `term/mod.rs`: prompt-aware reflow. The prompt mark's line is kept until
  a command runs; when the columns change at a prompt, the prompt (its first
  row down) is cleared and left to the shell, and after the reflow the
  cursor goes as many rows below its start as before — the count zsh, bash
  and fish move up by when they redraw — so no pieces of old prompts stay
  behind (as kitty does; tty7 does likewise). Only a prompt starting on
  screen. Test: `tests/artty.rs`.
- `term/mod.rs`: two regional indicators make one flag (🇰🇷), two cells.
- `vte/mod.rs`: OSC strings are capped at 64 MB (vte's std build had no
  limit): past it they're dropped when they end. `term/kitty.rs`: file
  transfers read only absolute paths to regular files outside /dev, /proc
  and /sys, and errors don't tell why.
- `term/kitty.rs`, `term/placeholder.rs`: kitty's Unicode placeholders, the
  way images get through tmux. `U=1` keeps an image (fit to its `c`×`r`
  cells) as a virtual placement, shown wherever U+10EEEE cells name it: the
  id in the foreground color, row, column and the id's high byte in
  diacritics, missing ones inferred from the cell before. `Term` only keeps
  the placements (`placeholder_image`); artty-core's frame turns the cells
  into image spans. Test: `tests/artty.rs`, `artty-core` `frame.rs`.
