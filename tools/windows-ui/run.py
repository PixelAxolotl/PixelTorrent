"""Uses the real app on Windows like a person would: `run.py PixelTorrent.exe SCENARIO`."""
import hashlib, json, os, shutil, subprocess, sys, time, traceback, winreg
from PIL import ImageGrab
from pywinauto import Desktop, keyboard, mouse
import kit
from kit import *

SHOTS.mkdir(exist_ok=True)
shutil.rmtree(ROOT, ignore_errors=True)
(ROOT / "app").mkdir(parents=True)
EXE = ROOT / "app" / "PixelTorrent.exe"
shutil.copy(sys.argv[1], EXE)
app, web = App(EXE), Server()
DOWN = DATA / "downloads"


def reg(path, name=""):
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as k:
            return winreg.QueryValueEx(k, name)[0]
    except OSError:
        return None


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest() if path.exists() else None


def found(name, data, root=DOWN):
    """The finished file, wherever under `root` the layout put it."""
    want = hashlib.sha256(data).hexdigest()
    return next((p for p in root.rglob("*") if p.name == name and p.is_file() and p.stat().st_size == len(data) and digest(p) == want), None)


def add_file(path):
    subprocess.run([str(EXE), str(path)], timeout=20)
    assert wait(lambda: app.window("Add"), 20), "no Add window"
    time.sleep(1)


def confirm_add():
    app.click("Add torrent", title="Add", nth=-1)
    wait(lambda: not app.window("Add"), 10)


def make(n, size, prefix="Clip"):
    out = []
    for i in range(1, n + 1):
        name = f"{prefix} {i:02}.bin"
        data = content(name, size)
        meta, ih = web.add(name, {name: data})
        path = ROOT / f"{name}.torrent"
        path.write_bytes(meta)
        out.append((name, data, path, ih))
    return out


def links():
    app.start()
    shot("start")
    app.setting("default app", "Open magnet links and .torrent files")
    app.click("Make PixelTorrent the default", seconds=4)
    time.sleep(3)
    shot("default-app")
    check("the magnet link type points at this exe", str(EXE) in (reg(r"Software\Classes\magnet\shell\open\command") or ""))
    subprocess.run(["taskkill", "/f", "/im", "SystemSettings.exe"], capture_output=True)
    ih = "0123456789abcdef0123456789abcdef01234567"
    link = f"magnet:?xt=urn:btih:{ih}&dn=Linked+Show"
    os.startfile(link)
    ok = wait(lambda: app.window("Add"), 20)
    time.sleep(1); shot("magnet-running")
    check("a magnet link opens the Add window of the running app", ok and app.has("Linked Show", "Add"))
    if ok:
        app.click("Cancel", title="Add", nth=-1)
    name, data, path, _ = make(1, 3_000_000)[0]
    os.startfile(path)
    ok = wait(lambda: app.window("Add"), 20); time.sleep(1); shot("torrent-file")
    check("a .torrent file opens the Add window", ok and app.has(name, "Add"))
    confirm_add()
    check("it downloads and the file is right", wait(lambda: found(name, data), 40))
    time.sleep(2); shot("downloaded")
    check("the app closes", app.close() is not None)
    os.startfile(link)
    pid = wait(lambda: next((int(l.split(",")[1].strip('"')) for l in subprocess.run(["tasklist", "/fo", "csv", "/nh", "/fi", "imagename eq PixelTorrent.exe"], capture_output=True, text=True).stdout.splitlines() if "PixelTorrent" in l), None), 20)
    if check("a magnet link starts the app when it is closed", pid):
        app.attach(pid)
        ok = wait(lambda: app.window("Add"), 30); time.sleep(1); shot("magnet-cold")
        check("and shows the Add window", ok and app.has("Linked Show", "Add"))


