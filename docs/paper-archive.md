# Paper recording archives

`scripts/paper_archive.py` creates a local, compressed archive from a finalized
paper bundle. It refuses a missing or busy writer lock, incomplete summary,
unsafe files, or any bundle that the included exact runner cannot replay and
audit. The runner's full binary, Git revision, run identity, raw `.ndjson.gz`
input segments (repeat `--input` for resumed segments), adjacent `.exits.json`
files when present, and generated audit, replay, and
review reports are stored together. The review report pins balances, fees, PnL,
and open positions. Optional log files require an explicit `--log` argument.
If no raw gzip input is adjacent or supplied, the bundle's `timeline.jsonl` is
the complete recorded input used by replay.

The archive command reads its sources and never deletes or rewrites them. It
checks each SHA-256, restores and replays a staged copy with the pinned runner,
then publishes the output atomically without overwriting an existing path.
Encrypted exports require an explicit private local `--scratch-dir`. Plaintext
tar and extracted files stay there. Only ciphertext is written to the destination
filesystem. The tool checks free space on both filesystems and reserves 1 GiB
on scratch by default. Limits are 64 GiB compressed, 64 GiB unpacked, 100,000
files, and 6 hours per runner verification. Restore rejects
traversal, symlinks, special files, duplicates, missing files, checksum errors,
and truncated transfers. Restore requires the operator's trusted local runner
path and compares its SHA-256 to the archived runner hash before executing it.
The archived executable is never run on restore. It verifies identity and
deterministic replay before atomically publishing a new directory. An existing
destination is never replaced.

The archive report includes `disk_budget` for the output filesystem and
`scratch_budget` for the work filesystem. Keep at least `scratch_budget.required_bytes`
free when archiving. If scratch shares the trial filesystem, add that amount to
the busy projection when setting the service's `--min-free-bytes`. For the
example busy projection, default scratch planning is about 25,772,543,488 bytes
after the run, based on twice the projected data plus the 1 GiB scratch reserve.
With the 12,349,400,832-byte trial projection, 1 GB each for reports and logs,
6 GB for retained releases and rollback, and 4 GB headroom, coarse total free
space planning is about 50,121,944,320 bytes. If scratch is on the trial
filesystem, use that total for `--min-free-bytes`. If scratch is a separate
local filesystem such as `/srv/strathub-paper/archive-scratch`, keep the
service threshold at 24,349,400,832 bytes for the trial filesystem and budget
about 25,772,543,488 bytes on scratch. The archive command checks both
filesystems again using the actual inputs.

## Check a storage budget

Pass the remaining trial, final-report, log, rollback-build, and preserved-space
requirements in bytes. The command performs a read-only free-space check. The
scratch example assumes `/srv/strathub-paper/archive-scratch` is an existing
private directory on a separate local filesystem.

```sh
if [ -f "$PWD/scripts/paper_archive.py" ]; then
  ARCHIVE_TOOL="$PWD/scripts/paper_archive.py"
else
  read -r -p 'Verified full release SHA: ' RELEASE_SHA
  ARCHIVE_TOOL="/opt/strathub/releases/$RELEASE_SHA/paper_archive.py"
fi
python3 "$ARCHIVE_TOOL" budget \
  --path /var/lib/strathub-paper/trials \
  --trial-bytes 12349400832 \
  --reports-bytes 1000000000 \
  --logs-bytes 1000000000 \
  --rollback-bytes 6000000000 \
  --reserve-bytes 4000000000

python3 "$ARCHIVE_TOOL" budget \
  --path /srv/strathub-paper/archive-scratch \
  --required-bytes 25772543488
```

The JSON status is `ok`, `warning`, or `insufficient`. `insufficient` exits 2
when requested requirements exceed free space. `warning` means free
space is below 20% of the filesystem by default. Set
`--warning-free-percent` to change that warning threshold. The check never
cleans files or changes a capture.

Two local recordings showed sharply different rates. The busy 120-minute
afternoon bundle was 483,279,249 bytes, plus 30,900,480 bytes of raw input and
378,639 bytes of exits. The quieter 200-minute hockey bundle was 36,734,317
bytes, plus 653,115 bytes of raw input and 508,231 bytes of exits.
Linear 48-hour projections from the recorded bytes are 12,349,400,832
bytes for the busy afternoon run and 545,697,547 bytes for the quieter hockey
run, before reports, logs, rollback builds, and headroom. The calculation uses
each recording's observed bundle, raw input, and exits sizes directly, with no
synthetic data adjustment. The afternoon run had complete coverage. The hockey
run had coverage gaps. These are observed sizing samples, not capacity
guarantees. Budget the busy rate unless the expected trial workload has better
evidence.

For example, reserve the measured busy projection, 1 GB for final reports, 1 GB
for logs, 6 GB for rollback builds, and 4 GB of free-space headroom. Use the
resulting `required_bytes` value for the service preflight.

