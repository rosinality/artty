# Icon art

These are artty's app icon paintings, in Korean ink-painting style (수묵화).
Each is a pair of full-bleed 1024 px squares; macOS applies the rounded shape.

- `light.png`: black ink on white paper.
- `dark.png`: the same painting in white ink on black. It is generated from
  `light.png`, so the strokes line up when the appearance switches.

Both were made with Codex image generation. Liane's leaf painting was the
reference for brush and paper style, so the two apps' icons look related.

The paintings:

- `orchid/`: the icon in use. Crossing orchid (난초) leaves with one bloom.
  It is the most painterly, but its thin leaves fade at the smallest icon
  sizes.
- `prompt/`: a chevron and cursor stroke, `>_`, in formal calligraphy (해서):
  rounded, controlled strokes in deep black. It reads best at small sizes. (It
  was repainted from a rougher dry-brush version, using the orchid as the
  reference for smoother brushwork.) It is shrunk to 80 % of the canvas, for a
  wider margin, with `../shrink.py IN OUT 0.8`.

The paintings are kept without the seal. `../add_seal.py` stamps the vermilion
seal 아띠 at build time. 아띠 sounds like "artty", and it is an old Korean word
for a friend.

`scripts/make-icon.sh` builds the icon from `orchid/`. Use
`scripts/make-icon.sh --art prompt` for the prompt, and `--no-seal` to leave
the seal off.