def closing():
    app.start()
    web.rate = 150_000
    clips = make(5, 12_000_000)
    for name, _, path, _ in clips:
        add_file(path); confirm_add()
    time.sleep(12); shot("five-running")
    took = app.close()
    check("closes with five downloads running", took is not None, f"{took and round(took, 2)} s")
    print("\n".join(l for l in log_tail(6000).splitlines() if "closing" in l))
    before = web.sent
    app.start(); time.sleep(4); shot("reopened")
    check("all five are back", all(app.has(n) for n, *_ in clips))
    resumed = [json.loads((DATA / "resumes" / f"{ih}.json").read_text(encoding="utf-8")) for *_, ih in clips]
    check("none was paused by closing", not any(r.get("paused") for r in resumed))
    time.sleep(6)

    # What Windows sends every window when it shuts down.
    t = time.time()
    for h, *_ in windows_of(app.p.pid, False):
        r = kit.wintypes.DWORD()
        user32.SendMessageTimeoutW(h, 0x0011, 0, 0, 2, 5000, kit.ctypes.byref(r))
    for h, *_ in windows_of(app.p.pid, False):
        r = kit.wintypes.DWORD()
        user32.SendMessageTimeoutW(h, 0x0016, 1, 0, 2, 5000, kit.ctypes.byref(r))
    info(f"shutdown messages answered in {time.time() - t:.2f} s")
    tail = log_tail(3000)
    app.kill()
    print(tail[-1500:])
    before = web.sent
    web.rate = None
    app.start(); time.sleep(3); shot("after-shutdown")
    check("all five are back after a Windows shutdown", all(app.has(n) for n, *_ in clips))
    ok = wait(lambda: all(found(n, d) for n, d, *_ in clips), 90)
    check("all five finish with the right contents", ok)
    total = sum(len(d) for _, d, *_ in clips)
    check("what was downloaded before was kept", web.sent - before < total, f"{(web.sent - before) / 1e6:.0f} of {total / 1e6:.0f} MB fetched after it")


def importing():
    backup = Path(os.environ["LOCALAPPDATA"]) / "qBittorrent" / "BT_backup"
    shutil.rmtree(backup.parent, ignore_errors=True); backup.mkdir(parents=True)
    lib = ROOT / "My Anime ライブラリ"
    want = {}
    for i in range(1, 13):
        single = i % 3 == 0
        name = f"[Axo] Show {i:02} - 01.mkv" if single else f"[Axo] Show {i:02} (Batch)"
        files = {name: content(name, 1_500_000)} if single else {f"Episode {e:02}.mkv": content(f"{name}{e}", 700_000) for e in (1, 2, 3)}
        meta, ih = torrent(name, files)
        save = lib / ("Finished" if i % 2 else "Seeding")
        for rel, data in files.items():
            p = save / rel if single else save / name / rel
            if i == 12:
                continue  # its files are gone
            p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(data)
            want[p] = hashlib.sha256(data).hexdigest()
        (backup / f"{ih}.torrent").write_bytes(meta)
        (backup / f"{ih}.fastresume").write_bytes(benc({
            "file-format": "libtorrent resume file", "file-version": 1, "info-hash": bytes.fromhex(ih),
            "save_path": str(save).replace("\\", "/"), "qBt-savePath": str(save).replace("\\", "/"),
            "qBt-category": "anime", "qBt-tags": ["weekly"], "paused": 1 if i == 5 else 0, "name": name}))
    stamps = {p: p.stat().st_mtime_ns for p in want}
    app.start()
    app.setting("qbittorrent", "Import from qBittorrent")
    app.click("Find my qBittorrent torrents"); time.sleep(3); shot("preview")
    button = wait(lambda: app.find("Import 1", exact=False), 15)
    if not check("the import finds the torrents", button, button and button.window_text()):
        print(app.names()); return
    app.click(button.window_text()); time.sleep(8); shot("imported")
    jobs = lambda: [json.loads(p.read_text(encoding="utf-8")) for p in (DATA / "resumes").glob("*.json")]
    check("eleven torrents are in the list", wait(lambda: len(jobs()) == 11, 20), len(jobs()))
    app.click("Torrents"); time.sleep(5); shot("list")
    app.click("Paused", nth=0); time.sleep(1); app.click("Show", exact=False, nth=0); app.click("Resume", exact=False)
    app.click("All"); time.sleep(6); shot("paused-one-resumed")
    check("the paused one is complete once resumed", app.names().count("100.0%") == 11, app.names().count("100.0%"))
    check("no file was changed", all(digest(p) == h for p, h in want.items()))
    check("no file was even rewritten", all(p.stat().st_mtime_ns == s for p, s in stamps.items()))
    check("closes", app.close() is not None)
    app.start(); time.sleep(5); shot("list-after-restart")
    check("still eleven after a restart", len(jobs()) == 11)


