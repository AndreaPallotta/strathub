use crate::{
    nfl_holdout,
    shadow_bundle::{
        nfl_prior::PregameBooks, read_manifest, replay_with_game_updates, timeline, Event,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use strathub_engine::sports::PregameMidpoint;
use strathub_feeds::{
    game_state::{GameState, GameStatus},
    sportsbook::SportsbookQuote,
};

type BenchmarkResult<T> = Result<T, Box<dyn std::error::Error>>;
const WIDTH: usize = 6;

#[derive(Deserialize, Serialize)]
struct Input {
    holdout_start_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    historical_import: Option<serde_json::Value>,
    rows: Vec<Observation>,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    game_id: String,
    kickoff_ms: i64,
    observed_at_ms: i64,
    decision_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_at_ms: Option<i64>,
    // A digest-matched historical archive gives an upper bound for knowing
    // the outcome. This is distinct from a live observation of the final.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label_available_by_ms: Option<i64>,
    home_won: bool,
    home_score_margin: i16,
    game_seconds_remaining: u16,
    pregame_home_probability: Option<TimedProbability>,
    play: Option<Play>,
    nflfastr_home_probability: Option<TimedProbability>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct TimedProbability {
    observed_at_ms: i64,
    probability: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<PregameSource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum PregameSource {
    Sportsbook,
    KalshiMidpoint,
}

#[derive(Deserialize, Serialize)]
struct Play {
    home_has_possession: bool,
    yards_to_end_zone: u8,
    down: u8,
    yards_to_go: u8,
    home_timeouts: u8,
    away_timeouts: u8,
}

impl Observation {
    fn label_time(&self) -> Option<i64> {
        self.label_available_by_ms.or(self.completed_at_ms)
    }

    fn baseline(&self) -> f64 {
        let time = (f64::from(self.game_seconds_remaining) / 3_600.0).sqrt();
        f64::from(self.home_score_margin) / (3.0 + 6.0 * time)
    }

    fn features(&self, include_pregame: bool) -> Option<[f64; WIDTH]> {
        let p = self.play.as_ref()?;
        let side = if p.home_has_possession { 1.0 } else { -1.0 };
        let prior = self
            .pregame_home_probability
            .filter(|_| include_pregame)
            .map_or(0.0, |prior| {
                let prob = prior.probability.clamp(0.01, 0.99);
                (prob / (1.0 - prob)).ln()
            });
        Some([
            1.0,
            prior * (f64::from(self.game_seconds_remaining) / 3_600.0).sqrt(),
            side,
            side * (0.5 - f64::from(p.yards_to_end_zone) / 100.0),
            side * ((4.0 - f64::from(p.down)) / 3.0 - f64::from(p.yards_to_go.min(30)) / 30.0),
            (f64::from(p.home_timeouts) - f64::from(p.away_timeouts)) / 3.0,
        ])
    }

    fn validate(&self) -> bool {
        !self.game_id.is_empty()
            && self.kickoff_ms <= self.decision_at_ms
            && self.observed_at_ms <= self.decision_at_ms
            && self
                .completed_at_ms
                .is_none_or(|completed| self.decision_at_ms < completed)
            && self.label_available_by_ms.is_none_or(|available| {
                self.decision_at_ms < available
                    && self
                        .completed_at_ms
                        .is_none_or(|completed| completed <= available)
            })
            && self.game_seconds_remaining <= 3_600
            && self.play.as_ref().is_none_or(|play| {
                (1..=4).contains(&play.down)
                    && play.yards_to_end_zone <= 100
                    && play.yards_to_go <= 100
                    && play.home_timeouts <= 3
                    && play.away_timeouts <= 3
            })
            && [
                &self.pregame_home_probability,
                &self.nflfastr_home_probability,
            ]
            .into_iter()
            .flatten()
            .all(|prior| {
                (0.0..=1.0).contains(&prior.probability)
                    && prior.observed_at_ms <= self.decision_at_ms
            })
            && self
                .pregame_home_probability
                .as_ref()
                .is_none_or(|prior| prior.observed_at_ms < self.kickoff_ms)
    }
}

fn probability(logit: f64) -> f64 {
    (1.0 / (1.0 + (-logit).exp())).clamp(0.01, 0.99)
}

fn score(row: &Observation, weights: &[f64; WIDTH], features: &[f64; WIDTH]) -> f64 {
    probability(
        row.baseline()
            + weights
                .iter()
                .zip(features)
                .map(|(w, x)| w * x)
                .sum::<f64>(),
    )
}

fn fit(games: &BTreeMap<&str, Vec<&Observation>>, include_pregame: bool) -> [f64; WIDTH] {
    let samples: Vec<_> = games
        .values()
        .flat_map(|rows| {
            let weight = 1.0 / (games.len() * rows.len()) as f64;
            rows.iter()
                .filter_map(move |row| Some((*row, row.features(include_pregame)?, weight)))
        })
        .collect();
    let mut weights = [0.0; WIDTH];
    for _ in 0..600 {
        let mut gradient = [0.0; WIDTH];
        for &(row, features, weight) in &samples {
            let error = score(row, &weights, &features) - f64::from(row.home_won);
            for (g, x) in gradient.iter_mut().zip(features) {
                *g += weight * error * x;
            }
        }
        for (w, g) in weights.iter_mut().zip(gradient) {
            *w -= 0.25 * (g + 0.01 * *w);
        }
    }
    weights
}

fn mean_game_brier(
    games: &BTreeMap<&str, Vec<&Observation>>,
    forecast: impl Fn(&Observation) -> f64,
) -> Option<f64> {
    (!games.is_empty()).then(|| {
        games
            .values()
            .map(|rows| {
                rows.iter()
                    .map(|row| (forecast(row) - f64::from(row.home_won)).powi(2))
                    .sum::<f64>()
                    / rows.len() as f64
            })
            .sum::<f64>()
            / games.len() as f64
    })
}

/// Give each game one unit of total weight, just as in the Brier comparison.
/// Show the number of distinct games behind each bin to expose sparse buckets.
fn calibration(
    games: &BTreeMap<&str, Vec<&Observation>>,
    forecast: impl Fn(&Observation) -> f64,
) -> serde_json::Value {
    #[derive(Default, Clone, Copy)]
    struct Bin {
        games: usize,
        observations: usize,
        weight: f64,
        predicted: f64,
        wins: f64,
    }
    let mut bins = [Bin::default(); 10];
    for rows in games.values() {
        let mut seen = [false; 10];
        let weight = 1.0 / rows.len() as f64;
        for row in rows {
            let p = forecast(row);
            let i = ((p * 10.0) as usize).min(9);
            let bin = &mut bins[i];
            bin.games += usize::from(!seen[i]);
            seen[i] = true;
            bin.observations += 1;
            bin.weight += weight;
            bin.predicted += p * weight;
            bin.wins += f64::from(row.home_won) * weight;
        }
    }
    let absolute_error = bins
        .iter()
        .map(|bin| (bin.predicted - bin.wins).abs())
        .sum::<f64>()
        / games.len() as f64;
    let buckets: Vec<_> = bins
        .into_iter()
        .enumerate()
        .filter(|(_, bin)| bin.observations > 0)
        .map(|(i, bin)| {
            serde_json::json!({
                "from": i as f64 / 10.0, "to": (i+1) as f64 / 10.0,
                "games": bin.games, "observations": bin.observations,
                "share_of_weight": bin.weight / games.len() as f64,
                "mean_home_probability": bin.predicted / bin.weight,
                "home_win_rate": bin.wins / bin.weight,
            })
        })
        .collect();
    serde_json::json!({"expected_calibration_error":absolute_error,"bins":buckets})
}

fn paired_brier_delta(
    games: &BTreeMap<&str, Vec<&Observation>>,
    baseline: impl Fn(&Observation) -> f64,
    candidate: impl Fn(&Observation) -> f64,
) -> serde_json::Value {
    let differences: Vec<_> = games
        .values()
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let outcome = f64::from(row.home_won);
                    (candidate(row) - outcome).powi(2) - (baseline(row) - outcome).powi(2)
                })
                .sum::<f64>()
                / rows.len() as f64
        })
        .collect();
    let n = differences.len();
    let mean = (n > 0).then_some(differences.iter().sum::<f64>() / n as f64);
    let interval = mean.filter(|_| n >= 30).map(|mean| {
        let variance = differences
            .iter()
            .map(|delta| (delta - mean).powi(2))
            .sum::<f64>()
            / (n - 1) as f64;
        let half_width = 1.96 * (variance / n as f64).sqrt();
        [mean - half_width, mean + half_width]
    });
    serde_json::json!({
        "games": n,
        "mean_candidate_minus_baseline": mean,
        "approximate_95_percent_interval": interval,
    })
}

