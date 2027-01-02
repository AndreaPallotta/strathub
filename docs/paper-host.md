# Paper host preparation

This guide prepares one dedicated Linux VPS for paper sessions. The reference
plan in [issue #189](https://github.com/AndreaPallotta/strathub/issues/189) is
four slices, two vCPUs, 8 GB RAM, 160 GB SSD, and 8 TB monthly transfer. Confirm
the current price, location, renewal terms, and extras while ordering. The
operator owns provisioning and billing.

Ubuntu 24.04 LTS x86-64 is the test target. The bootstrap also accepts Ubuntu
26.04 x86-64, but 24.04 is the compatibility baseline. Keep the host dedicated
to this paper workload. Do not put a source checkout, CI runner, compiler, or
venue credentials on it.

## Prepare the host

Keep the provider recovery console available throughout setup. Record the
machine's SSH host key fingerprint from that console, then compare it with the
key presented by SSH before accepting the host. Pin the verified key in the
operator's `known_hosts`. Keep host key checking enabled.

Run the bootstrap from the operator workstation by sending the reviewed script
over the already verified SSH connection. This avoids a source checkout on the
host. The script supports a read-only check and an explicit preparation action.
Its preparation installs only Python, CA certificates, curl,
unattended-upgrades, and UFW, plus chrony when there is no active system clock
provider. It enables clock synchronization and Ubuntu's daily update timers,
then creates these separated identities and locations:

| Purpose | Account or path | Access |
| --- | --- | --- |
| Administration | root through verified SSH key | Interactive administration |
| Release staging | `strathub-deploy` and `/var/lib/strathub-deploy/staging` | Restricted upload area |
| Paper runtime | `strathub-paper` and `/var/lib/strathub-paper/trials` | Unprivileged service data |
| Versioned releases | `/opt/strathub/releases` | Root-owned, read-only after install |
| Service files | `/opt/strathub/service` | Root-owned service launcher |
| Logs | `/var/log/strathub-paper` | Separate from trial evidence |

Run `--check` before preparation to see missing prerequisites and after it to
verify readiness. A clean host reports missing prerequisites and returns
unsuccessfully from this initial diagnostic. Run it separately before the
preparation commands. Use `--dry-run` to review an action. Repeating
preparation must preserve release directories, recordings, logs, existing
authorized keys, and existing SSH policy. Stop and investigate any reported
conflict rather than removing paths or accounts. Preparation never starts a
paper trial.

```sh
HOST=your-host-name
ADMIN_KEY=/private/path/operator-key
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  "root@$HOST" 'bash -s -- --check' < scripts/bootstrap-paper-host.sh
```

After reviewing the diagnostic, prepare and verify the host in a separate
command block:

```sh
HOST=your-host-name
ADMIN_KEY=/private/path/operator-key
PUBLIC_KEY=/path/to/operator-key.pub
set -eu
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  "root@$HOST" 'bash -s -- --prepare' < scripts/bootstrap-paper-host.sh
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  "root@$HOST" 'bash -s -- --check' < scripts/bootstrap-paper-host.sh
scp -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  "$PUBLIC_KEY" "root@$HOST:/root/paper-admin.pub" && \
  ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
    "root@$HOST" 'bash -s -- --authorize-root-key /root/paper-admin.pub' < scripts/bootstrap-paper-host.sh
```

Before hardening SSH or enabling the firewall, copy the intended public key to
the host and authorize it through the bootstrap. Test it from a new SSH
connection with control reuse disabled, public key authentication required,
and host key checking enabled. Keep the original verified session and recovery
console open. Only then use the separately gated hardening action with its
explicit root-key canary confirmation. It checks the SSH configuration and
port before adding key-only root access and default-deny
inbound IPv4 and IPv6 rules with SSH allowed. UFW must already have IPv6
support enabled. Active UFW must already have default-deny inbound and an
explicit TCP/22 allow. Other active firewall services block hardening. The
action does not reset or replace an existing firewall. Test a fresh SSH login
again before closing the original session.

```sh
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes \
  -o ControlMaster=no -o ControlPath=none \
  -o PreferredAuthentications=publickey -o PasswordAuthentication=no \
  -o BatchMode=yes -o StrictHostKeyChecking=yes "root@$HOST" true && \
  ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes \
    -o StrictHostKeyChecking=yes "root@$HOST" \
    'bash -s -- --harden-access --confirm-root-key-canary' < scripts/bootstrap-paper-host.sh
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes \
  -o ControlMaster=no -o ControlPath=none \
  -o PreferredAuthentications=publickey -o PasswordAuthentication=no \
  -o BatchMode=yes -o StrictHostKeyChecking=yes "root@$HOST" true
```

If access fails, use the provider recovery console. Remove the managed SSH
drop-in and reload the last valid SSH policy. If UFW was inactive before the
hardening attempt, disable it to restore that state.

```sh
sudo rm -f /etc/ssh/sshd_config.d/00-strathub-paper-hardening.conf
sudo sshd -t && sudo systemctl reload ssh.service
# Run only when UFW was inactive before the hardening attempt
sudo ufw disable
```

Choose a maintenance window before applying host updates that may restart
services or the machine. Check clock synchronization, security update status,
and available disk space during routine maintenance.

```sh
timedatectl status
systemctl status apt-daily.timer apt-daily-upgrade.timer --no-pager
df -h / /var/lib/strathub-paper
```

Keep enough free space for the expected recording, reports, logs, rollback
release, and reserve. The service guide explains per-trial disk thresholds and
stop/recovery behavior.

## Trading credentials

The shipped paper service has no trading credential support. Its launcher
starts the runner with a minimal environment, and paper sessions do not need
Kalshi trading credentials. [Issue #199](https://github.com/AndreaPallotta/strathub/issues/199)
tracks a separate demo service account. The proposed design has an operator
provision encrypted credentials over verified SSH, keep the encrypted files
readable only by root, and deliver them to that service through
[systemd `LoadCredentialEncrypted=`](https://systemd.io/CREDENTIALS/).

A Kalshi key ID identifies a key. The PEM private signing key is the secret.
Keep production credentials separate from demo credentials. Never upload a
whole `~/.secrets` directory or place secrets in GitHub Actions builds, logs,
or release archives.

## Check feed reachability and recovery

After preparation, run the repository's public-feed check from the selected
host region:

```sh
HOST=your-host-name
ADMIN_KEY=/private/path/operator-key
ssh -T -i "$ADMIN_KEY" -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes \
  "root@$HOST" \
  'sudo -u strathub-paper env -i PATH=/usr/bin:/bin python3 -I -' \
  < scripts/check-paper-egress.py
```

The check prints one JSON record with a result for each public HTTPS request
and the Polymarket WebSocket handshake and ping. It exits nonzero if a probe
fails. A CLOB result with `sampled: false` verifies the clock endpoint only.
Look at each service before deciding which paper trials are viable. An ESPN
403 can leave NFL decisions waiting for current game state even when both
market feeds work. A dated NCAA soccer 404 means that page was unavailable
for the requested day. Neither result proves the cause. Record unavailable
feeds, respect access restrictions, and repeat the check after network or
host changes.

Keep a verified off-host backup of paper evidence and the exact release used
for each run. Follow the [paper archive restore procedure](paper-archive.md)
into a new directory, then verify it with the matching release. Do not
overwrite a damaged or existing trial. Review the provider invoice monthly
for recurring cost, transfer, storage, and optional charges. The dashboard and
API remain private on loopback and must not be opened to the public internet.

This guide ends at host readiness and public-feed reachability. Issue #192 is
the next boundary for the paper-session operation work.
