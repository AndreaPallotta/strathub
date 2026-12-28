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
