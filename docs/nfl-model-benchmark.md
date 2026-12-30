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
Once the game is observed live, the exporter stops accepting pregame quotes.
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
