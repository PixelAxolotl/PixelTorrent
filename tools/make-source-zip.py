"""Packs the full source of the checked-out commit, with the rqbit fork.

The source zip that GitHub adds to a release leaves submodules out, so attach
this one to each release. Usage: python tools/make-source-zip.py [output.zip]
"""
import subprocess
import sys
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def git(*args, folder=ROOT):
    return subprocess.run(["git", "-C", str(folder), *args], check=True, stdout=subprocess.PIPE).stdout.decode()


def files(folder=""):
    """Tracked files below `folder`, going into submodules."""
    for entry in git("ls-files", "-z", "--stage", folder=ROOT / folder).split("\0"):
        if not entry:
            continue
        info, name = entry.split("\t", 1)
        path = f"{folder}/{name}" if folder else name
        if info.startswith("160000"):
            yield from files(path)
        else:
            yield path


if git("status", "--porcelain", "--untracked-files=no").strip():
    sys.exit("There are uncommitted changes, or the submodule is not at its pinned commit.")
if any(line.startswith("-") for line in git("submodule", "status").splitlines()):
    sys.exit("Run `git submodule update --init` first.")

version = tomllib.loads((ROOT / "app" / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
top = f"PixelTorrent-{version}-source"
out = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "app" / "target" / f"{top}.zip"
out.parent.mkdir(parents=True, exist_ok=True)
names = list(files())
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for name in names:
        z.write(ROOT / name, f"{top}/{name}")
print(out)
