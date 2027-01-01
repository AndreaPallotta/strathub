use crate::{
    nfl_holdout,
    scorecard::{self, Evaluation, Game, Protocol, Routing},
    shadow_bundle::{read_manifest, replay_with_game_updates, Manifest, Markets},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};

type ExportResult<T> = Result<T, Box<dyn std::error::Error>>;

const STRATEGY: &str = "nfl_in_game";
const BASELINE: &str = "equal_teams_no_trade";
const SELECTION: &str = "first_fresh_in_game_scoreboard";

fn capture_config(manifest: &Manifest) -> ExportResult<Value> {
    if !matches!(manifest.markets, Markets::Sports { in_game: true, .. }) {
        return Err("scorecard export requires a capture with NFL in-game enabled".into());
    }
    let mut capture = serde_json::to_value(manifest)?;
    let fields = capture
        .as_object_mut()
        .expect("manifest serializes as object");
    for key in ["run_id", "started_at_ms", "duration_ms"] {
        fields.remove(key);
    }
    capture["markets"]
        .as_object_mut()
        .expect("sports configuration")
        .remove("pairs");
    Ok(capture)
}

#[derive(Deserialize, Serialize)]
struct ProtocolInput {
    #[serde(flatten)]
    protocol: Protocol,
    #[serde(default)]
    frozen_capture: Option<Value>,
}

pub(crate) fn freeze(
    reference_bundle: &Path,
    output: &Path,
    holdout_start_ms: i64,
    min_games: usize,
    max_brier_score: f64,
    max_settled_drawdown_usd: f64,
) -> ExportResult<String> {
    let reference = read_manifest(reference_bundle)?;
    let now = chrono::Utc::now().timestamp_millis();
    let input = freeze_configuration(
        &reference,
        now,
        holdout_start_ms,
        min_games,
        max_brier_score,
        max_settled_drawdown_usd,
    )?;
    crate::demo_checkpoint::write_new_json(output, &input)?;
    Ok(serde_json::to_string_pretty(&input)?)
}

fn freeze_configuration(
    reference: &Manifest,
    now: i64,
    holdout_start_ms: i64,
    min_games: usize,
    max_brier_score: f64,
    max_settled_drawdown_usd: f64,
) -> ExportResult<ProtocolInput> {
    if holdout_start_ms <= now || reference.started_at_ms > now {
        return Err(
            "Holdout kickoff must be in the future and the reference must already exist".into(),
        );
    }
    let revision = reference
        .git_revision
        .as_ref()
        .filter(|revision| !revision.trim().is_empty())
        .ok_or("Freeze requires a reference capture with a recorded Git revision")?;
    let protocol = Protocol {
        strategy_id: STRATEGY.into(),
        model_version: revision.clone(),
        baseline_id: BASELINE.into(),
        frozen_at_ms: now,
        holdout_start_ms,
        min_games,
        max_brier_score,
        max_settled_drawdown_usd,
    };
    let evaluation = Evaluation {
        schema_version: 1,
        protocol,
        games: Vec::new(),
    };
    scorecard::evaluate(&evaluation)?;
    Ok(ProtocolInput {
        protocol: evaluation.protocol,
        frozen_capture: Some(capture_config(reference)?),
    })
}

#[derive(Clone, Copy)]
struct Forecast {
    probability: f64,
    input_at_ms: i64,
    decision_at_ms: i64,
    entry: u64,
}

pub(crate) fn export(
    protocol_path: &Path,
    configuration: &Path,
    paths: &[PathBuf],
) -> ExportResult<String> {
    let input: ProtocolInput = serde_json::from_reader(BufReader::new(File::open(protocol_path)?))?;
    let reference = read_manifest(configuration)?;
    verify_reference(&input, &reference)?;
    let replay_revision = option_env!("STRATHUB_GIT_REVISION").or(option_env!("GITHUB_SHA"));
    let output = build(input.protocol, &reference, paths, replay_revision)?;
    Ok(serde_json::to_string_pretty(&output)?)
}

fn verify_reference(input: &ProtocolInput, reference: &Manifest) -> ExportResult<()> {
    if let Some(config) = &input.frozen_capture {
        if *config != capture_config(reference)? {
            return Err("Replay reference differs from the pre-holdout frozen settings".into());
        }
    }
    Ok(())
}

