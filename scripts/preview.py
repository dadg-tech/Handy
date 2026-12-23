#!/usr/bin/env python3
"""Local development host for Handy's SwiftUI preview in a browser panel."""

import base64
import json
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

UI = Path(__file__).resolve().parents[1] / "macos-ui"
ICON = UI.parent / "backend" / "icons" / "icon.icns"
HTML = Path(__file__).with_suffix(".html")
BUILD = UI / ".build" / "preview"
SWIFT = ["swift", "build", "--package-path", str(UI), "--scratch-path", str(BUILD),
         "-Xswiftc", "-DHANDY_PREVIEW"]
APP = BUILD / "Handy Preview.app"
render_lock = threading.Lock()
status = {"revision": 0, "state": "building"}


def run(*args, **kwargs):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True, **kwargs).stdout.strip()


def build():
    run(*SWIFT)
    binary = Path(run(*SWIFT, "--show-bin-path")) / "HandyUI"
    with tempfile.TemporaryDirectory(dir=BUILD) as temp:
        bundle = Path(temp) / APP.name
        contents = bundle / "Contents"
        (contents / "MacOS").mkdir(parents=True)
        shutil.copy2(binary, contents / "MacOS" / "HandyPreview")
        (contents / "Resources").mkdir()
        shutil.copy2(ICON, contents / "Resources" / ICON.name)
        (contents / "Info.plist").write_bytes(plistlib.dumps({
            "CFBundleExecutable": "HandyPreview", "CFBundlePackageType": "APPL",
            "CFBundleIconFile": ICON.name,
            "CFBundleIdentifier": "com.pais.handy.development-preview",
            "LSUIElement": True,
        }))
        run("codesign", "--force", "--sign", "-", str(bundle))
        with render_lock:
            if APP.exists():
                APP.rename(Path(temp) / "old.app")
            bundle.rename(APP)


def watch():
    global status
    previous = None
    while True:
        files = [ICON, UI / "Package.swift", *(UI / "Sources").rglob("*.swift")]
        try:
            stamp = {path: path.stat().st_mtime_ns for path in files}
        except FileNotFoundError:  # Editor's atomic save.
            time.sleep(0.2)
            continue
        if stamp != previous:
            previous = stamp
            status = dict(revision=status["revision"], state="building")
            try:
                build()
                status = dict(revision=time.time_ns() // 1000000, state="ready")
                print("SwiftUI preview ready", flush=True)
            except (OSError, subprocess.CalledProcessError) as error:
                print(getattr(error, "stdout", "") or error, flush=True)
                status = dict(revision=status["revision"], state="failed")
        time.sleep(0.6)


def render(request):
    with render_lock, tempfile.TemporaryDirectory() as temp:
        directory = Path(temp)
        (directory / "request.json").write_bytes(request)
        run("open", "-g", "-n", "-W", str(APP), "--args", temp, timeout=12)
        if (directory / "error").exists():
            raise ValueError((directory / "error").read_text())
        frame = json.loads((directory / "frame.json").read_text())
        frame["png"] = base64.b64encode((directory / "frame.png").read_bytes()).decode("ascii")
        return frame


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, data, mime="application/json", code=200):
        self.send_response(code)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Frame-Options", "DENY")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.headers.get("Host") != self.server.address:
            return self.send_error(403)
        if self.path == "/":
            return self.reply(HTML.read_bytes(), "text/html; charset=utf-8")
        if self.path == "/status":
            return self.reply(json.dumps(status).encode())
        self.send_error(404)

    def do_POST(self):
        if (self.path != "/frame" or self.headers.get("Host") != self.server.address
                or self.headers.get("Origin") != "http://" + self.server.address
                or self.headers.get("Content-Type") != "application/json"):
            return self.send_error(403)
        size = self.headers.get("Content-Length", "")
        if not size.isdecimal() or not 0 < int(size) <= 1024:
            return self.send_error(400)
        try:
            frame = render(self.rfile.read(int(size)))
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            print(error, flush=True)
            return self.reply(b'{"error":"Render failed"}', code=500)
        self.reply(json.dumps(frame).encode())


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", int(os.getenv("HANDY_PREVIEW_PORT", "18425"))), Handler) as server:
        server.address = "%s:%d" % server.server_address
        print(f"Handy Preview at http://{server.address}/", flush=True)
        threading.Thread(target=watch, daemon=True).start()
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
