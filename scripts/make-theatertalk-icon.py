"""Draws the TheaterTalk icon (1024x1024 PNG): stage curtains framing a
speech bubble with a voice waveform. Run: python3 scripts/make-theatertalk-icon.py"""
import math, sys
from PIL import Image, ImageDraw, ImageFilter

S = 1024
out = sys.argv[1] if len(sys.argv) > 1 else "branding/theatertalk-icon.png"

img = Image.new("RGB", (S, S))
px = img.load()
top, bottom = (34, 22, 48), (12, 8, 20)  # dark stage
for y in range(S):
    t = y / (S - 1)
    c = tuple(int(top[i] + (bottom[i] - top[i]) * t) for i in range(3))
    for x in range(S):
        px[x, y] = c
d = ImageDraw.Draw(img)

# Spotlight on the stage.
glow = Image.new("L", (S, S), 0)
ImageDraw.Draw(glow).ellipse((170, 250, 854, 900), fill=120)
glow = glow.filter(ImageFilter.GaussianBlur(120))
img = Image.composite(Image.new("RGB", (S, S), (120, 70, 60)), img, glow)
d = ImageDraw.Draw(img)

# Curtains: folds drawn as vertical bands, inner edge swept back.
def curtain(left):
    for i in reversed(range(14)):
        x0 = i * 20
        shade = 0.55 + 0.45 * (0.5 + 0.5 * math.cos(i * 1.3))
        col = (int(178 * shade), int(24 * shade), int(42 * shade))
        pts = []
        for y in range(0, S + 1, 16):
            t = y / S
            sweep = 230 * (t ** 1.6)
            x = x0 + 40 + sweep * (1 - i / 14)
            pts.append((x, y))
        pts = [(0, 0)] + pts + [(0, S)]
        if not left:
            pts = [(S - x, y) for x, y in pts]
        d.polygon(pts, fill=col)
curtain(True)
curtain(False)
# Valance across the top.
d.rectangle((0, 0, S, 120), fill=(150, 18, 34))
for i in range(9):
    cx = i * 128 + 64
    d.ellipse((cx - 70, 70, cx + 70, 170), fill=(150, 18, 34))
d.rectangle((0, 108, S, 116), fill=(222, 178, 82))

# Speech bubble.
bx0, by0, bx1, by1 = 262, 340, 762, 690
d.rounded_rectangle((bx0, by0, bx1, by1), radius=110, fill=(250, 246, 238))
d.polygon([(380, 680), (330, 800), (470, 688)], fill=(250, 246, 238))

# Waveform bars in gold.
bars = [0.35, 0.65, 1.0, 0.75, 0.45]
bw, gap = 46, 30
total = len(bars) * bw + (len(bars) - 1) * gap
x = (bx0 + bx1) / 2 - total / 2
cy = (by0 + by1) / 2
for h in bars:
    hh = 220 * h
    d.rounded_rectangle((x, cy - hh / 2, x + bw, cy + hh / 2), radius=bw / 2, fill=(206, 150, 40))
    x += bw + gap

img.save(out)
print("wrote", out)