fn evaluate(input: &Input) -> BenchmarkResult<serde_json::Value> {
    let mut labels = BTreeMap::new();
    let mut train = BTreeMap::<_, Vec<_>>::new();
    let mut holdout = BTreeMap::<_, Vec<_>>::new();
    let mut reference = BTreeMap::<_, Vec<_>>::new();
    let mut missing_context = 0;
    let mut crossing_cutoff = BTreeSet::new();
    for row in &input.rows {
        if !row.validate() {
            return Err(format!(
                "invalid or future-dated NFL observation for {}",
                row.game_id
            )
            .into());
        }
        let label = (
            row.kickoff_ms,
            row.home_won,
            row.completed_at_ms,
            row.label_available_by_ms,
        );
        if labels
            .insert(row.game_id.as_str(), label)
            .is_some_and(|previous| previous != label)
        {
            return Err(format!("inconsistent kickoff or outcome for {}", row.game_id).into());
        }
        if row.kickoff_ms < input.holdout_start_ms
            && row.label_time().unwrap_or(row.decision_at_ms) >= input.holdout_start_ms
        {
            crossing_cutoff.insert(row.game_id.as_str());
        }
        if row.play.is_none() {
            missing_context += 1;
            continue;
        }
        let game = row.game_id.as_str();
        if row.kickoff_ms < input.holdout_start_ms {
            train.entry(game).or_default().push(row);
        } else {
            holdout.entry(game).or_default().push(row);
            if row.nflfastr_home_probability.is_some() {
                reference.entry(game).or_default().push(row);
            }
        }
    }
    train.retain(|game, _| !crossing_cutoff.contains(game));
    let train_games_without_completion_time = train
        .values()
        .filter(|rows| rows[0].completed_at_ms.is_none())
        .count();
    if train.is_empty() || holdout.is_empty() {
        return Err(
            "train and holdout each need a distinct game with complete play context".into(),
        );
    }
    let weights = fit(&train, true);
    let train_with_prior = train
        .values()
        .filter(|rows| {
            rows.iter()
                .any(|row| row.pregame_home_probability.is_some())
        })
        .count();
    let context_only_weights = if train_with_prior == 0 {
        weights
    } else {
        fit(&train, false)
    };
    let predict = |row: &Observation, weights: &[f64; WIDTH], include_pregame| {
        score(
            row,
            weights,
            &row.features(include_pregame)
                .expect("complete play context"),
        )
    };
    let model = |row: &Observation| predict(row, &weights, true);
    let context_only = |row: &Observation| predict(row, &context_only_weights, false);
    let baseline = |row: &Observation| probability(row.baseline());
    Ok(serde_json::json!({
        "schema_version": 1,
        "model": "score_clock_with_fitted_play_context",
        "holdout_start_ms": input.holdout_start_ms,
        "train_games": train.len(), "holdout_games": holdout.len(),
        "train_rows": train.values().map(Vec::len).sum::<usize>(),
        "holdout_rows": holdout.values().map(Vec::len).sum::<usize>(),
        "historical_import": input.historical_import,
        "training_games_with_pregame_prior": train_with_prior,
        "pre_holdout_games_excluded_for_label_timing": crossing_cutoff.len(),
        "training_games_without_completion_time": train_games_without_completion_time,
        "training_games_with_release_bound": train.values().filter(|rows| rows[0].label_available_by_ms.is_some()).count(),
        "training_label_timing_verified": train.values().all(|rows| rows[0].label_time().is_some()),
        "latest_training_label_bound_ms": train.values().filter_map(|rows| rows[0].label_time()).max(),
        "rows_without_context": missing_context,
        "holdout_games_with_pregame_prior": holdout.values().filter(|rows| {
            rows.iter().any(|row| row.pregame_home_probability.is_some())
        }).count(),
        "feature_order": ["intercept","decayed_pregame_log_odds","possession","field_position","down_and_distance","timeouts"],
        "weights": weights,
        "holdout_game_weighted_brier": {
            "score_clock": mean_game_brier(&holdout, baseline),
            "play_context": mean_game_brier(&holdout, model),
            "play_context_without_pregame": mean_game_brier(&holdout, context_only),
        },
        "paired_holdout_brier_delta": paired_brier_delta(&holdout, baseline, model),
        "holdout_game_weighted_calibration": {
            "score_clock": calibration(&holdout, baseline),
            "play_context": calibration(&holdout, model),
        },
        "matched_nflfastr_comparison": {
            "games": reference.len(),
            "score_clock": mean_game_brier(&reference, baseline),
            "play_context": mean_game_brier(&reference, model),
            "nflfastr": mean_game_brier(&reference, |row| row.nflfastr_home_probability.as_ref().unwrap().probability),
        },
    }))
}

