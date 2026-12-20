"""Builds app/assets icons from the logo grid in logo.svg / logo-dark.svg.

icon.ico/png       dark tile, light P (used when the app theme is dark)
icon-light.ico/png light tile, dark P (used when the app theme is light)
The 6x7 glyph sits exactly centred on a 18-unit grid (cells are 2 units).
"""
import io, struct
from pathlib import Path
from PIL import Image

PINK = (0xF0, 0x82, 0x9C, 255)
THEMES = {
    "": ((0x17, 0x19, 0x1F, 255), (0xEC, 0xE9, 0xE2, 255)),            # dark tile
    "-light": ((0xF6, 0xF4, 0xEE, 255), (0x17, 0x19, 0x1F, 255)),      # light tile
}
CELLS = [(0,0),(1,0),(2,0),(3,0),(0,1),(4,1),(0,2),(4,2),(0,3),(1,3),(2,3),(3,3),(0,4),(0,5),(0,6)]
UNITS, CELL, OX, OY = 18, 2, 3, 2  # glyph 12x14 units -> offsets 3 and 2 centre it

def master(bg, fg, scale=32):
    img = Image.new("RGBA", (UNITS * scale,) * 2, bg)
    px = img.load()
    def fill(cx, cy, col):
        x0, y0 = (OX + cx * CELL) * scale, (OY + cy * CELL) * scale
        for y in range(y0, y0 + CELL * scale):
            for x in range(x0, x0 + CELL * scale):
                px[x, y] = col
    for c in CELLS: fill(*c, fg)
    fill(5, 3, PINK)
    return img

out = Path(__file__).resolve().parent.parent / "app" / "assets"
sizes = [16, 24, 32, 48, 64, 128, 256]
for suffix, (bg, fg) in THEMES.items():
    m = master(bg, fg)
    m.resize((256, 256), Image.BOX).save(out / f"icon{suffix}.png")
    imgs = []
    for s in sizes:
        b = io.BytesIO(); m.resize((s, s), Image.BOX).save(b, "PNG"); imgs.append((s, b.getvalue()))
    head = struct.pack("<HHH", 0, 1, len(imgs))
    off = 6 + 16 * len(imgs)
    ents, data = b"", b""
    for s, p in imgs:
        ents += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(p), off + len(data))
        data += p
    (out / f"icon{suffix}.ico").write_bytes(head + ents + data)
