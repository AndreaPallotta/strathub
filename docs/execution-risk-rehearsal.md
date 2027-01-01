# Execution risk rehearsal

Create a new fixture-only report from the repository root:

```sh
python3 scripts/execution-risk-rehearsal.py --report /tmp/new-execution-rehearsal.json
```

Version 2 runs one test process per Rust target. It records the source revision,
requires each named test to pass exactly once and checks the Git revision and
working tree before the run and after each group. A changed revision or dirty
tree produces a failed report. Use a new output path and keep the checkout
clean until the command finishes. The fixture processes receive the candidate
revision and omit the venue and sportsbook credential variables.

The report covers journal and halt persistence, bounded partial reductions,
order-risk and cash reconciliation, API rejection, and synthetic recovery
through a settlement. The demo router spaces reserved attempts by at least
two seconds across separate processes. The rate gate preserves compatibility
with earlier journal entries that have no reservation timestamp.

For the live demo follow-up, verify a clean account checkpoint, approve the
specific demo intent, confirm the venue fill, force a restart with that
position open, reconcile the position and cash, and review its bounded exit.
Exercise a venue or network gap, unresolved intent and halt recovery. Retain
the local journal and publish an anonymized result. Fixture evidence alone
leaves live demo and production rehearsal pending.

## Settlement

When the last reconciled route holds one demo YES position and the venue later
settles that market, compare the venue result with the durable account journal:

```sh
strathub kalshi-demo-audit-settlement --ticker YOUR_DEMO_TICKER
```

The audit checks the same demo account, the settlement clock and quantity, the
binary payout, and the exact cash change with a flat account. To adopt the verified checkpoint, first halt demo routing and rerun the
command with `--reconcile`. This appends the terminal account state and retains
daily reservations, including risk carried overnight. Then resume through the
usual account checks. The command reads the
[Kalshi settlement endpoint](https://docs.kalshi.com/api-reference/portfolio/get-settlements).

## Reviewing the demo journal offline

The Linux safety directory contains the private, append-only route journal.
Inspect it with read locks. The command opens existing files only, performs no
network requests and never clears an intent or changes the halt state.

```sh
strathub kalshi-demo-recovery-report \
  --journal-dir "$HOME/.local/state/strathub/kalshi-demo" \
  --restart-receipt PATH_TO_SAVED_RECEIPT.json \
  --strategy-journal PATH_TO_SIGNALS.json
```

Both supplementary files are optional. Repeat `--restart-receipt` for distinct
one-cent tests. The restart script now saves the original acknowledgement
under `data/shadow/demo-restart.*/receipt.json`. The client and venue order
IDs, expiry and terminal cancellation must match. The strategy option replays
the first eligible capped passive bid and verifies the market, price, timing
and order identity against the venue record. A canceled order can prove the
signal reached the venue without proving a fill. A missing build revision
cannot establish that the replay used the original model.

New terminal records preserve the private intent, baseline, reconciliation
time and whether routing was halted during recovery. Older records can be
checked against their predecessor. For a legacy first entry, supply the
original flat checkpoint with `--baseline` if available. Without it an
unfilled first cancellation is listed but its account transition is excluded.
A checkpoint taken later cannot establish the original balance.

The report recalculates the reservations, fixed-point quantities, price and
fee bounds, cash and position transitions, partial fills and settlement.
A recorded transport interruption and a venue submission rejection (HTTP
400 or 422) require matching halted recovery. Only the latter requires an
absent order after expiry. A 429, a canceled order or missing order alone
cannot prove a rejected order. No failed submission is retried.

`historical_risk` shows the demo router's limits and reservations in cents
and hundredths of a contract. It reports the last observed UTC day and the
highest daily reservation in the journal. Opening exposure counts once per
day. Canceled entries retain their price and fee reservations. A reduction
reserves its fee. An active order contributes only when its saved intent
and reservation agree with the preceding account state. Missing or
inconsistent active evidence leaves the totals unavailable.

The remaining amount is historical. It cannot establish today's available
balance or authorize another order.

Invalid, conflicting, unmatched or locked evidence returns an error. A valid
report with missing observations has `status: incomplete`. Review `checks`,
`active_intent` and `last_checkpoint_flat` before interpreting it. These are
historical observations. Check the current account separately. Keep the
private files local and share only reviewed, redacted reports. Neither
a fixture run nor a completed journal audit authorizes trading.