pub(crate) fn export_bundles(paths: &[PathBuf], holdout_start_ms: i64) -> BenchmarkResult<String> {
    let mut rows = Vec::new();
    let mut verified_runs = BTreeSet::new();
    let mut emitted_games = BTreeSet::new();
    let mut completed = 0;
    for path in paths {
        let manifest = read_manifest(path)?;
        if !verified_runs.insert(manifest.run_id.clone()) {
            return Err("Duplicate NFL benchmark run ID".into());
        }
        let positions = replay_with_game_updates(path, &manifest, |_, _, _, _| {})?;
        let games = nfl_holdout::collect(path, &manifest, &positions, "nfl_in_game")?;
        let games: BTreeMap<_, _> = games
            .into_iter()
            .filter(|game| game.tracked_from_kickoff_to_final && game.home_won.is_some())
            .map(|game| (game.pair.event_key.clone(), game))
            .collect();
        completed += games.len();
        let mut matched_priors = BTreeMap::<String, SportsbookQuote>::new();
        let mut market_priors = PregameBooks::new(&manifest);
        let mut observed_live = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        let mut bundle_games = BTreeSet::new();
        for entry in timeline(path)? {
            let entry = entry?;
            market_priors.observe(&entry);
            match entry.event {
                Event::Sportsbook { quotes, .. } => {
                    for (key, game) in &games {
                        if entry.received_at_ms >= game.pair.kickoff_ms
                            || observed_live.contains(key)
                        {
                            continue;
                        }
                        let mut matches = quotes.iter().filter(|quote| {
                            quote.home_team == game.pair.home_team
                                && quote.away_team == game.pair.away_team
                                && quote.kickoff_ms.abs_diff(game.pair.kickoff_ms) <= 15 * 60_000
                                && quote.received_at_ms <= entry.received_at_ms
                                && quote.is_usable_at(entry.received_at_ms)
                        });
                        if let (Some(quote), None) = (matches.next(), matches.next()) {
                            if matched_priors
                                .get(key)
                                .is_none_or(|prior| quote.source_at_ms >= prior.source_at_ms)
                            {
                                matched_priors.insert(key.clone(), quote.clone());
                            }
                        }
                    }
                }
                Event::SportsbookQuotaExhausted => matched_priors.clear(),
                Event::GameStates { keys, states } => {
                    for key in keys {
                        let Some(game) = games.get(&key) else {
                            continue;
                        };
                        let now = entry.received_at_ms;
                        if now >= game.final_score_at_ms.unwrap_or(i64::MIN) {
                            continue;
                        }
                        let mut states = states.iter().filter(|state| {
                            state.sport == game.pair.sport
                                && state.home_team == game.pair.home_team
                                && state.away_team == game.pair.away_team
                                && state.scheduled_start_ms.abs_diff(game.pair.kickoff_ms)
                                    <= 15 * 60_000
                        });
                        let (Some(state), None) = (states.next(), states.next()) else {
                            continue;
                        };
                        if matches!(state.status, GameStatus::InProgress | GameStatus::Final) {
                            observed_live.insert(key.clone());
                        }
                        let prior = sportsbook_pregame_prior(
                            matched_priors.get(&key),
                            game.pair.kickoff_ms,
                        )
                        .or_else(|| market_priors.get(&key).map(TimedProbability::from));
                        let Some(mut row) = recorded_observation(
                            state,
                            &key,
                            game.pair.kickoff_ms,
                            now,
                            game.home_won.unwrap(),
                            prior,
                        ) else {
                            continue;
                        };
                        row.completed_at_ms = game.final_score_at_ms;
                        if duplicates.insert((key.clone(), state.period, state.clock_seconds)) {
                            bundle_games.insert(key);
                            rows.push(row);
                        }
                    }
                }
                _ => {}
            }
        }
        for game in bundle_games {
            if !emitted_games.insert(game) {
                return Err("A complete NFL game appears in more than one input bundle".into());
            }
        }
    }
    rows.sort_by(|a, b| {
        (a.kickoff_ms, &a.game_id, a.decision_at_ms).cmp(&(
            b.kickoff_ms,
            &b.game_id,
            b.decision_at_ms,
        ))
    });
    let complete_context_rows = rows.iter().filter(|row| row.play.is_some()).count();
    let mut prior_rows_by_source = BTreeMap::<PregameSource, usize>::new();
    for source in rows
        .iter()
        .filter_map(|row| row.pregame_home_probability?.source)
    {
        *prior_rows_by_source.entry(source).or_default() += 1;
    }
    let mut output = serde_json::to_value(Input {
        holdout_start_ms,
        historical_import: None,
        rows,
    })?;
    output["capture_evidence"] = serde_json::json!({
        "verified_run_ids": verified_runs,
        "completed_games_observed": completed,
        "games_with_benchmark_observations": emitted_games.len(),
        "complete_play_context_rows": complete_context_rows,
        "pregame_prior_rows_by_source": prior_rows_by_source,
    });
    Ok(serde_json::to_string_pretty(&output)?)
}

