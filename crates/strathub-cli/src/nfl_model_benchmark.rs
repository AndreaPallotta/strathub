use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

type BenchmarkResult<T> = Result<T, Box<dyn std::error::Error>>;
const WIDTH: usize = 6;

#[derive(Deserialize)]
struct Input {
    holdout_start_ms: i64,
    rows: Vec<Observation>,
}

#[derive(Deserialize)]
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

#[derive(Deserialize)]
struct TimedProbability {
    observed_at_ms: i64,
    probability: f64,
}

#[derive(Deserialize)]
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

pub(crate) fn benchmark(path: &Path) -> BenchmarkResult<String> {
    let input = serde_json::from_reader(std::fs::File::open(path)?)?;
    Ok(serde_json::to_string_pretty(&evaluate(&input)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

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
