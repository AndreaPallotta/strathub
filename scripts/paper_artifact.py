#!/usr/bin/env python3
"""Assemble and verify an attested Linux paper-runner archive."""

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import tempfile


REVISION = re.compile(r"[0-9a-f]{40}")
MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
MAX_BUNDLE_BYTES = 64 * 1024 * 1024
MAX_UNPACKED_BYTES = 512 * 1024 * 1024
MAX_FILES = 10_000
REQUIRED_FILES = {"strathub", "supervise-paper.py", "start", "REVISION", "VERSION",
                  "start-paper-service.py", "systemd/strathub-paper@.service",
                  "paper-health.py", "paper_archive.py",
                  "SHA256SUMS", "ui/dist/index.html"}


def digest(stream):
    value = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        value.update(chunk)
    return value.hexdigest()


def file_digest(path):
    with path.open("rb") as stream:
        return digest(stream)


def _version(binary):
    result = subprocess.run([str(binary), "--version"], capture_output=True, text=True,
                            check=False, timeout=15)
    if result.returncode or not result.stdout.strip():
        raise ValueError("release CLI did not pass its --version smoke check")
    return result.stdout.strip().splitlines()[0]


def _copy_input(source, destination, executable=False):
    source = Path(source)
    if source.is_symlink() or not source.is_file():
        raise ValueError(f"Expected a regular input file: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(0o500 if executable else 0o444)


def _dashboard_files(source):
    root = Path(source)
    if root.is_symlink() or not root.is_dir() or not (root / "index.html").is_file():
        raise ValueError("Dashboard must be a regular directory containing index.html")
    files = []
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root)
        if path.is_symlink():
            raise ValueError("Dashboard must not contain symlinks")
        if path.is_file():
            if not _safe_name(f"ui/dist/{relative.as_posix()}"):
                raise ValueError("Dashboard contains an unsafe path")
            files.append((relative, path))
        elif not path.is_dir():
            raise ValueError("Dashboard contains a non-regular entry")
    return files


def _populate(root, binary, supervisor, launcher, service_launcher, systemd_unit,
              dashboard, revision):
    if not isinstance(revision, str) or not REVISION.fullmatch(revision):
        raise ValueError("Revision must be a full lowercase Git commit SHA")
    version = _version(Path(binary).absolute())
    dashboard_files = _dashboard_files(dashboard)
    _copy_input(binary, root / "strathub", executable=True)
    _copy_input(supervisor, root / "supervise-paper.py", executable=True)
    supervisor_dir = Path(supervisor).absolute().parent
    _copy_input(supervisor_dir / "paper-health.py", root / "paper-health.py")
    _copy_input(supervisor_dir / "paper_archive.py", root / "paper_archive.py")
    _copy_input(launcher, root / "start", executable=True)
    _copy_input(service_launcher, root / "start-paper-service.py", executable=True)
    _copy_input(systemd_unit, root / "systemd" / "strathub-paper@.service")
    (root / "REVISION").write_text(revision + "\n", encoding="ascii")
    (root / "REVISION").chmod(0o444)
    (root / "VERSION").write_text(version + "\n", encoding="utf-8")
    (root / "VERSION").chmod(0o444)
    for relative, source in dashboard_files:
        _copy_input(source, root / "ui" / "dist" / relative)

    files = {
        path.relative_to(root).as_posix(): file_digest(path)
        for path in sorted(root.rglob("*")) if path.is_file()
    }
    manifest = {
        "schema_version": 1,
        "target": "x86_64-unknown-linux-gnu",
        "revision": revision,
        "version": version,
        "files": files,
    }
    (root / "MANIFEST.json").write_text(
        json.dumps(manifest, sort_keys=True, indent=2) + "\n", encoding="utf-8")
    (root / "MANIFEST.json").chmod(0o444)
    checksums = [f"{file_digest(path)}  {path.relative_to(root).as_posix()}"
                 for path in sorted(root.rglob("*")) if path.is_file()]
    (root / "SHA256SUMS").write_text("\n".join(checksums) + "\n", encoding="utf-8")
    (root / "SHA256SUMS").chmod(0o444)
    return manifest


