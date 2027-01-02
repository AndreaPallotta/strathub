# Paper run health checks

`scripts/paper-health.py` reads the supervisor's `status.json` and prints a
versioned JSON health result. It does not call the trading API or change
strategy state. A healthy process and a successful HTTP health response do
not prove that feeds or the recorder are advancing.

## Check a local run

The service keeps status under `/var/lib/strathub-paper/trials/<trial-id>/`.
For a local check, run the checker as the service account so it can read the
private file and write its state alongside the trial:

```sh
trial_id=trial-2027-01
release=/opt/strathub/releases/FULL_COMMIT_SHA
sudo -u strathub-paper python3 "$release/paper-health.py" \
  --status "/var/lib/strathub-paper/trials/$trial_id/status.json" \
  --state-file "/var/lib/strathub-paper/trials/$trial_id/health-state.json"
```

The checker returns 0 when healthy, 1 when a health condition is active, and 2
when alert delivery fails. The JSON result includes the run ID, supervisor
phase, pinned revision and digest when the supervisor publishes them, heartbeat
age, last timeline time and growth, disk headroom, feed freshness, disabled
strategies, retry count, active alert codes and raised/recovered transitions.
Missing telemetry is reported as unknown rather than fabricated.
The service identity fields come from `service.revision`,
`service.binary_sha256` and `service.deadline_at_ms`. The
`service.child_health` field reports whether a child is running. Operational
phases come from the top-level
`phase`, with terminal service lifecycle values taking precedence. Feed and
child freshness checks stop after capture exits. Validation uses the supervisor's
advancing heartbeat and `validation_heartbeat_at_ms`, so a long audit or replay
stays healthy while a crashed or stalled validation is detected.

By default, the checker alerts on a heartbeat older than 15 seconds during
startup, running, restart or validation, feed or idle discovery older than 125
seconds during capture, a stopped timeline with independently fresh inputs, a
dead local child, less than 2 GiB or 5 percent free disk, or failed final
validation. Feed and capture-child checks are suspended after the child exits.
Thresholds can be changed with the corresponding
`--heartbeat-timeout-seconds`, `--feed-stale-seconds`,
`--timeline-stale-seconds`, `--min-free-bytes` and `--min-free-percent`
options. Healthy quiet games remain healthy when their feed evidence is fresh.
During idle periods, a successful discovery scan is the feed evidence.

## Alert delivery and deduplication

Set `PAPER_HEALTH_WEBHOOK_URL` to a private HTTPS JSON webhook URL. Each new
alert code is posted once, and one recovery event is posted when that condition
clears. `--state-file` stores only alert codes, run ID and the previous timeline
byte count so repeated checks can deduplicate and calculate recording growth.
If delivery fails, the transition stays pending and the next check retries it.

Webhook bodies contain only the checker name, event kind, static alert code and
short text. They omit run IDs, paths, venue names, market identifiers, quotes,
orders, P&L, webhook URLs and credentials. Keep the environment file that
contains the URL readable only by the monitor account. The checker never
enables strategies or submits orders.

## Detect a missing host without a paid service

A monitor on the paper host cannot report that the entire host is down. Run the
same script from another private, always-on Linux machine and read the remote
status over SSH. The trial directory and status file remain private to the
paper service account. Give the monitor key a forced command that can return
only one validated `status.json` file.

Create a dedicated SSH account for this one trial on the paper host. Replace
`trial-2027-01` with its fixed ID. If the account or either target file already
exists, stop and inspect it before continuing. Disable password authentication
for this account and permit its public key only. The account receives no
directory permissions. Its forced command runs one exact `cat` as
`strathub-paper`.

```sh
sudo useradd --system --create-home --home-dir /var/lib/paper-health-read \
  --shell /bin/sh paper-health-read
sudo install -d -o paper-health-read -g paper-health-read -m 0700 \
  /var/lib/paper-health-read/.ssh
sudo sh -c 'umask 077; set -C; cat > /etc/sudoers.d/paper-health-read && chown root:root /etc/sudoers.d/paper-health-read && chmod 0440 /etc/sudoers.d/paper-health-read' <<'SUDO'
paper-health-read ALL=(strathub-paper) NOPASSWD: /usr/bin/cat -- /var/lib/strathub-paper/trials/trial-2027-01/status.json
SUDO
sudo visudo -cf /etc/sudoers.d/paper-health-read
sudo sh -c 'umask 077; set -C; cat > /var/lib/paper-health-read/.ssh/authorized_keys && chown paper-health-read:paper-health-read /var/lib/paper-health-read/.ssh/authorized_keys && chmod 0600 /var/lib/paper-health-read/.ssh/authorized_keys' <<'KEY'
command="/usr/bin/sudo -n -u strathub-paper /usr/bin/cat -- /var/lib/strathub-paper/trials/trial-2027-01/status.json",no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-pty ssh-ed25519 <monitor-public-key>
KEY
```
Install the monitor's public key in `authorized_keys` and keep its private key
on the monitor host with mode `0600`. This grants read access to that single
status file through `sudo`. It grants no shell, directory listing, other file
read, agent forwarding, X11 forwarding or TCP forwarding. Use a separate key
and exact sudoers entry for each monitored trial.

```sh
trial_id=trial-2027-01
install -d -m 0700 "$HOME/.local/state/strathub-paper-health"
python3 "$HOME/strathub/releases/FULL_COMMIT_SHA/paper-health.py" \
  --ssh-target paper-health-read@paper-vps \
  --remote-status "/var/lib/strathub-paper/trials/$trial_id/status.json" \
  --state-file "$HOME/.local/state/strathub-paper-health/$trial_id.json"
```

Create the state directory with mode `0700` on the monitor host, then put the
command in that machine's existing cron or systemd timer. Keep SSH host-key
checking enabled and pin the paper host key through the monitor account's
`known_hosts` file.
An SSH timeout, authentication failure or unreadable remote status raises
`host_heartbeat_missing`. It means the heartbeat could not be reached, not
that power loss is proven. If status becomes unavailable, the checker keeps
previous unrelated alerts active until a later readable status confirms their
recovery. This uses the existing SSH path and requires no
monitoring subscription. The second machine can use the protected webhook
environment variable above for notification.

## Test with synthetic data

The tests use temporary status files and mocked process, SSH and webhook
operations, including a status object emitted by the supervisor's publisher.
They cover missing and stale status, dead child, dead host,
healthy idle discovery, disconnected feed, stopped timeline, disk pressure,
failed final validation, deduplicated alerts, recovery and webhook redaction.

```sh
python3 -m unittest scripts.tests.test_paper_health
```
