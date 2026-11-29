# Icon art

These are artty's app icon paintings, in Korean ink-painting style (수묵화).
Each is a pair of full-bleed 1024 px squares; macOS applies the rounded shape.

- `light.png`: black ink on white paper.
- `dark.png`: the same painting in white ink on black. It is generated from
  `light.png`, so the strokes line up when the appearance switches.

Both were made with Codex image generation. Liane's leaf painting was the
reference for brush and paper style, so the two apps' icons look related.

The paintings:

- `prompt/`: the icon in use. A calligraphic chevron and cursor stroke, `>_`.
- `orchid/`: crossing orchid (난초) leaves with one bloom. It is more
  painterly, but its thin leaves fade at the smallest icon sizes.

The paintings are kept without the seal. `../add_seal.py` stamps the vermilion
seal 아띠 at build time. 아띠 sounds like "artty", and it is an old Korean word
for a friend.

`scripts/make-icon.sh` builds the icon from `prompt/`. Use
`scripts/make-icon.sh --art orchid` for the orchid, and `--no-seal` to leave
the seal off.
