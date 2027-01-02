# Engine contention check

## Decision

Keep the modular engine and its single `EngineInner` mutex for the current paper
service. The same lock protects strategy evaluation, risk checks, execution,
ledger mutations, market mappings, and snapshots. This gives one serial order
for competing intents and settlement. Strategy registration uses an ordered map,
so a repeatable feed sequence has a deterministic tie break. Do not split
position ownership based on dashboard or offline-report load alone.

The HTTP backtest and optimizer handlers already use `tokio::task::spawn_blocking`.
Their jobs copy the dataset path/config and perform loading and computation after
the short config lock, so they do not hold the live state mutex for the full job.
Optimization uses Rayon and can still compete for CPU and disk. Offline CLI
reports run separately and likewise contend for host resources, not this mutex.

## Local comparison

Set these variables to a local CLI binary and a local paper bundle.

```sh
export STRATHUB_CONTENTION_CLI=/path/to/local/strathub
export STRATHUB_CONTENTION_BUNDLE=/path/to/local/paper-run.bundle
export CARGO_TARGET_DIR="$PWD/target/engine-contention"
cargo test -p strathub-engine contention_probe_workload_comparison -- --ignored --nocapture
```

Each mode processed three identical rounds of 20,000 in-memory book events.
The benchmark compared baseline, continuous snapshots plus one non-reading
subscriber, four concurrent actual `spawn_blocking` backtests, four concurrent
actual optimizations, and three concurrent local `audit-run` report processes.
The jobs used `data/samples/fed_decision_dec_2026.ndjson.gz`. Report jobs read
the existing 36 MiB hockey bundle. The runtime's blocking pool was capped at
two workers, so each four-job batch had at most two queued behind the running
workers. Queue wait is submit-to-worker-start time, not an internal queue-depth
counter.

One debug run reported aggregated ingestion and mutex wait p50/p95/p99 in
microseconds.

| Load | Ingestion p50/p95/p99 | Mutex wait p50/p95/p99 | Other observations |
| --- | --- | --- | --- |
| Baseline | 6 / 6 / 7 | 1 / 1 / 1 | 60,000 events |
| Snapshots and lagging subscriber | 8 / 12 / 1,446 | 1 / 2 / 15 | 8,504 snapshots and 58,464 notifications reported lagged |
| Four backtests | 6 / 7 / 8 | 1 / 1 / 1 | Worker start wait p95 64 ms and job duration p95 66 ms |
| Four optimizations | 6 / 10 / 12 | 1 / 1 / 2 | Worker start wait p95 73 ms and job duration p95 74 ms |
| Three offline audits | 6 / 7 / 11 | 1 / 1 / 1 | Report duration p95 4.9 s |

The snapshot case's ingestion p99 was 1.446 ms versus 7 µs at baseline. The
largest observed mutex wait was with concurrent snapshots. Backtest,
optimization and report work did not materially move the ingestion or lock
percentiles. The lagged subscriber confirms that a client must resnapshot after
lag. The blocking-pool wait is visible under an intentionally capped two-worker
pool, but live state remains available while jobs run. These results support
keeping position ownership in-process for the tested workload. They do not
measure release-mode throughput, multiple API clients, all possible market
strategies, production feed decoding, or a shared VPS, and are not a capacity
SLO.

`spawn_blocking` still has no app-level admission limit or production queue
telemetry. Add a limit or expose queue metrics if API job concurrency is
unbounded in deployment. Shared-VPS tuning and reliability evidence belong to
#196.

## Contention and correctness boundaries

Current ownership lives in these components.

- `EngineInner` owns strategy instances, risk limits, kill switch state, market
  mappings, current books, and routing holds. One mutex serializes feed
  evaluation, risk decisions, execution, settlement coordination, and snapshots.
- `ExecutionSimulator` creates fills and delegates accounting to `AccountLedger`.
  The ledger owns cash, fees, exposure, positions, and its settled-market set.
- Pending demo reservations and the demo route journal are outside this engine
  state. The CLI stores them in `demo_smoke/safety.rs` and
  `demo_smoke/routing.rs`, with an execution lock and append-only terminal
  entries.

The engine currently serializes feed handling and snapshots through one mutex.
Snapshots clone bounded recent fills (200), logs (300), and execution reports
(200). Shadow exit samples are capped at 17,280. Broadcast capacity is 512 and
sends are nonblocking. A slow subscriber can be told it lagged and the WebSocket
path expects it to reconnect and load a fresh snapshot. A dashboard that polls
aggressively still adds lock acquisition and clone work.

The ledger enforces the shared exposure cap when each fill is applied. Concurrent
feed callers therefore cannot both commit against the same stale exposure
snapshot. Market settlement is recorded once by `(venue, market_id)`. Later fills
or duplicate settlement return `MarketAlreadySettled`. These are in-memory
invariants. Restart recovery and replay idempotency still depend on persisted
record order and validated input identity. A duplicate settlement intentionally
fails closed and latches an entry hold. A routing test asserts that contract.
This conservative response is not an automatic recovery path and needs
operator intervention or process recovery if the feed redelivers a settlement.
At the ledger checkpoint boundary,
`cloned_settlement_recovery_does_not_credit_twice` copies a settled ledger,
then verifies that a duplicate settlement leaves cash and exposure unchanged.
This covers ledger-state recovery only and does not claim full engine-process
recovery. The CLI-level
`interrupted_process_resumes_without_reapplying_fills_or_clearing_holds` test
checks that restart replay does not duplicate fills and preserves routing holds.

Before splitting position ownership, bound background backtest and optimization
admission, publish immutable snapshots so cloning can happen outside the hot
lock, or move read-only analytics and dashboard aggregation to workers consuming
those snapshots. Those options can reduce blocking and lock hold time while
keeping economic decisions inside one owner.

## Conditions for a position-service split

Revisit ownership only if representative local and shared-VPS measurements show
feed p95/p99 latency or missed freshness deadlines attributable to lock wait,
not CPU saturation, optimizer concurrency, disk I/O, or snapshot cloning. A
second independent order router or engine replica is also a reason to revisit
single-writer ownership because separate in-memory ledgers cannot serialize
shared exposure. Any separate position service must provide one ordered writer
for fills and settlements, idempotency keys for replayed events, sequence and
version checks that reject stale views, durable reconciliation after restart,
and fail-closed entry behavior when ownership or state is uncertain. Keep risk
authorization and settlement in the same transaction boundary. Measure the
cross-process round trip and recovery path before accepting any split.

Local results are not #196's shared-VPS capacity or reliability evidence.
