# Strategy validation scorecard

Freeze the model version, baseline, game selection, contract proposition, forecast
checkpoint, execution assumptions, and promotion thresholds before collecting the
chronological holdout. Keep every eligible game, including games with no signals
or fills. Record zero net PnL for a verified no-trade outcome, and use null when
the result is unavailable.

For NFL captures, extract paper outcome and coverage evidence with:

```sh
cargo run -p strathub-cli -- nfl-holdout-evidence <bundle> --strategy nfl_in_game
```

The report retains observed no-trade games and reports closed PnL only when
subscription spans kickoff through a captured final score, both venues supplied
fresh in-game quotes, the timeline has continuous recording coverage, and the
strategy has no residual position. A recording gap that overlaps kickoff
through the observed final keeps the game in the report with unverified routing.
Quote counts
measure observed activity. Review gaps and forecast checkpoints independently
before adding rows to the frozen scorecard.

Run the scorecard on a JSON export with one row per game.

```sh
cargo run -p strathub-cli -- strategy-scorecard evaluation.json
cargo run -p strathub-cli -- strategy-scorecard evaluation.json --bundle data/shadow/session.ndjson.gz.bundle
```

```json
{
  "schema_version": 1,
  "protocol": {
    "strategy_id": "nfl_fair_value",
    "model_version": "v1",
    "baseline_id": "pregame-50-50",
    "frozen_at_ms": 1760000000000,
    "holdout_start_ms": 1760000001000,
    "min_games": 30,
    "max_brier_score": 0.25,
    "max_settled_drawdown_usd": 25.0
  },
  "games": [
    {
      "game_id": "nfl:away-home:1760000002000",
      "kickoff_at_ms": 1760000002000,
      "decision_at_ms": 1760000001900,
      "model_input_at_ms": 1760000001850,
      "baseline_input_at_ms": 1760000001850,
      "completed_at_ms": 1760014402000,
      "proposition": "Home team wins including overtime",
      "model_probability": 0.58,
      "baseline_probability": 0.50,
      "outcome": true,
      "model_net_pnl_usd": 1.10,
      "baseline_net_pnl_usd": 0.30,
      "routing": "verified",
      "evidence": "fixture:game-review-1"
    }
  ]
}
```

Forecasts and baselines must target the same proposition, including settlement
rules. Net PnL for both strategies uses the same paper sizing and execution
assumptions with fees and exit or settlement costs deducted. The caller supplies
these labeled observations. Routing accepts `verified`, `failed`, or `unverified`.
A route review should check instrument, side, size, freshness, and fills against
its evidence. Optional `bundle_run_id` refers to a run bundle that must be passed
with `--bundle` for offline replay verification. Each bundle replay verifies the
recording independently of the supplied scorecard labels.

The JSON output reports three gates.

- Routing requires independent checks across the holdout. Any reported routing failure fails this gate.
- Calibration reports Brier scores and probability bins. The candidate must meet the frozen Brier threshold and at least match the baseline.
- Economics reports net results, settled-game drawdown, and the paired mean dollar difference. With at least 30 complete paired results, it includes an approximate 95% interval across games. A pass requires positive net results and a positive lower bound, within the drawdown limit.

The interval treats games as independent and can understate uncertainty when
exposures share teams or game days. Settled-game drawdown measures cumulative
settled results. It does not measure unrealized intragame losses. Any unavailable
holdout evidence or unresolved statistical result keeps its gate at
`insufficient_data`.
