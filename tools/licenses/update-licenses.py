"""Rewrites THIRD-PARTY-LICENSES.txt, which is also built into the app.

Run it before a release and after changing dependencies. Needs cargo-about:
    cargo install cargo-about --locked --features cli
"""
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
FONTS = ROOT / "app" / "ui" / "fonts"
LINE = "=" * 80

crates = subprocess.run(
    ["cargo", "about", "generate", "--locked", "-m", str(ROOT / "app" / "Cargo.toml"),
     "-c", str(HERE / "about.toml"), str(HERE / "about.hbs")],
    check=True, stdout=subprocess.PIPE, encoding="utf-8",
).stdout

parts = ["""PixelTorrent includes the work of others, listed here with their licenses.

librqbit and its crates are a changed version of rqbit, kept at
https://github.com/PixelAxolotl/rqbit. librqbit-dualstack-sockets is changed too;
its changes are described in third-party/dualstack-sockets/PIXEL-PATCH.md.

The country database is IP Geolocation by DB-IP (https://db-ip.com), licensed
CC BY 4.0 (https://creativecommons.org/licenses/by/4.0/).
"""]
for name, notice in [
    ("DotGothic16", "OFL-DotGothic16.txt"),
    ("Zen Kaku Gothic New", "OFL-ZenKakuGothicNew.txt"),
]:
    text = (FONTS / notice).read_text(encoding="utf-8")
    parts.append(f"{LINE}\nSIL Open Font License 1.1 (OFL-1.1)\n\nUsed by:\n- the {name} font\n\n{text}\n")
parts.append(crates)

lines = [line.rstrip() for line in "\n".join(parts).replace("\r\n", "\n").split("\n")]
(ROOT / "THIRD-PARTY-LICENSES.txt").write_text("\n".join(lines).strip() + "\n", encoding="utf-8", newline="\n")