pub(crate) fn check_recording(protocol_path: &Path, manifest: &Manifest) -> ExportResult<Protocol> {
    let input: ProtocolInput = serde_json::from_reader(BufReader::new(File::open(protocol_path)?))?;
    if input.frozen_capture.is_none() {
        return Err("Recording progress requires a protocol with frozen capture settings".into());
    }
    verify_reference(&input, manifest)?;
    let protocol = input.protocol;
    if protocol.strategy_id != STRATEGY
        || protocol.baseline_id != BASELINE
        || manifest.git_revision.as_deref() != Some(&protocol.model_version)
        || manifest.started_at_ms < protocol.frozen_at_ms
    {
        return Err("Recording strategy, build or start time conflicts with the protocol".into());
    }
    let evaluation = Evaluation {
        schema_version: 1,
        protocol,
        games: Vec::new(),
    };
    scorecard::evaluate(&evaluation)?;
    Ok(evaluation.protocol)
}

fn build(
    protocol: Protocol,
    reference: &Manifest,
    paths: &[PathBuf],
    replay_revision: Option<&str>,
) -> ExportResult<Value> {
    let revision = reference
        .git_revision
        .as_deref()
        .unwrap_or(&reference.engine_version);
    if protocol.strategy_id != STRATEGY
        || protocol.model_version != revision
        || protocol.baseline_id != BASELINE
        || reference.started_at_ms > protocol.frozen_at_ms
    {
        return Err(format!(
            "protocol must freeze {STRATEGY}, model {revision}, and {BASELINE} before the holdout"
        )
        .into());
    }

    let capture = capture_config(reference)?;
    let frozen_model_reconstructed = reference
        .git_revision
        .as_deref()
        .zip(replay_revision)
        .is_some_and(|(recorded, replayed)| recorded == replayed);
    let mut evaluation = Evaluation {
        schema_version: 1,
        protocol,
        games: Vec::new(),
    };
    let mut evidence = BTreeMap::new();
    let mut runs = BTreeSet::new();
    for path in paths {
        let manifest = read_manifest(path)?;
        if capture_config(&manifest)? != capture
            || manifest.started_at_ms < evaluation.protocol.frozen_at_ms
            || !runs.insert(manifest.run_id.clone())
        {
            return Err(format!("bundle {} duplicates a run, predates the freeze, or differs from the frozen configuration", manifest.run_id).into());
        }

        let mut forecasts = BTreeMap::new();
        let positions = replay_with_game_updates(path, &manifest, |engine, entry, now, keys| {
            for (game_id, probability, input_at_ms) in engine.nfl_in_game_home_forecasts(now, keys)
            {
                forecasts.entry(game_id).or_insert(Forecast {
                    probability,
                    input_at_ms,
                    decision_at_ms: now,
                    entry,
                });
            }
        })
        .map_err(|err| format!("unverified replay for bundle {}: {err}", manifest.run_id))?;
        let games = nfl_holdout::collect(path, &manifest, &positions, STRATEGY)?;
        let unmatched = positions
            .iter()
            .filter(|position| position.key.strategy_id == STRATEGY)
            .any(|position| {
                !games
                    .iter()
                    .any(|game| game.contains_market(position.key.venue, &position.key.market_id))
            });

        for game in games
            .into_iter()
            .filter(|game| game.pair.kickoff_ms >= evaluation.protocol.holdout_start_ms)
        {
            let id = game.pair.event_key.clone();
            let kickoff_at_ms = game.pair.kickoff_ms;
            let forecast = forecasts.get(&id).copied();
            let decision_at_ms = forecast.map_or(kickoff_at_ms, |forecast| forecast.decision_at_ms);
            let completed_at_ms = game
                .final_score_at_ms
                .filter(|time| *time > decision_at_ms)
                .map(|time| time.max(game.last_accounting_at_ms.unwrap_or(time)));
            let mut routing_blockers = game.routing_blockers();
            if unmatched {
                routing_blockers.push("unmapped_strategy_positions");
            }
            let routing_verified = routing_blockers.is_empty();
            let net_pnl = game
                .paper_closed_pnl_usd
                .filter(|_| completed_at_ms.is_some() && routing_verified);
            evaluation.games.push(Game {
                game_id: id.clone(),
                kickoff_at_ms,
                decision_at_ms,
                model_input_at_ms: forecast.map_or(kickoff_at_ms, |forecast| forecast.input_at_ms),
                baseline_input_at_ms: evaluation.protocol.frozen_at_ms,
                completed_at_ms,
                model_probability: forecast
                    .filter(|_| frozen_model_reconstructed)
                    .map(|forecast| forecast.probability),
                baseline_probability: Some(0.5),
                proposition: format!("{} wins", game.pair.home_team),
                outcome: game
                    .home_won
                    .filter(|_| completed_at_ms.is_some() && game.tracked_from_kickoff_to_final),
                model_net_pnl_usd: net_pnl,
                baseline_net_pnl_usd: net_pnl.map(|_| 0.0),
                routing: if routing_verified {
                    Routing::Verified
                } else {
                    Routing::Unverified
                },
                evidence: format!("run {} / timeline.jsonl / game {id}", manifest.run_id),
                bundle_run_id: Some(manifest.run_id.clone()),
            });
            evidence.insert(
                id,
                json!({
                    "coverage": game,
                    "routing_blockers": routing_blockers,
                    "residual_exposure": game.matched_open_contracts > 1e-9,
                    "forecast_entry": forecast.map(|forecast| forecast.entry),
                "reconstructed_home_probability": forecast.map(|forecast| forecast.probability),
                    "bundle_run_id": manifest.run_id,
                    "replay_verified": true,
                    "unmapped_strategy_positions": unmatched,
                }),
            );
        }
    }
    evaluation.games.sort_by(|a, b| a.game_id.cmp(&b.game_id));
    let mut scorecard = scorecard::evaluate(&evaluation)?;
    scorecard["verified_bundle_run_ids"] = json!(runs);
    let mut output = serde_json::to_value(evaluation)?;
    output["source"] = json!({
        "candidate": {
            "strategy_id": STRATEGY,
            "model_version": revision,
            "venue": "kalshi_and_polymarket",
            "execution_profile": "nfl_in_game_dual_venue_v1",
        },
        "selection": SELECTION,
        "frozen_capture_configuration": capture,
        "configuration_run_id": reference.run_id,
        "replay_revision": replay_revision,
        "frozen_model_reconstructed": frozen_model_reconstructed,
        "game_evidence": evidence,
    });
    output["scorecard"] = scorecard;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow_bundle::{apply_market, BundleWriter, Event, Summary, SCHEMA_VERSION};
    use strathub_core::{OrderBook, Outcome, Price, PriceLevel, Venue};
    use strathub_feeds::FeedEvent;

    fn protocol() -> Protocol {
        Protocol {
            strategy_id: STRATEGY.into(),
            model_version: "test-revision".into(),
            baseline_id: BASELINE.into(),
            frozen_at_ms: 900,
            holdout_start_ms: 1_000,
            min_games: 2,
            max_brier_score: 0.25,
            max_settled_drawdown_usd: 10.0,
        }
    }

    #[test]
    fn exports_a_reproducible_scorecard_with_a_zero_trade_game() -> ExportResult<()> {
        let temp = std::env::temp_dir().join(format!(
            "strathub-scorecard-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let mut manifest: Manifest = serde_json::from_value(json!({
            "schema_version": SCHEMA_VERSION,
            "run_id": "",
            "engine_version": strathub_core::VERSION,
            "git_revision": "test-revision",
            "started_at_ms": 950,
            "duration_ms": 5_000,
            "initial_cash_usd": 1_000.0,
            "max_exposure_usd": 500.0,
            "max_drawdown_pct": 0.25,
            "delay_ms": 250,
            "max_quote_age_ms": 5_000,
            "slippage_bps": 50.0,
            "kalshi_poll_interval_ms": 1_000,
            "markets": {
                "type": "sports", "fair_value": false, "paper_fills": false,
                "in_game": true, "mean_reversion": false,
                "pairs": [{
                    "event_key": "fixture", "away_team": "NYJ", "home_team": "BUF",
                    "kickoff_ms": 1_000, "kalshi_market_id": "kalshi", "kalshi_yes_team": "BUF",
                    "polymarket_market_id": "poly", "polymarket_yes_token_id": "yes", "polymarket_no_token_id": "no"
                }]
            }
        }))?;
        let engine = manifest.engine()?;
        let mut writer = BundleWriter::create(&temp.join("holdout"), &mut manifest)?;
        let protocol_path = temp.join("protocol.json");
        let mut frozen = ProtocolInput {
            protocol: protocol(),
            frozen_capture: Some(capture_config(&manifest)?),
        };
        crate::demo_checkpoint::write_new_json(&protocol_path, &frozen)?;
        let live = temp.join("holdout.bundle");
        let inspect = || -> ExportResult<Value> {
            Ok(serde_json::from_str(&nfl_holdout::progress(
                &live,
                &protocol_path,
            )?)?)
        };
        assert_eq!(inspect()?["through_entry"], 0);
        let mut wrong_delay = read_manifest(&live)?;
        wrong_delay.delay_ms += 1;
        assert!(check_recording(&protocol_path, &wrong_delay).is_err());
        frozen.frozen_capture = None;
        let incomplete = temp.join("missing-settings.json");
        crate::demo_checkpoint::write_new_json(&incomplete, &frozen)?;
        assert!(check_recording(&incomplete, &manifest).is_err());
        for (now, status, score) in [(1_000, "in_progress", 0), (3_000, "final", 7)] {
            let keys = vec!["fixture".to_string()];
            let states = vec![serde_json::from_value(json!({
                "provider_id": "fixture", "scheduled_start_ms": 1_000, "observed_at_ms": now,
                "away_team": "NYJ", "home_team": "BUF", "status": status,
                "period": 1, "clock_seconds": 900, "away_score": 0, "home_score": score
            }))?];
            engine.update_game_states(&keys, &states);
            writer.append(now, Event::GameStates { keys, states })?;
            if status == "final" {
                let snapshot = inspect()?;
                assert_eq!(snapshot["replay_verified"], false);
                assert_eq!(snapshot["games"][0]["phase"], "final_seen");
                assert_eq!(snapshot["games"][0]["fresh_live_score_updates"], 1);
                assert_eq!(snapshot["games"][0]["synchronized_quote_samples"], 1);
                assert!(snapshot["games"][0].get("paper_closed_pnl_usd").is_none());
                continue;
            }
            for (venue, market) in [(Venue::Kalshi, "kalshi"), (Venue::Polymarket, "poly")] {
                let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
                    venue,
                    market,
                    Outcome::Yes,
                    now,
                    vec![PriceLevel::new(Price::new(0.49)?, 25.0)?],
                    vec![PriceLevel::new(Price::new(0.51)?, 25.0)?],
                )?);
                let result = apply_market(&engine, event.clone(), now);
                assert!(result.fills.is_empty());
                writer.append(
                    now,
                    Event::Market {
                        source_at_ms: now,
                        event,
                        fills: result.fills,
                        execution_reports: Some(result.execution_reports),
                        pnl_usd: engine.total_pnl_usd(),
                        processing_error: result.error,
                    },
                )?;
            }
        }
        engine.finish_shadow_session_at("completed", 5_950);
        let path = writer.finish(Summary::from_engine(&engine, false, 0, 0)?)?;
        assert!(inspect().is_err());
        let mut reference = read_manifest(&path)?;
        reference.started_at_ms = 100;
        let paths = [path];
        let output = build(protocol(), &reference, &paths, Some("test-revision"))?;
        assert_eq!(
            output,
            build(protocol(), &reference, &paths, Some("test-revision"))?
        );
        assert_eq!(output["games"][0]["model_probability"], 0.5);
        assert_eq!(output["games"][0]["outcome"], true);
        assert_eq!(output["games"][0]["model_net_pnl_usd"], 0.0);
        assert_eq!(output["games"][0]["routing"], "verified");
        assert_eq!(output["source"]["candidate"]["strategy_id"], "nfl_in_game");
        assert_eq!(
            output["source"]["candidate"]["venue"],
            "kalshi_and_polymarket"
        );
        assert_eq!(
            output["source"]["candidate"]["model_version"],
            "test-revision"
        );
        assert_eq!(
            output["source"]["game_evidence"]["fixture"]["coverage"]["synchronized_quote_samples"],
            1
        );
        assert_eq!(output["scorecard"]["status"], "insufficient_data");
        assert_eq!(
            output["source"]["game_evidence"]["fixture"]["coverage"]["fees_usd"],
            0.0
        );
        let unknown_model = build(protocol(), &reference, &paths, None)?;
        assert!(unknown_model["games"][0]["model_probability"].is_null());
        assert_eq!(unknown_model["source"]["frozen_model_reconstructed"], false);
        let frozen = freeze_configuration(&reference, 900, 1_000, 2, 0.25, 10.0)?;
        assert!(verify_reference(&frozen, &reference).is_ok());
        assert!(freeze_configuration(&reference, 1_000, 1_000, 2, 0.25, 10.0).is_err());
        reference.delay_ms += 1;
        assert!(verify_reference(&frozen, &reference).is_err());
        assert!(build(protocol(), &reference, &paths, Some("test-revision")).is_err());
        std::fs::remove_dir_all(temp)?;
        Ok(())
    }
}
