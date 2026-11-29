"""Shrink a painting about its centre onto paper of its own colour.
    shrink.py IN OUT SCALE"""
import sys
from PIL import Image, ImageDraw, ImageFilter, ImageStat
src, out, scale = sys.argv[1], sys.argv[2], float(sys.argv[3])
art = Image.open(src).convert("RGB")
n = art.size[0]
# Paper colour: the median of a border strip, where there's no ink.
strip = art.crop((0, n - 40, n, n))
paper = tuple(int(v) for v in ImageStat.Stat(strip).median)
canvas = Image.new("RGB", art.size, paper)
m = round(n * scale)
small = art.resize((m, m), Image.LANCZOS)
# Feathered edge, so the seam between the scaled paper and the canvas vanishes.
mask = Image.new("L", (m, m), 0)
f = 48
ImageDraw.Draw(mask).rectangle((f, f, m - f, m - f), fill=255)
mask = mask.filter(ImageFilter.GaussianBlur(f / 2))
o = (n - m) // 2
canvas.paste(small, (o, o), mask)
canvas.save(out)
