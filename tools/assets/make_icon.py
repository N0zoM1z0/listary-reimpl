"""Draw the listary-reimpl app icon (blue rounded square, white magnifier).

Usage: python3 -I tools/assets/make_icon.py crates/app/res/app.ico
"""

import sys

from PIL import Image, ImageDraw

SIZE = 256
img = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle((8, 8, SIZE - 8, SIZE - 8), radius=56, fill=(26, 115, 232, 255))
# Magnifier: ring + handle.
cx, cy, r = 110, 108, 58
d.ellipse((cx - r, cy - r, cx + r, cy + r), outline=(255, 255, 255, 255), width=22)
d.line((cx + 42, cy + 42, 200, 196), fill=(255, 255, 255, 255), width=30)
d.ellipse((186, 182, 214, 210), fill=(255, 255, 255, 255))
img.save(sys.argv[1], sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (256, 256)])
print("wrote", sys.argv[1])
