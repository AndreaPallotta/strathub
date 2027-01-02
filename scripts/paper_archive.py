#!/usr/bin/env python3
"""Create, inspect, and restore verified local paper-run archives."""

import argparse
import fcntl
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import shutil
import stat
import subprocess
import tarfile
import tempfile

MAX_ARCHIVE_BYTES = 64 * 1024 * 1024 * 1024
MAX_UNPACKED_BYTES = 64 * 1024 * 1024 * 1024
MAX_ARCHIVE_MANIFEST_BYTES = 8 * 1024 * 1024
MAX_FILES = 100_000
RUNNER_TIMEOUT_SECONDS = 6 * 60 * 60
GPG_TIMEOUT_SECONDS = 6 * 60 * 60
DEFAULT_SCRATCH_RESERVE_BYTES = 1024 * 1024 * 1024
ACCOUNTING_FIELDS = (
    "initial_cash_usd", "cash_usd", "fills", "fees_usd", "total_pnl_usd",
    "realized_pnl_usd", "unrealized_pnl_usd", "ledger_exposure_usd",
    "position_cost_basis_usd", "open_positions",
)


def _json(path):
    def unique(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("duplicate JSON object key")
            result[key] = value
        return result
    return json.loads(Path(path).read_text(encoding="utf-8"), object_pairs_hook=unique)


def _safe_name(name):
    if not isinstance(name, str) or not name or any(c in name for c in "\\\x00\r\n"):
        return False
    path = PurePosixPath(name)
    return (path.as_posix() == name and not path.is_absolute()
            and all(part not in ("", ".", "..") for part in path.parts))


def _regular(path):
    path = Path(path)
    return not path.is_symlink() and path.is_file() and stat.S_ISREG(path.stat().st_mode)


def _digest(path):
    value = hashlib.sha256()
    with Path(path).open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            value.update(chunk)
    return value.hexdigest()


def _tree(root, prefix):
    root = Path(root)
    if root.is_symlink() or not root.is_dir():
        raise ValueError(f"expected a regular directory: {root}")
    items = []
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        name = f"{prefix}/{rel}"
        if not _safe_name(name) or path.is_symlink():
            raise ValueError("source contains an unsafe path or symlink")
        if path.is_dir():
            continue
        if not _regular(path):
            raise ValueError("source contains a non-regular file")
        items.append((name, path))
    return items


def _lock_closed_bundle(bundle):
    lock = Path(bundle) / "writer.lock"
    if not _regular(lock):
        raise ValueError("bundle writer lock is missing or unsafe")
    stream = lock.open("rb")
    try:
        fcntl.flock(stream.fileno(), fcntl.LOCK_SH | fcntl.LOCK_NB)
    except (BlockingIOError, OSError) as error:
        stream.close()
        raise ValueError("bundle is active or cannot be locked for a read-only archive") from error
    return stream


def budget(path, required_bytes, warning_free_percent=20):
    path = Path(path)
    if not path.is_dir() or path.is_symlink():
        raise ValueError("budget path must be an existing regular directory")
    usage = shutil.disk_usage(path)
    warning_bytes = usage.total * warning_free_percent // 100
    status = "insufficient" if usage.free < required_bytes else (
        "warning" if usage.free < warning_bytes else "ok")
    return {"status": status, "available_bytes": usage.free,
            "required_bytes": required_bytes, "warning_threshold_bytes": warning_bytes,
            "total_bytes": usage.total}


def _command(binary, args, timeout=RUNNER_TIMEOUT_SECONDS):
    try:
        result = subprocess.run([str(binary), *map(str, args)], capture_output=True,
                                text=True, check=False, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError("pinned runner command could not complete") from error
    if result.returncode:
        raise ValueError("pinned runner did not verify the paper bundle")
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise ValueError("pinned runner returned invalid JSON") from error


def _verified_reports(runner, bundle, manifest, summary, timeout=RUNNER_TIMEOUT_SECONDS):
    if not isinstance(manifest, dict) or not isinstance(summary, dict):
        raise ValueError("bundle manifest and summary must be JSON objects")
    replay = _command(runner, ["replay-run", bundle], timeout)
    audit = _command(runner, ["audit-run", bundle], timeout)
    review = _command(runner, ["review-run", bundle], timeout)
    if any(not isinstance(report, dict) for report in (replay, audit, review)):
        raise ValueError("pinned runner returned an invalid verification report")
    identity = (manifest.get("run_id"), manifest.get("git_revision"))
    for report in (replay, audit):
        if (report.get("run_id"), report.get("git_revision")) != identity:
            raise ValueError("runner report identity differs from the bundle")
    if audit.get("session_status") != "completed" or audit.get("final_summary_present") is not True:
        raise ValueError("audit did not verify a finalized recording")
    if replay.get("verified") is not True or replay.get("summary") != summary:
        raise ValueError("deterministic replay does not match the saved summary")
    if (review.get("run", {}).get("id"), review.get("run", {}).get("git_revision")) != identity:
        raise ValueError("review report identity differs from the bundle")
    if (review.get("run", {}).get("engine_version") != manifest.get("engine_version")
            or review.get("run", {}).get("bundle_schema_version") != manifest.get("schema_version")):
        raise ValueError("runner reader version differs from the bundle manifest")
    accounting = review.get("accounting")
    if not isinstance(accounting, dict) or not all(key in accounting for key in ACCOUNTING_FIELDS):
        raise ValueError("review report lacks balance, fee, or position accounting")
    return {"audit": audit, "replay": replay, "review": review,
            "accounting": {key: accounting[key] for key in ACCOUNTING_FIELDS}}


def _source_files(bundle, input_path=None, exits_path=None, logs=()):
    bundle = Path(bundle).absolute()
    if bundle.is_symlink() or not bundle.is_dir() or not bundle.name.endswith(".bundle"):
        raise ValueError("archive source must be a closed .bundle directory")
    requested_inputs = input_path if isinstance(input_path, (list, tuple)) else ([input_path] if input_path else [])
    if not requested_inputs:
        adjacent = bundle.with_name(bundle.name[:-7])
        if adjacent.exists() or adjacent.is_symlink():
            requested_inputs = [adjacent]
    candidates = _tree(bundle, "bundle")
    inputs = []
    for requested in requested_inputs:
        source = Path(requested).absolute()
        if not _regular(source):
            raise ValueError("raw compressed input is missing or not a regular file")
        with gzip.open(source, "rb") as stream:
            expanded = 0
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                expanded += len(chunk)
                if expanded > MAX_UNPACKED_BYTES:
                    raise ValueError("raw input expands beyond the archive size limit")
        inputs.append(source)
        candidates.append((f"inputs/raw/{source.name}", source))
    requested_exits = exits_path if isinstance(exits_path, (list, tuple)) else ([exits_path] if exits_path else [])
    known_exits = {Path(path).absolute() for path in requested_exits}
    for source in inputs:
        adjacent = Path(str(source) + ".exits.json")
        if adjacent.exists() or adjacent.is_symlink():
            known_exits.add(adjacent)
    if not inputs and not known_exits:
        adjacent = bundle.with_name(bundle.name[:-7] + ".exits.json")
        if adjacent.exists() or adjacent.is_symlink():
            known_exits.add(adjacent)
    for source in sorted(known_exits):
        if not _regular(source):
            raise ValueError("exit comparison is not a regular file")
        candidates.append((f"inputs/exits/{source.name}", source))
    for log in logs:
        log = Path(log).absolute()
        if not _regular(log):
            raise ValueError("log input is missing or not a regular file")
        candidates.append((f"logs/{log.name}", log))
    names = [name for name, _ in candidates]
    if len(names) != len(set(names)) or len(names) > MAX_FILES:
        raise ValueError("archive inputs contain duplicate names or too many files")
    return candidates


def _sync_file(path):
    with Path(path).open("rb") as stream:
        os.fsync(stream.fileno())


def _publish(source, destination):
    destination = Path(destination).absolute()
    if destination.exists() or destination.is_symlink():
        raise ValueError("refusing to overwrite an existing archive or restore directory")
    destination.parent.mkdir(parents=True, exist_ok=True)
    os.link(source, destination)
    Path(source).unlink()
    fd = os.open(destination.parent, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
    return destination


def _mounted_target(path):
    current = Path(path).resolve()
    while current != current.parent:
        if os.path.ismount(current):
            return current != Path("/")
        current = current.parent
    return False


def _runner_version(runner):
    try:
        result = subprocess.run([str(runner), "--version"], capture_output=True,
                                text=True, check=False, timeout=15)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError("exact runner is not executable") from error
    if result.returncode or not result.stdout.strip():
        raise ValueError("exact runner failed its --version check")
    return result.stdout.strip().splitlines()[0]


def _write_tar(path, candidates, reports, runner, runner_version, manifest, summary):
    files = {}
    all_sources = list(candidates) + [("runner/strathub", Path(runner))]
    report_bytes = {
        f"reports/{name}.json": (json.dumps(value, sort_keys=True, indent=2) + "\n").encode()
        for name, value in reports.items() if name in {"audit", "replay", "review"}
    }
    for name, source in all_sources:
        if not _safe_name(name) or not _regular(source):
            raise ValueError("archive input is unsafe or not a regular file")
        files[name] = {"sha256": _digest(source), "size": source.stat().st_size}
    for name, content in report_bytes.items():
        files[name] = {"sha256": hashlib.sha256(content).hexdigest(), "size": len(content)}
    archive_manifest = {
        "schema_version": 1,
        "run_id": manifest["run_id"],
        "git_revision": manifest["git_revision"],
        "runner_version": runner_version,
        "runner_sha256": files["runner/strathub"]["sha256"],
        "summary": summary,
        "accounting": reports["accounting"],
        "files": files,
    }
    with tarfile.open(path, "w:gz", compresslevel=6) as archive:
        for name, source in all_sources:
            if _digest(source) != files[name]["sha256"]:
                raise ValueError("archive input changed while packaging")
            info = tarfile.TarInfo(name)
            info.size = files[name]["size"]
            info.mode = 0o500 if name == "runner/strathub" else 0o400
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mtime = 0
            with Path(source).open("rb") as stream:
                archive.addfile(info, stream)
        for name, content in report_bytes.items():
            info = tarfile.TarInfo(name)
            info.size = len(content)
            info.mode = 0o400
            info.uid = info.gid = info.mtime = 0
            info.uname = info.gname = ""
            archive.addfile(info, __import__("io").BytesIO(content))
        encoded = (json.dumps(archive_manifest, sort_keys=True, indent=2) + "\n").encode()
        info = tarfile.TarInfo("archive-manifest.json")
        info.size = len(encoded)
        info.mode = 0o400
        info.uid = info.gid = info.mtime = 0
        info.uname = info.gname = ""
        archive.addfile(info, __import__("io").BytesIO(encoded))
    return archive_manifest


def _extract_tar_checked(archive_path, destination):
    if not _regular(archive_path) or Path(archive_path).stat().st_size > MAX_ARCHIVE_BYTES:
        raise ValueError("archive is missing, unsafe, or too large")
    destination = Path(destination)
    files = {}
    total = 0
    try:
        source = tarfile.open(archive_path, "r:gz")
    except (OSError, tarfile.TarError) as error:
        raise ValueError("archive is not a valid gzip tar") from error
    with source:
        members = []
        total = 0
        seen = set()
        for member in source:
            if not _safe_name(member.name) or not member.isfile() or member.name in seen:
                raise ValueError("archive has an unsafe, duplicate, or non-regular member")
            if member.size < 0 or member.size > MAX_UNPACKED_BYTES - total:
                raise ValueError("archive exceeds its unpacked size limit")
            total += member.size
            seen.add(member.name)
            members.append(member)
            if len(members) > MAX_FILES:
                raise ValueError("archive has too many members")
        if not members or len(members) > MAX_FILES:
            raise ValueError("archive has an invalid member count")
        for member in members:
            files[member.name] = member
        index_member = files.get("archive-manifest.json")
        if index_member is None:
            raise ValueError("archive manifest is missing")
        if index_member.size > MAX_ARCHIVE_MANIFEST_BYTES:
            raise ValueError("archive manifest exceeds its size limit")
        index_stream = source.extractfile(index_member)
        index_content = index_stream.read()
        index = json.loads(index_content)
        if not isinstance(index, dict):
            raise ValueError("archive manifest must be a JSON object")
        entries = index.get("files")
        if (index.get("schema_version") != 1 or not isinstance(entries, dict)
                or set(entries) != set(files) - {"archive-manifest.json"}):
            raise ValueError("archive manifest does not match its members")
        for name, member in files.items():
            if name == "archive-manifest.json":
                continue
            record = entries[name]
            if (not isinstance(record, dict) or record.get("size") != member.size
                    or not isinstance(record.get("sha256"), str)):
                raise ValueError("archive file metadata is invalid")
            stream = source.extractfile(member)
            target = destination / name
            target.parent.mkdir(parents=True, exist_ok=True)
            digest = hashlib.sha256()
            with target.open("xb") as output:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
                    output.write(chunk)
            if digest.hexdigest() != record["sha256"]:
                raise ValueError(f"archive checksum failed: {name}")
            target.chmod(0o500 if name == "runner/strathub" else 0o400)
        index_path = destination / "archive-manifest.json"
        index_path.write_bytes(index_content)
        index_path.chmod(0o400)
    return index


def _extract_tar(archive_path, destination):
    try:
        return _extract_tar_checked(archive_path, destination)
    except (EOFError, OSError, tarfile.TarError, gzip.BadGzipFile) as error:
        raise ValueError("archive is truncated or corrupt") from error


def _same_report(expected, actual, kind):
    if kind == "review":
        return (expected.get("run") == actual.get("run")
                and expected.get("accounting") == actual.get("accounting"))
    return expected == actual


def _verify_restored(root, index, trusted_runner, runner_timeout=RUNNER_TIMEOUT_SECONDS):
    bundle = root / "bundle"
    embedded_runner = root / "runner/strathub"
    trusted_runner = Path(trusted_runner).absolute()
    manifest = _json(bundle / "manifest.json")
    summary = _json(bundle / "summary.json")
    if not isinstance(manifest, dict) or not isinstance(summary, dict):
        raise ValueError("bundle manifest and summary must be JSON objects")
    if (manifest.get("run_id"), manifest.get("git_revision")) != (
            index.get("run_id"), index.get("git_revision")):
        raise ValueError("restored bundle identity differs from archive manifest")
    state_path = root / "trial/trial-state.json"
    if state_path.exists():
        state = _json(state_path)
        if (not isinstance(state, dict) or state.get("schema_version") != 1
                or state.get("mode") != "all-paper"
                or state.get("lifecycle") not in {"finished", "failed"}
                or state.get("run_id") != index.get("run_id")
                or state.get("revision") != index.get("git_revision")
                or state.get("binary_sha256") != index.get("runner_sha256")):
            raise ValueError("archived trial state does not verify the runner and completed run")
    expected_runner_hash = index.get("runner_sha256")
    if (not _regular(trusted_runner) or not os.access(trusted_runner, os.X_OK)
            or _digest(embedded_runner) != expected_runner_hash
            or _digest(trusted_runner) != expected_runner_hash):
        raise ValueError("trusted local runner does not match the archived runner checksum")
    if _runner_version(trusted_runner) != index.get("runner_version"):
        raise ValueError("restored runner version differs from archive manifest")
    reports = _verified_reports(trusted_runner, bundle, manifest, summary, runner_timeout)
    if reports["accounting"] != index.get("accounting"):
        raise ValueError("restored balances, fees, or positions differ from archive")
    for kind in ("audit", "replay", "review"):
        expected = _json(root / f"reports/{kind}.json")
        if not _same_report(expected, reports[kind], kind):
            raise ValueError(f"restored {kind} report differs from the archived verification")
    return {"run_id": index["run_id"], "git_revision": index["git_revision"],
            "runner_sha256": index["runner_sha256"], "replay_verified": True,
            "accounting_verified": True}


def _rename_directory_noreplace(source, destination):
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    renameat2 = getattr(libc, "renameat2", None)
    if renameat2 is None:
        raise ValueError("safe no-overwrite restore publication is unavailable on this system")
    renameat2.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int,
                          ctypes.c_char_p, ctypes.c_uint]
    renameat2.restype = ctypes.c_int
    result = renameat2(-100, os.fsencode(source), -100, os.fsencode(destination), 1)
    if result != 0:
        error = ctypes.get_errno()
        if error == 17:
            raise ValueError("refusing to overwrite an existing restore directory")
        raise OSError(error, os.strerror(error))


def _decrypt_gpg(archive, output, gpg):
    if Path(archive).stat().st_size > MAX_ARCHIVE_BYTES:
        raise ValueError("encrypted archive exceeds its compressed size limit")
    try:
        process = subprocess.Popen(
            [gpg, "--batch", "--yes", "--no-auto-key-retrieve", "--decrypt", str(archive)],
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    except OSError as error:
        raise ValueError("local GPG decryption could not start") from error
    total = 0
    try:
        with Path(output).open("xb") as stream:
            while True:
                chunk = process.stdout.read(1024 * 1024)
                if not chunk:
                    break
                total += len(chunk)
                if total > MAX_ARCHIVE_BYTES:
                    process.kill()
                    process.wait()
                    raise ValueError("decrypted archive exceeds its compressed size limit")
                stream.write(chunk)
            if process.wait(timeout=GPG_TIMEOUT_SECONDS) != 0:
                raise ValueError("local GPG decryption failed")
            stream.flush()
            os.fsync(stream.fileno())
    except BaseException:
        if process.poll() is None:
            process.kill()
            process.wait()
        raise
    finally:
        process.stdout.close()
    if total == 0:
        raise ValueError("local GPG decryption produced an empty archive")


def restore_archive(archive, destination, runner, gpg="gpg", scratch_dir=None,
                    runner_timeout=RUNNER_TIMEOUT_SECONDS):
    archive = Path(archive).absolute()
    destination = Path(destination).absolute()
    if destination.exists() or destination.is_symlink():
        raise ValueError("refusing to overwrite an existing restore directory")
    if not _regular(archive):
        raise ValueError("archive must be a regular file")
    destination.parent.mkdir(parents=True, exist_ok=True)
    encrypted_source = archive.name.endswith(".gpg")
    if encrypted_source and scratch_dir is None:
        raise ValueError("encrypted restore requires an explicit trusted local scratch directory")
    temp_root = Path(scratch_dir).absolute() if encrypted_source else destination.parent
    if temp_root.is_symlink() or not temp_root.is_dir() or (encrypted_source and temp_root.stat().st_mode & 0o077):
        raise ValueError("scratch directory must be a private, existing local directory")
    if encrypted_source and _mounted_target(archive.parent) and temp_root.stat().st_dev == archive.parent.stat().st_dev:
        raise ValueError("decrypted restore scratch must be on a different local filesystem")
    if encrypted_source and temp_root.stat().st_dev != destination.parent.stat().st_dev:
        raise ValueError("restore scratch and destination must share a local filesystem")
    with tempfile.TemporaryDirectory(prefix="paper-restore-", dir=temp_root) as temp:
        temp = Path(temp)
        tar_path = archive
        if archive.name.endswith(".gpg"):
            tar_path = temp / "decrypted.tar.gz"
            _decrypt_gpg(archive, tar_path, gpg)
        stage = temp / "restored"
        stage.mkdir(mode=0o700)
        index = _extract_tar(tar_path, stage)
        result = _verify_restored(stage, index, runner, runner_timeout)
        result["encrypted_source"] = encrypted_source
        _rename_directory_noreplace(stage, destination)
        return {**result, "restored_to": str(destination)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    check = commands.add_parser("budget", help="check free space without changing files")
    check.add_argument("--path", type=Path, required=True)
    check.add_argument("--required-bytes", type=int, default=0)
    check.add_argument("--trial-bytes", type=int, default=0)
    check.add_argument("--reports-bytes", type=int, default=0)
    check.add_argument("--logs-bytes", type=int, default=0)
    check.add_argument("--rollback-bytes", type=int, default=0)
    check.add_argument("--reserve-bytes", type=int, default=0)
    check.add_argument("--warning-free-percent", type=int, default=20)

    pack = commands.add_parser("archive", help="verify and package a closed paper run")
    pack.add_argument("--bundle", type=Path, required=True)
    pack.add_argument("--runner", type=Path, required=True)
    pack.add_argument("--output", type=Path, required=True)
    pack.add_argument("--input", type=Path, action="append", default=[],
                      help="raw gzip input segment; repeat for resumed segments")
    pack.add_argument("--exits", type=Path, action="append", default=[])
    pack.add_argument("--log", type=Path, action="append", default=[])
    pack.add_argument("--encrypt-to", help="GPG public-key recipient; creates a local .gpg file")
    pack.add_argument("--gpg", default="gpg")
    pack.add_argument("--preserve-free-bytes", type=int, default=512 * 1024 * 1024)
    pack.add_argument("--scratch-dir", type=Path,
                      help="private local scratch required for encrypted archives")
    pack.add_argument("--scratch-reserve-bytes", type=int, default=DEFAULT_SCRATCH_RESERVE_BYTES)
    pack.add_argument("--runner-timeout-seconds", type=int, default=RUNNER_TIMEOUT_SECONDS)
    pack.add_argument("--trusted-runner-revision")
    pack.add_argument("--trusted-runner-sha256")
    pack.add_argument("--require-mount", action="store_true",
                      help="refuse output unless an ancestor is a non-root mountpoint")

    unpack = commands.add_parser("restore", help="verify and restore an archive to a new directory")
    unpack.add_argument("--archive", type=Path, required=True)
    unpack.add_argument("--destination", type=Path, required=True)
    unpack.add_argument("--runner", type=Path, required=True,
                        help="trusted local runner binary; it must match the archived SHA-256")
    unpack.add_argument("--gpg", default="gpg")
    unpack.add_argument("--scratch-dir", type=Path,
                        help="private local scratch required for encrypted restore")
    unpack.add_argument("--runner-timeout-seconds", type=int, default=RUNNER_TIMEOUT_SECONDS)
    args = parser.parse_args()
    try:
        if args.command == "budget":
            values = (args.required_bytes, args.trial_bytes, args.reports_bytes,
                      args.logs_bytes, args.rollback_bytes, args.reserve_bytes)
            if any(value < 0 for value in values) or not 0 <= args.warning_free_percent <= 100:
                raise ValueError("budget sizes and warning percentage must be non-negative")
            report = budget(args.path, sum(values), args.warning_free_percent)
            print(json.dumps(report, sort_keys=True))
            return 2 if report["status"] == "insufficient" else 0
        if args.command == "archive":
            if (args.preserve_free_bytes < 0 or args.scratch_reserve_bytes < 0
                    or args.runner_timeout_seconds <= 0):
                raise ValueError("reserve sizes must be non-negative and timeout positive")
            if args.encrypt_to is not None:
                if (not args.encrypt_to or args.encrypt_to.startswith("-")
                        or any(char.isspace() for char in args.encrypt_to)):
                    raise ValueError("GPG recipient must be a non-empty key ID or email")
                if not args.output.name.endswith(".gpg"):
                    raise ValueError("encrypted output path must end in .gpg")
            report = archive_bundle(
                args.bundle, args.runner, args.output, args.input, args.exits, args.log,
                args.encrypt_to, args.gpg, args.preserve_free_bytes, args.require_mount,
                args.scratch_dir, args.scratch_reserve_bytes, args.runner_timeout_seconds,
                args.trusted_runner_revision, args.trusted_runner_sha256)
        else:
            if args.runner_timeout_seconds <= 0:
                raise ValueError("runner timeout must be positive")
            report = restore_archive(args.archive, args.destination, args.runner, args.gpg,
                                     args.scratch_dir, args.runner_timeout_seconds)
        print(json.dumps(report, sort_keys=True))
        return 0
    except (OSError, ValueError, EOFError, tarfile.TarError,
            json.JSONDecodeError, gzip.BadGzipFile) as error:
        parser.exit(2, f"paper archive: {error}\n")


def archive_bundle(bundle, runner, output, input_path=None, exits_path=None, logs=(),
                   encrypt_to=None, gpg="gpg", preserve_free_bytes=0,
                   require_mount=False, scratch_dir=None,
                   scratch_reserve_bytes=DEFAULT_SCRATCH_RESERVE_BYTES,
                   runner_timeout=RUNNER_TIMEOUT_SECONDS, trusted_runner_revision=None,
                   trusted_runner_sha256=None):
    bundle = Path(bundle).absolute()
    runner = Path(runner).absolute()
    if not _regular(runner) or not os.access(runner, os.X_OK):
        raise ValueError("pinned runner must be a regular executable file")
    lock = _lock_closed_bundle(bundle)
    try:
        manifest = _json(bundle / "manifest.json")
        summary = _json(bundle / "summary.json")
        if not isinstance(manifest, dict) or not isinstance(summary, dict):
            raise ValueError("bundle manifest and summary must be JSON objects")
        revision = manifest.get("git_revision")
        if (not isinstance(revision, str) or len(revision) != 40
                or any(c not in "0123456789abcdef" for c in revision)
                or not str(manifest.get("run_id", "")).startswith("paper-")
                or summary.get("status") != "completed"):
            raise ValueError("only a completed bundle with pinned identity can be archived")
        candidates = _source_files(bundle, input_path, exits_path, logs)
        state_path = bundle.parent / "trial-state.json"
        if state_path.exists() or state_path.is_symlink():
            if not _regular(state_path):
                raise ValueError("adjacent trial state is unsafe")
            state = _json(state_path)
            if (not isinstance(state, dict) or state.get("schema_version") != 1
                    or state.get("mode") != "all-paper"
                    or state.get("lifecycle") not in {"finished", "failed"}
                    or state.get("run_id") != manifest.get("run_id")
                    or state.get("revision") != revision
                    or state.get("binary_sha256") != _digest(runner)):
                raise ValueError("adjacent trial state does not verify this completed run and runner")
            candidates.append(("trial/trial-state.json", state_path))
        elif (trusted_runner_revision != revision or not isinstance(trusted_runner_sha256, str)
              or trusted_runner_sha256 != _digest(runner)):
            raise ValueError("legacy bundle requires explicit trusted runner revision and SHA-256")
        release_revision = runner.parent / "REVISION"
        if release_revision.exists() and (
                not _regular(release_revision) or release_revision.read_text().strip() != revision):
            raise ValueError("runner release revision differs from the bundle")
        output = Path(output).absolute()
        bundle_root = bundle.resolve()
        if output.parent.resolve().is_relative_to(bundle_root):
            raise ValueError("archive output must be outside the source bundle")
        if output.exists() or output.is_symlink():
            raise ValueError("refusing to overwrite an existing archive")
        if require_mount and not _mounted_target(output.parent):
            raise ValueError("archive output parent is not on a mounted filesystem")
        output.parent.mkdir(parents=True, exist_ok=True)
        runner_version = _runner_version(runner)
        if runner_version != f"strathub {manifest.get('engine_version', '')}":
            raise ValueError("pinned runner version differs from the bundle reader version")
        reports = _verified_reports(runner, bundle, manifest, summary, runner_timeout)
        report_bytes = sum(len((json.dumps(reports[name], sort_keys=True, indent=2) + "\n").encode())
                           for name in ("audit", "replay", "review"))
        source_bytes = (sum(path.stat().st_size for _, path in candidates)
                        + runner.stat().st_size + report_bytes)
        if encrypt_to and scratch_dir is None:
            raise ValueError("encrypted archive requires an explicit trusted local scratch directory")
        work_parent = Path(scratch_dir).absolute() if encrypt_to else output.parent
        if work_parent.is_symlink() or not work_parent.is_dir():
            raise ValueError("archive scratch directory must be an existing regular directory")
        if encrypt_to and (work_parent.stat().st_mode & 0o077
                           or (_mounted_target(output.parent)
                               and work_parent.stat().st_dev == output.parent.stat().st_dev)):
            raise ValueError("encrypted archive scratch must be private and on a separate local filesystem")
        budget_result = budget(output.parent, source_bytes + preserve_free_bytes)
        scratch_budget = budget(work_parent, source_bytes * 2 + scratch_reserve_bytes)
        if budget_result["status"] == "insufficient" or scratch_budget["status"] == "insufficient":
            raise ValueError("insufficient free space for archive and preserved reserve")
        with tempfile.TemporaryDirectory(prefix="paper-archive-", dir=work_parent) as temp:
            temp = Path(temp)
            tar_path = temp / "archive.tar.gz"
            archive_index = _write_tar(tar_path, candidates, reports, runner,
                                       runner_version, manifest, summary)
            verify_dir = temp / "verify"
            verify_dir.mkdir(mode=0o700)
            unpacked_index = _extract_tar(tar_path, verify_dir)
            verified = _verify_restored(verify_dir, unpacked_index, runner, runner_timeout)
            if verified["run_id"] != archive_index["run_id"]:
                raise ValueError("archive verification changed run identity")
            if encrypt_to:
                with tempfile.TemporaryDirectory(prefix="paper-ciphertext-", dir=output.parent) as out_temp:
                    encrypted = Path(out_temp) / "archive.gpg"
                    try:
                        result = subprocess.run(
                            [gpg, "--batch", "--yes", "--no-auto-key-retrieve", "--output",
                             str(encrypted), "--encrypt", "--recipient", encrypt_to, str(tar_path)],
                            capture_output=True, check=False, timeout=GPG_TIMEOUT_SECONDS)
                    except (OSError, subprocess.TimeoutExpired) as error:
                        raise ValueError("local GPG encryption failed") from error
                    if result.returncode or not _regular(encrypted):
                        raise ValueError("local GPG encryption failed")
                    encrypted.chmod(0o600)
                    _sync_file(encrypted)
                    published = _publish(encrypted, output)
            else:
                tar_path.chmod(0o600)
                _sync_file(tar_path)
                published = _publish(tar_path, output)
            return {"archive": str(published), "run_id": manifest["run_id"],
                    "git_revision": revision, "archive_bytes": published.stat().st_size,
                    "encrypted": bool(encrypt_to), "replay_verified": True,
                    "accounting_verified": True, "disk_budget": budget_result,
                    "scratch_budget": scratch_budget}
    finally:
        lock.close()


if __name__ == "__main__":
    raise SystemExit(main())
