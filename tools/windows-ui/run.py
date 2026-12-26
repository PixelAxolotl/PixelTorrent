"""Opens the real app on Windows, uses it and saves pictures."""
import ctypes, os, shutil, subprocess, sys, time, traceback
from pathlib import Path
from PIL import ImageGrab
from pywinauto import Desktop, mouse

ctypes.windll.shcore.SetProcessDpiAwareness(2)
ROOT = Path(os.environ["RUNNER_TEMP"]) / "pt"
SHOTS = Path("shots"); SHOTS.mkdir(exist_ok=True)
shutil.rmtree(ROOT, ignore_errors=True); ROOT.mkdir()
EXE = ROOT / "app" / "PixelTorrent.exe"; EXE.parent.mkdir()
shutil.copy(sys.argv[1], EXE)
DATA = Path(os.environ["APPDATA"]) / "pixeltorrent"

def shot(name):
    ImageGrab.grab(all_screens=True).convert("RGB").save(SHOTS / f"{name}.jpg", quality=70)

def win(title="PixelTorrent", timeout=30):
    w = Desktop(backend="uia").window(title_re=title, top_level_only=True)
    w.wait("exists visible", timeout=timeout)
    return w

print("screen", ImageGrab.grab().size, "session", os.environ.get("SESSIONNAME"))
shot("00-desktop")
p = subprocess.Popen([str(EXE)])
try:
    time.sleep(8)
    print("running", p.poll())
    for w in Desktop(backend="uia").windows():
        print("window", repr(w.window_text()), w.class_name(), w.rectangle())
    shot("01-start")
    w = win()
    t = time.time(); kids = w.descendants(); print("tree", len(kids), time.time() - t)
    for k in kids[:120]:
        print(" ", k.element_info.control_type, repr(k.window_text()), k.rectangle())
    r = w.rectangle(); mouse.click(coords=(r.left + 590, r.top + 60)); time.sleep(2); shot("02-mouse-click")
except Exception:
    traceback.print_exc(); shot("99-error")
log = DATA / "logs" / "pixeltorrent.log"
print(log.read_text(encoding="utf-8")[-5000:] if log.exists() else "no log")
p.kill()