def shell():
    app.start()
    app.setting("theme", "System, light or dark theme")
    def bar():
        r = app.window().rectangle()
        return sum(ImageGrab.grab().getpixel((r.left + 500, r.top + 16))[:3])
    app.click("Dark"); time.sleep(1); shot("dark")
    check("the title bar is dark in the Dark theme", bar() < 250, bar())
    app.click("System"); time.sleep(1)
    key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
    def center():
        r = app.window().rectangle()
        return ImageGrab.grab().getpixel((r.left + 200, r.bottom - 20))
    seen, bars = [], []
    for light in (1, 0, 1):
        subprocess.run(["reg", "add", key, "/v", "AppsUseLightTheme", "/t", "REG_DWORD", "/d", str(light), "/f"], capture_output=True)
        r = kit.wintypes.DWORD()
        user32.SendMessageTimeoutW(0xFFFF, 0x001A, 0, "ImmersiveColorSet", 2, 2000, kit.ctypes.byref(r))
        time.sleep(3); app.front(); seen.append(sum(center()[:3])); bars.append(bar()); shot(f"system-{'light' if light else 'dark'}")
    check("the System theme follows Windows", seen[0] > 500 and seen[1] < 250 and seen[2] > 500, seen)
    check("and so does the title bar", bars[0] > 500 and bars[1] < 250 and bars[2] > 500, bars)

    app.setting("start when", "Start when I log in"); shot("startup-setting")
    app.click("Start at login, minimized to the tray")
    app.setting("tray", "Keep running in the tray")
    app.click("Keep running in the tray when I close the window (use Quit in the tray menu to exit)")
    app.setting("toast", "Tell me when a download finishes")
    app.click("Tell me when a download finishes", nth=-1)
    app.save_settings(); shot("saved")
    run = reg(r"Software\Microsoft\Windows\CurrentVersion\Run", "PixelTorrent")
    check("Start at login is registered", run and str(EXE) in run and "--minimized" in run, run)

    web.rate = 900_000
    name, data, path, _ = make(1, 9_000_000)[0]
    add_file(path); confirm_add(); time.sleep(4); shot("taskbar-progress"); 
    for i in range(4):
        ImageGrab.grab((900, 1140, 1100, 1200)).resize((800, 240)).save(SHOTS / f"taskbar-{i}.jpg"); time.sleep(1.5)
    check("downloads", wait(lambda: found(name, data), 60))
    time.sleep(1.5); shot("finished-notification")
    keyboard.send_keys("{VK_LWIN down}n{VK_LWIN up}"); time.sleep(2.5); shot("notification-center")
    info("look at notification-center: it should list Clip 01.bin")
    keyboard.send_keys("{ESC}"); time.sleep(1); app.front()
    app.click("Notices"); time.sleep(1); shot("notices")
    check("the Notices tab lists it", app.has("Clip 01"))

    pid = app.p.pid
    user32.PostMessageW(app.main(), 0x0010, 0, 0); time.sleep(3); shot("in-tray")
    check("closing keeps it running in the tray", app.p.poll() is None and not app.main())
    subprocess.run([str(EXE)], timeout=30)
    check("opening it again shows the same copy", wait(app.main, 10) and app.p.pid == pid)
    user32.PostMessageW(app.main(), 0x0010, 0, 0); time.sleep(2)
    tray = next((h for h, t, c in windows_of(pid, False) if "tray" in (c + t).lower()), None)
    print("hidden windows", windows_of(pid, False))
    try:
        bar = Desktop(backend="uia").window(class_name="Shell_TrayWnd")
        icons = [k for k in bar.descendants() if k.window_text()]
        print("taskbar", [k.window_text() for k in icons])
        icon = next((k for k in icons if k.window_text().startswith("PixelTorrent") and k.element_info.control_type == "Button"), None)
        more = next((k for k in icons if "hidden icons" in k.window_text().lower()), None)
        if more:
            more.click_input(); time.sleep(2); shot("hidden-icons")
            for w in Desktop(backend="uia").windows():
                for k in w.descendants() if "Overflow" in w.class_name() or "overflow" in w.window_text().lower() else []:
                    if k.window_text().startswith("PixelTorrent"):
                        icon = k
        if check("its icon is in the tray", icon):
            icon.click_input(button="right"); time.sleep(1.5); shot("tray-menu")
            menu = Desktop(backend="uia").window(class_name="#32768")
            print("menu", [k.window_text() for k in menu.descendants()])
            menu.child_window(title="Quit").click_input()
            check("Quit in the tray menu ends it", wait(lambda: app.p.poll() is not None, 20))
    except Exception:
        traceback.print_exc(); shot("tray-error")
    app.kill()

    # What Windows runs at login.
    app.p = subprocess.Popen(run)
    time.sleep(8); shot("login-start")
    check("the login command starts it hidden", app.p.poll() is None and not app.main())
    subprocess.run([str(EXE)], timeout=30)
    check("and it can be opened", wait(app.main, 10))


