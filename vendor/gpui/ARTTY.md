# GPUI 0.2.2, patched

This is the crates.io release of GPUI 0.2.2 (Apache-2.0), minus its examples
and tests, with three changes for artty:

- `src/platform/mac/metal_renderer.rs`, `build_pipeline_state`: the alpha
  channel blends with `OneMinusSourceAlpha` ("over") instead of `One`. With
  `One`, alphas added up, so on a translucent window everything drawn over
  the background (a hovered or selected sidebar row, the sidebar itself) came
  out more opaque than the window's opacity, and stacking made it worse.

- `src/window.rs`, `PendingInput`: how long a keystroke sequence (`cmd-e 1`)
  waits for its next key is settable (`set_pending_input_timeout`), and may
  be unlimited, as in Ghostty; it was a fixed second.

- `src/elements/text.rs`, `TextLayout::layout`: text that's truncated
  (`truncate()`, `text_ellipsis()`) is measured again when the width it's
  truncated to changes. Its measure kept the first size for text that
  doesn't wrap, taken before its width was known (untruncated), so a row's
  text was clipped mid-letter, never ended with "…". And the line, once
  truncated, is shaped to check it fits (the characters' widths summed,
  which truncation goes by, can be short of it): if not, truncated again,
  narrower. Measured at several widths in one layout (Taffy sizes a row's
  items more than once), each truncation is kept, and the one painted is
  the one for the text's bounds, not the last measured. Each measure
  truncates its own copy of the runs: the closure's runs stay the
  untruncated text's. (Truncating them in place, as GPUI did when it
  measured once, left a later measure with the full text and runs cut to a
  truncation's length: ending mid-character in it, Core Text's layout
  panicked slicing the text.)

- `src/platform/mac/platform.rs`, `did_finish_launching`: with
  `ARTTY_OPEN_INACTIVE=1` (artty opened by a script, for screenshots) the
  app is an accessory one, not regular: macOS made a regular one the active
  app as it launched, taking the keyboard from what you were typing in.

To update GPUI, replace `src`, `resources`, `build.rs` and `Cargo.toml`
(dropping `[[example]]` and `[[test]]` tables) from the new release and
reapply the changes above.
