# StratHub v3 Architecture & Rewrite Spec

**Repository:** `AndreaPallotta/strathub`
**Governance:** `nightwatch v0.3.0` (Rust + Python + TypeScript/React)
**Goal:** Rewrite StratHub into a deterministic, testable, headless prediction-market algorithmic trading platform (backtesting, live recording, and live paper trading on real Kalshi & Polymarket feeds) with a thin browser/desktop UI.

---

## 1. Root Causes Identified in v1/v2 (`27c11db`)

1. **Stubbed models & optimizer:** `run_backtest` (`src-tauri/src/lib.rs`) returned a hardcoded 15-point array (`pnl_increments`); `ParameterOptimizer::run_grid_search` (`optimizer.rs`) used a synthetic linear equation ignoring the strategy.
2. **Broken `PyStrategyBridge` (`py_bridge.rs`):** Turned Python `SELL` actions into `BUY`, depended on CWD `sys.path`, ignored `size`/`price`, and silently fell back to a hidden Rust loop that overrode `min_edge_enter > 0.04` to `0.015`.
3. **Exposure accounting leak (`simulator.rs`):** Zeroed `pos.avg_price` before subtracting `fill_size * pos.avg_price` from `exposure` on full position closes, permanently hitting `max_exposure_usd` ($5,000) and halting trading.
4. **Global parameter collision:** All strategies shared one flat `HashMap<String, f64>`, and `stat_arb` fell through to `arb_example.py`.
5. **Unnatural infrastructure & zero testable data:** Legacy Python v1 (`core/`, `run.py`, `strategies/base.py`) coexisted with the Tauri-owned v2 Rust core; `MockSyntheticFeed` generated random walks instead of prediction-market orderbooks/expirations; real `KalshiClient` sat unused in legacy Python `core/`.

---

## 2. Target v3 Workspace Architecture (Option A)

```text
strathub/
├── Cargo.toml                   # Workspace manifest
├── crates/
│   ├── strathub-core/           # Domain models, binary orderbook sim, Strategy trait, backtester, rayon optimizer
│   ├── strathub-feeds/          # Public Kalshi & Polymarket REST/WS clients, recorder, replay store
│   ├── strathub-engine/         # Async live paper-trading daemon, axum HTTP/WS API, Python worker supervisor
│   └── strathub-cli/            # Terminal CLI (`fetch`, `record`, `backtest`, `optimize`, `serve`)
├── sdk/
│   └── python/                  # Optional out-of-process Python Strategy SDK (stdio JSON-RPC)
├── ui/                          # Thin React/Vite web dashboard talking to strathub-engine over HTTP/WS
└── docs/
    └── v3-architecture.md
```

### Core Invariants (Locked in `.nightwatch/invariants.toml`)
- **ADR-001:** Headless Rust workspace + thin React/Vite web UI (`strathub-engine` runs independently of desktop windows).
- **ADR-002 (Option A):** Native Rust `Strategy` trait executes deterministically in backtests & optimizations; external Python strategies run in an optional out-of-process stdio JSON-RPC worker with explicit error handling (zero silent fallbacks).
- **ADR-003:** Zero hardcoded backtests, optimizers, synthetic random feeds (outside unit tests), or stubbed CPU/RAM metrics.
- **ADR-004:** Prediction-market accounting models `Outcome::Yes | Outcome::No` (`$0.00..$1.00`), orderbook depth, venue fees, settlement (`$1.00`/`$0.00`), and pre-reset cost exposure release.
- **ADR-005:** Verify strategies against real public Kalshi/Polymarket data via `strathub fetch` / `strathub record` historical replay and live public WebSocket paper trading.

---

## 3. Milestones & Execution Order

### M1: Workspace Foundation & Prediction-Market Core
- **#1:** Retire `core/`, `run.py`, `env.yaml`, and embedded Tauri engine ownership; scaffold Cargo workspace, CI, and enable `nightwatch` probes.
- **#2:** Implement `strathub-core` binary models, orderbook-depth fill simulator, venue fee curves, binary settlement, and leak-free exposure ledger (with `nightwatch probe` mutation tests).

### M2: Real Market Feeds & Historical Recorder
- **#3:** Public Kalshi (`trade-api/v2`) & Polymarket (`clob`/`gamma`) REST/WS feed adapters + pair mapping + offline JSON fixture tests.
- **#4:** `strathub fetch`, `strathub record`, checked-in real sample history, and deterministic `ReplayFeed` with settlement events.

### M3: Strategy Runtime, Real Backtester & Python Worker SDK
- **#5:** Native Rust `Strategy` trait, isolated per-strategy params, cross-venue arb & inventory-aware binary MM strategies, and drawdown kill switch.
- **#6:** Real event-driven `BacktestEngine` and parallel `rayon` grid + walk-forward `ParameterOptimizer` via CLI.
- **#7:** Optional `sdk/python/strathub_sdk` + Rust stdio JSON-RPC subprocess supervisor (`pytest` + Rust integration tests).

### M4: Headless Daemon & Thin React Dashboard
- **#8:** Standalone `strathub-engine` async daemon (`strathub serve`), `axum` HTTP/WS API, real metrics, webhooks, and live paper trading.
- **#9:** Rewire `ui/` to `strathub-engine` HTTP/WS (remove Tauri IPC requirement & duplicate components, add Vitest tests, verify with `nightwatch` React pack).

---

## 4. Agent Workflow Conventions
1. Always work **one issue per branch** (`feat/issue-<n>-<slug>` or `<type>/<slug>`), referencing `#<n>` in every commit (and `Closes #<n>` in the PR).
2. Run `nightwatch run start --issue "#<n>"` before implementing each issue, keep commits `<= 600` non-excluded lines, run `nightwatch probe --fail-on-findings` after core edits, and review `nightwatch briefing` before opening the PR.
3. Never use `git commit --no-verify` on feature work (only the initial `.nightwatch/invariants.toml` creation commit uses `--no-verify` per Nightwatch bootstrap rules).
