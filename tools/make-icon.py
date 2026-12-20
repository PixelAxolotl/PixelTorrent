"""Builds app/assets/icon.ico (and icon.png) from the logo grid in logo-dark.svg."""
import io, struct, sys
from pathlib import Path
from PIL import Image

BG, FG, ACCENT = (0x17, 0x19, 0x1F, 255), (0xEC, 0xE9, 0xE2, 255), (0xF0, 0x82, 0x9C, 255)
CELLS = [(0,0),(1,0),(2,0),(3,0),(0,1),(4,1),(0,2),(4,2),(0,3),(1,3),(2,3),(3,3),(0,4),(0,5),(0,6)]
GRID, OX, OY = 10, 2, 1

def render(size):
    img = Image.new("RGBA", (size, size), BG)
    px = img.load()
    for y in range(size):
        for x in range(size):
            cx, cy = x * GRID // size - OX, y * GRID // size - OY
            if (cx, cy) in CELLS: px[x, y] = FG
            elif (cx, cy) == (5, 3): px[x, y] = ACCENT
    return img

out = Path(__file__).resolve().parent.parent / "app" / "assets"
sizes = [16, 24, 32, 48, 64, 128, 256]
render(256).save(out / "icon.png")
imgs = []
for s in sizes:
    b = io.BytesIO(); render(s).save(b, "PNG"); imgs.append((s, b.getvalue()))
head = struct.pack("<HHH", 0, 1, len(imgs))
off = 6 + 16 * len(imgs)
ents, data = b"", b""
for s, p in imgs:
    ents += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(p), off + len(data))
    data += p
(out / "icon.ico").write_bytes(head + ents + data)
