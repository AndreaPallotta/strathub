#!/usr/bin/env bash
set -euo pipefail

if [[ ! -f /.dockerenv || ! -f /bootstrap-paper-host.sh || ! -f /smoke.sh || $EUID != 0 ]]; then
  echo 'Run only in the disposable Ubuntu container defined in ci.yml.' >&2
  exit 1
fi

# The bootstrap's real account, package, and filesystem work runs in this
# disposable Ubuntu container. systemctl is a shim because PID 1 is not systemd.
cat >/usr/sbin/policy-rc.d <<'EOF'
#!/bin/sh
exit 101
EOF
chmod 0755 /usr/sbin/policy-rc.d

cat >/usr/local/bin/systemctl <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >>/tmp/systemctl-calls
if [[ "$1" == is-active ]]; then
  if [[ "$3" == systemd-timesyncd.service && "${STRATHUB_TEST_TIMESYNCD_ACTIVE:-0}" == 1 ]]; then
    exit 0
  fi
  [[ -e "/tmp/systemctl-${3}.active" ]]
  exit $?
fi
if [[ "$1" == enable && "$2" == --now ]]; then
  for service in "${@:3}"; do
    touch "/tmp/systemctl-${service}.active"
  done
fi
EOF
chmod 0755 /usr/local/bin/systemctl

if bash /bootstrap-paper-host.sh --check; then
  echo 'clean image unexpectedly passed prerequisite check' >&2
  exit 1
fi
bash /bootstrap-paper-host.sh --prepare

install -d -o strathub-paper -g strathub-paper -m 0700 /var/lib/strathub-paper/trials/existing-trial
printf 'keep-this-recording\n' >/var/lib/strathub-paper/trials/existing-trial/evidence.ndjson
chown strathub-paper:strathub-paper /var/lib/strathub-paper/trials/existing-trial/evidence.ndjson
install -d -o root -g root -m 0555 /opt/strathub/releases/pinned-release
printf 'keep-this-release\n' >/opt/strathub/releases/pinned-release/REVISION
chmod 0444 /opt/strathub/releases/pinned-release/REVISION
printf 'keep-this-log\n' >/var/log/strathub-paper/operator.log
chown strathub-paper:strathub-paper /var/log/strathub-paper/operator.log
chmod 0640 /var/log/strathub-paper/operator.log

STRATHUB_TEST_TIMESYNCD_ACTIVE=1 bash /bootstrap-paper-host.sh --prepare
bash /bootstrap-paper-host.sh --check

for account in strathub-deploy strathub-paper; do
  entry=$(getent passwd "$account")
  [[ "${entry##*:}" == /usr/sbin/nologin ]]
  [[ "$(passwd -S "$account" | awk '{print $2}')" == L ]]
  getent group "$account" >/dev/null
done
[[ "$(stat -c '%U:%G:%a' /var/lib/strathub-paper/trials/existing-trial)" == strathub-paper:strathub-paper:700 ]]
[[ "$(cat /var/lib/strathub-paper/trials/existing-trial/evidence.ndjson)" == keep-this-recording ]]
[[ "$(stat -c '%U:%G:%a' /opt/strathub/releases/pinned-release/REVISION)" == root:root:444 ]]
[[ "$(cat /opt/strathub/releases/pinned-release/REVISION)" == keep-this-release ]]
[[ "$(stat -c '%U:%G:%a' /var/log/strathub-paper/operator.log)" == strathub-paper:strathub-paper:640 ]]
[[ "$(cat /var/log/strathub-paper/operator.log)" == keep-this-log ]]
for package in python3 ca-certificates curl chrony unattended-upgrades ufw; do
  dpkg-query -W -f='${db:Status-Status}' "$package" | grep -qx installed
done
[[ "$(grep -xc 'enable --now chrony.service' /tmp/systemctl-calls)" == 1 ]]
grep -qx 'enable --now apt-daily.timer apt-daily-upgrade.timer' /tmp/systemctl-calls
printf 'Ubuntu 24.04 bootstrap prepare-twice smoke passed\n'