fn sportsbook_pregame_prior(
    prior: Option<&SportsbookQuote>,
    kickoff_ms: i64,
) -> Option<TimedProbability> {
    let quote = prior.filter(|quote| {
        quote.received_at_ms < kickoff_ms
            && quote.is_usable_at(kickoff_ms.min(quote.kickoff_ms).saturating_sub(1))
    })?;
    Some(TimedProbability {
        observed_at_ms: quote.received_at_ms,
        probability: quote.home_probability,
        source: Some(PregameSource::Sportsbook),
    })
}

impl From<PregameMidpoint> for TimedProbability {
    fn from(prior: PregameMidpoint) -> Self {
        Self {
            observed_at_ms: prior.received_at_ms,
            probability: prior.home_probability,
            source: Some(PregameSource::KalshiMidpoint),
        }
    }
}

fn recorded_observation(
    state: &GameState,
    game_id: &str,
    kickoff_ms: i64,
    now: i64,
    home_won: bool,
    prior: Option<TimedProbability>,
) -> Option<Observation> {
    if !matches!(state.status, GameStatus::InProgress)
        || !(0..=30_000).contains(&now.saturating_sub(state.observed_at_ms))
        || now < kickoff_ms
    {
        return None;
    }
    let period = state.period.filter(|period| (1..=4).contains(period))?;
    let clock = state.clock_seconds.filter(|clock| *clock <= 900)?;
    let seconds = u16::from(4 - period) * 900 + u16::try_from(clock).ok()?;
    if seconds == 0 {
        return None;
    }
    let play = state.nfl_situation.as_ref().and_then(|situation| {
        let home_has_possession = if situation.possession_team == state.home_team {
            true
        } else if situation.possession_team == state.away_team {
            false
        } else {
            return None;
        };
        Some(Play {
            home_has_possession,
            yards_to_end_zone: situation.yards_to_end_zone?,
            down: situation.down?,
            yards_to_go: situation.yards_to_go?,
            home_timeouts: situation.home_timeouts?,
            away_timeouts: situation.away_timeouts?,
        })
    });
    let score_margin = i32::from(state.home_score?) - i32::from(state.away_score?);
    let row = Observation {
        game_id: game_id.into(),
        kickoff_ms,
        observed_at_ms: state.observed_at_ms,
        decision_at_ms: now,
        completed_at_ms: None,
        label_available_by_ms: None,
        home_won,
        home_score_margin: i16::try_from(score_margin).ok()?,
        game_seconds_remaining: seconds,
        pregame_home_probability: prior,
        play,
        nflfastr_home_probability: None,
    };
    row.validate().then_some(row)
}

