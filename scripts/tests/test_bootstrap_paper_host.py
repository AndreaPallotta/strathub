"""Non-privileged tests for the Ubuntu host bootstrap phases."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "bootstrap-paper-host.sh"


class BootstrapPaperHostTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        base = Path(self.temp.name)
        self.root = base / "root"
        self.root.mkdir()
        self.bin = base / "bin"
        self.bin.mkdir()
        (self.root / "etc").mkdir()
        (self.root / "etc/os-release").write_text('ID=ubuntu\nVERSION_ID="24.04"\n')
        (self.root / "etc/default").mkdir(parents=True)
        (self.root / "etc/default/ufw").write_text('IPV6=yes\n')
        self.log = base / "commands.log"
        self.users = base / "users"
        self.users.mkdir()
        self.write_mock("apt-get", 'echo "apt-get $*" >> "$MOCK_LOG"\n')
        self.write_mock(
            "systemctl",
            'if [[ "$1" == is-active ]]; then\n'
            '  case "$3" in\n'
            '    systemd-timesyncd.service|chrony.service|unattended-upgrades.service|firewalld.service|nftables.service|iptables.service) exit 1;;\n'
            '  esac\n'
            'fi\n'
            'echo "systemctl $*" >> "$MOCK_LOG"\n',
        )
        self.write_mock("useradd", 'touch "$MOCK_USERS/${@: -1}"; echo "useradd $*" >> "$MOCK_LOG"\n')
        self.write_mock(
            "getent",
            'if [[ "$1" == passwd && "$2" == root ]]; then echo "root:x:0:0:root:/root:/bin/bash"; exit 0; fi\n'
            'if [[ "$1" == passwd && -e "$MOCK_USERS/$2" ]]; then home="/var/lib/strathub-deploy"; [[ "$2" != strathub-paper ]] || home="/var/lib/strathub-paper"; uid="${MOCK_USER_UID:-999}"; echo "$2:x:$uid:999::$home:/usr/sbin/nologin"; exit 0; fi\n'
            'if [[ "$1" == group && -e "$MOCK_USERS/$2" ]]; then echo "$2:x:999:"; exit 0; fi\nexit 2\n',
        )
        self.write_mock("passwd", 'if [[ "$1" == -S ]]; then echo "$2 L 2027-01-01 0 99999 7 -1"; else echo "passwd $*" >> "$MOCK_LOG"; fi\n')
        self.write_mock("id", 'if [[ "$1" == -G ]]; then echo 999; else echo 1000; fi\n')
        self.write_mock("install", 'last="${@: -1}"; if [[ " $* " == *" -d "* ]]; then mkdir -p "$last"; else source="${@: -2:1}"; mkdir -p "$(dirname "$last")"; cp "$source" "$last"; fi\n')
        self.write_mock("chown", 'exit 0\n')
        self.write_mock("stat", 'case "$1" in -c) case "$2" in %U|%G) if [[ -n "${MOCK_STAT_OWNER:-}" ]]; then echo "$MOCK_STAT_OWNER"; else case "$3" in */strathub-paper* ) echo strathub-paper;; */strathub-deploy* ) echo strathub-deploy;; *) echo root;; esac; fi;; %a) echo "${MOCK_STAT_MODE:-700}";; esac;; *) exec /usr/bin/stat "$@";; esac\n')
        self.write_mock("dpkg-query", 'echo "install ok installed"\n')
        self.write_mock("sshd", 'if [[ "$1" == -T ]]; then if [[ "${MOCK_BAD_SSHD:-}" == yes ]]; then echo "passwordauthentication yes"; else printf "%s\\n" "permitrootlogin prohibit-password" "pubkeyauthentication yes" "authenticationmethods publickey" "passwordauthentication no" "kbdinteractiveauthentication no"; fi; fi\n')
        self.write_mock("ss", 'echo "LISTEN 0 128 0.0.0.0:22 0.0.0.0:*"\n')
        self.write_mock("ufw", 'if [[ "${MOCK_UFW_FAIL:-}" == yes ]]; then exit 1; elif [[ "$1" == status ]]; then if [[ -e "$MOCK_USERS/ufw-active" ]]; then printf "%s\\n" "Status: active" "Default: deny (incoming), allow (outgoing), disabled (routed)"; [[ "${MOCK_UFW_IPV6_ONLY:-}" == yes ]] || echo "22/tcp ALLOW IN Anywhere"; [[ "${MOCK_UFW_LIMIT:-}" != yes ]] || echo "22/tcp LIMIT IN Anywhere"; echo "22/tcp (v6) ALLOW IN Anywhere (v6)"; [[ "${MOCK_UFW_AMBIGUOUS:-}" != yes ]] || echo "80/tcp ALLOW IN Anywhere"; else echo "Status: inactive"; fi; elif [[ "$1" == show ]]; then [[ "${MOCK_UFW_SAVED:-}" != yes ]] || echo "ufw allow 80/tcp"; elif [[ "$1" == --force && "$2" == enable ]]; then touch "$MOCK_USERS/ufw-active"; echo "ufw $*" >> "$MOCK_LOG"; else echo "ufw $*" >> "$MOCK_LOG"; fi\n')
        self.write_mock("iptables", 'echo "-P INPUT ACCEPT"; [[ "${MOCK_IPTABLE_EXTRA:-}" != yes ]] || echo "-A INPUT -p tcp --dport 80 -j ACCEPT"\n')
        self.write_mock("ip6tables", 'echo "-P INPUT ACCEPT"; [[ "${MOCK_IPTABLE_EXTRA:-}" != yes ]] || echo "-A INPUT -p tcp --dport 80 -j ACCEPT"\n')
        self.write_mock("ssh-keygen", 'echo "256 SHA256:fixture test (ED25519)"\n')

    def tearDown(self):
        self.temp.cleanup()

    def write_mock(self, name, body):
        target = self.bin / name
        target.write_text("#!/usr/bin/env bash\nset -e\n" + body)
        target.chmod(0o755)

    def run_script(self, *args, extra_env=None):
        env = os.environ.copy()
        env.update(
            PATH=f"{self.bin}:{env['PATH']}",
            STRATHUB_BOOTSTRAP_ROOT=str(self.root),
            STRATHUB_BOOTSTRAP_TEST_MODE="mocked",
            MOCK_LOG=str(self.log),
            MOCK_USERS=str(self.users),
        )
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["bash", str(SCRIPT), *args], env=env, text=True, capture_output=True
        )

    def test_prepare_is_repeatable_and_preserves_existing_trial_data(self):
        trial = self.root / "var/lib/strathub-paper/trials/existing"
        trial.mkdir(parents=True)
        (trial / "status.json").write_text('{"state":"running"}')
        for _ in range(2):
            result = self.run_script("--prepare")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((trial / "status.json").read_text(), '{"state":"running"}')
        self.assertTrue((self.root / "opt/strathub/releases").is_dir())
        self.assertTrue((self.root / "var/lib/strathub-deploy/staging").is_dir())
        log = self.log.read_text()
        self.assertEqual(log.count("useradd "), 2)
        self.assertEqual(log.count("apt-get update"), 2)
        self.assertNotIn("dist-upgrade", log)

    def test_default_check_is_read_only(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 1)
        self.assertIn("Read-only check found prerequisites", result.stdout)
        self.assertFalse(self.log.exists())

    def test_authorized_key_append_is_idempotent_and_preserves_existing_lines(self):
        ssh_dir = self.root / "root/.ssh"
        ssh_dir.mkdir(parents=True)
        auth = ssh_dir / "authorized_keys"
        auth.write_text("ssh-ed25519 AAAAexisting existing")
        key = Path(self.temp.name) / "operator.pub"
        line = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixture operator"
        key.write_text(line + "\n")
        for _ in range(2):
            result = self.run_script("--authorize-root-key", str(key))
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(auth.read_text(), "ssh-ed25519 AAAAexisting existing\n" + line + "\n")

    def test_hardening_requires_canary_before_any_ssh_or_firewall_change(self):
        result = self.run_script("--harden-access")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("requires --confirm-root-key-canary", result.stderr)
        self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())
        self.assertFalse(self.log.exists())

    def prepare_hardening_fixtures(self):
        (self.root / "root/.ssh").mkdir(parents=True)
        (self.root / "root/.ssh/authorized_keys").write_text("ssh-ed25519 AAAAfixture operator\n")
        (self.root / "etc/ssh/sshd_config.d").mkdir(parents=True)

    def test_effective_sshd_failure_removes_only_new_dropin(self):
        self.prepare_hardening_fixtures()
        result = self.run_script(
            "--harden-access", "--confirm-root-key-canary", extra_env={"MOCK_BAD_SSHD": "yes"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())
        self.assertNotIn("ufw --force enable", self.log.read_text())

    def test_hardening_second_invocation_is_a_noop(self):
        self.prepare_hardening_fixtures()
        for _ in range(2):
            result = self.run_script("--harden-access", "--confirm-root-key-canary")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.log.read_text().count("ufw --force enable"), 1
        )

    def test_check_cannot_be_combined_with_prepare(self):
        result = self.run_script("--check", "--prepare")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("choose one action", result.stderr)
        self.assertFalse(self.log.exists())

    def test_hardening_refuses_inactive_saved_rules_and_ambiguous_active_rules(self):
        self.prepare_hardening_fixtures()
        result = self.run_script(
            "--harden-access", "--confirm-root-key-canary", extra_env={"MOCK_UFW_SAVED": "yes"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())
        (self.users / "ufw-active").touch()
        result = self.run_script(
            "--harden-access", "--confirm-root-key-canary", extra_env={"MOCK_UFW_AMBIGUOUS": "yes"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())
        for invalid in ({"MOCK_UFW_IPV6_ONLY": "yes"}, {"MOCK_UFW_LIMIT": "yes"}):
            result = self.run_script("--harden-access", "--confirm-root-key-canary", extra_env=invalid)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())

    def test_hardening_refuses_uninspectable_ufw(self):
        self.prepare_hardening_fixtures()
        result = self.run_script(
            "--harden-access", "--confirm-root-key-canary", extra_env={"MOCK_UFW_FAIL": "yes"}
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("could not inspect UFW state", result.stderr)
        self.assertFalse((self.root / "etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf").exists())

    def test_check_rejects_wrong_private_directory_mode_and_account_uid(self):
        for path in (
            "opt/strathub", "opt/strathub/releases", "opt/strathub/service",
            "var/lib/strathub-paper", "var/lib/strathub-paper/trials",
            "var/log/strathub-paper", "var/lib/strathub-deploy",
            "var/lib/strathub-deploy/staging",
        ):
            (self.root / path).mkdir(parents=True, exist_ok=True)
        for user in ("strathub-paper", "strathub-deploy"):
            (self.users / user).touch()
        result = self.run_script(extra_env={"MOCK_STAT_MODE": "777", "MOCK_USER_UID": "0"})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsafe ownership/mode", result.stdout)


if __name__ == "__main__":
    unittest.main()
