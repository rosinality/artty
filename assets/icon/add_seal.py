"""Stamp the vermilion seal (낙관) onto the icon paintings.

    python add_seal.py art/light.png art/dark.png OUT_DIR TEXT

TEXT is the seal's two characters, read top to bottom.

The seal is drawn here, not generated, so the Hangul is exact. The
characters are cut out (음각), so they show the paper: white on the light
icon, black on the dark one. It is placed in the empty lower right, inside
the area macOS keeps when it rounds the corners. On the light paper it is
multiplied in, as stamp paste sinks into paper.

Needs rsvg-convert and Pillow (run with `uv run --with pillow`).
"""
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image, ImageChops

# Position and size on a 1024 canvas.
X, Y, S = 760, 758, 116

SEALS = {
    "light": dict(red="#c0311c", cut="#ffffff"),
    "dark": dict(red="#d23a22", cut="#000000"),
}


def seal_svg(red, cut, text):
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">
  <defs>
    <filter id="seal" x="-10%" y="-10%" width="120%" height="120%">
      <feTurbulence type="fractalNoise" baseFrequency="0.08" numOctaves="3" seed="21" result="t"/>
      <feDisplacementMap in="SourceGraphic" in2="t" scale="6" xChannelSelector="R" yChannelSelector="G" result="d"/>
      <feTurbulence type="fractalNoise" baseFrequency="0.35" numOctaves="2" seed="4" result="s"/>
      <feColorMatrix in="s" type="matrix" values="0 0 0 0 0  0 0 0 0 0  0 0 0 0 0  0 0 0 -6 4.6" result="k"/>
      <feComposite in="d" in2="k" operator="in"/>
    </filter>
  </defs>
  <g filter="url(#seal)" transform="rotate(-3 {X + S / 2} {Y + S / 2})">
    <rect x="{X}" y="{Y}" width="{S}" height="{S}" rx="10" fill="{red}"/>
    <rect x="{X + 9}" y="{Y + 9}" width="{S - 18}" height="{S - 18}" rx="5" fill="none" stroke="{cut}" stroke-width="3.5"/>
    <text x="{X + S / 2}" y="{Y + S * 0.48}" font-family="NanumMyeongjoExtraBold, Nanum Myeongjo" font-weight="800"
          font-size="52" fill="{cut}" text-anchor="middle">{text[0]}</text>
    <text x="{X + S / 2}" y="{Y + S * 0.88}" font-family="NanumMyeongjoExtraBold, Nanum Myeongjo" font-weight="800"
          font-size="52" fill="{cut}" text-anchor="middle">{text[1]}</text>
  </g>
</svg>"""


def stamp(art_path, mode, out_path, text):
    art = Image.open(art_path).convert("RGB").resize((1024, 1024), Image.LANCZOS)
    with tempfile.TemporaryDirectory() as tmp:
        svg = Path(tmp) / "seal.svg"
        png = Path(tmp) / "seal.png"
        svg.write_text(seal_svg(text=text, **SEALS[mode]))
        subprocess.run(["rsvg-convert", "-w", "1024", "-h", "1024", str(svg), "-o", str(png)], check=True)
        seal = Image.open(png).convert("RGBA")
    if mode == "light":
        # Paste sinks into the paper: multiply the colour, keep the cut-outs.
        layer = Image.new("RGB", art.size, (255, 255, 255))
        layer.paste(seal, (0, 0), seal)
        out = ImageChops.multiply(art, layer)
    else:
        out = art.copy()
        out.paste(seal, (0, 0), seal)
    out.save(out_path)


if __name__ == "__main__":
    light, dark, out_dir, text = sys.argv[1], sys.argv[2], Path(sys.argv[3]), sys.argv[4]
    if len(text) != 2:
        sys.exit("the seal takes two characters")
    out_dir.mkdir(parents=True, exist_ok=True)
    stamp(light, "light", out_dir / "light.png", text)
    stamp(dark, "dark", out_dir / "dark.png", text)
    print("stamped", out_dir / "light.png", out_dir / "dark.png")
