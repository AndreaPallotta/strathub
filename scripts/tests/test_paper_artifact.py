"""Assembly, provenance-policy and safe-extraction tests for paper artifacts."""

import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[1]
with patch.object(sys, "path", [str(SCRIPTS), *sys.path]):
    artifact = runpy.run_path(str(SCRIPTS / "paper_artifact.py"))


REVISION = "a" * 40
REPOSITORY = "example/strathub"


class PaperArtifactTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.binary = self.root / "strathub"
        self.binary.write_text("#!/bin/sh\necho 'strathub 3.0.0-test'\n", encoding="utf-8")
        self.binary.chmod(0o755)
        self.supervisor = self.root / "supervise-paper.py"
        self.supervisor.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        self.paper_health = self.root / "paper-health.py"
        self.paper_health.write_text(
            "import argparse\nargparse.ArgumentParser().parse_args()\n", encoding="utf-8")
        self.paper_archive = self.root / "paper_archive.py"
        self.paper_archive.write_text(
            "import argparse\nargparse.ArgumentParser().parse_args()\n", encoding="utf-8")
        self.launcher = self.root / "start-paper-trial.sh"
        self.launcher.write_text("#!/usr/bin/env bash\n", encoding="utf-8")
        self.service_launcher = self.root / "start-paper-service.py"
        self.service_launcher.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
        self.systemd_unit = self.root / "strathub-paper@.service"
        self.systemd_unit.write_text("[Service]\n", encoding="utf-8")
        self.dashboard = self.root / "dashboard"
        (self.dashboard / "assets").mkdir(parents=True)
        (self.dashboard / "index.html").write_text("<html>same origin</html>\n", encoding="utf-8")
        (self.dashboard / "assets" / "app.js").write_text("export {};\n", encoding="utf-8")
        self.archive = self.root / "strathub-paper-linux-x86_64.tar.gz"
        artifact["assemble"](self.binary, self.supervisor, self.launcher,
                             self.service_launcher, self.systemd_unit, self.dashboard,
                             REVISION, self.archive)
        self.bundle = self.root / "attestation.jsonl"
        self.write_bundle(self.archive)

    @staticmethod
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def write_bundle(self, archive, revision=REVISION, **overrides):
        statement = {
            "digest": self.digest(archive), "repository": REPOSITORY,
            "workflow": f"{REPOSITORY}/.github/workflows/ci.yml",
            "source_ref": "refs/heads/main", "source_digest": revision,
        }
        statement.update(overrides)
        self.bundle.write_text(json.dumps(statement), encoding="utf-8")

    def gh_verifier(self, command, **kwargs):
        bundle = json.loads(Path(command[command.index("--bundle") + 1]).read_text(encoding="utf-8"))
        archive = Path(command[3])
        checks = (
            bundle["digest"] == self.digest(archive),
            bundle["repository"] == command[command.index("--repo") + 1] == REPOSITORY,
            bundle["workflow"] == command[command.index("--signer-workflow") + 1],
            bundle["source_ref"] == command[command.index("--source-ref") + 1] == "refs/heads/main",
            bundle["source_digest"] == command[command.index("--source-digest") + 1],
        )
        return subprocess.CompletedProcess(command, 0 if all(checks) else 1,
                                           "verified", "policy or digest mismatch")

    def rewrite_archive(self, destination, remove=(), replace=None, extra=None):
        with tarfile.open(self.archive, "r:gz") as original, tarfile.open(destination, "w:gz") as changed:
            for member in original.getmembers():
                if member.name in remove:
                    continue
                source = original.extractfile(member)
                data = source.read() if source else b""
                if replace and member.name == replace[0]:
                    data = replace[1]
                info = tarfile.TarInfo(member.name)
                info.mode = member.mode
                info.size = len(data)
                changed.addfile(info, __import__("io").BytesIO(data))
            if extra:
                changed.addfile(extra[0], __import__("io").BytesIO(extra[1]))

    def test_assembles_only_runtime_files_with_revision_and_hashes(self):
        manifest = artifact["_validate_archive"](self.archive, REVISION)
        self.assertEqual(manifest["version"], "strathub 3.0.0-test")
        self.assertIn("ui/dist/index.html", manifest["files"])
        self.assertIn("strathub", manifest["files"])
        self.assertIn("paper-health.py", manifest["files"])
        self.assertIn("paper_archive.py", manifest["files"])
        self.assertIn("start-paper-service.py", manifest["files"])
        self.assertIn("systemd/strathub-paper@.service", manifest["files"])
        self.assertFalse(any("capture" in name or "recording" in name or name.startswith("run/")
                             for name in manifest["files"]))

    def test_prepare_directory_uses_the_same_revision_and_checksum_layout(self):
        destination = self.root / "prepared-trial"
        manifest = artifact["assemble_directory"](
            self.binary, self.supervisor, self.launcher, self.service_launcher,
            self.systemd_unit, self.dashboard, REVISION, destination)
        self.assertEqual(manifest["revision"], REVISION)
        self.assertTrue((destination / "ui/dist/index.html").is_file())
        self.assertTrue((destination / "paper-health.py").is_file())
        self.assertTrue((destination / "paper_archive.py").is_file())
        result = subprocess.run(["sha256sum", "--check", "--quiet", "SHA256SUMS"],
                                cwd=destination, check=False)
        self.assertEqual(result.returncode, 0)

    def test_prepare_directory_copies_real_sibling_operator_tools(self):
        destination = self.root / "prepared-with-tools"
        artifact["assemble_directory"](
            self.binary, SCRIPTS / "supervise-paper.py", self.launcher,
            self.service_launcher, self.systemd_unit, self.dashboard, REVISION, destination)
        for name in ("paper-health.py", "paper_archive.py"):
            self.assertEqual((destination / name).read_bytes(), (SCRIPTS / name).read_bytes())
            result = subprocess.run([sys.executable, str(destination / name), "--help"],
                                    capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_install_verifies_attestation_and_extracts_new_directory(self):
        destination = self.root / "release" / REVISION
        destination.parent.mkdir()
        manifest = artifact["install"](self.archive, self.bundle, REPOSITORY, REVISION,
                                        destination, run=self.gh_verifier)
        self.assertEqual(manifest["revision"], REVISION)
        self.assertEqual((destination / "VERSION").read_text().strip(), "strathub 3.0.0-test")
        self.assertTrue(os.access(destination / "strathub", os.X_OK))
        self.assertEqual((destination / "ui/dist/index.html").read_text(), "<html>same origin</html>\n")
        for tool in ("paper-health.py", "paper_archive.py"):
            result = subprocess.run([sys.executable, str(destination / tool), "--help"],
                                    capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing_or_tampered_file_is_rejected_even_with_matching_archive_attestation(self):
        for label, change, message in (
                ("missing", {"remove": ("strathub",)}, "missing a file"),
                ("changed", {"replace": ("strathub", b"altered binary")}, "checksum failed")):
            altered = self.root / f"{label}.tar.gz"
            self.rewrite_archive(altered, **change)
            self.write_bundle(altered)
            destination = self.root / label
            with self.subTest(label), self.assertRaisesRegex(ValueError, message):
                artifact["install"](altered, self.bundle, REPOSITORY, REVISION,
                                    destination, run=self.gh_verifier)
            self.assertFalse(destination.exists())

    def test_mismatched_revision_or_changed_archive_fails_provenance(self):
        destination = self.root / "wrong-revision"
        with self.assertRaisesRegex(ValueError, "provenance verification failed"):
            artifact["install"](self.archive, self.bundle, REPOSITORY, "b" * 40,
                                destination, run=self.gh_verifier)
        self.archive.write_bytes(self.archive.read_bytes() + b"tampered")
        with self.assertRaisesRegex(ValueError, "provenance verification failed"):
            artifact["install"](self.archive, self.bundle, REPOSITORY, REVISION,
                                destination, run=self.gh_verifier)
        self.assertFalse(destination.exists())

    def test_provenance_policy_rejects_wrong_repo_workflow_or_ref(self):
        destination = self.root / "wrong-policy"
        expected = {
            "repository": "another/repository",
            "workflow": f"{REPOSITORY}/.github/workflows/release.yml",
            "source_ref": "refs/heads/feature",
        }
        for field, value in expected.items():
            with self.subTest(field=field):
                self.write_bundle(self.archive, **{field: value})
                with self.assertRaisesRegex(ValueError, "provenance verification failed"):
                    artifact["install"](self.archive, self.bundle, REPOSITORY, REVISION,
                                        destination, run=self.gh_verifier)
        self.assertFalse(destination.exists())

    def test_unsafe_tar_member_is_rejected_before_extraction(self):
        altered = self.root / "unsafe.tar.gz"
        member = tarfile.TarInfo("../outside")
        member.size = 1
        self.rewrite_archive(altered, extra=(member, b"x"))
        self.write_bundle(altered)
        destination = self.root / "unsafe-release"
        with self.assertRaisesRegex(ValueError, "unsafe, duplicate, or non-regular"):
            artifact["install"](altered, self.bundle, REPOSITORY, REVISION,
                                destination, run=self.gh_verifier)
        self.assertFalse((self.root / "outside").exists())


if __name__ == "__main__":
    unittest.main()
