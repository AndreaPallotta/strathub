#!/usr/bin/env python3
"""Exec the pinned, unprivileged systemd paper trial from a root-owned config."""

import argparse
import json
import os
from pathlib import Path
import re
import stat
import sys


TRIAL_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}")
REVISION = re.compile(r"[0-9a-f]{40}")
CONFIG_ROOT = Path("/etc/strathub-paper/trials")
STATE_ROOT = Path("/var/lib/strathub-paper/trials")


def load_config(trial_id, config_root=CONFIG_ROOT):
    if not TRIAL_ID.fullmatch(trial_id):
        raise ValueError("trial ID must use letters, digits, dot, underscore or dash")
    path = config_root / f"{trial_id}.json"
    for directory in (config_root, config_root.parent):
        directory_info = directory.lstat()
        if (stat.S_ISLNK(directory_info.st_mode) or not stat.S_ISDIR(directory_info.st_mode)
                or directory_info.st_uid != 0 or directory_info.st_mode & 0o022):
            raise ValueError("trial config directories must be root-owned and not group/world writable")
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o022:
        raise ValueError("trial config must be a non-writable regular file")
    if info.st_uid != 0:
        raise ValueError("trial config must be owned by root")
    value = json.loads(path.read_text(encoding="utf-8"))
    required = {"schema_version", "release_dir", "revision", "duration_minutes", "port",
                "min_free_bytes"}
    if (not isinstance(value, dict) or set(value) != required
            or not isinstance(value.get("schema_version"), int)
            or isinstance(value.get("schema_version"), bool) or value["schema_version"] != 1):
        raise ValueError("trial config has an unsupported schema or fields")
    if not isinstance(value["revision"], str) or not REVISION.fullmatch(value["revision"]):
        raise ValueError("trial revision must be a full lowercase commit SHA")
    if not isinstance(value["release_dir"], str):
        raise ValueError("release directory must be text")
    release = Path(value["release_dir"])
    if (not release.is_absolute() or release.is_symlink() or not release.is_dir()
            or release != Path("/opt/strathub/releases") / value["revision"]):
        raise ValueError("release directory must be the immutable path for this revision")
    resolved = release.resolve(strict=True)
    if resolved != release:
        raise ValueError("release path or one of its parents is a symlink")
    for directory in release.parents:
        directory_info = directory.lstat()
        if (stat.S_ISLNK(directory_info.st_mode) or not stat.S_ISDIR(directory_info.st_mode)
                or directory_info.st_uid != 0 or directory_info.st_mode & 0o022):
            raise ValueError("release parent directories must be root-owned and not group/world writable")
    marker = release / "REVISION"
    binary = release / "strathub"
    supervisor = release / "supervise-paper.py"
    dashboard = release / "ui" / "dist"
    readonly_paths = [release, release / "ui", dashboard, marker, binary, supervisor,
                      dashboard / "index.html"]
    for item in readonly_paths:
        info = item.lstat()
        if info.st_uid != 0 or info.st_mode & 0o222:
            raise ValueError(f"release entry must be root-owned and read-only: {item.relative_to(release)}")
    for item in (release / "ui", dashboard):
        if item.is_symlink() or not item.is_dir():
            raise ValueError(f"release is missing a regular directory: {item.relative_to(release)}")
    for item in (marker, binary, supervisor, dashboard / "index.html"):
        if item.is_symlink() or not item.is_file():
            raise ValueError(f"release is missing a regular file: {item.relative_to(release)}")
    if marker.read_text(encoding="ascii").strip() != value["revision"]:
        raise ValueError("trial config revision does not match its release marker")
    duration = value["duration_minutes"]
    port = value["port"]
    minimum = value["min_free_bytes"]
    if (not isinstance(duration, int) or isinstance(duration, bool) or not 1 <= duration <= 10080
            or not isinstance(port, int) or isinstance(port, bool) or not 1024 <= port <= 65535
            or not isinstance(minimum, int) or isinstance(minimum, bool) or minimum <= 0):
        raise ValueError("trial duration, port or storage threshold is outside its allowed range")
    return release, value


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trial", required=True)
    args = parser.parse_args()
    try:
        release, config = load_config(args.trial)
    except (OSError, ValueError, json.JSONDecodeError) as error:
        print(f"Paper service config rejected: {error}", file=sys.stderr)
        return 1
    run_dir = STATE_ROOT / args.trial
    if run_dir.is_symlink():
        print("Paper trial directory must not be a symlink", file=sys.stderr)
        return 1
    run_dir.mkdir(mode=0o700, parents=True, exist_ok=True)
    command = [
        sys.executable, str(release / "supervise-paper.py"),
        "--binary", str(release / "strathub"),
        "--run-dir", str(run_dir),
        "--duration-minutes", str(config["duration_minutes"]),
        "--port", str(config["port"]),
        "--dashboard-dir", str(release / "ui" / "dist"),
        "--max-restarts", "3",
        "--min-free-bytes", str(config["min_free_bytes"]),
        "--require-complete-coverage", "--service-mode",
    ]
    environment = {"PATH": "/usr/bin:/bin", "HOME": str(run_dir), "LANG": "C.UTF-8"}
    os.execve(sys.executable, command, environment)


if __name__ == "__main__":
    sys.exit(main())