def assemble_directory(binary, supervisor, launcher, service_launcher, systemd_unit,
                       dashboard, revision, destination):
    destination = Path(destination).absolute()
    if destination.exists() or destination.is_symlink():
        raise ValueError("Refusing to overwrite an existing paper directory")
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.mkdir(mode=0o700)
    try:
        _populate(destination, binary, supervisor, launcher, service_launcher, systemd_unit,
                  dashboard, revision)
        _validate_directory(destination, revision)
        manifest = json.loads((destination / "MANIFEST.json").read_text(encoding="utf-8"),
                              object_pairs_hook=_unique_object)
        return manifest
    except Exception:
        shutil.rmtree(destination)
        raise


def assemble(binary, supervisor, launcher, service_launcher, systemd_unit,
             dashboard, revision, output):
    if not isinstance(revision, str) or not REVISION.fullmatch(revision):
        raise ValueError("Revision must be a full lowercase Git commit SHA")
    output = Path(output).absolute()
    if output.exists() or output.is_symlink():
        raise ValueError("Refusing to overwrite an existing paper artifact")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="paper-artifact-", dir=output.parent) as temporary:
        root = Path(temporary)
        _populate(root, binary, supervisor, launcher, service_launcher, systemd_unit,
                  dashboard, revision)
        with tarfile.open(output, "w:gz", compresslevel=9) as archive:
            for path in sorted(root.rglob("*")):
                if not path.is_file():
                    continue
                name = path.relative_to(root).as_posix()
                info = archive.gettarinfo(str(path), arcname=name)
                info.uid = info.gid = 0
                info.uname = info.gname = ""
                info.mtime = 0
                info.mode = 0o500 if name in {"strathub", "supervise-paper.py", "start",
                                               "start-paper-service.py"} else 0o444
                with path.open("rb") as stream:
                    archive.addfile(info, stream)
    _validate_archive(output, revision)
    return output


def _validate_directory(root, expected_revision=None):
    root = Path(root)
    files = {}
    for path in root.rglob("*"):
        if path.is_symlink():
            raise ValueError("Paper runner directory contains a symlink")
        if path.is_file():
            name = path.relative_to(root).as_posix()
            if not _safe_name(name):
                raise ValueError("Paper runner directory contains an unsafe path")
            files[name] = path
        elif not path.is_dir():
            raise ValueError("Paper runner directory contains a non-regular entry")
    if "MANIFEST.json" not in files or "SHA256SUMS" not in files:
        raise ValueError("Paper runner manifest or checksum list is missing")
    try:
        manifest = json.loads(files["MANIFEST.json"].read_text(encoding="utf-8"),
                              object_pairs_hook=_unique_object)
    except (OSError, json.JSONDecodeError) as error:
        raise ValueError("Paper runner manifest is invalid") from error
    if (not isinstance(manifest, dict) or manifest.get("schema_version") != 1
            or manifest.get("target") != "x86_64-unknown-linux-gnu"
            or not isinstance(manifest.get("revision"), str)
            or not REVISION.fullmatch(manifest["revision"])
            or (expected_revision is not None and manifest["revision"] != expected_revision)
            or not isinstance(manifest.get("version"), str)
            or not isinstance(manifest.get("files"), dict)):
        raise ValueError("Paper runner manifest has invalid metadata")
    expected_files = manifest["files"]
    if set(files) != set(expected_files) | {"MANIFEST.json", "SHA256SUMS"}:
        raise ValueError("Paper runner directory is missing or has unlisted files")
    if not REQUIRED_FILES.issubset(files):
        raise ValueError("Paper runner directory lacks a required file")
    actual = {}
    for name, expected in expected_files.items():
        if not _safe_name(name) or not isinstance(expected, str) or not re.fullmatch(r"[0-9a-f]{64}", expected):
            raise ValueError("Paper runner manifest contains an invalid file entry")
        actual[name] = file_digest(files[name])
        if actual[name] != expected:
            raise ValueError(f"Paper runner checksum failed: {name}")
    if (files["REVISION"].read_text(encoding="ascii").strip() != manifest["revision"]
            or files["VERSION"].read_text(encoding="utf-8").strip() != manifest["version"]):
        raise ValueError("Paper runner revision or version differs from its manifest")
    sums = {}
    for line in files["SHA256SUMS"].read_text(encoding="utf-8").splitlines():
        checksum, separator, name = line.partition("  ")
        if not separator or name in sums or not re.fullmatch(r"[0-9a-f]{64}", checksum):
            raise ValueError("Paper runner checksum list is invalid")
        sums[name] = checksum
    expected_sums = {**actual, "MANIFEST.json": file_digest(files["MANIFEST.json"])}
    if sums != expected_sums:
        raise ValueError("Paper runner checksum list differs from its files")
    for name in ("strathub", "supervise-paper.py", "start", "start-paper-service.py"):
        if not files[name].stat().st_mode & 0o111:
            raise ValueError(f"Paper runner executable lacks its executable bit: {name}")
    return manifest