pub(crate) fn benchmark(path: &Path) -> BenchmarkResult<String> {
    let input = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path)?))?;
    Ok(serde_json::to_string_pretty(&evaluate(&input)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chronological_split_excludes_training_games_whose_labels_arrived_late() {
        let row = |game, kickoff, decision, final_at| {
            serde_json::json!({
                "game_id": game, "kickoff_ms": kickoff, "observed_at_ms": decision,
                "decision_at_ms": decision, "completed_at_ms": final_at, "home_won": true,
                "home_score_margin": 3, "game_seconds_remaining": 900,
                "play": {"home_has_possession": true, "yards_to_end_zone": 24, "down": 2,
                    "yards_to_go": 4, "home_timeouts": 1, "away_timeouts": 2},
            })
        };
        let input = serde_json::from_value(serde_json::json!({
            "holdout_start_ms": 2000,
            "rows": [
                row("early-final", 1000, 1400, Some(1900)),
                row("overlap", 1500, 1800, Some(2200)),
                row("legacy-late", 1600, 2001, None),
                row("holdout", 2300, 2400, Some(2700)),
            ]
        }))
        .unwrap();
        let report = evaluate(&input).unwrap();
        assert_eq!(report["train_games"], 1);
        assert_eq!(report["holdout_games"], 1);
        assert_eq!(report["pre_holdout_games_excluded_for_label_timing"], 2);
        assert_eq!(report["training_label_timing_verified"], true);
    }

    #[test]
    fn release_bound_is_never_treated_as_an_exact_final_time() {
        let row = |id, start, known_by, won| {
            serde_json::json!({
                "game_id":id,"kickoff_ms":start,"decision_at_ms":start+1,
                "observed_at_ms":start+1,"label_available_by_ms":known_by,"home_won":won,
                "home_score_margin":0,"game_seconds_remaining":1200,
                "play":{"home_has_possession":true,"yards_to_end_zone":25,"down":2,
                    "yards_to_go":5,"home_timeouts":3,"away_timeouts":2}
            })
        };
        let mut input: Input = serde_json::from_value(serde_json::json!({
            "holdout_start_ms":500,
            "rows":[row("early",100,490,true),row("late",200,500,true),
                row("test",600,700,false),row("test",600,700,false),row("other",650,750,true)]
        }))
        .unwrap();
        let report = evaluate(&input).unwrap();
        assert_eq!(report["train_games"], 1);
        assert_eq!(report["training_games_with_release_bound"], 1);
        assert_eq!(report["training_games_without_completion_time"], 1);
        assert_eq!(report["training_label_timing_verified"], true);
        assert_eq!(report["pre_holdout_games_excluded_for_label_timing"], 1);
        let calibration = &report["holdout_game_weighted_calibration"]["score_clock"];
        assert_eq!(calibration["expected_calibration_error"], 0.0);
        let bucket = &calibration["bins"][0];
        assert_eq!(bucket["observations"], 3);
        assert_eq!(bucket["games"], 2);
        assert_eq!(bucket["home_win_rate"], 0.5);
        input.rows[0].completed_at_ms = Some(491);
        assert!(evaluate(&input).is_err());
        input.rows[0].completed_at_ms = None;
        input.rows[0].label_available_by_ms = Some(100);
        assert!(evaluate(&input).is_err());
    }

    #[test]
    fn market_prior_is_point_in_time_depth_checked_and_home_oriented() {
        use strathub_core::{OrderBook, Outcome, Price, PriceLevel, Venue};
        use strathub_feeds::SportsMarketPair;
        let kalshi_pregame_prior = |book: &OrderBook, pair: &SportsMarketPair, now, delay, age| {
            PregameMidpoint::from_book(book, pair, now, delay, age).map(TimedProbability::from)
        };
        let mut pair: SportsMarketPair = serde_json::from_value(serde_json::json!({
            "sport": "nfl", "event_key": "game", "kickoff_ms": 1_000_000,
            "home_team": "HOME", "away_team": "AWAY", "kalshi_yes_team": "AWAY",
            "kalshi_market_id": "GAME-A", "polymarket_market_id": "other",
            "polymarket_yes_token_id": "1", "polymarket_no_token_id": "2"
        }))
        .unwrap();
        let book = |observed, bid, ask, size| {
            let level = |price| PriceLevel::new(Price::new(price).unwrap(), size).unwrap();
            OrderBook::new(
                Venue::Kalshi,
                "GAME-A",
                Outcome::Yes,
                observed,
                vec![level(bid)],
                vec![level(ask)],
            )
            .unwrap()
        };
        let fresh = book(999_000, 0.27, 0.29, 2.0);
        let prior = kalshi_pregame_prior(&fresh, &pair, 999_100, 250, 5_000).unwrap();
        assert!((prior.probability - 0.72).abs() < 1e-12);
        assert_eq!(prior.source, Some(PregameSource::KalshiMidpoint));
        assert_eq!(prior.observed_at_ms, 999_100);
        assert!(kalshi_pregame_prior(&fresh, &pair, 1_000_000, 250, 5_000).is_none());
        assert!(kalshi_pregame_prior(&fresh, &pair, 998_999, 250, 5_000).is_none());
        assert!(kalshi_pregame_prior(&fresh, &pair, 999_100, 250, 300).is_none());
        let old = book(699_999, 0.27, 0.29, 2.0);
        assert!(kalshi_pregame_prior(&old, &pair, 700_000, 250, 5_000).is_none());
        let thin = book(999_000, 0.27, 0.29, 0.9);
        assert!(kalshi_pregame_prior(&thin, &pair, 999_100, 250, 5_000).is_none());
        let wide = book(999_000, 0.27, 0.41, 2.0);
        assert!(kalshi_pregame_prior(&wide, &pair, 999_100, 250, 5_000).is_none());
        pair.kalshi_yes_team = "HOME".into();
        let home = kalshi_pregame_prior(&fresh, &pair, 999_100, 250, 5_000).unwrap();
        assert!((home.probability - 0.28).abs() < 1e-12);
        pair.kalshi_yes_team = "UNKNOWN".into();
        assert!(kalshi_pregame_prior(&fresh, &pair, 999_100, 250, 5_000).is_none());
    }

    #[test]
    fn recorded_rows_preserve_context_and_reject_future_inputs() {
        let mut state: GameState = serde_json::from_value(serde_json::json!({
            "provider_id": "game", "scheduled_start_ms": 1000, "observed_at_ms": 1100,
            "away_team": "AWAY", "home_team": "HOME", "status": "in_progress",
            "period": 2, "clock_seconds": 600, "away_score": 7, "home_score": 10,
            "nfl_situation": {"possession_team": "HOME", "yards_to_end_zone": 23,
                "down": 1, "yards_to_go": 10, "home_timeouts": 2, "away_timeouts": 1}
        }))
        .unwrap();
        let mut prior = SportsbookQuote {
            bookmaker: "draftkings".into(),
            event_id: "game".into(),
            kickoff_ms: 1000,
            away_team: "AWAY".into(),
            home_team: "HOME".into(),
            source_at_ms: 800,
            received_at_ms: 900,
            home_probability: 0.6,
        };
        let row = recorded_observation(
            &state,
            "game",
            1000,
            1200,
            true,
            sportsbook_pregame_prior(Some(&prior), 1000),
        )
        .unwrap();
        assert_eq!(row.game_seconds_remaining, 2400);
        assert_eq!(row.home_score_margin, 3);
        assert!(row.play.unwrap().home_has_possession);
        assert_eq!(row.pregame_home_probability.unwrap().probability, 0.6);

        prior.received_at_ms = 1001;
        state.nfl_situation = None;
        let row = recorded_observation(
            &state,
            "game",
            1000,
            1200,
            true,
            sportsbook_pregame_prior(Some(&prior), 1000),
        )
        .unwrap();
        assert!(row.play.is_none());
        assert!(row.pregame_home_probability.is_none());
        assert!(recorded_observation(&state, "game", 1000, 1099, true, None).is_none());
    }

    #[test]
    fn benchmark_splits_games_and_rejects_a_future_prior() {
        let row = |game, kickoff, prob_observed| {
            serde_json::json!({
                "game_id":game, "kickoff_ms":kickoff, "observed_at_ms":kickoff+1,
                "decision_at_ms":kickoff+2, "home_won":true, "home_score_margin":3,
                "game_seconds_remaining":1500,
                "pregame_home_probability":{"observed_at_ms":prob_observed,"probability":0.6},
                "play":{"home_has_possession":true,"yards_to_end_zone":23,"down":1,
                    "yards_to_go":10,"home_timeouts":2,"away_timeouts":1},
            })
        };
        let input = |rows| {
            serde_json::from_value::<Input>(serde_json::json!({
                "holdout_start_ms":200, "rows":rows,
            }))
            .unwrap()
        };
        let valid = evaluate(&input([row("train", 100, 99), row("test", 200, 199)])).unwrap();
        assert_eq!(valid["holdout_games"], 1);
        assert_eq!(valid["holdout_games_with_pregame_prior"], 1);
        assert!(valid["holdout_game_weighted_brier"]["play_context_without_pregame"].is_number());
        assert_eq!(valid["matched_nflfastr_comparison"]["games"], 0);
        assert!(evaluate(&input([row("train", 100, 99), row("test", 200, 203)])).is_err());
    }
}
