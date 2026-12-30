# Execution risk rehearsal

Create a new fixture-only report from the repository root:

```sh
python3 scripts/execution-risk-rehearsal.py --report /tmp/new-execution-rehearsal.json
```

The report identifies the source revision and requires each named test to run
exactly once. It covers journal and halt persistence, bounded partial reductions,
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
