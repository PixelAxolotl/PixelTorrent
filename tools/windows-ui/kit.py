"""Local torrents, a web server for them, and hands and eyes for the app."""
import ctypes, hashlib, http.server, os, shutil, subprocess, threading, time
from ctypes import wintypes
from pathlib import Path
from PIL import ImageGrab
from pywinauto import Desktop, keyboard, mouse

ctypes.windll.shcore.SetProcessDpiAwareness(2)
user32 = ctypes.windll.user32
ROOT = Path(os.environ["RUNNER_TEMP"]) / "pt"
SHOTS = Path("shots")
DATA = Path(os.environ["APPDATA"]) / "pixeltorrent"
RESULTS = []


def benc(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, str):
        v = v.encode()
    if isinstance(v, bytes):
        return b"%d:" % len(v) + v
    if isinstance(v, list):
        return b"l" + b"".join(map(benc, v)) + b"e"
    items = sorted((k.encode(), x) for k, x in v.items())
    return b"d" + b"".join(benc(k) + benc(x) for k, x in items) + b"e"


def content(name, size):
    out, i = bytearray(), 0
    while len(out) < size:
        out += hashlib.sha512(f"{name}{i}".encode()).digest() * 64
        i += 1
    return bytes(out[:size])


def torrent(name, files, url=None, piece=65536):
    """`files` maps path to bytes; one named like the torrent makes a single-file one."""
    data = b"".join(files.values())
    pieces = b"".join(hashlib.sha1(data[i:i + piece]).digest() for i in range(0, len(data), piece))
    info = {"name": name, "piece length": piece, "pieces": pieces}
    if list(files) == [name]:
        info["length"] = len(data)
    else:
        info["files"] = [{"length": len(b), "path": p.split("/")} for p, b in files.items()]
    meta = {"info": info, "creation date": 1700000000}
    if url:
        meta["url-list"] = url
    return benc(meta), hashlib.sha1(benc(info)).hexdigest()


class Server:
    """Files by path, with ranges; `rate` is bytes a second for each answer."""

    def __init__(self):
        self.files, self.rate, self.sent = {}, None, 0
        outer = self

        class H(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):
                pass

            def do_GET(self):
                from urllib.parse import unquote
                body = outer.files.get(unquote(self.path))
                if body is None:
                    self.send_response(404); self.send_header("content-length", "0"); self.end_headers(); return
                rng, total = self.headers.get("range"), len(body)
                if rng:
                    a, b = rng.split("=")[1].split("-")
                    a = int(a); b = int(b) if b else total - 1
                    body = body[a:b + 1]
                    self.send_response(206); self.send_header("content-range", f"bytes {a}-{a + len(body) - 1}/{total}")
                else:
                    self.send_response(200)
                self.send_header("content-length", str(len(body))); self.end_headers()
                try:
                    for i in range(0, len(body), 16384):
                        self.wfile.write(body[i:i + 16384]); outer.sent += len(body[i:i + 16384])
                        if outer.rate:
                            time.sleep(16384 / outer.rate)
                except OSError:
                    pass

        self.http = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.http.daemon_threads = True
        self.http.handle_error = lambda *a: None  # the app hangs up when it closes
        self.url = f"http://127.0.0.1:{self.http.server_port}"
        threading.Thread(target=self.http.serve_forever, daemon=True).start()

    def add(self, name, files):
        for p, b in files.items():
            self.files[f"/{p}" if list(files) == [name] else f"/{name}/{p}"] = b
        single = list(files) == [name]
        return torrent(name, files, f"{self.url}/{name}" if single else f"{self.url}/")


def big_screen():
    """The runner starts at 1024 x 768, smaller than the app's window."""
    import win32api, win32con
    modes, i = [], 0
    while True:
        try:
            modes.append(win32api.EnumDisplaySettings(None, i)); i += 1
        except Exception:
            break
    sizes = sorted({(m.PelsWidth, m.PelsHeight) for m in modes})
    want = next((s for s in ((1600, 1200), (1600, 900), (1440, 900), (1920, 1080), (1280, 1024)) if s in sizes), sizes[-1])
    m = next(m for m in modes if (m.PelsWidth, m.PelsHeight) == want)
    m.Fields = win32con.DM_PELSWIDTH | win32con.DM_PELSHEIGHT
    r = win32api.ChangeDisplaySettings(m, 0)
    time.sleep(2)
    info(f"screen {want}: {r}; now {user32.GetSystemMetrics(0)} x {user32.GetSystemMetrics(1)}")
    # The runner's own console is in the way of screenshots.
    h = user32.FindWindowW("CASCADIA_HOSTING_WINDOW_CLASS", None)
    if h:
        user32.ShowWindow(h, 6)


def shot(name):
    h = user32.FindWindowW(None, "System Properties")  # the runner's own note about its paging file
    if h:
        user32.PostMessageW(h, 0x0010, 0, 0); time.sleep(0.5)
    n = len(list(SHOTS.glob("*.jpg")))
    ImageGrab.grab(all_screens=True).convert("RGB").save(SHOTS / f"{n:02}-{name}.jpg", quality=65)


def check(what, ok, note=""):
    RESULTS.append(bool(ok))
    print(f"{'PASS' if ok else 'FAIL'}: {what}" + (f" ({note})" if note != "" else ""), flush=True)
    return ok


