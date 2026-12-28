use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

#[derive(Deserialize, Serialize)]
pub(crate) struct Evaluation {
    pub(crate) schema_version: u32,
    pub(crate) protocol: Protocol,
    pub(crate) games: Vec<Game>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Protocol {
    pub(crate) strategy_id: String,
    pub(crate) model_version: String,
    pub(crate) baseline_id: String,
    pub(crate) frozen_at_ms: i64,
    pub(crate) holdout_start_ms: i64,
    pub(crate) min_games: usize,
    pub(crate) max_brier_score: f64,
    pub(crate) max_settled_drawdown_usd: f64,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Game {
    pub(crate) game_id: String,
    pub(crate) kickoff_at_ms: i64,
    pub(crate) decision_at_ms: i64,
    pub(crate) model_input_at_ms: i64,
    pub(crate) baseline_input_at_ms: i64,
    pub(crate) completed_at_ms: Option<i64>,
    pub(crate) model_probability: Option<f64>,
    pub(crate) baseline_probability: Option<f64>,
    pub(crate) proposition: String,
    pub(crate) outcome: Option<bool>,
    pub(crate) model_net_pnl_usd: Option<f64>,
    pub(crate) baseline_net_pnl_usd: Option<f64>,
    pub(crate) routing: Routing,
    pub(crate) evidence: String,
    pub(crate) bundle_run_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Routing {
    Verified,
    Failed,
    Unverified,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pass,
    Fail,
    InsufficientData,
}

#[derive(Serialize)]
struct Calibration {
    games: usize,
    model_brier: Option<f64>,
    baseline_brier: Option<f64>,
    bins: Vec<ReliabilityBin>,
    status: Status,
}

#[derive(Serialize)]
struct ReliabilityBin {
    lower_probability: f64,
    upper_probability: f64,
    games: usize,
    mean_probability: f64,
    observed_rate: f64,
}

#[derive(Serialize)]
struct Economics {
    games: usize,
    model_net_pnl_usd: f64,
    baseline_net_pnl_usd: f64,
    mean_paired_difference_usd: Option<f64>,
    paired_mean_approx_95_interval_usd: Option<[f64; 2]>,
    settled_drawdown_usd: f64,
    status: Status,
}

pub(crate) fn run(path: &Path, bundles: &[PathBuf]) -> Result<String, Box<dyn std::error::Error>> {
    let evaluation: Evaluation = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let mut output = evaluate(&evaluation)?;
    let mut verified_runs = BTreeSet::new();
    for bundle in bundles {
        let manifest = crate::shadow_bundle::read_manifest(bundle)?;
        if verified_runs.insert(manifest.run_id) {
            crate::shadow_bundle::replay(bundle)?;
        } else {
            return Err("duplicate run ID in --bundle arguments".into());
        }
    }
    for game in &evaluation.games {
        if let Some(run_id) = &game.bundle_run_id {
            if !verified_runs.contains(run_id) {
                return Err(format!(
                    "provide shadow bundle {run_id:?} referenced by {}",
                    game.game_id
                )
                .into());
            }
        }
    }
    output["verified_bundle_run_ids"] = serde_json::json!(verified_runs);
    Ok(serde_json::to_string_pretty(&output)?)
}

pub(crate) fn evaluate(input: &Evaluation) -> Result<serde_json::Value, String> {
    let protocol = &input.protocol;
    if input.schema_version != 1 {
        return Err(format!(
            "unsupported scorecard input schema {}",
            input.schema_version
        ));
    }
    if protocol.strategy_id.trim().is_empty()
        || protocol.model_version.trim().is_empty()
        || protocol.baseline_id.trim().is_empty()
        || protocol.holdout_start_ms < protocol.frozen_at_ms
        || protocol.min_games < 2
        || !(0.0..=1.0).contains(&protocol.max_brier_score)
        || !protocol.max_settled_drawdown_usd.is_finite()
        || protocol.max_settled_drawdown_usd < 0.0
    {
        return Err("invalid scorecard protocol".into());
    }

    let mut seen = BTreeSet::new();
    let mut games = Vec::new();
    for game in &input.games {
        if game.game_id.trim().is_empty() || !seen.insert(&game.game_id) {
            return Err(format!("blank or repeated game ID {:?}", game.game_id));
        }
        if game.kickoff_at_ms < protocol.holdout_start_ms {
            continue;
        }
        let valid = game.decision_at_ms >= protocol.holdout_start_ms
            && game.decision_at_ms >= game.model_input_at_ms
            && game.decision_at_ms >= game.baseline_input_at_ms
            && game
                .completed_at_ms
                .is_none_or(|time| time > game.decision_at_ms)
            && (game.outcome.is_none() || game.completed_at_ms.is_some())
            && (game.model_net_pnl_usd.is_none() || game.completed_at_ms.is_some())
            && (game.baseline_net_pnl_usd.is_none() || game.completed_at_ms.is_some())
            && game
                .model_probability
                .is_none_or(|p| (0.0..=1.0).contains(&p))
            && game
                .baseline_probability
                .is_none_or(|p| (0.0..=1.0).contains(&p))
            && game.model_net_pnl_usd.is_none_or(f64::is_finite)
            && game.baseline_net_pnl_usd.is_none_or(f64::is_finite)
            && !game.evidence.trim().is_empty()
            && !game.proposition.trim().is_empty();
        if !valid {
            return Err(format!(
                "invalid timestamps, probabilities, outcome, or evidence in {}",
                game.game_id
            ));
        }
        games.push(game);
    }

    let verified = games
        .iter()
        .filter(|game| game.routing == Routing::Verified)
        .count();
    let failed = games
        .iter()
        .filter(|game| game.routing == Routing::Failed)
        .count();
    let routing = if failed > 0 {
        Status::Fail
    } else if verified >= protocol.min_games && verified == games.len() {
        Status::Pass
    } else {
        Status::InsufficientData
    };
    let calibration = calibration(&games, protocol);
    let economics = economics(&games, protocol)?;
    let status = match [routing, calibration.status, economics.status] {
        statuses if statuses.iter().any(|s| matches!(s, Status::Fail)) => Status::Fail,
        [Status::Pass, Status::Pass, Status::Pass] => Status::Pass,
        _ => Status::InsufficientData,
    };
    Ok(serde_json::json!({
        "schema_version": 1,
        "protocol": protocol,
        "held_out_games": games.len(),
        "excluded_earlier_games": input.games.len() - games.len(),
        "status": status,
        "routing": {
            "status": routing,
            "verified_games": verified,
            "failed_games": failed,
            "unverified_games": games.len() - verified - failed,
        },
        "calibration": calibration,
        "economics": economics,
    }))
}

fn calibration(games: &[&Game], protocol: &Protocol) -> Calibration {
    let mut bins = [(0usize, 0.0, 0.0); 10];
    let (mut count, mut model_sum, mut baseline_sum) = (0, 0.0, 0.0);
    for game in games {
        if let (Some(model), Some(baseline), Some(outcome)) = (
            game.model_probability,
            game.baseline_probability,
            game.outcome,
        ) {
            let outcome = f64::from(outcome);
            count += 1;
            model_sum += (model - outcome).powi(2);
            baseline_sum += (baseline - outcome).powi(2);
            let bin = &mut bins[((model * 10.0) as usize).min(9)];
            bin.0 += 1;
            bin.1 += model;
            bin.2 += outcome;
        }
    }
    let model_brier = (count != 0).then_some(model_sum / count as f64);
    let baseline_brier = (count != 0).then_some(baseline_sum / count as f64);
    let status = if count < protocol.min_games || count < games.len() {
        Status::InsufficientData
    } else if model_sum <= baseline_sum
        && model_brier.is_some_and(|score| score <= protocol.max_brier_score)
    {
        Status::Pass
    } else {
        Status::Fail
    };
    Calibration {
        games: count,
        model_brier,
        baseline_brier,
        bins: bins
            .into_iter()
            .enumerate()
            .filter(|(_, (count, _, _))| *count > 0)
            .map(|(index, (count, forecast, outcome))| ReliabilityBin {
                lower_probability: index as f64 / 10.0,
                upper_probability: (index + 1) as f64 / 10.0,
                games: count,
                mean_probability: forecast / count as f64,
                observed_rate: outcome / count as f64,
            })
            .collect(),
        status,
    }
}

fn economics(games: &[&Game], protocol: &Protocol) -> Result<Economics, String> {
    let mut settled: Vec<_> = games
        .iter()
        .filter_map(|game| {
            Some((
                game.completed_at_ms?,
                game.model_net_pnl_usd?,
                game.baseline_net_pnl_usd?,
            ))
        })
        .collect();
    settled.sort_by_key(|row| row.0);
    let (mut equity, mut baseline_total, mut peak, mut drawdown) = (0.0, 0.0, 0.0_f64, 0.0_f64);
    let (mut mean, mut variance_sum) = (0.0, 0.0);
    let mut previous_time = None;
    for (index, &(time, model, baseline)) in settled.iter().enumerate() {
        if previous_time.is_some_and(|previous| previous != time) {
            peak = peak.max(equity);
            drawdown = drawdown.max(peak - equity);
        }
        previous_time = Some(time);
        equity += model;
        baseline_total += baseline;
        let delta = (model - baseline) - mean;
        mean += delta / (index + 1) as f64;
        variance_sum += delta * ((model - baseline) - mean);
    }
    drawdown = drawdown.max(peak - equity);
    let count = settled.len();
    let interval = (count >= 30).then(|| {
        let stderr = (variance_sum.max(0.0) / (count - 1) as f64 / count as f64).sqrt();
        // Normal-approximation interval over paired game outcomes.
        [mean - 1.96 * stderr, mean + 1.96 * stderr]
    });
    if ![equity, baseline_total, mean, drawdown, variance_sum]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err("non-finite cumulative PnL or variance".into());
    }
    let status = if drawdown > protocol.max_settled_drawdown_usd {
        Status::Fail
    } else if count < protocol.min_games || count < games.len() {
        Status::InsufficientData
    } else if equity <= 0.0 {
        Status::Fail
    } else if let Some([lower, upper]) = interval {
        if upper < 0.0 {
            Status::Fail
        } else if lower <= 0.0 {
            Status::InsufficientData
        } else {
            Status::Pass
        }
    } else {
        Status::InsufficientData
    };
    Ok(Economics {
        games: count,
        model_net_pnl_usd: equity,
        baseline_net_pnl_usd: baseline_total,
        mean_paired_difference_usd: (count > 0).then_some(mean),
        paired_mean_approx_95_interval_usd: interval,
        settled_drawdown_usd: drawdown,
        status,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Evaluation {
        Evaluation {
            schema_version: 1,
            protocol: Protocol {
                strategy_id: "fair_value".into(),
                model_version: "fixture-v1".into(),
                baseline_id: "coin_flip".into(),
                frozen_at_ms: 90,
                holdout_start_ms: 100,
                min_games: 30,
                max_brier_score: 0.2,
                max_settled_drawdown_usd: 5.0,
            },
            games: (0..31)
                .map(|i| {
                    let at = if i == 0 { 50 } else { 100 + i * 10 };
                    Game {
                        game_id: format!("game-{i}"),
                        kickoff_at_ms: at,
                        decision_at_ms: at,
                        model_input_at_ms: at,
                        baseline_input_at_ms: at,
                        completed_at_ms: Some(at + 300),
                        model_probability: Some(0.8),
                        baseline_probability: Some(0.5),
                        proposition: "home winner".into(),
                        outcome: Some(true),
                        model_net_pnl_usd: Some(1.0),
                        baseline_net_pnl_usd: Some(0.25),
                        routing: Routing::Verified,
                        evidence: format!("fixture:{i}"),
                        bundle_run_id: None,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn scores_the_holdout_and_blocks_missing_evidence() {
        let mut input = fixture();
        let output = evaluate(&input).unwrap();
        assert_eq!(output["held_out_games"], 30);
        assert_eq!(output["economics"]["model_net_pnl_usd"], 30.0);
        assert_eq!(output["status"], "pass");
        input.games[1].outcome = None;
        assert_eq!(evaluate(&input).unwrap()["status"], "insufficient_data");
        input.games[2].routing = Routing::Failed;
        assert_eq!(evaluate(&input).unwrap()["status"], "fail");
    }

    #[test]
    fn rejects_future_inputs_and_duplicate_games() {
        let mut input = fixture();
        input.games[1].baseline_input_at_ms += 1;
        assert!(evaluate(&input).is_err());
        input.games[1].baseline_input_at_ms -= 1;
        input.games[0].game_id = input.games[1].game_id.clone();
        assert!(evaluate(&input).is_err());
    }
}
