# Unattended Linux paper service

Prepare the host with [Paper host preparation](paper-host.md) first. That
bootstrap creates the locked `strathub-paper` runtime account and durable
directories. This unit runs one all-paper session under that account. It has no
credential environment, serves its dashboard on loopback, and writes each
trial below `/var/lib/strathub-paper/trials/<trial-id>`. The release directory
stays read-only and separate from the trial directory.

Use an attested Linux runner release from the same commit as this service
launcher and unit. Keep each release in its own directory and do not replace
that directory while a trial is active. The supervisor records the release
revision and binary SHA-256, trial settings, bundle run ID, original deadline,
and resume attempt count. It refuses to resume if any of those checks fail.

## Install the service files

Set `revision` to the full lowercase commit SHA. Manually install the verified
archive as root under `/root/strathub-verified/$revision`, owned by root with
mode `0700`, and with no symlinks anywhere in the extracted tree. Never install
a systemd unit or scripts directly from the writable deploy staging area. If
an archive came through deploy staging, verify its provenance and digest again
before copying it into the root-private directory. These commands verify the
runtime account and its existing trial directory, then stop if the release
path, service launcher, or unit already exists. Use a new revision directory
for an updated release. Never remove or recreate the trial directory.

```sh
set -eu
revision=FULL_COMMIT_SHA
trial=trial-2027-01
staging="/root/strathub-verified/$revision"
release="/opt/strathub/releases/$revision"
verified_root=/root/strathub-verified
launcher=/opt/strathub/service/start-paper-service.py
unit=/etc/systemd/system/strathub-paper@.service

case "$revision" in
  *[!0-9a-f]*) echo "revision must be a lowercase full commit SHA" >&2; exit 1 ;;
esac
test "${#revision}" -eq 40
sudo test -d "$verified_root"
sudo test ! -L "$verified_root"
sudo test "$(sudo stat -c '%U:%G:%a' "$verified_root")" = root:root:700
sudo test -d "$staging"
sudo test ! -L "$staging"
sudo test "$(sudo stat -c '%U:%G:%a' "$staging")" = root:root:700
sudo test -z "$(sudo find "$staging" -type l -print -quit)"
sudo test ! -e "$release"
sudo test ! -L "$release"
sudo test ! -e "$launcher"
sudo test ! -L "$launcher"
sudo test ! -e "$unit"
sudo test ! -L "$unit"
getent passwd strathub-paper >/dev/null
test "$(getent passwd strathub-paper | cut -d: -f7)" = /usr/sbin/nologin
test "$(stat -c '%U:%G' /var/lib/strathub-paper/trials)" = strathub-paper:strathub-paper

sudo install -d -o root -g root -m 0755 /opt/strathub/releases
sudo install -d -o root -g root -m 0755 /opt/strathub/service
sudo mkdir "$release"
sudo cp -a "$staging/." "$release/"
sudo chown -R root:root "$release"
sudo find "$release" -type d -exec chmod 0555 {} +
sudo find "$release" -type f -exec chmod go-w {} +
sudo chmod 0555 "$release/strathub" "$release/supervise-paper.py"
sudo install -m 0555 "$release/start-paper-service.py" "$launcher"
sudo install -m 0644 "$release/systemd/strathub-paper@.service" "$unit"
```

The release tree remains owned by root and is not writable by
`strathub-paper`. Create one root-owned config for each new recording. The
following command refuses to replace an existing config file.

```sh
set -eu
revision=FULL_COMMIT_SHA
trial=trial-2027-01
release="/opt/strathub/releases/$revision"
config="/etc/strathub-paper/trials/$trial.json"
sudo test ! -e "$config"
sudo test ! -L "$config"
sudo install -d -o root -g strathub-paper -m 0750 /etc/strathub-paper/trials
printf '{\n  "schema_version": 1,\n  "release_dir": "%s",\n  "revision": "%s",\n  "duration_minutes": 2880,\n  "port": 18766,\n  "min_free_bytes": 24349400832\n}\n' \
  "$release" "$revision" | sudo sh -c 'umask 027; set -C; cat > "$1"' sh "$config"
sudo chown root:strathub-paper "$config"
sudo chmod 0640 "$config"
```

Set `min_free_bytes` from a busy-rate recording projection plus report, log,
rollback, and free-space reserve estimates. The example is a 48-hour budget
using the measured busy projection and those additional allowances. Recheck it
for the intended sports schedule and host. The supervisor checks the filesystem
before it creates a capture and publishes free space in `status.json`.

## Start, inspect, stop, and resume

```sh
trial=trial-2027-01
sudo systemctl daemon-reload
sudo systemctl enable --now "strathub-paper@$trial.service"
sudo systemctl status "strathub-paper@$trial.service"
sudo cat "/var/lib/strathub-paper/trials/$trial/status.json"
```

`systemctl stop` or an orderly host shutdown sends SIGTERM to the supervisor.
It asks the child to flush and close its current recording segment without
writing a bundle summary. The next boot or manual service start resumes the
same bundle with the same pinned binary and original deadline. A power loss
uses the same resume path. An incomplete timeline entry, missing manifest,
processing error, or interrupted finalization is preserved and reported as
damaged.

To intentionally end and finalize a trial, send SIGUSR1 to the supervisor
through systemd.

```sh
trial=trial-2027-01
sudo systemctl kill --kill-whom=main --signal=SIGUSR1 \
  "strathub-paper@$trial.service"
```

That request asks the CLI to stop normally, finalize the bundle, and run audit
and replay. A short or failed trial remains terminal and cannot qualify as a
complete window. Use a new trial ID and an empty trial directory for a new
recording. Never clear or reuse a damaged trial directory.

The service uses `KillMode=mixed` so shutdown first reaches the supervisor,
which checkpoints the child. If the supervisor crashes, systemd stops any
remaining child in the unit cgroup before restarting it. Resume attempts are
counted in durable trial state and bounded at three, including attempts after
service restarts. The per-trial supervisor lock prevents a second writer.
Child output goes to the system journal. Service mode does not append child
output to `shadow.log`. Configure `journald.conf` limits such as `SystemMaxUse`
and `MaxRetentionSec` for the host's log budget. The standalone desktop
launcher keeps its existing per-run `shadow.log` behavior.

If state becomes `damaged`, `failed`, or `coverage_failed`, leave the trial
files in place. Inspect `status.json`, `shadow.log`, the bundle manifest, and
the last complete timeline entry. Do not point a different release or changed
settings at that directory. Stage a newer release in a different immutable
directory and use it for a future trial.

Each release includes the standalone health and archive tools. They run
without a source checkout. Read their options with
`python3 /opt/strathub/releases/$revision/paper-health.py --help` and
`python3 /opt/strathub/releases/$revision/paper_archive.py --help`.