```sh
if [ -f "$PWD/scripts/paper_archive.py" ]; then
  ARCHIVE_TOOL="$PWD/scripts/paper_archive.py"
else
  read -r -p 'Verified full release SHA: ' RELEASE_SHA
  ARCHIVE_TOOL="/opt/strathub/releases/$RELEASE_SHA/paper_archive.py"
fi
python3 "$ARCHIVE_TOOL" budget \
  --path /var/lib/strathub-paper/trials \
  --trial-bytes 12349400832 \
  --reports-bytes 1000000000 \
  --logs-bytes 1000000000 \
  --rollback-bytes 6000000000 \
  --reserve-bytes 4000000000

read -r -p 'Verified full release SHA: ' RELEASE_SHA
TRIAL=/var/lib/strathub-paper/trials/slate-2027-01-01
RUNNER=/opt/strathub/releases/$RELEASE_SHA/strathub

python3 scripts/supervise-paper.py \
  --binary "$RUNNER" \
  --run-dir "$TRIAL" \
  --duration-minutes 2880 \
  --min-free-bytes 24349400832
```

Set `min_free_bytes` to the same value in the service configuration.

In #191 service mode, child output and audit/replay diagnostics go to systemd
journald. Configure journald `SystemMaxUse` and `MaxRetentionSec` on the VPS for
log retention. No capture or evidence files are rotated or deleted.

## Archive and restore

Use the exact runner binary from the run's release artifact. When
`trial-state.json` is adjacent, the archive checks its finished or failed
lifecycle, run ID, release revision, and binary SHA-256 before invoking the
runner. A failed service lifecycle can still archive a completed bundle when
the summary, audit, and deterministic replay all verify. Incomplete samples
remain rejected. Legacy bundles without state require an operator supplied
trusted release revision and runner SHA-256. The tool also checks a release
directory `REVISION` file when one is present. The raw input path
defaults to the sibling file obtained by removing `.bundle` from the bundle
directory name when that file exists. Repeat `--input` for additional compressed
segments from resumed captures. Adjacent `.exits.json` files are included
automatically. A truncated gzip input causes a fail-closed archive error. The
original file stays untouched for recovery or forensic review.

```sh
read -r -p 'Verified full release SHA: ' RELEASE_SHA
TRIAL=/var/lib/strathub-paper/trials/slate-2027-01-01
RUNNER=/opt/strathub/releases/$RELEASE_SHA/strathub
if [ -f "$PWD/scripts/paper_archive.py" ]; then
  ARCHIVE_TOOL="$PWD/scripts/paper_archive.py"
else
  ARCHIVE_TOOL="/opt/strathub/releases/$RELEASE_SHA/paper_archive.py"
fi

python3 "$ARCHIVE_TOOL" archive \
  --bundle "$TRIAL/capture.ndjson.gz.bundle" \
  --runner "$RUNNER" \
  --output /var/lib/strathub-paper/archives/slate.tar.gz

python3 "$ARCHIVE_TOOL" restore \
  --archive /var/lib/strathub-paper/archives/slate.tar.gz \
  --runner "$RUNNER" \
  --destination /var/lib/strathub-paper/restored/slate
```

For a locally encrypted copy addressed to an operator-controlled GPG public
key, opt in explicitly. This writes an encrypted file locally and does not
upload or transmit anything. Transfer it using the operator's chosen channel.
The recipient key must already be available to local GPG. Automatic key
retrieval is disabled. For a mounted operator backup, `--require-mount` refuses
to write unless the destination has a non-root mountpoint ancestor. The
operator must confirm that mount is actually off-host. Choose a private local
scratch directory on a different filesystem from a mounted destination. The
tool never sends data over a network. Encrypted restore also needs private local
scratch so decryption and restored plaintext do not land on the mounted archive
filesystem. Restore scratch must share a local filesystem with the restore
destination so the verified directory can be published atomically.

```sh
read -r -p 'Verified full release SHA: ' RELEASE_SHA
TRIAL=/var/lib/strathub-paper/trials/slate-2027-01-01
RUNNER=/opt/strathub/releases/$RELEASE_SHA/strathub
if [ -f "$PWD/scripts/paper_archive.py" ]; then
  ARCHIVE_TOOL="$PWD/scripts/paper_archive.py"
else
  ARCHIVE_TOOL="/opt/strathub/releases/$RELEASE_SHA/paper_archive.py"
fi
mkdir -p /var/lib/strathub-paper/archive-scratch \
  /var/lib/strathub-paper/restore-scratch
mkdir -p /srv/strathub-paper/archive-scratch
chmod 700 /var/lib/strathub-paper/archive-scratch \
  /var/lib/strathub-paper/restore-scratch
chmod 700 /srv/strathub-paper/archive-scratch

python3 "$ARCHIVE_TOOL" archive \
  --bundle "$TRIAL/capture.ndjson.gz.bundle" \
  --runner "$RUNNER" \
  --scratch-dir /srv/strathub-paper/archive-scratch \
  --encrypt-to operator@example.net \
  --require-mount \
  --output /mnt/operator-backup/strathub/slate.tar.gz.gpg

python3 "$ARCHIVE_TOOL" restore \
  --archive /mnt/operator-backup/strathub/slate.tar.gz.gpg \
  --runner "$RUNNER" \
  --scratch-dir /var/lib/strathub-paper/restore-scratch \
  --destination /var/lib/strathub-paper/restored/slate
```

Retain the original run until the restored copy reports replay and accounting
verification success. Keep an encrypted off-host copy and the exact runner
artifact where the operator's retention policy requires recovery after VPS
loss. This utility has no delete command. Active, incomplete, unverified, and
sole copies remain untouched. Choose any backup storage separately. This tool
does not provision storage or incur hosted backup charges.
