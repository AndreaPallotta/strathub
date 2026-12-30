#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s [--recover-active] KALSHI_DEMO_TICKER\n' "${0##*/}"
    printf 'Tests recovery after the router exits with one live 1-cent demo bid.\n'
    printf 'Use --recover-active to finish a prior test without sending a new order.\n'
}

if [[ "${1:-}" == "--help" && $# -eq 1 ]]; then
    usage
    exit 0
fi
recover_only=false
if [[ "${1:-}" == "--recover-active" ]]; then
    recover_only=true
    shift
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
signal_id="demo-restart-$(date -u +%Y%m%dT%H%M%S)-$$"

route() {
    "$strathub" kalshi-demo-route \
        --signal-id "$signal_id" \
        --ticker "$ticker" \
        --bid-cents 1 \
        --observed-at "$(date -u +%FT%TZ)" \
        --confirm-demo "$@"
}

if [[ "$recover_only" == true ]]; then
    active=$("$strathub" kalshi-demo-inspect --active)
    printf '%s\n' "$active"
    order_id=$(jq -er --arg ticker "$ticker" '
        select(.environment == "kalshi_demo" and .order.ticker == $ticker and
             (.client_order_id | startswith("strathub-route-demo-restart-"))) |
        .order.order_id | select(type == "string" and length > 0)
    ' <<<"$active") || {
        printf 'No journaled restart-test order matches this ticker.\n' >&2
        exit 1
    }
else
    before=$("$strathub" kalshi-demo-check)
    printf '%s\n' "$before"
    if ! jq -e '.environment == "kalshi_demo" and .resting_orders == 0 and .occupied_markets == 0' \
        <<<"$before" >/dev/null; then
        printf 'Start with a flat Kalshi demo account and no resting orders.\n' >&2
        exit 1
    fi
fi

halt_on_failure() {
    local code=$?
    if (( code != 0 )); then
        printf 'Restart test failed. Halting demo routing and checking the recorded order.\n' >&2
        "$strathub" kalshi-demo-halt || true
    fi
}
trap halt_on_failure EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

if [[ "$recover_only" == false ]]; then
    umask 077
    mkdir -p data/shadow
    receipt_dir=$(mktemp -d data/shadow/demo-restart.XXXXXXXX)
    exit_code=0
    receipt=$(route --recovery-test) || exit_code=$?
    printf '%s\n' "$receipt"
    if [[ $exit_code -ne 75 ]] || ! jq -e --arg client "strathub-route-$signal_id" \
        '.environment == "kalshi_demo" and .interrupted_after_submit == true and
         .client_order_id == $client and (.order_id | type == "string" and length > 0)' \
        <<<"$receipt" >/dev/null; then
        printf 'Expected an interrupted router with an acknowledged resting order.\n' >&2
        exit 1
    fi
    order_id=$(jq -r '.order_id' <<<"$receipt")
    printf '%s\n' "$receipt" > "$receipt_dir/receipt.json"
    printf 'Saved private restart receipt in %s/receipt.json\n' "$receipt_dir"

    if blocked=$(route 2>&1) || [[ "$blocked" != *'prior demo intent is unresolved'* ]]; then
        printf 'Expected the active journal to block a fresh router. Received:\n%s\n' "$blocked" >&2
        exit 1
    fi
    printf '%s\n' "$blocked"
fi

wait_for_order() {
    local expected=$1 evidence='' attempt
    for attempt in 1 2 3; do
        if evidence=$("$strathub" kalshi-demo-inspect --active) &&
            jq -e --arg id "$order_id" --arg status "$expected" \
                '.order.order_id == $id and .order.status == $status' <<<"$evidence" >/dev/null; then
            printf '%s\n' "$evidence"
            return 0
        fi
        if [[ $attempt -lt 3 ]]; then
            sleep 1
        fi
    done
    printf 'Expected order %s to be %s. Last observation:\n%s\n' "$order_id" "$expected" "$evidence" >&2
    return 1
}

if [[ "$recover_only" == false ]]; then
    active=$(wait_for_order resting)
    printf '%s\n' "$active"
fi

halt=$("$strathub" kalshi-demo-halt)
printf '%s\n' "$halt"
if [[ "$halt" != *'Kalshi acknowledged cancellation.'* &&
    ( "$recover_only" == false || "$halt" != *'recorded order is no longer resting'* ) ]]; then
    printf 'Expected Kalshi to acknowledge cancellation of the journaled order.\n' >&2
    exit 1
fi

terminal=$(wait_for_order canceled)
printf '%s\n' "$terminal"
if ! jq -e --arg id "$order_id" '.order.order_id == $id and .order.status == "canceled" and
    .fills == [] and .canceled_without_fill == true and .account_matches_baseline == true' \
    <<<"$terminal" >/dev/null; then
    printf 'The interrupted order did not reconcile as canceled without fills.\n' >&2
    exit 1
fi

"$strathub" kalshi-demo-resume --confirm-demo
if [[ "$recover_only" == true ]]; then
    printf 'PASS: Reconciled the previously interrupted demo order. No new order was submitted.\n'
    exit 0
fi
if duplicate=$(route 2>&1) || [[ "$duplicate" != *'signal ID already has a terminal journal entry'* ]]; then
    printf 'Expected the recovered signal ID to be rejected. Received:\n%s\n' "$duplicate" >&2
    exit 1
fi
printf '%s\n' "$duplicate"

after=$("$strathub" kalshi-demo-check)
printf '%s\n' "$after"
if ! jq -e --argjson before "$before" '. == $before' <<<"$after" >/dev/null; then
    printf 'The demo account changed during the restart test.\n' >&2
    exit 1
fi

printf 'PASS: Recovered and canceled a resting demo order after the submitting process exited.\n'
