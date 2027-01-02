"""Safety checks for local paper archive, budget, and restore workflows."""

import fcntl
import gzip
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().parents[1] / "paper_archive.py"
SPEC = importlib.util.spec_from_file_location("paper_archive", SCRIPT)
ARCHIVE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ARCHIVE)

REVISION = "1" * 40
SUMMARY = {
    "status": "completed", "timeline_entries": 1, "fills": 2,
    "total_pnl_usd": 0.1, "realized_pnl_usd": 0.2,
    "unrealized_pnl_usd": -0.1, "fees_usd": 0.03,
}
ACCOUNTING = {
    "initial_cash_usd": 100.0, "cash_usd": 99.97, "fills": 2,
    "fees_usd": 0.03, "total_pnl_usd": 0.1,
    "realized_pnl_usd": 0.2, "unrealized_pnl_usd": -0.1,
    "ledger_exposure_usd": 1.0, "position_cost_basis_usd": 1.0,
    "open_positions": [{"market": "sample", "quantity": 1.0}],
}


class PaperArchiveTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="paper-archive-test-")
        self.root = Path(self.temp.name)
        self.bundle = self.root / "sample.ndjson.gz.bundle"
        self.bundle.mkdir()
        (self.bundle / "writer.lock").touch()
        (self.bundle / "manifest.json").write_text(json.dumps({
            "schema_version": 2, "run_id": "paper-sample", "git_revision": REVISION,
            "engine_version": "3.0.0-alpha.1",
        }))
        (self.bundle / "summary.json").write_text(json.dumps(SUMMARY))
        (self.bundle / "timeline.jsonl").write_text('{"id":1}\n')
        with gzip.open(self.root / "sample.ndjson.gz", "wb") as stream:
            stream.write(b"synthetic raw input\n")
        (self.root / "sample.ndjson.gz.exits.json").write_text('{"schema_version":1}\n')
        with gzip.open(self.root / "resumed-2.ndjson.gz", "wb") as stream:
            stream.write(b"synthetic resumed input\n")
        (self.root / "resumed-2.ndjson.gz.exits.json").write_text('{"schema_version":1}\n')
        self.runner = self.root / "strathub"
        self.write_runner()
        self.runner.chmod(0o700)

    def tearDown(self):
        self.temp.cleanup()

    def write_runner(self, fail=False):
        source = '''#!/usr/bin/env python3
import json, pathlib, sys
if sys.argv[1:] == ["--version"]:
 print("strathub 3.0.0-alpha.1"); raise SystemExit
kind, bundle = sys.argv[1], pathlib.Path(sys.argv[2])
m=json.loads((bundle/"manifest.json").read_text())
s=json.loads((bundle/"summary.json").read_text())
identity={"run_id":m["run_id"],"git_revision":m["git_revision"]}
if kind == "replay-run": out={**identity,"verified":True,"summary":s}
elif kind == "audit-run": out={**identity,"session_status":"completed","final_summary_present":True}
elif kind == "review-run": out={"run":{"id":m["run_id"],"git_revision":m["git_revision"],"engine_version":m["engine_version"],"bundle_schema_version":m["schema_version"]},"accounting":''' + json.dumps(ACCOUNTING) + '''}
else: raise SystemExit(4)
print(json.dumps(out))
'''
        if fail:
            source = "#!/usr/bin/env python3\nraise SystemExit(2)\n"
        self.runner.write_text(source)
        self.runner.chmod(0o700)
        (self.root / "trial-state.json").write_text(json.dumps({
            "schema_version": 1, "mode": "all-paper", "lifecycle": "finished",
            "run_id": "paper-sample", "revision": REVISION,
            "binary_sha256": ARCHIVE._digest(self.runner),
        }))

    def test_archive_restore_replays_and_preserves_identity_and_accounting(self):
        archive = self.root / "sample.tar.gz"
        result = ARCHIVE.archive_bundle(
            self.bundle, self.runner, archive,
            input_path=[self.root / "sample.ndjson.gz", self.root / "resumed-2.ndjson.gz"],
            preserve_free_bytes=0)
        self.assertTrue(result["replay_verified"])
        self.assertTrue(archive.exists())
        self.assertEqual(archive.stat().st_mode & 0o777, 0o600)
        destination = self.root / "restored"
        restored = ARCHIVE.restore_archive(archive, destination, self.runner)
        self.assertEqual(restored["run_id"], "paper-sample")
        self.assertTrue(restored["accounting_verified"])
        self.assertEqual(destination.stat().st_mode & 0o777, 0o700)
        self.assertEqual((destination / "bundle/timeline.jsonl").read_text(), '{"id":1}\n')
        self.assertTrue((destination / "inputs/raw/sample.ndjson.gz").is_file())
        self.assertTrue((destination / "inputs/raw/resumed-2.ndjson.gz").is_file())
        self.assertTrue((destination / "inputs/exits/sample.ndjson.gz.exits.json").is_file())
        self.assertTrue((destination / "inputs/exits/resumed-2.ndjson.gz.exits.json").is_file())
        self.assertEqual(json.loads((destination / "archive-manifest.json").read_text())["accounting"], ACCOUNTING)

    def test_interrupted_or_corrupt_archive_leaves_no_restore(self):
        archive = self.root / "sample.tar.gz"
        ARCHIVE.archive_bundle(self.bundle, self.runner, archive, preserve_free_bytes=0)
        broken = self.root / "truncated.tar.gz"
        broken.write_bytes(archive.read_bytes()[:len(archive.read_bytes()) // 2])
        destination = self.root / "incomplete-restore"
        with self.assertRaises(ValueError):
            ARCHIVE.restore_archive(broken, destination, self.runner)
        self.assertFalse(destination.exists())

        size_limited = self.root / "size-limited"
        with patch.object(ARCHIVE, "MAX_UNPACKED_BYTES", 8):
            with self.assertRaisesRegex(ValueError, "size limit"):
                ARCHIVE.restore_archive(archive, size_limited, self.runner)
        self.assertFalse(size_limited.exists())

        missing_archive = self.root / "missing-member.tar.gz"
        with tarfile.open(archive, "r:gz") as source, tarfile.open(missing_archive, "w:gz") as target:
            for member in source:
                if member.name != "reports/audit.json":
                    target.addfile(member, source.extractfile(member))
        missing_destination = self.root / "missing-member-restore"
        with self.assertRaisesRegex(ValueError, "manifest does not match"):
            ARCHIVE.restore_archive(missing_archive, missing_destination, self.runner)
        self.assertFalse(missing_destination.exists())

        truncated_input = self.root / "interrupted-segment.ndjson.gz"
        truncated_input.write_bytes((self.root / "sample.ndjson.gz").read_bytes()[:-6])
        output = self.root / "incomplete-input.tar.gz"
        with self.assertRaises((EOFError, OSError)):
            ARCHIVE.archive_bundle(self.bundle, self.runner, output,
                                   input_path=truncated_input, preserve_free_bytes=0)
        self.assertFalse(output.exists())
        self.assertTrue(truncated_input.exists())

    def test_active_and_unsafe_sources_are_never_archived(self):
        with (self.bundle / "writer.lock").open("rb") as stream:
            fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(ValueError, "active"):
                ARCHIVE.archive_bundle(self.bundle, self.runner, self.root / "active.tar.gz",
                                       preserve_free_bytes=0)
        link = self.bundle / "outside-link"
        link.symlink_to(self.root / "sample.ndjson.gz")
        with patch.object(ARCHIVE, "_runner_version") as version:
            with self.assertRaisesRegex(ValueError, "symlink"):
                ARCHIVE.archive_bundle(self.bundle, self.runner, self.root / "unsafe.tar.gz",
                                       preserve_free_bytes=0)
            version.assert_not_called()
        self.assertFalse((self.root / "active.tar.gz").exists())
        self.assertFalse((self.root / "unsafe.tar.gz").exists())

        traversal = self.root / "traversal.tar.gz"
        with tarfile.open(traversal, "w:gz") as output:
            info = tarfile.TarInfo("../outside")
            info.size = 1
            output.addfile(info, __import__("io").BytesIO(b"x"))
        staged = self.root / "staged"
        staged.mkdir()
        with self.assertRaisesRegex(ValueError, "unsafe"):
            ARCHIVE._extract_tar(traversal, staged)
        self.assertFalse((self.root / "outside").exists())

        summary_path = self.bundle / "summary.json"
        summary = json.loads(summary_path.read_text())
        summary["status"] = "incomplete"
        summary_path.write_text(json.dumps(summary))
        with patch.object(ARCHIVE, "_runner_version") as version:
            with self.assertRaisesRegex(ValueError, "completed bundle"):
                ARCHIVE.archive_bundle(self.bundle, self.runner, self.root / "incomplete.tar.gz",
                                       preserve_free_bytes=0)
            version.assert_not_called()
        self.assertFalse((self.root / "incomplete.tar.gz").exists())

    def test_write_failure_and_existing_destination_preserve_source_and_old_copy(self):
        archive = self.root / "failed.tar.gz"
        self.write_runner(fail=True)
        with self.assertRaises(ValueError):
            ARCHIVE.archive_bundle(self.bundle, self.runner, archive, preserve_free_bytes=0)
        self.assertFalse(archive.exists())
        self.assertTrue((self.bundle / "timeline.jsonl").exists())

        self.write_runner()
        source_digest = ARCHIVE._digest(self.bundle / "timeline.jsonl")
        failed_write = self.root / "enospc.tar.gz"
        with patch.object(ARCHIVE.tarfile, "open", side_effect=OSError("No space left on device")):
            with self.assertRaisesRegex(OSError, "No space"):
                ARCHIVE.archive_bundle(self.bundle, self.runner, failed_write, preserve_free_bytes=0)
        self.assertFalse(failed_write.exists())
        self.assertEqual(ARCHIVE._digest(self.bundle / "timeline.jsonl"), source_digest)

        with patch.object(ARCHIVE, "_runner_version") as version:
            with self.assertRaisesRegex(ValueError, "outside the source bundle"):
                ARCHIVE.archive_bundle(self.bundle, self.runner,
                                       self.bundle / "archive.tar.gz", preserve_free_bytes=0)
            version.assert_not_called()
        with patch.object(ARCHIVE.os.path, "ismount", return_value=False), \
                patch.object(ARCHIVE, "_runner_version") as version:
            with self.assertRaisesRegex(ValueError, "mounted filesystem"):
                ARCHIVE.archive_bundle(self.bundle, self.runner, self.root / "offhost.tar.gz.gpg",
                                       encrypt_to="operator@example.net", preserve_free_bytes=0,
                                       require_mount=True)
            version.assert_not_called()

        existing = self.root / "occupied"
        existing.mkdir()
        marker = existing / "keep"
        marker.write_text("original")
        with self.assertRaisesRegex(ValueError, "overwrite"):
            ARCHIVE.restore_archive(self.root / "missing.tar.gz", existing, self.runner)
        self.assertEqual(marker.read_text(), "original")

    def test_restore_refuses_untrusted_embedded_runner_before_execution(self):
        archive = self.root / "sample.tar.gz"
        ARCHIVE.archive_bundle(self.bundle, self.runner, archive, preserve_free_bytes=0)
        marker = self.root / "runner-was-executed"
        untrusted = self.root / "untrusted-runner"
        untrusted.write_text(f"#!/usr/bin/env python3\nfrom pathlib import Path\nPath({str(marker)!r}).touch()\n")
        untrusted.chmod(0o700)
        with self.assertRaisesRegex(ValueError, "trusted local runner"):
            ARCHIVE.restore_archive(archive, self.root / "refused", untrusted)
        self.assertFalse(marker.exists())
        self.assertFalse((self.root / "refused").exists())

    def test_stale_trial_state_refuses_runner_before_execution(self):
        marker = self.root / "stale-runner-executed"
        runner = self.root / "stale-runner"
        runner.write_text(f"#!/usr/bin/env python3\nfrom pathlib import Path\nPath({str(marker)!r}).touch()\n")
        runner.chmod(0o700)
        with self.assertRaisesRegex(ValueError, "adjacent trial state"):
            ARCHIVE.archive_bundle(self.bundle, runner, self.root / "stale.tar.gz",
                                   preserve_free_bytes=0)
        self.assertFalse(marker.exists())
        self.assertFalse((self.root / "stale.tar.gz").exists())

    def test_coverage_failed_lifecycle_with_completed_verified_summary_is_archivable(self):
        state_path = self.root / "trial-state.json"
        state = json.loads(state_path.read_text())
        state["lifecycle"] = "failed"
        state_path.write_text(json.dumps(state))
        archive = self.root / "coverage-gap.tar.gz"
        result = ARCHIVE.archive_bundle(self.bundle, self.runner, archive,
                                        preserve_free_bytes=0)
        self.assertTrue(result["replay_verified"])
        with tarfile.open(archive, "r:gz") as packed:
            recorded_state = json.load(packed.extractfile("trial/trial-state.json"))
        self.assertEqual(recorded_state["lifecycle"], "failed")

    def test_archive_manifest_is_bounded_and_must_be_object(self):
        huge = self.root / "huge-manifest.tar.gz"
        with tarfile.open(huge, "w:gz") as archive:
            payload = b" " * 9
            info = tarfile.TarInfo("archive-manifest.json")
            info.size = len(payload)
            archive.addfile(info, io.BytesIO(payload))
        staged = self.root / "huge-stage"
        staged.mkdir()
        with patch.object(ARCHIVE, "MAX_ARCHIVE_MANIFEST_BYTES", 8):
            with self.assertRaisesRegex(ValueError, "manifest exceeds"):
                ARCHIVE._extract_tar(huge, staged)

        scalar = self.root / "scalar-manifest.tar.gz"
        with tarfile.open(scalar, "w:gz") as archive:
            payload = b"[]"
            info = tarfile.TarInfo("archive-manifest.json")
            info.size = len(payload)
            archive.addfile(info, io.BytesIO(payload))
        with self.assertRaisesRegex(ValueError, "must be a JSON object"):
            ARCHIVE._extract_tar(scalar, staged)

    def test_decrypted_size_limit_stops_before_runner_execution(self):
        class OversizedDecrypt:
            def __init__(self):
                self.stdout = io.BytesIO(b"x" * 9)
            def poll(self):
                return -9
            def kill(self):
                pass
            def wait(self, timeout=None):
                return -9

        encrypted = self.root / "oversized.tar.gz.gpg"
        encrypted.write_bytes(b"gpg")
        marker = self.root / "decrypt-limit-runner-started"
        runner = self.root / "marker-runner"
        runner.write_text(f"#!/usr/bin/env python3\nfrom pathlib import Path\nPath({str(marker)!r}).touch()\n")
        runner.chmod(0o700)
        scratch = self.root / "decrypted-scratch"
        scratch.mkdir(mode=0o700)
        with patch.object(ARCHIVE, "MAX_ARCHIVE_BYTES", 8), \
                patch.object(ARCHIVE, "_mounted_target", return_value=False), \
                patch.object(ARCHIVE.subprocess, "Popen", return_value=OversizedDecrypt()):
            with self.assertRaisesRegex(ValueError, "decrypted archive exceeds"):
                ARCHIVE.restore_archive(encrypted, self.root / "too-large", runner,
                                         scratch_dir=scratch)
        self.assertFalse(marker.exists())
        self.assertFalse((self.root / "too-large").exists())

    def test_gpg_encryption_is_opt_in_local_and_no_key_retrieval_is_requested(self):
        calls = []
        real_run = subprocess.run
        def fake_gpg(args, **kwargs):
            if "--output" not in args:
                return real_run(args, **kwargs)
            calls.append(args)
            output = Path(args[args.index("--output") + 1])
            shutil.copyfile(args[-1], output)
            return SimpleNamespace(returncode=0)

        archive = self.root / "encrypted.tar.gz.gpg"
        scratch = self.root / "private-scratch"
        scratch.mkdir(mode=0o700)
        with patch.object(ARCHIVE, "_mounted_target", return_value=False), \
                patch.object(ARCHIVE.subprocess, "run", side_effect=fake_gpg):
            ARCHIVE.archive_bundle(self.bundle, self.runner, archive,
                                   encrypt_to="operator@example.net", preserve_free_bytes=0,
                                   scratch_dir=scratch, scratch_reserve_bytes=0)
        self.assertTrue(any("--encrypt" in call and "--recipient" in call for call in calls))
        self.assertTrue(all("--no-auto-key-retrieve" in call for call in calls))

    @unittest.skipUnless(shutil.which("gpg"), "GPG is not installed")
    def test_real_gpg_round_trip_uses_only_a_throwaway_offline_keyring(self):
        home = self.root / "throwaway-gnupg"
        home.mkdir(mode=0o700)
        home.chmod(0o700)
        env = {**os.environ, "GNUPGHOME": str(home)}
        recipient = "StratHub disposable test <archive-test@example.invalid>"
        try:
            subprocess.run([
                "gpg", "--batch", "--pinentry-mode", "loopback", "--passphrase", "",
                "--quick-generate-key", recipient, "rsa2048", "encr", "0",
            ], env=env, check=True, capture_output=True, timeout=60)
        except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            self.skipTest(f"isolated GPG agent unavailable: {error}")
        archive = self.root / "real-encrypted.tar.gz.gpg"
        destination = self.root / "real-gpg-restored"
        scratch = self.root / "real-private-scratch"
        scratch.mkdir(mode=0o700)
        restore_scratch = self.root / "restore-private-scratch"
        restore_scratch.mkdir(mode=0o700)
        with patch.dict(os.environ, {"GNUPGHOME": str(home)}), \
                patch.object(ARCHIVE, "_mounted_target", return_value=False):
            ARCHIVE.archive_bundle(self.bundle, self.runner, archive,
                                   encrypt_to=recipient, preserve_free_bytes=0,
                                   scratch_dir=scratch, scratch_reserve_bytes=0)
            result = ARCHIVE.restore_archive(archive, destination, self.runner,
                                             scratch_dir=restore_scratch)
        self.assertTrue(result["encrypted_source"])
        self.assertTrue(result["replay_verified"])
        corrupted = self.root / "corrupted-encrypted.tar.gz.gpg"
        data = bytearray(archive.read_bytes())
        data[len(data) // 2] ^= 0x40
        corrupted.write_bytes(data)
        with patch.dict(os.environ, {"GNUPGHOME": str(home)}):
            with self.assertRaises(ValueError):
                ARCHIVE.restore_archive(corrupted, self.root / "corrupt-restore", self.runner,
                                         scratch_dir=restore_scratch)
        self.assertFalse((self.root / "corrupt-restore").exists())

    def test_budget_reports_warning_and_fails_closed_on_shortfall(self):
        fake_usage = shutil._ntuple_diskusage(total=1000, used=850, free=150)
        with patch.object(ARCHIVE.shutil, "disk_usage", return_value=fake_usage):
            warning = ARCHIVE.budget(self.root, 100, 20)
            insufficient = ARCHIVE.budget(self.root, 200, 20)
        self.assertEqual(warning["status"], "warning")
        self.assertEqual(insufficient["status"], "insufficient")


if __name__ == "__main__":
    unittest.main()