def info(text):
    print(f"info: {text}", flush=True)


def wait(what, seconds=30, step=0.3):
    end = time.time() + seconds
    while time.time() < end:
        got = what()
        if got:
            return got
        time.sleep(step)
    return None


def press(x, y, button="left"):
    """A click at a person's speed; an instant one is sometimes missed."""
    mouse.move((x, y)); time.sleep(0.15)
    mouse.press(button, (x, y)); time.sleep(0.08)
    mouse.release(button, (x, y)); time.sleep(0.6)


def windows_of(pid, visible=True):
    found = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(h, _):
        p = wintypes.DWORD(); user32.GetWindowThreadProcessId(h, ctypes.byref(p))
        if p.value == pid and (not visible or user32.IsWindowVisible(h)):
            t = ctypes.create_unicode_buffer(300); user32.GetWindowTextW(h, t, 300)
            c = ctypes.create_unicode_buffer(300); user32.GetClassNameW(h, c, 300)
            found.append((h, t.value, c.value))
        return True

    user32.EnumWindows(each, 0)
    return found


class App:
    def __init__(self, exe):
        self.exe, self.p = Path(exe), None

    def start(self, *args, wait_window=True):
        t = time.time()
        self.p = subprocess.Popen([str(self.exe), *args])
        if wait_window and not wait(self.main, 40):
            shot("no-window"); raise RuntimeError(f"no window; exit code {self.p.poll()}")
        if wait_window:
            info(f"window after {time.time() - t:.1f} s"); time.sleep(1.5)
            user32.SetWindowPos(self.main(), 0, 60, 30, 0, 0, 0x0005); self.front(); time.sleep(0.5)
        return self

    def attach(self, pid):
        class P:
            def __init__(s): s.pid = pid
            def poll(s): return None if windows_of(pid, False) else 0
        self.p = P()

    def main(self):
        return next((h for h, t, c in windows_of(self.p.pid) if t.startswith("PixelTorrent")), None)

    def window(self, title=None):
        for h, t, c in windows_of(self.p.pid):
            if (title is None and h == self.main()) or (title and title.lower() in t.lower()):
                return Desktop(backend="uia").window(handle=h).wrapper_object()
        return None

    def names(self, title=None):
        w = self.window(title)
        return [k.window_text() for k in w.descendants()] if w else []

    def find(self, name, title=None, exact=True, nth=0):
        w = self.window(title)
        if not w:
            return None
        hits = []
        for k in w.descendants():
            t = k.window_text()
            if (t == name or (not exact and name in t)) and "Menu" not in k.element_info.control_type:
                r = k.rectangle()
                if r.width() > 0 and r.height() > 0:
                    hits.append(k)
        # A button and the text in it have the same name: the outer one comes first.
        return hits[nth] if len(hits) > nth else None

    def has(self, name, title=None, seconds=0, exact=False):
        return bool(wait(lambda: self.find(name, title, exact), seconds or 0.1))

    def front(self, title=None):
        w = self.window(title)
        if w:
            try:
                w.set_focus()
            except Exception as e:
                info(f"focus: {e}")

    def click(self, name, title=None, exact=True, seconds=8, right=False, nth=0):
        k = wait(lambda: self.find(name, title, exact, nth), seconds)
        if not k:
            shot("missing"); raise RuntimeError(f"cannot find {name!r}; there is {[n for n in self.names(title) if n][14:60]}")
        r = k.rectangle(); x, y = (r.left + r.right) // 2, (r.top + r.bottom) // 2
        # The box of a tick is left of its long label.
        if r.width() > 400:
            x = r.left + 10
        press(x, y, "right" if right else "left")

    def type(self, text, clear=True):
        if clear:
            keyboard.send_keys("^a{DELETE}")
        keyboard.send_keys("".join("{%s}" % c if c in "+^%~(){}[]" else c for c in text), with_spaces=True, pause=0.01)
        time.sleep(0.4)

    def setting(self, query, title):
        """Scrolls to a setting through the search box on the Settings screen."""
        self.front(); self.click("Settings")
        k = self.find("Search settings")
        if k:
            self.click("Search settings")
        else:  # the last search is still in the box
            r = self.find("Settings").rectangle(); w = self.window().rectangle()
            press(w.left + 90, r.bottom + 45)
        self.type(query); time.sleep(0.6)
        self.click(title); time.sleep(0.8)

    def save_settings(self):
        self.click("Save settings"); time.sleep(1)

    def close(self, seconds=25):
        """Asks the window to close like the X does; returns the seconds it took."""
        h, t = self.main(), time.time()
        user32.PostMessageW(h, 0x0010, 0, 0)
        done = wait(lambda: self.p.poll() is not None, seconds, 0.05)
        return time.time() - t if done else None

    def kill(self):
        if self.p and self.p.poll() is None:
            subprocess.run(["taskkill", "/f", "/pid", str(self.p.pid)], capture_output=True)
            time.sleep(1)


def fresh():
    shutil.rmtree(DATA, ignore_errors=True)


def log_tail(n=4000):
    f = DATA / "logs" / "pixeltorrent.log"
    return f.read_text(encoding="utf-8", errors="replace")[-n:] if f.exists() else "no log"
