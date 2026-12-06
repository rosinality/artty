"""Draw artty's interface icons (the title bar's and the sidebar's buttons)
as 48 px alpha masks, white = ink, tinted at run time like the program
icons. Line icons of one weight, drawn large and scaled down.

    uv run --no-project --with pillow python assets/icons/ui/make.py
"""

import os

from PIL import Image, ImageDraw

S = 192  # drawn at, then scaled to 48
W = 14  # stroke
OUT = os.path.dirname(os.path.abspath(__file__))


def canvas():
    im = Image.new("L", (S, S), 0)
    return im, ImageDraw.Draw(im)


def line(d, points):
    d.line(points, fill=255, width=W, joint="curve")
    for x, y in (points[0], points[-1]):
        d.ellipse((x - W / 2, y - W / 2, x + W / 2, y + W / 2), fill=255)


def box(d, x0, y0, x1, y1, r=26):
    d.rounded_rectangle((x0, y0, x1, y1), radius=r, outline=255, width=W)


def save(name, im):
    im.resize((48, 48), Image.LANCZOS).save(os.path.join(OUT, name + ".png"), optimize=True)


# The sidebar: a window with a column at its left.
im, d = canvas()
box(d, 22, 34, 170, 158)
line(d, [(72, 40), (72, 152)])
save("sidebar", im)

# The files drawer: a folder.
im, d = canvas()
line(d, [(28, 58), (28, 150), (164, 150), (164, 76), (98, 76), (82, 50), (36, 50), (28, 58)])
line(d, [(28, 92), (164, 92)])
save("drawer", im)

# Activity: a pulse.
im, d = canvas()
line(d, [(20, 104), (58, 104), (80, 52), (112, 148), (134, 92), (172, 92)])
save("activity", im)

# An agent's thread: a speech bubble.
im, d = canvas()
d.rounded_rectangle((24, 36, 168, 132), radius=30, outline=255, width=W)
line(d, [(60, 128), (48, 162), (96, 130)])
save("thread", im)

# A new tab: a plus.
im, d = canvas()
line(d, [(96, 40), (96, 152)])
line(d, [(40, 96), (152, 96)])
save("plus", im)

# A new workspace: a plus in a square.
im, d = canvas()
box(d, 30, 30, 162, 162, 30)
line(d, [(96, 66), (96, 126)])
line(d, [(66, 96), (126, 96)])
save("workspace", im)

# Group by agent: stacked layers.
im, d = canvas()
line(d, [(96, 34), (164, 70), (96, 106), (28, 70), (96, 34)])
line(d, [(28, 104), (96, 140), (164, 104)])
line(d, [(28, 136), (96, 172), (164, 136)])
save("group", im)
# Sessions: a card with another behind it (what's running, asleep, past).
im, d = canvas()
box(d, 24, 62, 136, 162, 24)
line(d, [(56, 30), (148, 30)])
d.arc((128, 30, 168, 70), 270, 360, fill=255, width=W)
line(d, [(168, 50), (168, 130)])
save("sessions", im)
# Split right: a pane with a line down its middle.
im, d = canvas()
box(d, 26, 38, 166, 154, 24)
line(d, [(96, 42), (96, 150)])
save("split-right", im)

# Split down: a pane with a line across its middle.
im, d = canvas()
box(d, 26, 38, 166, 154, 24)
line(d, [(30, 96), (162, 96)])
save("split-down", im)
# Zoom: arrows out to two corners.
im, d = canvas()
line(d, [(108, 84), (152, 40)])
line(d, [(112, 40), (152, 40), (152, 80)])
line(d, [(84, 108), (40, 152)])
line(d, [(40, 112), (40, 152), (80, 152)])
save("zoom", im)

# Close: a cross.
im, d = canvas()
line(d, [(52, 52), (140, 140)])
line(d, [(140, 52), (52, 140)])
save("close", im)
print("icons in", OUT)