def lock():
    app.start()
    app.setting("pin", "App lock")
    for box in ("PIN or password", "PIN or password again"):
        app.click(box, nth=0); app.type("2468", clear=False)
    app.click("Turn on app lock"); time.sleep(2); shot("lock-on")
    check("the lock can be turned on", app.has("Lock now"))
    user32.ShowWindow(app.main(), 6); time.sleep(2)
    user32.ShowWindow(app.main(), 9); time.sleep(0.15); shot("restored-at-once"); time.sleep(2); app.front(); shot("locked")
    check("minimizing locks it", app.has("PixelTorrent is locked", seconds=5))
    app.click("PIN or password"); app.type("1111", clear=False); app.click("Unlock"); time.sleep(3); shot("wrong-pin")
    check("a wrong PIN stays locked", app.has("PixelTorrent is locked"))
    app.click("PIN or password") if app.find("PIN or password") else None
    app.type("2468"); app.click("Unlock"); time.sleep(3); shot("unlocked")
    check("the right PIN opens it", not app.has("PixelTorrent is locked"))
    check("closes", app.close() is not None)
    app.start(); shot("locked-at-start")
    check("it starts locked", app.has("PixelTorrent is locked"))


def portable():
    app.start()
    app.setting("portable", "Portable mode")
    app.click("Keep settings and the downloads list in a folder beside the program"); time.sleep(1)
    app.save_settings(); shot("portable-on")
    check("the marker is written", (EXE.parent / "portable.txt").exists())
    app.close()
    app.start(); time.sleep(2); beside = EXE.parent / "PixelTorrentData"
    shot("portable-running")
    check("the profile is beside the program", (beside / "settings.json").exists())
    app.setting("portable", "Portable mode")
    app.click("Keep settings and the downloads list in a folder beside the program"); time.sleep(1)
    app.save_settings(); app.close()
    check("turning it off removes the marker", not (EXE.parent / "portable.txt").exists())
    app.start(); time.sleep(1)
    check("the usual profile is in use again", (DATA / "instance.lock").exists())

    app.setting("shutdown", "When downloads finish")
    app.click("Quit"); time.sleep(1)
    web.rate = 400_000
    name, data, path, _ = make(1, 3_000_000)[0]
    add_file(path); confirm_add()
    wait(lambda: found(name, data), 60)
    ok = wait(lambda: app.has("Cancel"), 30); shot("countdown")
    check("Quit when finished shows a countdown", ok)
    if ok:
        app.click("Cancel"); time.sleep(3); shot("countdown-cancelled")
        check("Cancel stops it", app.p.poll() is None and not app.has("Cancel"))


