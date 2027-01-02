#!/usr/bin/env bash
# Installed as "start" inside a prepared snapshot. No dependency on the checkout.
set -euo pipefail
cd "$(dirname -- "$0")"
umask 077
minutes=${1:-2880}
port=${2:-18766}
if (( $# > 2 )) || [[ ! $minutes =~ ^[1-9][0-9]*$ || ! $port =~ ^[1-9][0-9]{0,4}$ ]] || (( port > 65535 )); then
    echo "Usage: $0 [duration_minutes [port]]" >&2
    exit 2
fi
sha256sum --check --quiet SHA256SUMS
if [[ -e run/capture.ndjson.gz.bundle/summary.json ]]; then
    echo "Trial already finalized. See $PWD/run/status.json." >&2
    exit 1
fi
python3 - "$port" <<'PY'
import socket, sys
with socket.socket() as check:
    try:
        check.bind(("127.0.0.1", int(sys.argv[1])))
    except OSError as error:
        sys.exit(f"Dashboard port {sys.argv[1]} unavailable: {error}")
PY
unit="strathub-paper-$port"
dashboard_dir="$PWD/dashboard"
if [[ ! -d $dashboard_dir ]]; then
    dashboard_dir="$PWD/ui/dist"
fi
systemd-run --user --collect --unit="$unit" --service-type=exec --working-directory="$PWD" \
    --property=KillSignal=SIGINT --property=TimeoutStopSec=120 --property=UMask=0077 \
    systemd-inhibit --what=idle:sleep --mode=block --why="StratHub supervised paper session" \
    /usr/bin/env -i PATH=/usr/bin:/bin HOME="$HOME" LANG=C.UTF-8 \
    /usr/bin/python3 ./supervise-paper.py --binary ./strathub --run-dir ./run \
    --dashboard-dir "$dashboard_dir" --duration-minutes "$minutes" --port "$port" \
    --require-complete-coverage --rehearse-restart
echo "Dashboard http://127.0.0.1:$port"
echo "Status    $PWD/run/status.json"
echo "Logs      $PWD/run/shadow.log"
echo "Stop early with systemctl --user stop $unit"
