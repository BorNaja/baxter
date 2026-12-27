#!/usr/bin/env python3
"""Runs and drives baxter's GUI in a headless gamescope. See ../SKILL.md."""

import ctypes as c
import http.server
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[4]
WORK = REPO / "target/gui-check"
SESSION = WORK / "session"
SERVER = WORK / "server.pid"
PORT = 8765
SIZE = 60_000_000
# The masks of X
MODIFIERS = {"shift": 1, "ctrl": 4, "alt": 8}


def wait_for(what, check, seconds=15):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if found := check():
            return found
        time.sleep(0.1)
    sys.exit(f"Timed out: {what}. See {WORK / 'gui.log'}")


def session():
    """The process, X display and gamescope socket of the running GUI, or None"""
    try:
        pid, display, socket = SESSION.read_text().split()
        return (int(pid), display, socket) if comm(pid) == "baxter" else None
    except (OSError, ValueError):
        return None


def comm(pid):
    try:
        return Path(f"/proc/{pid}/comm").read_text().strip()
    except OSError:
        return None


class Screen:
    """The X display of the GUI"""

    def __init__(self, display):
        self.x, self.test = c.CDLL("libX11.so.6"), c.CDLL("libXtst.so.6")
        self.x.XOpenDisplay.restype = c.c_void_p
        for name in ("XStringToKeysym", "XInternAtom", "XDefaultRootWindow"):
            getattr(self.x, name).restype = c.c_ulong
        self.d = c.c_void_p(self.x.XOpenDisplay(display.encode()))
        if not self.d.value:
            sys.exit(f"Cannot open display {display}")

    def window(self):
        """The one that can be closed"""
        root, parent, kids, count = c.c_ulong(), c.c_ulong(), c.POINTER(c.c_ulong)(), c.c_uint()
        top = c.c_ulong(self.x.XDefaultRootWindow(self.d))
        self.x.XQueryTree(self.d, top, c.byref(root), c.byref(parent), c.byref(kids), c.byref(count))
        for window in kids[: count.value]:
            atoms, n = c.POINTER(c.c_ulong)(), c.c_int()
            if self.x.XGetWMProtocols(self.d, c.c_ulong(window), c.byref(atoms), c.byref(n)) and n.value:
                return window
        return None

    def close_window(self):
        class ClientMessage(c.Structure):
            _fields_ = [("type", c.c_int), ("serial", c.c_ulong), ("sent", c.c_int), ("display", c.c_void_p),
                        ("window", c.c_ulong), ("message", c.c_ulong), ("format", c.c_int),
                        ("data", c.c_long * 5), ("rest", c.c_long * 24)]  # fmt: skip

        protocols, delete = (self.x.XInternAtom(self.d, name, 0) for name in (b"WM_PROTOCOLS", b"WM_DELETE_WINDOW"))
        window = self.window()
        event = ClientMessage(33, 0, 1, None, window, protocols, 32, (c.c_long * 5)(delete))
        self.x.XSendEvent(self.d, c.c_ulong(window), 0, 0, c.byref(event))
        self.x.XFlush(self.d)

    def press(self, fake, code):
        fake(self.d, code, 1, c.c_ulong(0))
        fake(self.d, code, 0, c.c_ulong(0))
        self.x.XFlush(self.d)
        time.sleep(0.04)

    def key(self, keysym, held=0):
        # A faked press of Ctrl itself changes no modifiers in gamescope's Xwayland
        self.hold(held)
        self.press(self.test.XTestFakeKeyEvent, self.x.XKeysymToKeycode(self.d, c.c_ulong(keysym)))
        self.hold(0)

    def hold(self, mask):
        self.x.XkbLockModifiers(self.d, 0x100, sum(MODIFIERS.values()), mask)
        self.x.XFlush(self.d)
        time.sleep(0.04)

    def mouse(self, x, y, button, times=1):
        self.test.XTestFakeMotionEvent(self.d, -1, x, y, c.c_ulong(0))
        self.x.XFlush(self.d)
        time.sleep(0.15)
        for _ in range(times):
            self.press(self.test.XTestFakeButtonEvent, button)

    def do(self, step, socket):
        name, _, value = step.partition(":")
        if name == "click":
            self.mouse(*map(int, value.split(",")), button=1)
        elif name == "scroll":
            x, y, ticks = map(int, value.split(","))
            self.mouse(x, y, 5 if ticks > 0 else 4, abs(ticks))
        elif name == "type":
            for char in value:
                self.key(ord(char))
        elif name == "key":
            *held, last = value.split("+")
            self.key(self.x.XStringToKeysym(last.encode()), sum(MODIFIERS[name] for name in held))
        elif name == "close":
            self.close_window()
        elif name == "resize":
            self.x.XResizeWindow(self.d, c.c_ulong(self.window()), *map(int, value.split(",")))
            self.x.XFlush(self.d)
            time.sleep(0.5)
        elif name == "wait":
            time.sleep(float(value))
        elif name == "shot":
            screenshot(value, socket)
        else:
            sys.exit(f"Unknown step: {step}")


