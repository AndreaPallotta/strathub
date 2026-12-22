#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s KALSHI_DEMO_TICKER\n' "${0##*/}"
    printf 'Tests the kill switch and submits at most one 1-cent YES bid in Kalshi demo.\n'
}

if [[ "${1:-}" == "--help" && $# -eq 1 ]]; then
    usage
    exit 0
fi
if [[ $# -ne 1 || ! "${1:-}" =~ ^[A-Za-z0-9_-]{1,40}$ ]]; then
    usage >&2
    exit 2
fi

: "${KALSHI_DEMO_KEY_ID:?Export your Kalshi demo key ID first}"
: "${KALSHI_DEMO_PRIVATE_KEY_FILE:?Export the path to your Kalshi demo private key first}"
command -v jq >/dev/null || { printf 'This test requires jq.\n' >&2; exit 1; }

ticker=$1
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
cargo build --locked -p strathub-cli --target-dir target
strathub=./target/debug/strathub
signal_id="demo-test-$(date -u +%Y%m%dT%H%M%S)-$$"

route() {
    "$strathub" kalshi-demo-route \
        --signal-id "$signal_id" \
        --ticker "$ticker" \
        --bid-cents 1 \
        --observed-at "$(date -u +%FT%TZ)" \
        --confirm-demo
}

expect_rejection() {
    local expected=$1 output
    if output=$(route 2>&1) || [[ "$output" != *"$expected"* ]]; then
        printf 'Expected rejection containing "%s". Received:\n%s\n' "$expected" "$output" >&2
        return 1
    fi
    printf '%s\n' "$output"
}

account=$("$strathub" kalshi-demo-check)
printf '%s\n' "$account"
if ! jq -e '.environment == "kalshi_demo" and .resting_orders == 0 and .occupied_markets == 0' \
    <<<"$account" >/dev/null; then
    printf 'Start with a flat Kalshi demo account and no resting orders.\n' >&2
    exit 1
fi

"$strathub" kalshi-demo-halt

halt_on_failure() {
    local code=$?
    if (( code != 0 )); then
        printf 'Demo test failed or was interrupted. Checking the recorded order with the kill switch.\n' >&2
        "$strathub" kalshi-demo-halt || true
    fi
}
trap halt_on_failure EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

expect_rejection 'demo submissions are halted'
"$strathub" kalshi-demo-resume --confirm-demo

result=$(route)
printf '%s\n' "$result"
if ! jq -e '.environment == "kalshi_demo" and .order.status == "canceled" and
    .fills == [] and .canceled_without_fill == true' <<<"$result" >/dev/null; then
    printf 'The order did not reconcile as canceled without fills. Review the result above.\n' >&2
    exit 1
fi

expect_rejection 'signal ID already has a terminal journal entry'
printf 'PASS: Demo halt, order cancellation, and duplicate rejection verified.\n'
