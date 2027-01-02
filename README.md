# StratHub v3

StratHub is a headless, deterministic research and paper-trading platform for binary prediction markets on Kalshi and Polymarket. The Rust workspace owns market data normalization, simulation, backtesting, optimization, and the paper engine. The React dashboard is a thin client for that engine.

**Paper trading and research only.** StratHub does not place live orders or connect to account credentials. Results depend on public venue data, resolution rules, fees, and the simplified replay books documented below.

## Install and run

Install Rust, Node.js, and npm. From the repository root:

```sh
cargo install --path crates/strathub-cli
strathub doctor
strathub up
```

`strathub up` builds `ui/dist` when it is missing or older than the UI sources, starts the engine and dashboard on `http://127.0.0.1:8765`, and opens the browser. Use `strathub up --no-open` to suppress browser launch, `--port 9000` to select a port, or `--dataset path/to/data.ndjson.gz` to replay a dataset at startup.

`strathub up` is the interactive local server. It does not supervise an unattended
trial across process or host restarts. Use the Linux service guide for a durable
headless paper run.

For dashboard hot reload, run:

```sh
strathub up --dev
```

The Vite dashboard runs at `http://127.0.0.1:5173` and proxies `/api` and `/ws` to the paper engine on port 8765. Ctrl-C stops both processes.

## Operator guides

- [Paper host preparation](docs/paper-host.md) for Ubuntu VPS bootstrap,
  access hardening, recovery planning, and outbound feed checks
- [Unattended Linux paper service](docs/paper-service.md) for a dedicated
  headless trial with systemd restart and recovery handling
- [Paper health checks](docs/paper-health.md) for local status checks and a
  restricted SSH monitor on a separate host
- [Paper archive and retention](docs/paper-archive.md) for offline evidence
  packaging and retention controls
- [Engine contention decision](docs/engine-contention.md) for local performance
  evidence and the position-ownership boundary

Signed Linux runner releases include `paper-health.py` and `paper_archive.py`
at their root for status checks and offline paper archiving.

The desktop app is an interactive local engine and stops when the app closes.
The standalone `scripts/supervise-paper.py` instructions later in this README
remain for manually started Linux sessions. Use the service guide instead when
the host must supervise the trial unattended.

## Release downloads

Pushing a version tag (`v*`) builds production CLI archives and desktop installers
for Windows and Linux x64, and macOS on Apple Silicon and Intel. GitHub publishes
the release assets after all platform builds pass. A manual run of the release
workflow builds downloadable CI artifacts without publishing a GitHub release.

Extract the CLI archive and run `./strathub up` (or `.\strathub.exe up` in PowerShell)
from the extracted root. Keep the bundled `ui/dist` beside the binary. Node.js is
only needed when building the dashboard from source. Desktop installers have no
publisher certificate or notarization configured. Update the Cargo and Tauri app
versions to match the intended tag before releasing.

Install the desktop package for your platform and open StratHub. The app starts a
paper engine on `127.0.0.1:8766` and uses its bundled dashboard. It opens with the
default paper strategies and waits for input. Use the CLI to run live paper
shadow sessions. Closing StratHub stops its engine. If the port is in use, stop
the process holding it before opening StratHub again.

The app data directory contains a `datasets` folder for local replay files. On
Linux the data directory is `~/.local/share/com.strathub.desktop` by default and
logs live in its `logs` subdirectory. On macOS use
`~/Library/Application Support/com.strathub.desktop` for datasets and
`~/Library/Logs/com.strathub.desktop` for logs. On Windows use
`%APPDATA%\com.strathub.desktop` for datasets and
`%LOCALAPPDATA%\com.strathub.desktop\logs` for logs. Back up datasets before
uninstalling. Close the application before installing a newer package or
reinstalling an earlier version.

## Read-only Kalshi production preflight

A separately configured primary-account read key may be checked using
`KALSHI_PRODUCTION_READ_KEY_ID` and `KALSHI_PRODUCTION_READ_PRIVATE_KEY_FILE`.
Use the name recorded for that key at the venue. Create a new private
checkpoint with the demo account for the environment separation test.
Keep existing checkpoints for reconciliation.

```sh
strathub kalshi-demo-check --checkpoint /private/path/new-demo-account.json --initialize-checkpoint
strathub kalshi-production-check --demo-checkpoint /private/path/new-demo-account.json \
  --expected-key-name "StratHub preflight" --ticker YOUR_MARKET --confirm-production-read
```

The preflight checks that **both** the key ID and the signing key differ from
the saved demo identity before making a production request. Older checkpoints
without the public signing key fingerprint still work for demo account checks.
The preflight report contains a stable digest for comparing read credentials
across markets. Treat it as a linkable identifier. It omits key names, IDs,
signing keys and balances. A reviewer must confirm which account it belongs to.