def screenshot(name, socket):
    path = WORK / f"{name}.png"
    path.unlink(missing_ok=True)
    env = {**os.environ, "GAMESCOPE_WAYLAND_DISPLAY": socket}
    subprocess.run(["gamescopectl", "screenshot", str(path)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    # gamescope writes it in the background, and a PNG ends with IEND
    wait_for(f"no screenshot {path}", lambda: path.is_file() and b"IEND" in path.read_bytes()[-12:])
    print(path)


def start(fresh, download, size):
    if session():
        sys.exit("The GUI runs already")
    subprocess.run(["cargo", "build", "--quiet"], cwd=REPO, check=True)
    if fresh:
        stop_server()
        shutil.rmtree(WORK, ignore_errors=True)
    config, history = WORK / "config/baxter/config.toml", WORK / "data/baxter/history.json"
    for folder in (config.parent, history.parent, WORK / "sync"):
        folder.mkdir(parents=True, exist_ok=True)
    if not config.exists():
        config.write_text(f'output_dir = "{WORK}/out"\nrsync_destination = "{WORK}/sync"\nnotifications = false\n')
    if download:
        queue_download(history)
    SESSION.unlink(missing_ok=True)
    xdg = {f"XDG_{name}_HOME": str(WORK / name.lower()) for name in ("CONFIG", "DATA", "CACHE")}
    run = 'echo "$$ $DISPLAY $GAMESCOPE_WAYLAND_DISPLAY" > "$1"; unset WAYLAND_DISPLAY; exec "$2"'
    width, height = size.split(",")
    size = ["-W", width, "-H", height, "-w", width, "-h", height]
    # The time limit is for a session that nobody stopped
    command = ["timeout", "1800", "gamescope", "--backend", "headless", *size, "--"]
    command += ["sh", "-c", run, "sh", str(SESSION), str(REPO / "target/debug/baxter")]
    with open(WORK / "gui.log", "w") as log:
        subprocess.Popen(command, env={**os.environ, **xdg}, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
    _, display, _ = wait_for("the GUI did not start", session)
    screen = Screen(display)
    wait_for("no window", screen.window)
    # It opens at a size of its own
    screen.do(f"resize:{width},{height}", None)
    # The first feed and its covers
    time.sleep(4)
    print("Running")


def close():
    running = session()
    if not running:
        print("Not running")
        return
    # It stops the downloads as closing the window does, but without the question before that
    pid, _, _ = running
    os.kill(pid, signal.SIGTERM)
    wait_for("the GUI did not close", lambda: comm(pid) != "baxter")
    print("Closed")


def queue_download(history):
    """Serve a slow file, and make it the only download"""
    stop_server()
    with open(WORK / "server.log", "w") as log:
        server = subprocess.Popen([sys.executable, __file__, "serve"], stdout=log, stderr=log, start_new_session=True)
    SERVER.write_text(str(server.pid))
    entry = {"id": 1, "title": "Test Comic #1 (2024)", "url": f"http://127.0.0.1:{PORT}/test"}
    entry |= {"destination": f"{WORK}/out", "state": "Queued"}
    history.write_text(json.dumps({"schema_version": 1, "items": [entry]}))


def stop_server():
    try:
        pid = int(SERVER.read_text())
        # The number may belong to another program by now
        if b"gui.py" in Path(f"/proc/{pid}/cmdline").read_bytes():
            os.kill(pid, signal.SIGTERM)
    except (OSError, ValueError):
        pass
    SERVER.unlink(missing_ok=True)


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        print(self.path, "Range:", self.headers.get("Range"), flush=True)

    def do_GET(self):
        if "/dls/" not in self.path:
            link = f"http://127.0.0.1:{PORT}/getcomics.org/dls/1"
            self.send_response(200)
            self.end_headers()
            self.wfile.write(f"<h1>Test Comic</h1><a href='{link}' class='aio-red' title='DOWNLOAD NOW'>DOWNLOAD NOW</a>".encode())
            return
        at = int(self.headers.get("Range", "bytes=0-").removeprefix("bytes=").split("-")[0])
        self.send_response(206 if at else 200)
        if at:
            self.send_header("Content-Range", f"bytes {at}-{SIZE - 1}/{SIZE}")
        self.send_header("Content-Length", str(SIZE - at))
        self.send_header("Content-Disposition", 'attachment; filename="Test Comic 1.pdf"')
        self.end_headers()
        try:
            while at < SIZE:
                n = min(400_000, SIZE - at)
                self.wfile.write(b"x" * n)
                at += n
                time.sleep(0.1)
        except OSError:
            pass  # The download was stopped


def main():
    command, *rest = sys.argv[1:] or ["help"]
    sizes = [option.removeprefix("--size=") for option in rest if option.startswith("--size=")]
    if command == "start" and len(sizes) <= 1 and {o for o in rest if not o.startswith("--size=")} <= {"--fresh", "--download"}:
        start("--fresh" in rest, "--download" in rest, *(sizes or ["1200,820"]))
    elif command == "do" and rest:
        _, display, socket = session() or sys.exit("The GUI is not running")
        screen = Screen(display)
        for step in rest:
            screen.do(step, socket)
    elif command == "close":
        close()
    elif command == "stop":
        close()
        stop_server()
    elif command == "serve":
        http.server.ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
    else:
        sys.exit("Usage: gui.py start [--fresh] [--download] [--size=W,H] | do STEP... | close | stop")


main()
