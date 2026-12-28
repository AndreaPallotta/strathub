#!/usr/bin/env bash
set -euo pipefail

usage() {
    printf 'Usage: %s TICKER ENTRY_CAP_CENTS EXIT_FLOOR_CENTS NEW_REPORT_DIR --confirm-demo\n' "${0##*/}"
    printf 'Runs one supervised Kalshi demo entry, restart reconciliation, and bounded exit.\n'
}

fail() {
    printf '%s\n' "$*" >&2
    exit 1
}

valid_price() {
    [[ "$1" =~ ^[1-9][0-9]?$ ]]
}

if [[ $# -eq 1 && "$1" == --help ]]; then
    usage
    exit 0
fi
if [[ $# -ne 5 || "${5:-}" != --confirm-demo || ! "${1:-}" =~ ^[A-Z0-9-]{1,40}$ ]] ||
    ! valid_price "${2:-}" || ! valid_price "${3:-}"; then
    usage >&2
    exit 2
fi

: "${KALSHI_DEMO_KEY_ID:?Export your Kalshi demo key ID first}"
: "${KALSHI_DEMO_PRIVATE_KEY_FILE:?Export the path to your Kalshi demo private key first}"
command -v jq >/dev/null || fail 'This test requires jq.'

ticker=$1
cap=$2
floor=$3
umask 077
mkdir -- "$4"
report_dir=$(cd -- "$4" && pwd -P)
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
cargo build --locked -p strathub-cli --target-dir target
strathub=./target/debug/strathub
signal_id="demo-life-$(date -u +%Y%m%dT%H%M%S)-$$"

baseline=$("$strathub" kalshi-demo-check)
jq -e '.environment == "kalshi_demo" and .occupied_markets == 0 and .resting_orders == 0' \
    <<<"$baseline" >/dev/null || fail 'Start with a flat Kalshi demo account and no resting orders.'
sleep 2

entry=$("$strathub" kalshi-demo-enter --ticker "$ticker" --signal-id "$signal_id-in" \
    --max-cents "$cap" --confirm-demo)
jq -e --arg ticker "$ticker" --argjson cap "$cap" '
    select(.environment == "kalshi_demo" and .fills_match_order and .order.ticker == $ticker and
        .reconciled_entry.maximum_price_cents == $cap and (.order.remaining_count_fp | tonumber) == 0)
    | {status: .order.status, reconciliation: .reconciled_entry,
        fills: [.fills[] | {count_fp, yes_price_dollars, fee_cost}]}
' <<<"$entry" >"$report_dir/entry.json"
jq -e '(.reconciliation.acquired_yes_contracts | tonumber) > 0' \
    "$report_dir/entry.json" >/dev/null || fail 'No entry fill. Review the saved report before another attempt.'

"$strathub" kalshi-demo-halt
sleep 2
"$strathub" kalshi-demo-resume --confirm-demo
sleep 2

reduction=$("$strathub" kalshi-demo-reduce --ticker "$ticker" --signal-id "$signal_id-out" \
    --floor-cents "$floor" --confirm-demo)
jq -e --arg ticker "$ticker" --argjson floor "$floor" '
    select(.environment == "kalshi_demo" and .fills_match_order and .order.ticker == $ticker and
        .reconciled_reduction.minimum_price_cents == $floor and (.order.remaining_count_fp | tonumber) == 0)
    | {status: .order.status, reconciliation: .reconciled_reduction,
        fills: [.fills[] | {count_fp, yes_price_dollars, fee_cost}]}
' <<<"$reduction" >"$report_dir/exit.json"

sleep 2
after=$("$strathub" kalshi-demo-check)
jq -en --arg ticker "$ticker" --argjson before "$baseline" --argjson after "$after" \
    --slurpfile entry "$report_dir/entry.json" --slurpfile reduction "$report_dir/exit.json" '
    ($entry[0]) as $in | ($reduction[0]) as $out
    | ($out.reconciliation.remaining_yes_contracts | tonumber) as $remaining
    | {schema_version: 1, environment: "kalshi_demo", ticker: $ticker,
       entry: $in, exit: $out, restart_reconciled: true,
       net_cash_change_cents: ($after.balance_cents - $before.balance_cents),
       final_resting_orders: $after.resting_orders,
       outcome: (
          if $after.environment != "kalshi_demo" or $after.resting_orders != 0
              or ($after.balance_cents - $before.balance_cents) !=
                   ($in.reconciliation.cash_change_cents + $out.reconciliation.cash_change_cents)
          then "account_mismatch"
          elif $remaining > 0 and $after.occupied_markets == 1 then "position_open"
          elif $remaining == 0 and $after.occupied_markets == 0 and ($out.fills | length) > 0
          then "closed"
          else "account_mismatch" end
       )}
' >"$report_dir/summary.json"

outcome=$(jq -er '.outcome' "$report_dir/summary.json")
if [[ "$outcome" == account_mismatch ]]; then
    "$strathub" kalshi-demo-halt
    fail "Final account disagrees with the reconciled orders. Review $report_dir/summary.json."
fi
[[ "$outcome" == closed ]] || fail "A demo position remains open. Review $report_dir/summary.json."
printf 'PASS: Kalshi demo entry, restart reconciliation, and exit. Report: %s/summary.json\n' "$report_dir"
