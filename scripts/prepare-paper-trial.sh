#!/usr/bin/env bash
# Package one identifiable CLI, supervisor, and dashboard before a long run.
set -euo pipefail
umask 077
if (( $# != 1 )); then
    echo "Usage: $0 NEW_DIRECTORY" >&2
    exit 2
fi
destination=$(realpath -m -- "$1")
cd "$(dirname -- "$0")/.."
revision=$(git rev-parse HEAD)
check_source() {
    if [[ $(git rev-parse HEAD) != "$revision" || -n $(git status --porcelain -- crates ui scripts Cargo.toml Cargo.lock) ]]; then
        echo "Prepare from a clean revision. Source changes would make the recording ambiguous." >&2
        exit 1
    fi
}
check_source
if [[ -e $destination ]]; then
    echo "Choose a new directory. Existing trials are preserved." >&2
    exit 1
fi
STRATHUB_GIT_REVISION="$revision" cargo build --locked --release --target-dir target -p strathub-cli
VITE_ENGINE_API_URL='' VITE_API_BASE_URL='' VITE_WS_BASE_URL='' VITE_ENGINE_WS_URL='' npm --prefix ui run build
check_source
mkdir -p -- "$(dirname -- "$destination")"
mkdir -- "$destination"
install -m 500 target/release/strathub scripts/supervise-paper.py "$destination/"
install -m 500 scripts/start-paper-trial.sh "$destination/start"
cp -R ui/dist "$destination/dashboard"
cd "$destination"
printf '%s\n' "$revision" > REVISION
find REVISION strathub supervise-paper.py start dashboard -type f -print0 | sort -z | xargs -0 sha256sum > SHA256SUMS
echo "Prepared $revision. Start with $destination/start"
