use crate::{
    nfl_holdout,
    shadow_bundle::{read_manifest, replay_with_game_updates, timeline, Event},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use strathub_feeds::{
    game_state::{GameState, GameStatus},
    sportsbook::SportsbookQuote,
};

type BenchmarkResult<T> = Result<T, Box<dyn std::error::Error>>;
const WIDTH: usize = 6;

#[derive(Deserialize, Serialize)]
struct Input {
    holdout_start_ms: i64,
    rows: Vec<Observation>,
}

#[derive(Deserialize, Serialize)]
struct Observation {
    game_id: String,
    kickoff_ms: i64,
    observed_at_ms: i64,
    decision_at_ms: i64,
    home_won: bool,
    home_score_margin: i16,
    game_seconds_remaining: u16,
    pregame_home_probability: Option<TimedProbability>,
    play: Option<Play>,
    nflfastr_home_probability: Option<TimedProbability>,
}

#[derive(Deserialize, Serialize)]
struct TimedProbability {
    observed_at_ms: i64,
    probability: f64,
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
    fn baseline(&self) -> f64 {
        let time = (f64::from(self.game_seconds_remaining) / 3_600.0).sqrt();
        f64::from(self.home_score_margin) / (3.0 + 6.0 * time)
    }

    fn features(&self) -> Option<[f64; WIDTH]> {
        let p = self.play.as_ref()?;
        let side = if p.home_has_possession { 1.0 } else { -1.0 };
        let prior = self.pregame_home_probability.as_ref().map_or(0.0, |prior| {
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

fn fit(games: &BTreeMap<&str, Vec<&Observation>>) -> [f64; WIDTH] {
    let mut weights = [0.0; WIDTH];
    for _ in 0..600 {
        let mut gradient = [0.0; WIDTH];
        for rows in games.values() {
            let weight = 1.0 / (games.len() * rows.len()) as f64;
            for row in rows {
                let Some(features) = row.features() else {
                    continue;
                };
                let error = score(row, &weights, &features) - f64::from(row.home_won);
                for (g, x) in gradient.iter_mut().zip(features) {
                    *g += weight * error * x;
                }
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

fn evaluate(input: &Input) -> BenchmarkResult<serde_json::Value> {
    let mut labels = BTreeMap::new();
    let mut train = BTreeMap::<_, Vec<_>>::new();
    let mut holdout = BTreeMap::<_, Vec<_>>::new();
    let mut reference = BTreeMap::<_, Vec<_>>::new();
    let mut missing_context = 0;
    for row in &input.rows {
        if !row.validate() {
            return Err(format!(
                "invalid or future-dated NFL observation for {}",
                row.game_id
            )
            .into());
        }
        let label = (row.kickoff_ms, row.home_won);
        if labels
            .insert(row.game_id.as_str(), label)
            .is_some_and(|previous| previous != label)
        {
            return Err(format!("inconsistent kickoff or outcome for {}", row.game_id).into());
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
    if train.is_empty() || holdout.is_empty() {
        return Err(
            "train and holdout each need a distinct game with complete play context".into(),
        );
    }
    let weights = fit(&train);
    let model = |row: &Observation| {
        score(
            row,
            &weights,
            &row.features().expect("complete play context"),
        )
    };
    let baseline = |row: &Observation| probability(row.baseline());
    Ok(serde_json::json!({
        "schema_version": 1,
        "model": "score_clock_with_fitted_play_context",
        "holdout_start_ms": input.holdout_start_ms,
        "train_games": train.len(), "holdout_games": holdout.len(),
        "rows_without_context": missing_context,
        "feature_order": ["intercept","decayed_pregame_log_odds","possession","field_position","down_and_distance","timeouts"],
        "weights": weights,
        "holdout_game_weighted_brier": {
            "score_clock": mean_game_brier(&holdout, baseline),
            "play_context": mean_game_brier(&holdout, model),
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
        let mut duplicates = BTreeSet::new();
        let mut bundle_games = BTreeSet::new();
        for entry in timeline(path)? {
            let entry = entry?;
            match entry.event {
                Event::Sportsbook { quotes } => {
                    for (key, game) in &games {
                        if entry.received_at_ms >= game.pair.kickoff_ms {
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
                        let Some(row) = recorded_observation(
                            state,
                            &key,
                            game.pair.kickoff_ms,
                            now,
                            game.home_won.unwrap(),
                            matched_priors.get(&key),
                        ) else {
                            continue;
                        };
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
    let mut output = serde_json::to_value(Input {
        holdout_start_ms,
        rows,
    })?;
    output["capture_evidence"] = serde_json::json!({
        "verified_run_ids": verified_runs,
        "completed_games_observed": completed,
        "games_with_benchmark_observations": emitted_games.len(),
        "complete_play_context_rows": complete_context_rows,
    });
    Ok(serde_json::to_string_pretty(&output)?)
}

fn recorded_observation(
    state: &GameState,
    game_id: &str,
    kickoff_ms: i64,
    now: i64,
    home_won: bool,
    prior: Option<&SportsbookQuote>,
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
        home_won,
        home_score_margin: i16::try_from(score_margin).ok()?,
        game_seconds_remaining: seconds,
        pregame_home_probability: prior
            .filter(|quote| {
                quote.received_at_ms < kickoff_ms
                    && quote.is_usable_at(kickoff_ms.saturating_sub(1))
            })
            .map(|quote| TimedProbability {
                observed_at_ms: quote.received_at_ms,
                probability: quote.home_probability,
            }),
        play,
        nflfastr_home_probability: None,
    };
    row.validate().then_some(row)
}

pub(crate) fn benchmark(path: &Path) -> BenchmarkResult<String> {
    let input = serde_json::from_reader(std::fs::File::open(path)?)?;
    Ok(serde_json::to_string_pretty(&evaluate(&input)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let row = recorded_observation(&state, "game", 1000, 1200, true, Some(&prior)).unwrap();
        assert_eq!(row.game_seconds_remaining, 2400);
        assert_eq!(row.home_score_margin, 3);
        assert!(row.play.unwrap().home_has_possession);
        assert_eq!(row.pregame_home_probability.unwrap().probability, 0.6);

        prior.received_at_ms = 1001;
        state.nfl_situation = None;
        let row = recorded_observation(&state, "game", 1000, 1200, true, Some(&prior)).unwrap();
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
        assert_eq!(valid["matched_nflfastr_comparison"]["games"], 0);
        assert!(evaluate(&input([row("train", 100, 99), row("test", 200, 203)])).is_err());
    }
}