def _safe_name(name):
    if not isinstance(name, str) or not name or any(char in name for char in "\\\x00\r\n"):
        return False
    path = PurePosixPath(name)
    return (path.as_posix() == name and not path.is_absolute()
            and all(part not in ("", ".", "..") for part in path.parts))


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("Duplicate field in paper manifest")
        result[key] = value
    return result


def _validate_archive(path, expected_revision=None):
    path = Path(path)
    if path.is_symlink() or not path.is_file() or path.stat().st_size > MAX_ARCHIVE_BYTES:
        raise ValueError("Archive is missing, not a regular file, or too large")
    try:
        archive = tarfile.open(path, "r:gz")
    except (OSError, tarfile.TarError) as error:
        raise ValueError("Paper archive is not a readable gzip tar") from error
    with archive:
        members = []
        by_name = {}
        total = 0
        for member in archive:
            if len(members) >= MAX_FILES:
                raise ValueError("Archive has an invalid file count")
            if not _safe_name(member.name) or not member.isfile() or member.name in by_name:
                raise ValueError("Archive contains an unsafe, duplicate, or non-regular entry")
            if member.size < 0:
                raise ValueError("Archive contains an invalid file size")
            total += member.size
            if total > MAX_UNPACKED_BYTES:
                raise ValueError("Archive expands beyond the size limit")
            members.append(member)
            by_name[member.name] = member

        manifest_member = by_name.get("MANIFEST.json")
        if manifest_member is None:
            raise ValueError("Archive manifest is missing")
        manifest_stream = archive.extractfile(manifest_member)
        if manifest_stream is None:
            raise ValueError("Archive manifest is unreadable")
        try:
            manifest = json.load(manifest_stream, object_pairs_hook=_unique_object)
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise ValueError("Archive manifest is invalid JSON") from error
        if (not isinstance(manifest, dict) or manifest.get("schema_version") != 1
                or manifest.get("target") != "x86_64-unknown-linux-gnu"
                or not isinstance(manifest.get("revision"), str)
                or not REVISION.fullmatch(manifest["revision"])
                or not isinstance(manifest.get("version"), str)
                or not manifest["version"].strip() or not isinstance(manifest.get("files"), dict)):
            raise ValueError("Archive manifest has invalid metadata")
        if expected_revision is not None and manifest["revision"] != expected_revision:
            raise ValueError("Archive revision differs from the requested source revision")
        if set(manifest["files"]) != set(by_name) - {"MANIFEST.json", "SHA256SUMS"}:
            raise ValueError("Archive is missing a file or contains an unlisted file")
        if not REQUIRED_FILES.issubset(by_name):
            raise ValueError("Archive lacks a required runner file")
        actual = {}
        for name, expected in manifest["files"].items():
            if not _safe_name(name) or not isinstance(expected, str) or not re.fullmatch(r"[0-9a-f]{64}", expected):
                raise ValueError("Archive manifest contains an invalid file entry")
            if any(part in ("run", "data", "recordings") for part in PurePosixPath(name).parts):
                raise ValueError("Paper archive must not contain recordings")
            stream = archive.extractfile(by_name[name])
            if stream is None:
                raise ValueError(f"Archive file checksum failed: {name}")
            with stream:
                actual[name] = digest(stream)
                if actual[name] != expected:
                    raise ValueError(f"Archive file checksum failed: {name}")
        revision_stream = archive.extractfile(by_name["REVISION"])
        version_stream = archive.extractfile(by_name["VERSION"])
        if (revision_stream is None or revision_stream.read().decode("ascii").strip() != manifest["revision"]
                or version_stream is None or version_stream.read().decode("utf-8").strip() != manifest["version"]):
            raise ValueError("Archive revision or version marker differs from its manifest")
        sums_stream = archive.extractfile(by_name["SHA256SUMS"])
        manifest_stream = archive.extractfile(by_name["MANIFEST.json"])
        if sums_stream is None or manifest_stream is None:
            raise ValueError("Archive checksums are unreadable")
        with sums_stream, manifest_stream:
            sum_lines = sums_stream.read().decode("utf-8").splitlines()
            manifest_hash = hashlib.sha256(manifest_stream.read()).hexdigest()
        checksums = {}
        for line in sum_lines:
            checksum, separator, name = line.partition("  ")
            if not separator or name in checksums or not re.fullmatch(r"[0-9a-f]{64}", checksum):
                raise ValueError("Archive checksum list is invalid")
            checksums[name] = checksum
        expected_checksums = {**actual, "MANIFEST.json": manifest_hash}
        if checksums != expected_checksums:
            raise ValueError("Archive checksum list differs from its files")
        for name in ("strathub", "supervise-paper.py", "start", "start-paper-service.py"):
            if not by_name[name].mode & 0o111:
                raise ValueError(f"Archive executable lacks its executable bit: {name}")
        return manifest


