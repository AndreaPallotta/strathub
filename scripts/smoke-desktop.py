#!/usr/bin/env python3
"""Install a primary desktop package into a clean test environment and probe it."""

import base64
import http.client
import json
import os
import plistlib
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from html.parser import HTMLParser
from pathlib import Path


BASE = "http://127.0.0.1:8766"


class _DashboardAssets(HTMLParser):
    def __init__(self):
        super().__init__()
        self.entry = None

    def handle_starttag(self, tag, attrs):
        fields = dict(attrs)
        if tag == "script" and fields.get("type") == "module":
            self.entry = fields.get("src")


def one(directory, pattern):
    matches = list(directory.glob(pattern))
    if len(matches) != 1:
        raise RuntimeError(f"Expected one {pattern} in {directory}, found {matches}")
    return matches[0]


def install(bundle, scratch):
    destination = scratch / "installed"
    if sys.platform == "linux":
        subprocess.run(["dpkg-deb", "-x", one(bundle / "deb", "*.deb"), destination], check=True)
        return destination / "usr/bin/strathub_app"
    if sys.platform == "darwin":
        mount = scratch / "mounted"
        subprocess.run(
            ["hdiutil", "attach", "-readonly", "-nobrowse", "-mountpoint", mount, one(bundle / "dmg", "*.dmg")],
            check=True,
        )
        try:
            app = one(mount, "*.app")
            installed_app = destination / app.name
            shutil.copytree(app, installed_app, symlinks=True)
        finally:
            subprocess.run(["hdiutil", "detach", mount], check=True)
        if not (installed_app / "Contents/Resources/dashboard/index.html").is_file():
            raise RuntimeError("Desktop dashboard missing from the macOS bundle")
        with (installed_app / "Contents/Info.plist").open("rb") as file:
            executable = plistlib.load(file)["CFBundleExecutable"]
        return installed_app / "Contents/MacOS" / executable
    if sys.platform == "win32":
        subprocess.run(
            ["msiexec", "/a", one(bundle / "msi", "*.msi"), "/qn", f"TARGETDIR={destination}"],
            check=True,
        )
        return one(destination, "**/strathub_app.exe")
    raise RuntimeError(f"Unsupported smoke test platform {sys.platform}")


def fetch(path, headers=None, content_type=None):
    request = urllib.request.Request(BASE + path, headers=headers or {})
    # A host-level proxy should not receive local dashboard traffic.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(request, timeout=2) as response:
        if content_type and content_type not in response.headers.get_content_type():
            raise RuntimeError(f"Unexpected content type for {path}: {response.headers.get_content_type()}")
        return response.read()


def verify(process, version):
    for _ in range(120):
        if process.poll() is not None:
            raise RuntimeError(f"Desktop app stopped during startup ({process.returncode})")
        try:
            info = json.loads(fetch("/api/version"))
            break
        except (OSError, ValueError):
            time.sleep(0.25)
    else:
        raise RuntimeError("Desktop engine did not start")
    if info["version"] != version or info["mode"] != "paper":
        raise RuntimeError(f"Unexpected desktop version or mode: {info}")
    snapshot = json.loads(fetch("/api/snapshot"))
    if snapshot["mode"] != "paper" or not snapshot["strategies"]:
        raise RuntimeError("Desktop paper strategies unavailable")

    assets = _DashboardAssets()
    assets.feed(fetch("/").decode())
    if not assets.entry or not assets.entry.startswith("/assets/"):
        raise RuntimeError("Packaged dashboard entry point unavailable")
    fetch(assets.entry, content_type="javascript")

    connection = http.client.HTTPConnection("127.0.0.1", 8766, timeout=2)
    try:
        connection.request("GET", "/ws", headers={
            "Connection": "Upgrade",
            "Upgrade": "websocket",
            "Origin": BASE,
            "Sec-WebSocket-Version": "13",
            "Sec-WebSocket-Key": base64.b64encode(os.urandom(16)).decode("ascii"),
        })
        if connection.getresponse().status != 101:
            raise RuntimeError("Packaged dashboard WebSocket did not upgrade")
    finally:
        connection.close()

    try:
        fetch("/api/snapshot", {"Origin": "https://example.invalid"})
    except urllib.error.HTTPError as error:
        if error.code != 403:
            raise
    else:
        raise RuntimeError("Desktop accepted a request from another origin")


def main():
    bundle = Path(sys.argv[1]).resolve()
    version = sys.argv[2]
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 8766))
    with tempfile.TemporaryDirectory(prefix="strathub-desktop-") as temp:
        # On macOS the default temp path may start with a symlink (/var).
        # Tauri requires a symlink-free executable path to resolve bundle resources.
        scratch = Path(temp).resolve()
        binary = install(bundle, scratch)
        env = dict(os.environ)
        for name in ("XDG_DATA_HOME", "XDG_CONFIG_HOME", "LOCALAPPDATA", "APPDATA"):
            env[name] = str(scratch / name)
        command = [binary]
        if sys.platform == "linux" and not os.environ.get("DISPLAY"):
            command = ["xvfb-run", "-a", *command]
        separate_session = sys.platform == "linux"
        with (scratch / "desktop-output.log").open("w+") as output:
            process = subprocess.Popen(
                command, cwd=scratch, env=env, stdout=output, stderr=output,
                start_new_session=separate_session,
            )
            try:
                verify(process, version)
            except Exception:
                output.seek(0)
                print(output.read(), file=sys.stderr)
                raise
            finally:
                if separate_session:
                    try:
                        os.killpg(process.pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                elif process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
    print(f"Verified packaged StratHub {version} dashboard and paper API")


if __name__ == "__main__":
    main()