The preflight uses the fixed production read origin. It verifies that the venue returns the
expected primary-account read scope, and that the selected binary market and
balance are readable. The report checks primary-account holdings and resting
orders and verifies the trading state for the market's exchange index using
Kalshi's [positions](https://docs.kalshi.com/api-reference/portfolio/get-positions),
[orders](https://docs.kalshi.com/api-reference/orders/get-orders), and
[exchange status](https://docs.kalshi.com/api-reference/exchange/get-exchange-status)
endpoints. It exposes no order route and always reports production
arming as disabled. The funded gate requires separate demo and operator
acceptance.

Add `--bid-cents 40 --max-cost-cents 45` to rehearse one passive YES contract
against the current production book. The check requires visible two-sided
depth and compares modeled cost, including the maker fee, with the supplied
cap. The report records a read-only rehearsal.

Use `--strategy-samples 60 --max-cost-cents 45` in place of the manual bid to
observe a supported game winner. This checks up to 60 public books for the
same passive mean-reversion signal used by the demo. A signal triggers a
second account, winner rule and depth check. The result distinguishes
`no_signal` from `rehearsed`. Both use GET requests only. For reviewable
model identity, build the CLI from a clean checkout with
`STRATHUB_GIT_REVISION="$(git rev-parse HEAD)" cargo build --locked --release -p strathub-cli`.

## Kalshi demo account check

Generate a separate key in the [Kalshi demo environment](https://docs.kalshi.com/getting_started/demo_env)
and keep its private key file on your machine. Set these variables in your
shell, then run the read-only check:

```sh
export KALSHI_DEMO_KEY_ID='your-demo-key-id'
export KALSHI_DEMO_PRIVATE_KEY_FILE='/path/to/kalshi-demo-private-key.pem'
cargo run -p strathub-cli -- kalshi-demo-check
```

The check reports demo cash, portfolio value, resting-order count and occupied
markets. It uses Kalshi's demo endpoint and makes authenticated portfolio reads.

To save a reviewed primary-demo-account checkpoint and compare it later:

```sh
cargo run -p strathub-cli -- kalshi-demo-check --checkpoint /path/to/demo-baseline.json --initialize-checkpoint
cargo run -p strathub-cli -- kalshi-demo-check --checkpoint /path/to/demo-baseline.json
```

Checkpoint creation requires a new file. The comparison uses two matching
observations and checks available cash, resting order state, and open positions.
It ties the checkpoint to the configured demo key and omits mark-to-market
portfolio value from the comparison.

### Controlled demo order test

Use a currently open ticker from **Kalshi demo** and a primary demo account
with no open positions or resting orders. Run one smoke test at a time. Choose
a new journal path in an existing local directory. The command writes the
intent and account baseline before sending a single post-only YES bid of one
contract, capped at 5¢. It asks Kalshi to expire the order after at most 60
seconds, then attempts to cancel it immediately and checks the venue order,
fills, and account state. A resting post-only order can still fill before the
cancel reaches Kalshi.

```sh
cargo run -p strathub-cli -- kalshi-demo-smoke \
  --ticker YOUR_DEMO_TICKER --bid-cents 1 \
  --journal data/shadow/kalshi-demo-smoke.json --confirm-demo
```

After an interruption, timeout, or nonzero exit, use the original journal to
look up the order and fills. The inspection command only makes read requests.
An empty order result means the venue did not return a matching recent order.
Check the demo account and let the recorded expiration pass before deciding
whether to try a new journal. An unexpected fill requires reviewing the demo
position. The smoke test succeeds only after cancel acknowledgment, a
canceled order with zero fills, and a return to the saved account baseline.

The smoke test allows one submission attempt per UTC day per local OS account,
including rejected or uncertain requests. It takes an exclusive local lock,
uses a flat primary demo account as the starting point, and blocks new orders
while a previous intent remains unresolved. Safety files live under
`~/.local/state/strathub/kalshi-demo` on Unix and
`%LOCALAPPDATA%/strathub/kalshi-demo` on Windows. Keep this state across runs.
These controls govern the manual smoke test on this machine.

Persistently halt new demo submissions with:

```sh
cargo run -p strathub-cli -- kalshi-demo-halt
```

The halt is written before any network requests. If the recorded order is
resting, the command attempts to cancel that specific order. If it cannot
confirm the order, the halt remains active and the order retains its short
venue expiration. Use the same demo key to reconcile and explicitly resume:

```sh
cargo run -p strathub-cli -- kalshi-demo-resume --confirm-demo
```

Resume preserves the daily attempt reservation. An unresolved fill or account
discrepancy keeps submissions halted.

```sh
cargo run -p strathub-cli -- kalshi-demo-inspect \
  --journal data/shadow/kalshi-demo-smoke.json
```

### Guarded strategy signals in Kalshi demo

A strategy runner can invoke `kalshi-demo-route` with one fresh signal. Give
each signal a stable ID and an RFC 3339 UTC timestamp from the strategy.
The command accepts post-only YES buys of one contract at 1–99¢ on the
primary demo account. It checks the current demo ask, submits an expiring
order and attempts immediate cancellation of the remaining quantity.

```sh
cargo run -p strathub-cli -- kalshi-demo-route \
  --signal-id "$SIGNAL_ID" --ticker "$DEMO_TICKER" --bid-cents "$BID_CENTS" \
  --observed-at "$SIGNAL_OBSERVED_AT" --confirm-demo
```

Use a dedicated primary demo account on one machine. The first routed signal
requires a flat account. The local journal binds subsequent orders to the
last reconciled cash, positions, and resting orders. A signal older than 15
seconds or a crossing quote is rejected. Limits are two contracts per
market, five total, and $3 per UTC day in conservative loss reservations.
Overnight positions count at $1 per contract, and each attempt reserves its
limit price plus 5¢ for fees even when it does not fill.

A terminal signal ID is never submitted again. If the process stops after an
intent was written, use `kalshi-demo-halt` and `kalshi-demo-resume
--confirm-demo` to recover the order and verify fills, cash and positions.
Unexpected account changes, including external trades or settlement, require
review and keep routing blocked. The daily reservations survive recovery.
A manual smoke attempt blocks strategy routing for the rest of that UTC day.
After creating a strategy journal, use the guarded route command for demo orders.
The shadow runner continues to simulate orders locally.

To observe the existing mean-reversion strategy on one Kalshi demo winner book,
start a separate signal capture. The runner uses one contract and records the
quote, binary winner-market identity, original strategy intent, stable signal ID,
and eligibility decision. The observation command uses public demo reads and
requires credentials only when armed.

```sh
cargo run -p strathub-cli -- kalshi-demo-strategy \
  --ticker YOUR_DEMO_TICKER --journal /path/to/new-demo-signals.json
cargo run -p strathub-cli -- kalshi-demo-strategy-replay \
  --journal /path/to/new-demo-signals.json
```

Add `--confirm-demo --max-bid-cents YOUR_APPROVED_PRICE` to allow a single
eligible passive YES bid on a flat demo account. The cap is recorded and replayed. Use a new journal for each run. The strategy
requires at least 2¢ of net edge at the proposed passive bid after modeled maker
fees. The guarded router rechecks the live two-sided quote and its existing
limits before submitting post-only. Older journals replay with their original
ask-based signal rule.
Use `--samples 600` for about ten minutes of observation without resetting the
moving average. An armed run can finish without a signal. The replay command
reads the saved quotes and decisions offline.

### Replay passive bids on a paper recording

To investigate a quiet demo strategy, compare its signal logic on a completed
sports bundle. This example uses a 50¢ price ceiling for analysis.

```sh
strathub compare-passive-entry game.bundle --samples 30 --max-bid-cents 50
strathub compare-passive-entry game.bundle --samples 900 --max-bid-cents 50 --check-results > passive.json
```

The command first verifies the recorded paper replay. It runs the current
demo evaluator from a flat account on the first subscribed Kalshi YES contract
per fixture. Each sample must have been requested at least one second after
the prior receipt. The first eligible bid gets one independent quote recheck.
The report includes missing or rejected quotes, the sample count and timeline
entry IDs. A gap, restart or subscription loss ends that observation.

By default this is offline. `--check-results` looks up unresolved tickers using
public Kalshi data after replay. The first decision with a prior moving average
and a valid quote supplies one forecast per game. The Brier scores compare
that prior with the contemporaneous midpoint on the same resolved games.
No-signal games remain in the comparison.

The demo router requests cancellation on acknowledgment. A later quote cannot
show whether the bid filled before cancellation. For a successful quote
recheck, `if_fully_filled_net_cents` estimates settlement of one contract at
the bid after modeled maker fees. With no fill the result would be zero.
Actual fills and net P&L stay null. This experiment doesn't verify account
limits, live routing or release readiness.

To test restart recovery against a flat, authenticated Kalshi demo account, use
an open demo ticker:

```sh
./scripts/kalshi-demo-restart-test.sh YOUR_DEMO_TICKER
```

The test deliberately exits after the venue acknowledges a resting 1¢ YES bid.
Fresh CLI processes verify the active journal blocks submissions, cancel the
recorded order, reconcile the account, and reject a retry of the same signal ID.
If a step fails, the script engages the demo kill switch. Rerun with
`--recover-active YOUR_DEMO_TICKER` to inspect and reconcile the saved test
order without submitting another bid.

The restart test saves the private acknowledgement under `data/shadow/`.
To audit the existing journal offline, with no credentials, run

```sh
cargo run -p strathub-cli -- kalshi-demo-recovery-report \
  --journal-dir "$HOME/.local/state/strathub/kalshi-demo"
```

The [recovery evidence guide](docs/execution-risk-rehearsal.md) explains how to
match a restart receipt and strategy replay to the actual demo route, and
which checks still need venue observations.

For a supervised position lifecycle, approve a specific open demo winner
ticker and maximum YES price, then use a new entry signal ID. The command
requires a flat reconciled demo account, verifies one contract of executable
depth at the cap or better, and submits a single immediate-or-cancel YES bid.
The journal reports the acquired quantity and cash movement after reconciliation.

```sh
cargo run -p strathub-cli -- kalshi-demo-enter --ticker YOUR_DEMO_TICKER \
  --signal-id UNIQUE_ENTRY_ID --max-cents YOUR_MAXIMUM_YES_PRICE --confirm-demo
```

A zero-fill result leaves no position. After a positive fill, optionally test
restart recovery by running `kalshi-demo-halt` and then
`kalshi-demo-resume --confirm-demo` from fresh processes. A disagreement in
positions, cash, or resting orders leaves demo routing halted.

After a positive guarded demo fill, an operator can explicitly approve a
bounded reduction at a chosen YES floor price. The command uses the existing
reconciled journal and a fresh YES book. It caps the order at the held
quantity, one contract, and displayed bid depth at the approved floor or
better. It then sends a venue-enforced reduce-only IOC ask on demo. To exercise the complete
entry, restart reconciliation, and exit with approved terms, use the script with
a new output directory:

```sh
./scripts/kalshi-demo-lifecycle-test.sh DEMO_TICKER ENTRY_CAP_CENTS \
  EXIT_FLOOR_CENTS NEW_REPORT_DIR --confirm-demo
```

The report contains fill prices, sizes, fees, cash changes and residual exposure.
It omits account and order identifiers. The script stops on a zero-fill entry
or remains an incomplete test when the exit leaves a position open.

For a separately approved exit, run:

```sh
cargo run -p strathub-cli -- kalshi-demo-reduce --ticker YOUR_DEMO_TICKER \
  --signal-id UNIQUE_EXIT_ID --floor-cents YOUR_MINIMUM_YES_PRICE --confirm-demo
```

A partial exit reports the remaining YES quantity and reconciled cash change.
If reconciliation fails or the process is interrupted, use the demo halt and
resume commands before attempting another order. An external settlement or
account change still requires review.

## Workspace

- `strathub-core`: binary YES/NO contracts, depth-aware fills, fees, settlement, strategies, backtesting, and optimization.
- `strathub-feeds`: Kalshi and Polymarket public APIs, normalized feed types, recording, and deterministic replay.
- `strathub-engine`: independent HTTP/WebSocket paper daemon and Python worker supervisor.
- `strathub-cli`: `fetch`, `fetch-pair`, `record`, `inspect-dataset`, `backtest`, `optimize`, `serve`, `up`, `doctor`, and `dev check`.
- `sdk/python`: optional out-of-process Python strategy SDK using stdio JSON-RPC.
- `ui`: React/Vite dashboard served by the engine or via the Vite development proxy.

## CLI examples

```sh
# Inspect a checked-in sample
strathub inspect-dataset data/samples/fed_decision_dec_2026.ndjson.gz

# Fetch one venue's history
strathub fetch --venue kalshi --series KXFEDDECISION \
  --market KXFEDDECISION-26DEC-H25 --start-ts 1794000000 \
  --end-ts 1796947200 --period-mins 60 --settled yes \
  --output /tmp/fed-kalshi.ndjson.gz

# Backtest and optimize recorded data
strathub backtest --dataset data/samples/fed_decision_dec_2026.ndjson.gz \
  --kalshi-market KXFEDDECISION-26DEC-H25 --poly-market 3215008
strathub optimize --dataset data/samples/fed_decision_dec_2026.ndjson.gz \
  --grid min_edge_usd:0.01:0.05:0.01

# Run the pre-tag suite
strathub dev check
```

`strathub fetch-pair --help` shows the options for fetching and merging one equivalent market from both venues. Exact commands and provenance for checked-in samples are in [data/samples/README.md](data/samples/README.md).

## Data and accounting

The checked-in sample datasets include resolved December 2026 Fed and NBA markets. Kalshi history contains bid and ask closes. Polymarket Data API v2 history provides a price series without historical order-book depth; replay builds a narrow synthetic book around each mid. These derived books are suitable for deterministic strategy tests, not an estimate of executable historical fills. The former hand-written sample lives under `data/fixtures/` for tests only.

Dataset records are NDJSON or gzip-compressed NDJSON and carry monotonically increasing sequence numbers and timestamps. `fetch-pair` appends one settlement event for each venue after both histories.

## Python strategies

Python strategies run out of process. See [`sdk/python/strathub_sdk`](sdk/python/strathub_sdk) and its example strategy. The engine uses explicit JSON-RPC errors and timeouts; it has no silent native-strategy fallback.

## Verification

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 -m unittest discover -s sdk/python/tests
cd ui && npm test && npm run build
```

Issue branches also use the repository’s Nightwatch workflow: start a run with the issue number, scan changes, probe configured tests, and review the Nightwatch briefing before opening a pull request.

### Preview sports paper subscriptions

Use the public preview to pick a league and start time before a paper run.
It uses no keys, spends no sportsbook credits and sends no orders.

```bash
cargo run -p strathub-cli -- sports-scan --sports football,basketball --max-games 4
cargo run -p strathub-cli -- sports-scan --leagues ncaa-hockey,ncaa-womens-basketball --lookahead-hours 24 --json
```

With no filters, the preview covers the same leagues as `shadow --mode all-paper`.
It previews a fresh session with no held positions. The shared game cap applies
once per fixture, even if both teams have a winner contract. Selection is a
subscription decision. Each strategy still checks its own entry and risk rules.

The default horizon extends 12 hours ahead (1–24 with `--lookahead-hours`).
Upcoming contracts show when the 45-minute subscription window opens in UTC.
Only games within that window or up to four hours past kickoff get a quote
check. The JSON includes market identifiers, checked books, per-leg rejection
reasons, and any scheduled or in-progress NCAA games without a verified match.
Listing counts are league-wide. A null Polymarket count means that league only
checks Kalshi. Check `complete` before using the result. Failed requests mark the
scan incomplete and other leagues still report their results.

### NFL shadow sessions

```bash
cargo run -p strathub-cli -- nfl-scan --json
cargo run -p strathub-cli -- shadow --nfl --nfl-fair-value --max-games 6
cargo run -p strathub-cli -- shadow --mode nfl-paper --max-games 12 --duration-minutes 60
```

The scan compares available NFL game winner books by matchup and kickoff date.
Shadow refreshes sports discovery every minute, including when no games are available.
It subscribes within 45 minutes of kickoff and considers games up to four hours
past kickoff. With NFL In-Game enabled, a selected NFL game keeps its original
market and YES team until a final score or the end of that window. A temporary
loss of liquidity leaves scoreboard tracking active. Quote age, depth and
pricing checks still apply to orders. The game counts toward `--max-games`.
Games with open positions retain their subscriptions until the position is
closed or settled, even after a final score. The dashboard shows the ESPN scoreboard
and a ranked list of paper candidates. The same list is available as JSON at
`http://127.0.0.1:8765/api/nfl-candidates`.

`--mode nfl-paper` is a shortcut for `--nfl --nfl-fair-value --nfl-paper-fills`.
All other shadow options remain available, and explicitly supplied values override
their defaults (for example, `--max-games 12`).

Select both existing sports strategies explicitly to evaluate mean reversion
across the chosen leagues and NFL Fair Value on NFL games. The strategies share
the paper account and retain separate positions. Headless mode serves the
loopback API without requiring a browser or a frontend build and exits when the
session finalizes.

```sh
cargo run -p strathub-cli -- shadow --sports nfl,nba --strategies mean-reversion,nfl-fair-value --headless
```

Use sport names for discovery and `--leagues` to narrow the selection. Existing
league names remain valid in `--sports`, and `--mode nfl-paper` remains NFL-only.

```sh
cargo run -p strathub-cli -- shadow --mode all-paper --sports football,basketball
cargo run -p strathub-cli -- shadow --mode all-paper --sports football --leagues nfl
```

The football selector includes NCAA FBS football. To select only that league,
use `--leagues ncaa-football`. Pair discovery requires a common ESPN fixture,
an unambiguous Kalshi winner contract, and an equivalent Polymarket moneyline.
Use `--mode all-paper` for the generic paper strategy across selected leagues.
NFL Fair Value and NFL In-Game keep their NFL eligibility filters.

The basketball selector includes NCAA Division I men's basketball. Use
`--leagues ncaa-basketball` to select it separately.
Use `--leagues ncaa-womens-basketball` for Division I women's basketball on Kalshi.
Verified Kalshi winner markets can run paper on their own when the companion
Polymarket listing has incompatible settlement rules or is unavailable.

The baseball selector includes NCAA baseball (`--leagues ncaa-baseball`).
Timed Kalshi game identifiers distinguish same-day games between the same
schools. Eligible Kalshi winner markets can run the generic paper strategy
when a comparable Polymarket book is unavailable.

The hockey selector includes NCAA men's hockey (`--leagues ncaa-hockey`).
Its sports paper path uses official game-winner contracts. A two-venue match
requires a comparable Polymarket winner rule that includes overtime and
shootouts. A verified Kalshi game can run on its own.

The soccer selector includes NCAA Division I men's soccer
(`--leagues ncaa-soccer`). It uses the official NCAA scoreboard and verified
Kalshi win or draw contracts for 90 minutes plus stoppage time. NCAA soccer
currently runs as Kalshi-only paper and skips schools and rules it cannot match
unambiguously.

For a per-league NCAA report from a completed paper bundle:

```sh
strathub audit-ncaa-run data/shadow/YOUR_CAPTURE.ndjson.gz.bundle
```

The audit verifies replay and lists the subscribed fixtures, exact market IDs,
fresh two-sided quotes, fills and settlement feed observations by league.
Leagues without subscriptions or without fill or settlement samples are visible
in the summary. Ambiguous market identities are excluded from quote and fill
attribution. Recent rolling captures also record discovery failures and
matching candidates that failed quote checks or stayed outside the selected
subscriptions. Discovery only examines the rolling subscription window.
A settlement sample qualifies when the venue resolves the exact market while
a replayed paper position is still open. The report records the settled
contract count and winning outcome.

Use `--mode all-paper` to select all supported leagues.
Mean Reversion runs on subscribed markets. NFL Fair Value and NFL In-Game run on
NFL games, each with its own paper positions. You can override the leagues,
strategy list, and run length:

```sh
cargo run -p strathub-cli -- shadow --mode all-paper --sports nba,nfl --duration-minutes 120
```

The game cap is shared. When multiple leagues have usable pairs, the earliest
game in each gets a slot before the remaining slots are filled by kickoff time.

Each shadow run writes a `.bundle` directory beside its market capture. Use the
path printed at shutdown to inspect the manifest and final accounting or replay
the recorded feed and scoreboard inputs offline.

```sh
cargo run -p strathub-cli -- inspect-run data/shadow/<capture>.ndjson.gz.bundle
cargo run -p strathub-cli -- replay-run data/shadow/<capture>.ndjson.gz.bundle
```

The timeline uses sequential IDs to link market inputs to fills and PnL.
A missing summary means the bundle did not finalize. To reconstruct the paper
account from the recorded event prefix, use `strathub recover-run <bundle>`.
The command verifies the recorded inputs against their paper outcomes and
reports the reconstructed accounting without connecting to any feeds. Replay reports a mismatch
or an unsupported session explicitly, including sessions with dashboard control
changes during recording.

To resume a paper session after an unexpected process exit, use its original
bundle path:

```sh
cargo run -p strathub-cli -- resume-shadow data/shadow/<capture>.ndjson.gz.bundle --headless
```

Resume preserves the original run ID, deadline, paper positions, strategy state
and journaled dashboard controls. A single writer owns the bundle. The resumed
session appends to the same timeline and writes a new gzip segment inside the
bundle. It waits for fresh two-sided quotes from both venues before routing,
and the NFL model also needs a fresh scoreboard. A normal Ctrl+C finalizes the
session. Use `recover-run` for older bundles and for offline inspection.

Shadow sessions automatically hold paper routing when either venue lacks fresh,
two-sided quotes. NFL strategies also require fresh scoreboard and quote inputs
for a tracked NFL game. A healthy feed clears automatic holds. Operator and
strategy-error holds require review.

To compare exit policies on a completed paper capture, run:

```sh
cargo run -p strathub-cli -- compare-run data/shadow/<capture>.ndjson.gz.bundle --edge-profit-usd 2 --cutoff-seconds-before-end 300
```

The JSON report compares the original hold path, a sampled executable full-close
profit threshold, and a time cutoff. All paths start from the captured strategy
fills. Extra liquidation uses remaining bid depth, the configured quote age and
slippage, and the run's venue fee schedules. After the exit, the counterfactual
stops applying new strategy fills and continues to mark or settle residual
positions. The report includes net exit proceeds and the value of unsold contracts.

Use `strathub audit-run <bundle>` for the machine-readable audit of a completed
session. It verifies cash, fees, exposure, and positions against replay. It
reports settlements, subscription changes, feed gaps, and sampled per-strategy
activity, including discovery with no eligible games, feed holds, risk blocks,
and fresh data with no order attempts. Individual order attempts and outcomes
are recorded in the bundle timeline.

After an unclean stop, audit the existing recording without restarting it.

```sh
strathub audit-run --allow-interrupted PATH_TO_BUNDLE
strathub review-run --allow-interrupted PATH_TO_BUNDLE
strathub compare-quote-history PATH_TO_BUNDLE
strathub review-settlements PATH_TO_BUNDLE
```

The first three commands work offline. An interrupted audit verifies the saved
entries and cannot qualify a 48-hour run. The comparison replays the same
subscriptions, books and recorded settlements with both mean-reversion
policies. New runs reset price history on restart and when the mapping between
the venue and team changes. The comparison cannot reconstruct unsubscribed
quotes or trades that might have occurred during a feed outage.

`review-settlements` uses public venue reads to project what holding the open
paper positions through resolution would have paid. The original marks and
the later results stay separate. It checks the Polymarket tokens held since
the most recent entry from flat. A conflicting mapping during a holding or
an unconfirmed result leaves the total unknown. None of these commands
change the recording.

The `by_event` rows in both review commands combine every traded market for
one game across venues and include closed positions. Each row shows fills,
fees, gross and net P&L. Realized P&L already includes the fees. The offline
review keeps the settlement estimate null for games with open positions.
The settlement review fills in that estimate when all remaining outcomes
are verified. A market with missing or conflicting game mappings gets a
separate row with `game: null`.

New shadow sessions cap deployed capital at $100 per venue market and $200 per
verified event in sports discovery. Use `--max-market-exposure-usd` and
`--max-event-exposure-usd` to set tighter caps. These budgets use gross open cost
basis across strategies and do not credit cross-market hedges. Risk checks
reserve the full proposed order notional for the decision, retain exposure
across subscription changes, and leave reductions available. Manual pairs use
the market cap because they have no verified event mapping. Risk settings are
recorded in the run manifest for replay and resume.

A finalized paper bundle can also produce a versioned JSON metrics report.

```sh
cargo run -p strathub-cli -- analyze-run PATH_TO_RUN.bundle > paper-metrics.json
```

Open the JSON from **Run Analytics** in the dashboard. To review saved reports
without starting the engine, open `ui/dist/reports.html` directly in a browser.
The dashboard build includes this standalone file. To build just the viewer
after installing UI dependencies, run `npm --prefix ui run build:reports`.
Choose **Open report** or drop one JSON file into the viewer. It accepts
`analyze-run`, `review-run`, `review-settlements`, `compare-nfl-prior`,
`compare-nfl-context`, `compare-passive-entry`, `audit-ncaa-cohort` and
`compare-sportsbook-research` outputs. It makes no
network requests and contains no recordings. New reports show coverage gaps
even when an earlier recorder labeled the session completed.

The `analyze-run` report verifies replay,
then reconstructs performance, drawdown, return on
peak deployed capital, exposure by venue market, event and strategy, limit
utilization, and execution outcomes from the recorded events. Closed-trade
statistics allocate paid entry fees to sales and settlements. Event exposure
aggregates verified market mappings, including contracts still held after rolling
discovery. The settlement floor credits opposite outcomes within a single venue
market and assumes the worst independently across different markets. Markets
without verified mappings are reported separately.

The fill-rate denominator includes rejected attempts and excludes observe-only
and stale skips. Quote age and local processing time describe the simulation.
Paper orders have no venue cancellation rate. Missing attempt reports in older
bundles produce null execution rates.

For NCAA evidence across finalized recordings, use the cohort audit:

```sh
strathub audit-ncaa-cohort --bundle PATH_A.bundle --bundle PATH_B.bundle
```

It preserves quiet runs and reports which leagues still lack a position
settlement in a complete recording.

For shorter sessions, add `--check-results` after the games finish. This
reads public results for the remaining NCAA positions and adds a separate
`after_capture` section to each league and run. It reports the last marks,
fees and net P&L if held to settlement per game. An unresolved result, an
ambiguous position or no traded games leaves the league total null. Later
lookups never count as settlements witnessed by the running simulator.
The original bundles stay unchanged. Without the flag the audit is offline.

### Polymarket paper feed

The [public market stream](https://docs.polymarket.com/market-data/realtime-data)
starts each outcome with a depth snapshot. StratHub applies all changes in
sequence and removes levels at zero size. A batch produces at most one updated
book per outcome. The source timestamp determines quote age. A heartbeat alone
never makes a quote fresh.

Paper runs publish changes to best prices and decreases in displayed top
size immediately. Other depth changes are grouped by outcome for up to
250 ms. The last actual quote in the interval keeps its original timestamp.
Set `--polymarket-depth-sample-ms 0` to publish every batch. Values through
1,000 ms are supported. The run manifest stores this setting. Older manifests
without it continue to use full snapshots without incremental changes on
resume. The standalone recorder always keeps all normalized batches.

A sequence gap, publisher restart, invalid batch or lost connection triggers a
fresh subscription. The paper journal records `polymarket_ws_reset` before new
books can be used. The simulator and replay both discard the affected prices
and pending signals while retaining the portfolio. These changes apply to new
captures. Older recordings cannot recover changes missed during collection.

### Supervise a paper run on Linux

For a 48-hour trial on a Linux desktop with systemd, prepare a new snapshot
from a clean revision with the UI dependencies installed. Only the second
command starts recording.

```sh
./scripts/prepare-paper-trial.sh data/shadow/all-paper-48h
./data/shadow/all-paper-48h/start
```

The launcher verifies a private copy of the release CLI, dashboard and
supervisor. It runs `all-paper` in a transient user service, with no trading
credentials or sportsbook polling. You can close the terminal, switch branches,
rebuild, and use port 8765 for development. Leave the trial directory in place.
Keep the machine plugged in, online, logged in and the lid open. The service
requests an idle and sleep inhibitor for its lifetime. It cannot prevent a
shutdown, forced suspend, or loss of power.

Watch [the trial dashboard](http://127.0.0.1:18766) and
`data/shadow/all-paper-48h/run/status.json`. The recorder checkpoints after
30 seconds, exits, and resumes in a new process on the original deadline.
The dashboard briefly disconnects during that restart. The supervisor checks
coverage, restart evidence and replay when the run ends. Look for
`phase: finished` and `completed_48h_with_restart: true`. Reports are in
`run/audit.json` and `run/replay.json`. New recordings have a unique run ID
that stays the same across restarts and moves, even when multiple trials
use the same filename. The supervisor matches both reports to that ID.
Use the original copied binary to resume a revision-stamped trial. Another
revision or an unstamped development binary can still review it offline.
After an unexpected supervisor exit,
invoke the same launcher to resume an unfinished recording. To end early,
use `systemctl --user stop strathub-paper-18766`. An early stop finalizes a
short recording and cannot count as a completed trial.

For a separate one-minute smoke test, prepare a different directory and call
its launcher with `start 1 18767` (minutes and port). Use a fresh directory
for each new run.

#### Attested Linux paper runner

A push to `main` publishes `paper-runner-linux-x86_64-<commit>` only after the
Rust, Python and UI CI jobs pass. The archive contains the revision-stamped
release CLI, supervisor, launcher and same-origin dashboard, with a manifest
and per-file SHA-256 checksums. Its separate GitHub provenance bundle covers
the archive digest. It contains no recording, environment file or key. The
immutable Actions artifact is retained for 30 days, subject to the repository
retention limit. Download both files before it expires.

Use `paper_artifact.py` from a checkout at the artifact's exact main revision.
Download the artifact from the corresponding CI run with the authenticated
GitHub CLI. Verification uses the included provenance bundle and does not need
a GitHub CLI login. The GitHub CLI may need network access to refresh its
Sigstore trusted-root data. Once that data is available locally, bundle
verification can run offline. Extract it into a new version directory with
these commands:

```sh
read -r -p 'Full 40-character commit SHA: ' revision
read -r -p 'Successful CI run ID: ' run_id
artifact="paper-runner-linux-x86_64-$revision"
gh run download "$run_id" --repo AndreaPallotta/strathub --name "$artifact" \
  --dir "$HOME/Downloads/$artifact"
mkdir -p "$HOME/strathub/releases"
python3 scripts/paper_artifact.py install \
  --archive "$HOME/Downloads/$artifact/strathub-paper-linux-x86_64-$revision.tar.gz" \
  --attestation "$HOME/Downloads/$artifact/strathub-paper-linux-x86_64-$revision.tar.gz.attestation.jsonl" \
  --repository AndreaPallotta/strathub --revision "$revision" \
  --destination "$HOME/strathub/releases/$revision"
```

The installer checks the attestation repository, CI workflow, `main` ref,
source SHA and archive digest before validating file hashes and extracting
regular files into a new directory. It rejects missing, changed or unsafe
entries and never overwrites an existing version. Start a trial from that
version directory with its `start` launcher. Keep the directory and its
recording in place until the trial finishes. For rollback, select a previous
version for a future trial. Do not replace or restart a running trial's pinned
binary.

#### Standalone supervisor for manually started Linux runs

Build `strathub` first, then use an exclusive local run directory. The
supervisor starts a headless all-paper session, resumes the same bundle after
an unexpected child exit, and runs the audit and replay once it finalizes. This
is a manually started process, separate from the dedicated system service in
the [unattended service guide](docs/paper-service.md).

```sh
python3 scripts/supervise-paper.py --binary ./target/debug/strathub \
  --run-dir data/shadow/runner-20261223 --duration-minutes 2880
```

Add `--require-complete-coverage` to fail the final check for gaps in the
recording or a sustained market-data outage. Check `market_data.input_outage`
in `status.json` even if the process is running. The supervisor tracks fresh
books while subscribed and successful scans when idle. Stale quotes and
repeated heartbeats do not reset those timers. A recovered connection clears
the current warning. `first_input_outage_observed_at_ms` records the first
warning seen by this supervisor process. The final audit tracks
recording gaps over 15 seconds separately from periods over 125 seconds
without any fresh book while subscribed, or without a successful discovery
scan while idle. The latter threshold allows one missed minute-long scan
and five seconds of jitter. Individual venue and league errors remain visible
even when other feeds stay healthy. These cutoffs do not relax trading limits.

The CLI distinguishes the planned window from the wall time until finalization.
An overnight pause can leave a verified replay with missing data. Inspect
`recording_coverage` in the audit, run review, metrics, settlement and NFL
comparison reports. Its `time_in_long_gaps_ms` sums the full intervals between
observations when they exceed 15 seconds, including a trailing gap up to the
scheduled deadline. `finalization_delay_ms` measures time after that deadline
and contributes no recording coverage. Earlier stops count only up to the stop.
The session status describes how the process ended. Always check coverage
before using the results as evidence.

For a persistent systemd user service, enable lingering for the runner account
with `loginctl enable-linger`. Save the following as
`~/.config/systemd/user/strathub-paper.service` using your absolute paths.

```ini
[Unit]
Description=StratHub supervised paper session

[Service]
ExecStart=/usr/bin/python3 /absolute/repo/scripts/supervise-paper.py --binary /absolute/repo/target/debug/strathub --run-dir /absolute/recordings/paper-trial
KillMode=mixed
TimeoutStopSec=180

[Install]
WantedBy=default.target
```

Run `systemctl --user daemon-reload` and `systemctl --user enable --now strathub-paper`.
Check progress in the run directory's `status.json` for the heartbeat, feed
gaps, disk usage, child exit, and final audit and replay. The dashboard listens
on loopback. `systemctl --user stop strathub-paper` asks the child to finalize.
To test restart recovery on a dedicated paper trial, terminate the child PID
shown in a fresh `status.json`. The supervisor resumes its original deadline
and journaled controls. Use a new directory for a new session. If an interrupted
bundle cannot resume, preserve it and inspect it with `recover-run`.

For a live 48-hour paper trial, start with a dedicated local recording:

```sh
cargo run -p strathub-cli -- shadow --mode all-paper --headless --duration-minutes 2880 \
  --record-to data/shadow/unattended-trial.ndjson.gz
```

Resume the unfinished bundle after a process interruption using `resume-shadow`
and its original bundle path. Let the session reach its original deadline, then
run `audit-run` and `replay-run` on the bundle. The audit reports elapsed time and
restart count. The recording coverage fields show silent periods in the
timeline and how long recording stopped before the deadline. A run can
verify on replay even when its recording has a gap. Inspect feed gaps and
quote coverage before drawing conclusions about the trial.


Use `--sportsbook-prior` with `--mode nfl-paper` to opt in to an NFL
pregame prior from DraftKings via [The Odds API](https://the-odds-api.com/liveapi/guides/v4/).
Set `ODDS_API_KEY` in your local environment before running. The session polls
once a minute until the tracked NFL kickoffs. It uses complete two-outcome
moneylines observed in the last five minutes and waits for a valid prior when a
quote is missing, stale, or ambiguous. In-game fair value continues
to use the scoreboard. Capture files include source and receipt timestamps and
normalized probabilities. If The Odds API reports exhausted credits, the
session stops polling, clears the sportsbook prior, and skips new pregame NFL
Fair Value entries. In-game evaluation continues using the scoreboard. Open
paper positions keep their marks and can settle. The stop is recorded in the
bundle and survives a resume. Start a new session to use sportsbook data again
after credits replenish.

```sh
cargo run -p strathub-cli -- shadow --mode nfl-paper --sportsbook-prior
cargo run -p strathub-cli -- compare-signals data/shadow/<capture>.ndjson.gz.bundle
```

The comparison first verifies the original paper run, then changes only whether
the replay sees the sportsbook observations. It reports mark-to-market PnL,
fees and fill counts for both runs. Use held-out game results for evaluation
across sessions.

New sports shadow runs require a usable sportsbook prior for pregame NFL
Fair Value entries. With no qualifying prior, the strategy waits for
regulation. Older recorded bundles retain their original pregame policy. During
regulation it applies a logistic curve to the score margin, scaled by
`3 + 6 × sqrt(seconds remaining / 3600)`. It treats the outcomes as complements
and does not model tie probability, possession, or team strength. It skips
overtime, final games, missing data, and overdue quotes or scoreboard observations.
Estimated edge subtracts modeled taker fees and the configured slippage buffer.
Polymarket NFL fees use a fixed sports rate of 0.05 in the variance fee model.

Add `--nfl-paper-fills` to simulate entries. A paper entry needs at least five
contracts at the qualifying ask, at least 2¢ of estimated edge per contract, and
another usable quote at the same price or better after the execution delay.
The strategy opens at most one paper position per game. Session PnL uses market
marks. The scoreboard does not settle positions.

To benchmark sports cross-venue pricing on recorded books:

```sh
cargo run -p strathub-cli -- benchmark-cross-venue <bundle> --minimum-edge-usd 0.10
```

This offline experiment models complementary two-way positions on Kalshi and
Polymarket with separate execution delays. It reports completed pairs,
unmatched exposure and recorded mean-reversion PnL. Only settlement events
present in the capture are applied. The simulated second leg can move against
the first after it fills.

### NFL in-game paper strategy

Start shortly before kickoff and leave time for the full game:

```sh
cargo run -p strathub-cli -- shadow --sports nfl --strategies nfl-in-game --duration-minutes 240
```

NFL In-Game is also included in the all-paper preset. It uses up to five
contracts and one open position
per game for this strategy. During regulation it buys when fair value exceeds
the ask by at least 2¢ per contract after estimated fees and slippage. It sells
when the net executable bid exceeds the fair value of holding by the same
margin. A close frees the game for another entry. Both sides recheck the signal
and price after the execution delay, using fresh quotes and scoreboard state.

With `--sportsbook-prior` and `ODDS_API_KEY`, the strategy carries the last
usable pregame moneyline into regulation and reduces its weight as time runs
out. Without a usable prior, it uses score and clock. The optional prior
uses pregame data. Live venue books drive execution. Overtime is outside this
policy, and positions still held can settle through the existing venue feed.

New bundles allow NFL In-Game exits when the book used to close and the required
scoreboard inputs are fresh. Other venue feed holds still block new entries.
Manual and accounting holds, restart warmup, and route limits apply to exits.

To evaluate it, capture full games, then run `audit-run` and `replay-run` on the
bundle. Provider-reported credit costs and the remaining balance are recorded
with successful refreshes where available. `compare-signals` includes a coverage report for bundles with missing
or unmatched sportsbook data. Its top-level PnL difference covers the entire
recording. A later holdout cutoff limits calibration, and the report withholds
holdout economics when the recording includes earlier execution. For economic
holdout evidence, start a fresh paper session at or after the frozen cutoff.
Its calibration comparison uses the first in-game forecast with a sportsbook
prior and the scoreboard-only prediction at the same recorded timeline entry.
It counts completed games with no prior-backed forecast separately. Use it to
measure how that prior changes trades and PnL. Compare the results across
held-out games and include fees, unresolved positions, and quote gaps.

For a key-free NFL experiment, record from before kickoff with NFL In-Game
enabled. Compare the score-and-clock model against one that starts from the
last usable pregame Kalshi midpoint. Both replays use the same recorded
subscriptions, execution rules and venue settlements.

```sh
strathub compare-nfl-prior game.bundle --holdout-start-ms "$cutoff" > nfl-prior.json
```

The comparison runs offline and leaves the original strategy unchanged.
Look at the first fill and its fee in each replay. A session mark includes
open contracts. Only `holdout_delta_closed_pnl_usd` measures the difference
after both replays close all positions. Missing inputs and incomplete games
appear in the [NFL comparison report](docs/nfl-model-benchmark.md).
To isolate the effect of possession, field position, down, distance and
timeouts, run `strathub compare-nfl-context game.bundle --benchmark benchmark.json`.
Use `--pregame-midpoint` to give both sides the same pregame price.
The [historical benchmark guide](docs/nfl-model-benchmark.md#reproduce-a-historical-benchmark)
explains how to build the report from archived seasons.

### Short sportsbook research sessions

For NFL, NBA or NHL, use `--sample-sportsbook` to collect at most one
DraftKings moneyline snapshot per named league. Set `ODDS_API_KEY` locally.
Pick a fresh recording path and start within 45 minutes of a scheduled game.
The cutoff is a Unix timestamp in milliseconds and selects games by kickoff.

```sh
cutoff=$(date +%s)000
capture="data/shadow/pregame-$cutoff.ndjson.gz"
strathub shadow --mode all-paper --leagues nba,nhl --sample-sportsbook nba,nhl \
  --headless --duration-minutes 3 --record-to "$capture"
strathub compare-sportsbook-research --bundle "$capture.bundle" --holdout-start-ms "$cutoff"
```

Sampling waits for a recent scheduled scoreboard match and a usable Kalshi
book. Requests run one at a time. An error, exhausted credits or uncertain
quota stops further sampling while the paper run continues. A resumed run
never repeats these requests. Saved `sportsbook-<league>.json` files include
the run ID and reported quota use. These observations stay separate from
strategy inputs. The recurring NFL `--sportsbook-prior` option is mutually
exclusive with sampling.

After the games finish, add `--check-results` to the comparison command.
This reads missing public ESPN and Kalshi results without using sportsbook
credits. The default comparison runs offline. Repeat `--bundle` for more
recordings. Explicit `--snapshot` arguments select standalone files from
`sportsbook-snapshot --league nba` instead of the samples in the bundles.

The research report freezes the first valid paired observation per game,
using the latest available Kalshi book at receipt. It compares each
de-vigged forecast with the market midpoint. Both simulations require at
least 2¢ of edge after taker fees and assumed slippage to buy one contract.
The first same-market YES book after the run's delay must still be fresh,
two-sided and executable at the same ask or better. A NO ask uses the
complement of the YES bid. Trades are held to settlement. The midpoint
baseline normally has no trade after costs.

The report requires a final scoreboard and agreeing venue outcome for
scoring. A verified no-trade earns zero. Missing confirmation, a feed
interruption during execution or unresolved results leave economics
unknown. Check the paired game count alongside Brier scores and P&L.
These figures describe an independent paper experiment. Use NFL
`compare-signals` to measure the effect on the existing NFL strategies.

To replay a profit exit for each position in one strategy, run:

```sh
cargo run -p strathub-cli -- compare-position-exits <bundle> --strategy nfl_in_game --profit-usd 0.50
```

The replay requires a full-position executable bid, net of both sides' fees and
exit slippage, and a confirming quote after the recorded execution delay.
Later recorded fills for a position that exited are omitted. Other strategies
keep their recorded fills. The report compares realized PnL, marks, and residual
exposure, with any later fills omitted shown explicitly.

### Compare paper exits

During a shadow session, the dashboard estimates what selling all open contracts
would yield using fresh visible bids, shared book depth, adverse slippage and
venue taker fees. The current sample and the sample about five minutes earlier
use the positions and quotes seen at those times. The session report includes
the cutoff estimate. When bids are stale, missing or too thin, it shows how
many contracts could not be sold and omits a full-close PnL.

Sampling runs every five seconds and at session end. The most recent 24 hours
of samples are saved beside the market recording as `.exits.json` after graceful
shutdown. These comparisons leave the paper portfolio and fill history intact.

### Benchmark cross-venue depth across captures

```sh
strathub benchmark-cross-venue first.bundle --compare-run second.bundle --share-recorded-depth
```

Each run is verified by replay and uses the same frozen execution assumptions.
With `--share-recorded-depth`, recorded strategies get first allocation of the
depth they filled on the recorded quote. The benchmark then trades against the
remaining depth. This is a replay with fixed recorded competition. It does not
simulate how other strategies would reroute after the benchmark trades.

Review partial legs, rejected attempts, expired signals, and unmatched contracts
alongside the final ledger exposure. A bundle that ended early remains labeled
with its recorded session status.

### Export a scorecard from recorded games

Before the holdout, save the reference bundle manifest configuration and a
scorecard protocol with `strategy_id` set to `nfl_in_game` and `baseline_id` set
to `equal_teams_no_trade`. The baseline assigns each team a 50% chance and places
zero paper orders. Set `model_version` to the reference bundle's Git revision
and build the recorder and exporter with that revision in
`STRATHUB_GIT_REVISION`. An unidentified or different replay build leaves model
probabilities unscored.

```sh
strathub export-strategy-scorecard protocol.json --configuration frozen-reference.bundle \
  --bundle holdout-a.bundle --bundle holdout-b.bundle > evaluation.json
strathub strategy-scorecard evaluation.json --bundle holdout-a.bundle --bundle holdout-b.bundle
```

The exporter takes the first fresh in-game scoreboard observation for each
eligible game and includes games with zero trades. It verifies recorded fills
and accounting, reports missing routing or outcome evidence, and leaves settled
PnL unavailable when coverage is incomplete or contracts remain open. The
export also includes the scorecard result, capture assumptions and replay links.

### Export a review package

```sh
strathub review-run current.bundle --compare-run prior.bundle --scorecard evaluation.json > review.json
```

The command verifies the completed paper bundle offline and exports run provenance,
routing outcome counts, fills, fees, settlement feed observations, and residual
exposure. Timeline entry numbers refer to `timeline.jsonl` in the referenced
bundle. Run comparisons describe the observed differences between verified
runs. A supplied scorecard assessment uses the rows in that file, with replay
verification scoped to the review command's run arguments. See the
[version 1 review fixture](crates/strathub-cli/tests/fixtures/run-review-v1.json).

After a recorder crash, use `--allow-interrupted` without comparison or
scorecard arguments. The review checks the writer has stopped and marks an
unfinished recording as `verified_prefix` with no finish time. Check the
recording and market coverage before drawing conclusions from the results.

Use the freeze command to save the exact reference configuration before kickoff.
Set the holdout start and acceptance thresholds before observing evaluation
games. The command creates a new protocol file and refuses to replace it.

```sh
strathub freeze-strategy-scorecard --configuration frozen-reference.bundle \
  --output new-protocol.json --holdout-start 2027-01-03T18:00:00Z \
  --min-games 30 --max-brier-score 0.25 --max-settled-drawdown-usd 25
```

Use the same identified build and execution configuration across capture sessions.
While the recorder is running, a separate process can check coverage offline.

```sh
strathub nfl-holdout-progress holdout-a.bundle --protocol new-protocol.json
```

This read-only snapshot checks the recorder revision and settings against
the protocol. It reports recent journal activity, scoreboard and quote ages,
play context, two-venue overlap, attempts, fills and gaps. A stale book can
be a quiet market. A stale recording means the journal itself stopped advancing.
An unfinished final line is deferred until the next check. Complete malformed
lines and mismatched settings fail the check. Progress is provisional, leaves
the writer untouched, and never supplies P&L or a passing scorecard.

Replay complete games from kickoff or earlier through the official result and
position settlement. Verified two-venue coverage requires overlapping fresh,
two-sided YES books for the same game while the scoreboard is fresh and the
game is in progress. The scorecard retains coverage failures and no-trade games.
The example thresholds are illustrative.