def _verify_attestation(archive, bundle, repository, revision, run=subprocess.run):
    if not isinstance(repository, str) or not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
        raise ValueError("Repository must be owner/name")
    if not REVISION.fullmatch(revision or ""):
        raise ValueError("Revision must be a full lowercase Git commit SHA")
    bundle = Path(bundle)
    if bundle.is_symlink() or not bundle.is_file():
        raise ValueError("Attestation bundle is missing or not a regular file")
    command = [
        "gh", "attestation", "verify", str(archive), "--bundle", str(bundle),
        "--repo", repository,
        "--signer-workflow", f"{repository}/.github/workflows/ci.yml",
        "--source-ref", "refs/heads/main", "--source-digest", revision,
    ]
    result = run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        detail = (result.stderr or result.stdout or "verification failed").strip().splitlines()
        raise ValueError(f"GitHub provenance verification failed: {detail[0][:240]}")


def install(archive, bundle, repository, revision, destination, run=subprocess.run):
    archive = Path(archive).absolute()
    bundle = Path(bundle).absolute()
    destination = Path(destination).absolute()
    if destination.exists() or destination.is_symlink():
        raise ValueError("Destination already exists; choose a new version directory")
    if not destination.parent.is_dir():
        raise ValueError("Destination parent directory does not exist")
    if not REVISION.fullmatch(revision or ""):
        raise ValueError("Revision must be a full lowercase Git commit SHA")
    if (archive.is_symlink() or not archive.is_file() or archive.stat().st_size > MAX_ARCHIVE_BYTES
            or bundle.is_symlink() or not bundle.is_file() or bundle.stat().st_size > MAX_BUNDLE_BYTES):
        raise ValueError("Archive and attestation bundle must be regular files")
    with tempfile.TemporaryDirectory(prefix=".paper-verify-", dir=destination.parent) as temporary:
        private = Path(temporary)
        verified_archive = private / "paper.tar.gz"
        verified_bundle = private / "attestation.jsonl"
        shutil.copyfile(archive, verified_archive)
        shutil.copyfile(bundle, verified_bundle)
        verified_archive.chmod(0o400)
        verified_bundle.chmod(0o400)
        if verified_archive.stat().st_size > MAX_ARCHIVE_BYTES:
            raise ValueError("Archive is too large")
        _verify_attestation(verified_archive, verified_bundle, repository, revision, run=run)
        manifest = _validate_archive(verified_archive, revision)
        destination.mkdir(mode=0o700)
        try:
            with tarfile.open(verified_archive, "r:gz") as package:
                for member in package:
                    target = destination.joinpath(*PurePosixPath(member.name).parts)
                    target.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                    source = package.extractfile(member)
                    if source is None:
                        raise ValueError("Archive file became unreadable during extraction")
                    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
                    if hasattr(os, "O_NOFOLLOW"):
                        flags |= os.O_NOFOLLOW
                    descriptor = os.open(target, flags, 0o600)
                    with source, os.fdopen(descriptor, "wb") as output:
                        shutil.copyfileobj(source, output, length=1024 * 1024)
                    os.chmod(target, 0o500 if member.name in {"strathub", "supervise-paper.py", "start",
                                                                "start-paper-service.py"} else 0o444)
        except Exception:
            shutil.rmtree(destination)
            raise
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    build = modes.add_parser("assemble", help="assemble the attested runner archive")
    build.add_argument("--binary", type=Path, required=True)
    build.add_argument("--supervisor", type=Path, required=True)
    build.add_argument("--launcher", type=Path, required=True)
    build.add_argument("--service-launcher", type=Path, required=True)
    build.add_argument("--systemd-unit", type=Path, required=True)
    build.add_argument("--dashboard", type=Path, required=True)
    build.add_argument("--revision", required=True)
    build.add_argument("--output", type=Path, required=True)
    local = modes.add_parser("assemble-directory", help="assemble a local trial directory")
    local.add_argument("--binary", type=Path, required=True)
    local.add_argument("--supervisor", type=Path, required=True)
    local.add_argument("--launcher", type=Path, required=True)
    local.add_argument("--service-launcher", type=Path, required=True)
    local.add_argument("--systemd-unit", type=Path, required=True)
    local.add_argument("--dashboard", type=Path, required=True)
    local.add_argument("--revision", required=True)
    local.add_argument("--destination", type=Path, required=True)
    install_parser = modes.add_parser("install", help="verify provenance and safely extract an archive")
    install_parser.add_argument("--archive", type=Path, required=True)
    install_parser.add_argument("--attestation", type=Path, required=True)
    install_parser.add_argument("--repository", required=True)
    install_parser.add_argument("--revision", required=True)
    install_parser.add_argument("--destination", type=Path, required=True)
    args = parser.parse_args()
    try:
        if args.mode == "assemble":
            result = assemble(args.binary, args.supervisor, args.launcher,
                              args.service_launcher, args.systemd_unit, args.dashboard,
                              args.revision, args.output)
            print(f"Assembled {result}")
        elif args.mode == "assemble-directory":
            manifest = assemble_directory(args.binary, args.supervisor, args.launcher,
                                          args.service_launcher, args.systemd_unit,
                                          args.dashboard, args.revision, args.destination)
            print(f"Prepared {manifest['version']} at revision {manifest['revision']}")
        else:
            manifest = install(args.archive, args.attestation, args.repository,
                               args.revision, args.destination)
            print(f"Verified and installed {manifest['version']} at revision {manifest['revision']}")
    except (OSError, ValueError, subprocess.SubprocessError, tarfile.TarError) as error:
        parser.exit(1, f"Paper artifact: {error}\n")


if __name__ == "__main__":
    main()