def feed():
    eps, body = [], {}
    def rss():
        items = "".join(f"<item><title>{t}</title><guid>{ih}</guid><link>{web.url}/t/{ih}.torrent</link><pubDate>Fri, 25 Dec 2026 0{n}:00:00 GMT</pubDate></item>" for n, t, ih, *_ in reversed(eps))
        web.files["/feed.xml"] = f'<?xml version="1.0"?><rss version="2.0"><channel><title>Axo</title><link>{web.url}</link><description>x</description>{items}</channel></rss>'.encode()
    def episode(n):
        name = f"[Axo] Pixel Garden - S01E{n:02} (1080p) [HEVC].mkv"
        data = content(name, 2_000_000)
        meta, ih = web.add(name, {name: data})
        web.files[f"/t/{ih}.torrent"] = meta
        eps.append((n, name, ih, data)); rss()
    episode(1); episode(2)
    app.start()
    library = Path.home() / "Shows"; library.mkdir()  # on the drive of the downloads, or they are copied
    app.setting("tidy", "Tidy library")
    app.click("Add finished episodes of followed shows to a library folder")
    r = app.find("Library folder").rectangle()
    kit.press(r.right + 250, (r.top + r.bottom) // 2); app.type(str(library)); app.save_settings(); shot("tidy-on")
    app.click("Following"); app.click("Add a feed", exact=False); time.sleep(1); shot("add-feed")
    app.click("https://example.com/rss.xml"); app.type(web.url + "/feed.xml", clear=False)
    app.click("Add feed"); time.sleep(4); shot("feed-added")
    app.click("Update all"); time.sleep(4); shot("feed-items")
    app.click("Follow series", seconds=10); time.sleep(2); shot("follow-dialog")
    app.click("Confirm follow", nth=-1); time.sleep(2)
    check("the episodes so far download", wait(lambda: all(found(t, d) for _, t, _, d in eps), 60))
    shot("followed")
    episode(3)
    app.click("Update all")
    check("a new episode downloads by itself", wait(lambda: found(eps[2][1], eps[2][3]), 60))
    app.click("Torrents"); time.sleep(2); shot("episodes")
    tidy = library / "Pixel Garden" / "Season 01"
    ok = wait(lambda: all(found(f"Pixel Garden - S01E0{n}.mkv", d, tidy) for n, _, _, d in eps), 15)
    check("the tidy library has all three", ok, [str(p.relative_to(library)) for p in library.rglob("*") if p.is_file()])
    check("linked, so they use no extra space", ok and all(p.stat().st_nlink == 2 for p in tidy.iterdir()))


def calendar():
    app.start()
    app.click("Calendar"); time.sleep(1); shot("off")
    app.click("Turn on AniList"); time.sleep(3); shot("turned-on")
    app.click("All") if app.find("All") else None
    time.sleep(15); shot("all")
    card = next((n for n in app.names() if " episode " in n), None)
    if not check("shows from AniList are listed", card, card):
        print(app.names()); return
    app.click(card); time.sleep(2); shot("episode")
    mark = next((n for n in app.names() if n.startswith("Bookmark ")), None)
    app.click(mark); time.sleep(2); shot("bookmarked")
    check("a show can be bookmarked", app.has("Remove bookmark from "))
    app.close(); app.start(); app.click("Calendar"); time.sleep(5); shot("after-restart")
    check("the bookmark is kept", app.has("Remove bookmark from "))


name = sys.argv[2]
try:
    fresh(); big_screen()
    globals()[name]()
except Exception as e:
    print("".join(traceback.format_exc().splitlines(True)[-6:])[:600]); shot("error")
    check(f"{name} ran to the end", False, str(e)[:80])
finally:
    print("---- log\n" + log_tail(2500))
    app.kill()
print(f"{name}: {sum(RESULTS)} of {len(RESULTS)} passed")
sys.exit(0 if all(RESULTS) else 1)
