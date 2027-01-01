# NFL model benchmark

NFL scoreboard observations contain optional play situation data when the feed
supplies possession and the corresponding NFL team. Each snapshot keeps the
parent scoreboard receipt timestamp and the provider's last play ID when
available. Live paper execution continues using the established score-and-clock
model during this experiment.

Run `cargo run -p strathub-cli -- benchmark-nfl-model observations.json` to
fit a logistic adjustment to the score-and-clock baseline. It uses pregame
strength, possession, field position, down and distance, and timeouts. A
chronological split by kickoff keeps every observation of a game in one split.
The training split excludes games whose observed completion falls on or after
the cutoff. Recorded bundles include the completion timestamp. Legacy
observations without it are identified as having unverified training label
timing, and games with late observations are still excluded.
The report compares game-weighted Brier scores on identical holdout rows.
It fits a second play-context model with the pregame input omitted to measure
the prior's incremental contribution. It also includes an optional matched
comparison to nflfastR.

To export input rows from completed paper recordings, repeat `--bundle` for
each verified run and supply the frozen holdout cutoff as Unix milliseconds:

```bash
cargo run -p strathub-cli -- export-nfl-model \
  --bundle data/shadow/<run>.ndjson.gz.bundle \
  --holdout-start-ms <cutoff-ms> > observations.json
```

The export requires a tracked game from kickoff through a non-tie final. It
keeps one fresh observation per period and clock and counts rows with play
context. It prefers a valid recorded sportsbook quote. Otherwise it can use
the home-oriented Kalshi YES midpoint from the last five minutes before the
scheduled kickoff. The midpoint requires a fresh, two-sided, uncrossed book,
at least one contract on both sides, and a spread of at most 10 cents.
The exporter requires a unique scheduled scoreboard match observed in the
last 30 seconds. Once the game is observed live, it stops accepting pregame quotes.
It labels each prior's source and reports coverage. The midpoint and fitted
comparison are offline research inputs. Recorded rows have no nflfastR
reference probability.

The JSON file has `holdout_start_ms` and a `rows` array. Each row contains
`game_id`, `kickoff_ms`, `observed_at_ms`, `decision_at_ms`, `home_won`,
`home_score_margin`, and `game_seconds_remaining`. Supply `play` with
`home_has_possession`, `yards_to_end_zone`, `down`, `yards_to_go`,
`home_timeouts`, and `away_timeouts` for complete observations. Missing play
context is counted. Optional `pregame_home_probability` and
`nflfastr_home_probability` objects each contain `observed_at_ms` and
`probability`. Record that timestamp using the data available to the decision.
The pregame prior must have been observed before kickoff. Convert nflfastR's
possession-team probability to home-team orientation. Ties need a separate
settlement-aware target and should be excluded from this binary benchmark.

The December 21 capture predates play situation recording. Measure coverage and
calibration on completed games with captured context before evaluating trading
performance or enabling the fitted model for routing.

[nflfastR win-probability inputs](https://nflfastr.com/reference/calculate_win_probability.html)

## Replay the effect of a pregame price

```sh
strathub compare-nfl-prior game.bundle --holdout-start-ms "$cutoff" > nfl-prior.json
```

This offline experiment verifies the original paper recording, then runs
NFL In-Game alone twice. Both runs omit external sportsbook quotes and
other strategies. The first uses the score and clock. The second adds
the last qualifying Kalshi midpoint to the same model, with its weight
decaying through regulation. A YES price for the away team is complemented
to obtain the home probability. The same quote checks apply to the benchmark
export. A game with no usable midpoint falls back to the baseline in the
second run and cannot count toward the paired comparison.

The cutoff selects games by kickoff in Unix milliseconds. It defaults to
the recording start. Each paired game uses the same first fresh scoreboard
entry for both forecasts. The Brier scores count only pairs with continuous
coverage through a verified non-tie final. Lower is better. The first paper
fill, order counts, fees and open exposure describe each replay, including
games that have yet to finish.

The P&L differences subtract score-and-clock P&L from midpoint P&L. The
session mark covers the entire recording, including unrealized P&L.
The closed holdout result requires a completed session starting at or after
the cutoff, synchronized in-game quotes, routing evidence, a paired final
for every game and zero residual exposure in both runs. A missing venue
settlement stays missing. Discovery, operator controls and available
settlements follow the original timeline even if one strategy trades less.
These conditional replays cannot qualify a strategy for funded routing.

## 2024 reference run

On 33,161 regular-season run and pass observations from 272 games, the training
split contained 183 games and the Dec 1 onward holdout contained 89 games.
Ties, overtime, deleted plays and missing features were excluded. Home margin
came from the pre-play possession-relative score differential, and the
reference was the pre-play home win probability. Game-weighted Brier scores
were 0.16427 for score and clock, 0.16114 with play context, and 0.15877 for the
published nflfastR reference. This historical run used game-relative decision
times and had no aligned executable market quotes. The reference model's
training cutoff was not established for this comparison.

[2024 nflverse play-by-play release](https://github.com/nflverse/nflverse-data/releases/expanded_assets/pbp)
