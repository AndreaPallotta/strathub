#!/usr/bin/env python3
"""Collect platform installers and package the CLI with its prebuilt dashboard."""

import json
import os
import shutil
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

INSTALLER_SUFFIXES = {
    "appimage": "AppImage",
    "deb": "deb",
    "dmg": "dmg",
    "msi": "msi",
    "nsis": "exe",
}


def main():
    git_ref = os.environ.get("GITHUB_REF", "")
    if git_ref.startswith("refs/tags/"):
        subprocess.run(
            [sys.executable, Path(__file__).with_name("release-readiness.py"),
             "--tag", git_ref.removeprefix("refs/tags/"), "--repository", os.environ["GITHUB_REPOSITORY"]],
            check=True,
        )
    target = os.environ["TARGET"]
    executable = os.environ["EXECUTABLE"]
    name = f"strathub-cli-{target}"
    binary = Path("target") / target / "release" / executable
    dashboard = Path("ui/dist")
    if not (dashboard / "index.html").is_file():
        raise FileNotFoundError(f"Missing production dashboard at {dashboard}")

    bundle_dir = Path("src-tauri/target") / target / "release/bundle"
    version = json.loads(Path("src-tauri/tauri.conf.json").read_text(encoding="utf-8"))["version"]
    subprocess.run(
        [sys.executable, Path(__file__).with_name("smoke-desktop.py"), bundle_dir, version],
        check=True,
    )

    assets = Path("release-assets")
    assets.mkdir(exist_ok=True)
    if executable.endswith(".exe"):
        with zipfile.ZipFile(assets / f"{name}.zip", "w", zipfile.ZIP_DEFLATED) as archive:
            archive.write(binary, f"{name}/{executable}")
            for path in sorted(dashboard.rglob("*")):
                if path.is_file():
                    archive.write(path, f"{name}/{path.as_posix()}")
    else:
        with tarfile.open(assets / f"{name}.tar.gz", "w:gz") as archive:
            archive.add(binary, f"{name}/{executable}")
            archive.add(dashboard, f"{name}/ui/dist")

    for bundle in os.environ["BUNDLES"].split(","):
        suffix = INSTALLER_SUFFIXES[bundle]
        installers = sorted((bundle_dir / bundle).glob(f"*.{suffix}"))
        if not installers:
            raise FileNotFoundError(f"No {bundle} installer in {bundle_dir}")
        for path in installers:
            shutil.copy2(path, assets / f"{target}-{path.name}")


if __name__ == "__main__":
    main()
