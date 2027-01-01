use crate::{
    rolling_games::RollingDiscovery, run_activity::ActivitySample, run_audit::RecordingCoverage,
};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use strathub_core::{Fill, MeanReversionMmStrategy};
use strathub_engine::shadow_control::ShadowControl;
use strathub_engine::{
    types::ExecutionReport, EngineConfig, EngineHandle, RiskLimits, ShadowExitSample,
};
use strathub_feeds::sportsbook::{SportsbookQuota, SportsbookQuote};
use strathub_feeds::{game_state::GameState, FeedEvent, NflMarketPair, SportsMarketPair};

mod analytics;
pub(crate) mod nfl_prior;
mod settlement_review;
pub(crate) use settlement_review::{review_settlements, SettlementReview};

pub(crate) fn analytics(path: &Path) -> BundleResult<String> {
    analytics::export(path)
}

pub(crate) const SCHEMA_VERSION: u32 = 2;
pub(crate) const POLYMARKET_RESET: &str = "polymarket_ws_reset";
type BundleResult<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Markets {
    Manual {
        kalshi: String,
        polymarket: String,
        yes_token: String,
        no_token: String,
    },
    Nfl {
        pairs: Vec<NflMarketPair>,
        fair_value: bool,
        paper_fills: bool,
    },
    Sports {
        pairs: Vec<SportsMarketPair>,
        fair_value: bool,
        paper_fills: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mean_reversion: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        isolate_quote_history: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        nfl_require_pregame_prior: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        in_game: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rolling: Option<RollingDiscovery>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        nfl_venue_local_exits: bool,
    },
}

impl Markets {
    pub(crate) fn engine(&self, config: EngineConfig) -> BundleResult<EngineHandle> {
        let mean_reversion_override = match self {
            Self::Sports { mean_reversion, .. } => *mean_reversion,
            _ => None,
        };
        match self {
            Self::Manual {
                kalshi, polymarket, ..
            } => Ok(EngineHandle::with_default_strategies_for_markets(
                config, kalshi, polymarket,
            )?),
            Self::Nfl {
                pairs,
                fair_value,
                paper_fills,
            }
            | Self::Sports {
                pairs,
                fair_value,
                paper_fills,
                ..
            } => {
                let engine = EngineHandle::new(config)?;
                if *fair_value {
                    engine.enable_nfl_fair_value(*paper_fills);
                    if matches!(
                        self,
                        Self::Sports {
                            nfl_require_pregame_prior: true,
                            ..
                        }
                    ) {
                        engine.require_nfl_pregame_prior();
                    }
                }
                if matches!(self, Self::Sports { in_game: true, .. }) {
                    engine.enable_nfl_in_game();
                    if matches!(
                        self,
                        Self::Sports {
                            nfl_venue_local_exits: true,
                            ..
                        }
                    ) {
                        engine.enable_nfl_venue_local_exits();
                    }
                }
                if mean_reversion_override.unwrap_or(!fair_value) {
                    let strategy =
                        MeanReversionMmStrategy::new("mean_reversion_mm", Default::default())?;
                    let strategy = if matches!(
                        self,
                        Self::Sports {
                            isolate_quote_history: true,
                            ..
                        }
                    ) {
                        strategy
                    } else {
                        strategy.with_legacy_quote_history()
                    };
                    engine.register_strategy(Box::new(strategy), true);
                }
                engine.track_sports_games(pairs.clone());
                Ok(engine)
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub schema_version: u32,
    pub run_id: String,
    pub engine_version: String,
    pub git_revision: Option<String>,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub initial_cash_usd: f64,
    pub max_exposure_usd: f64,
    pub max_drawdown_pct: f64,
    #[serde(default)]
    pub risk_limits: Option<RiskLimits>,
    pub delay_ms: u64,
    #[serde(default)]
    pub shared_execution_depth: bool,
    pub max_quote_age_ms: u64,
    pub slippage_bps: f64,
    pub kalshi_poll_interval_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polymarket_depth_sample_ms: Option<u64>,
    pub markets: Markets,
    #[serde(default)]
    pub sportsbook_prior: bool,
}

impl Manifest {
    pub(crate) fn engine(&self) -> BundleResult<EngineHandle> {
        let engine = self.markets.engine(EngineConfig {
            initial_cash_usd: self.initial_cash_usd,
            max_exposure_usd: self.max_exposure_usd,
            max_drawdown_pct: self.max_drawdown_pct,
            risk_limits: self.risk_limits.clone().unwrap_or_default(),
            risk_limits_enabled: self.risk_limits.is_some(),
            ..EngineConfig::default()
        })?;
        engine.set_shared_execution_depth(self.shared_execution_depth);
        engine.configure_shadow_execution(self.delay_ms, self.max_quote_age_ms, self.slippage_bps);
        engine.start_shadow_session_at(self.duration_ms, self.started_at_ms);
        Ok(engine)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub id: u64,
    pub received_at_ms: i64,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Event {
    Market {
        source_at_ms: i64,
        event: FeedEvent,
        fills: Vec<Fill>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution_reports: Option<Vec<ExecutionReport>>,
        pnl_usd: f64,
        processing_error: Option<String>,
    },
    GameStates {
        keys: Vec<String>,
        states: Vec<GameState>,
    },
    Sportsbook {
        quotes: Vec<SportsbookQuote>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quota: Option<SportsbookQuota>,
    },
    SportsbookQuotaExhausted,
    Gap {
        source: String,
    },
    Control {
        control: ShadowControl,
    },
    Restart,
    MarketsUpdated {
        pairs: Vec<SportsMarketPair>,
    },
    CollegeDiscovery {
        scan: crate::rolling_games::CollegeScan,
    },
    FeedHealth,
    Activity {
        sample: ActivitySample,
    },

    Exit {
        sample: ShadowExitSample,
    },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub status: String,
    pub finished_at_ms: i64,
    pub timeline_entries: u64,
    pub market_events: u64,
    pub fills: u64,
    pub total_pnl_usd: f64,
    pub realized_pnl_usd: f64,
    pub unrealized_pnl_usd: f64,
    pub fees_usd: f64,
    pub final_exit: Option<ShadowExitSample>,
    pub dashboard_controls_changed: bool,
}

impl Summary {
    pub(crate) fn from_engine(
        engine: &EngineHandle,
        dashboard_controls_changed: bool,
        timeline_entries: u64,
        fills: u64,
    ) -> BundleResult<Self> {
        let snapshot = engine.snapshot();
        let session = snapshot
            .shadow_session
            .ok_or("shadow session was not started")?;
        Ok(Self {
            timeline_entries,
            fills,
            final_exit: engine.shadow_exit_comparison().map(|exits| exits.latest),
            market_events: snapshot.events_processed,
            total_pnl_usd: snapshot.total_pnl_usd,
            realized_pnl_usd: snapshot.realized_pnl_usd,
            unrealized_pnl_usd: snapshot.unrealized_pnl_usd,
            fees_usd: snapshot.total_fees_usd,
            status: session.status,
            finished_at_ms: session
                .completed_at_ms
                .ok_or("shadow session did not finish")?,
            dashboard_controls_changed,
        })
    }
}

pub(crate) struct BundleWriter {
    path: PathBuf,
    writer: BufWriter<File>,
    entries: u64,
    latest_receipt_ms: Option<i64>,
    coverage: RecordingCoverage,
    _lock: File,
}

impl BundleWriter {
    pub(crate) fn create(output: &Path, manifest: &mut Manifest) -> BundleResult<Self> {
        // Supervisors in different directories all write capture.ndjson.gz.
        // Assign identity once, independent of filenames, clocks and later moves.
        let mut id = [0; 16];
        getrandom::fill(&mut id).map_err(|_| "could not generate paper run ID")?;
        let mut path = output.as_os_str().to_owned();
        path.push(".bundle");
        let path = PathBuf::from(path);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path.join("writer.lock"))?;
        lock.try_lock()
            .map_err(|error| format!("could not lock the run bundle: {error}"))?;
        manifest.schema_version = SCHEMA_VERSION;
        manifest.run_id = format!("paper-{:032x}", u128::from_be_bytes(id));
        write_json(&path.join("manifest.json"), manifest)?;
        let writer = BufWriter::new(File::create_new(path.join("timeline.jsonl"))?);
        Ok(Self {
            path,
            writer,
            entries: 0,
            latest_receipt_ms: None,
            coverage: RecordingCoverage::new(manifest),
            _lock: lock,
        })
    }

    pub(crate) fn resume(path: &Path) -> BundleResult<(Self, Manifest, EngineHandle, u64)> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join("writer.lock"))
            .map_err(|error| format!("could not open the resumable run lock: {error}"))?;
        lock.try_lock()
            .map_err(|error| format!("the run bundle is already open for writing: {error}"))?;
        let manifest = read_manifest(path)?;
        if manifest.schema_version != SCHEMA_VERSION {
            return Err("this bundle predates live restart support; use recover-run".into());
        }
        let git_revision = option_env!("STRATHUB_GIT_REVISION").or(option_env!("GITHUB_SHA"));
        if manifest.engine_version != strathub_core::VERSION
            || manifest
                .git_revision
                .as_deref()
                .is_some_and(|recorded| Some(recorded) != git_revision)
        {
            return Err("resume requires the matching StratHub build; use recover-run for offline verification".into());
        }
        if read_summary(path)?.is_some() || path.join("summary.json.tmp").try_exists()? {
            return Err("the run already finalized or was interrupted during finalization".into());
        }
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .open(path.join("timeline.jsonl"))?;
        if file.metadata()?.len() != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                return Err(
                    "the last timeline record is incomplete; the bundle was left untouched".into(),
                );
            }
        }
        let recovered = replay_timeline(path, &manifest, true)?;
        if recovered.had_processing_error {
            return Err(
                "the last capture has an engine processing error; use recover-run to inspect it"
                    .into(),
            );
        }
        let writer = BufWriter::new(file);
        Ok((
            Self {
                path: path.to_path_buf(),
                writer,
                entries: recovered.entries,
                latest_receipt_ms: recovered.latest_receipt_ms,
                coverage: recovered.coverage,
                _lock: lock,
            },
            manifest,
            recovered.engine,
            recovered.total_fills,
        ))
    }

    pub(crate) fn entries(&self) -> u64 {
        self.entries
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn coverage(&self, finished_at_ms: i64) -> crate::run_audit::RecordingReport {
        self.coverage.report(Some(finished_at_ms))
    }

    pub(crate) fn record_restart(&mut self, now_ms: i64) -> BundleResult<()> {
        if self.latest_receipt_ms.is_some_and(|latest| now_ms < latest) {
            return Err(
                "host time precedes the last recorded observation; refusing to restart".into(),
            );
        }
        self.append(now_ms, Event::Restart)?;
        self.flush()
    }

    pub(crate) fn append(&mut self, received_at_ms: i64, event: Event) -> BundleResult<()> {
        let id = self.entries + 1;
        serde_json::to_writer(
            &mut self.writer,
            &Entry {
                id,
                received_at_ms,
                event,
            },
        )?;
        writeln!(self.writer)?;
        self.writer.flush()?;
        self.entries = id;
        self.coverage.observe(received_at_ms);
        self.latest_receipt_ms = self.latest_receipt_ms.max(Some(received_at_ms));
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> BundleResult<()> {
        self.writer.flush()?;
        self.writer.get_ref().sync_data()?;
        Ok(())
    }

    pub(crate) fn finish(mut self, mut summary: Summary) -> BundleResult<PathBuf> {
        self.flush()?;
        summary.timeline_entries = self.entries;
        let temporary = self.path.join("summary.json.tmp");
        write_json(&temporary, &summary)?;
        fs::rename(temporary, self.path.join("summary.json"))?;
        Ok(self.path)
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> BundleResult<()> {
    let mut writer = BufWriter::new(File::create_new(path)?);
    serde_json::to_writer_pretty(&mut writer, value)?;
    writeln!(writer)?;
    writer.flush()?;
    writer.get_ref().sync_data()?;
    Ok(())
}

pub(crate) fn read_manifest(path: &Path) -> BundleResult<Manifest> {
    let manifest: Manifest = read_json(&path.join("manifest.json"))?;
    if !matches!(manifest.schema_version, 1 | SCHEMA_VERSION) {
        return Err(format!("unsupported bundle schema {}", manifest.schema_version).into());
    }
    Ok(manifest)
}

pub(crate) fn read_summary(path: &Path) -> BundleResult<Option<Summary>> {
    let file = path.join("summary.json");
    match File::open(file) {
        Ok(file) => Ok(Some(serde_json::from_reader(BufReader::new(file))?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> BundleResult<T> {
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
}

pub(crate) fn timeline(path: &Path) -> BundleResult<impl Iterator<Item = BundleResult<Entry>>> {
    let reader = BufReader::new(File::open(path.join("timeline.jsonl"))?);
    Ok(reader
        .lines()
        .enumerate()
        .map(|(index, line)| parse_entry(&line?, index as u64 + 1)))
}

fn parse_entry(line: &str, expected: u64) -> BundleResult<Entry> {
    let entry: Entry =
        serde_json::from_str(line).map_err(|error| format!("timeline line {expected}: {error}"))?;
    if entry.id != expected {
        return Err(format!("unexpected timeline ID {} on line {expected}", entry.id).into());
    }
    Ok(entry)
}

/// Diagnostic use only. Never wait for the writer or consume a partial append.
/// Replay and recovery must continue using the strict timeline reader.
pub(crate) fn timeline_snapshot<'a>(
    path: &Path,
    partial_tail: &'a mut bool,
) -> BundleResult<impl Iterator<Item = BundleResult<Entry>> + 'a> {
    let file = File::open(path.join("timeline.jsonl"))?;
    let len = file.metadata()?.len();
    let mut reader = BufReader::new(file.take(len));
    let mut bytes = Vec::new();
    let mut next = 0;
    Ok(std::iter::from_fn(move || {
        bytes.clear();
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) => None,
            Ok(_) if !bytes.ends_with(b"\n") => {
                *partial_tail = true;
                None
            }
            Ok(_) => {
                next += 1;
                Some(
                    std::str::from_utf8(&bytes)
                        .map_err(Into::into)
                        .and_then(|line| parse_entry(line, next)),
                )
            }
            Err(err) => Some(Err(err.into())),
        }
    }))
}

pub(crate) fn inspect(path: &Path) -> BundleResult<String> {
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "manifest": read_manifest(path)?,
        "summary": read_summary(path)?,
    }))?)
}

pub(crate) fn replay(path: &Path) -> BundleResult<String> {
    let manifest = read_manifest(path)?;
    let expected = completed_summary(path)?;
    let (actual, _) = simulate(path, &manifest, &expected, true)?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "run_id": manifest.run_id,
        "git_revision": manifest.git_revision,
        "started_at_ms": manifest.started_at_ms,
        "verified": true,
        "summary": actual,
    }))?)
}

#[derive(Default, Serialize)]
struct PriorCoverage {
    refresh_events: usize,
    refreshes_with_usable_matches: usize,
    first_refresh_at_ms: Option<i64>,
    last_refresh_at_ms: Option<i64>,
    received_quotes: usize,
    usable_matches: usize,
    quota_exhausted: bool,
    credits_with_reported_cost: Option<u64>,
    refreshes_with_reported_cost: usize,
    last_reported_credits_remaining: Option<u64>,
    earliest_source_at_ms: Option<i64>,
    latest_source_at_ms: Option<i64>,
}

#[derive(Default)]
struct Calibration {
    forecasts: std::collections::BTreeMap<String, (u64, i64, f64)>,
    outcomes: std::collections::BTreeMap<String, (i64, Option<bool>)>,
}

impl Calibration {
    fn observe(
        &mut self,
        engine: &EngineHandle,
        entry: u64,
        now: i64,
        keys: &[String],
        holdout: i64,
        match_forecasts: Option<&Calibration>,
    ) {
        let eligible: Vec<String> = engine
            .active_shadow_games()
            .into_iter()
            .filter(|pair| {
                pair.sport == strathub_feeds::Sport::Nfl
                    && pair.kickoff_ms >= holdout
                    && keys.contains(&pair.event_key)
                    && match_forecasts.is_none_or(|model| {
                        model.forecasts.get(&pair.event_key).is_some_and(
                            |&(model_entry, model_clock, _)| {
                                (model_entry, model_clock) == (entry, now)
                            },
                        )
                    })
            })
            .map(|pair| pair.event_key)
            .collect();
        let forecasts = if match_forecasts.is_some() {
            engine.nfl_in_game_home_forecasts(now, &eligible)
        } else {
            engine.nfl_in_game_home_forecasts_with_sportsbook_prior(now, &eligible)
        };
        for (key, probability, input) in forecasts {
            if input <= now {
                self.forecasts
                    .entry(key)
                    .or_insert((entry, now, probability));
            }
        }
        for (key, outcome) in engine.nfl_final_game_results(now, &eligible) {
            self.outcomes.entry(key).or_insert((now, outcome));
        }
    }
}

fn prior_calibration(
    with_prior: &Calibration,
    baseline: &Calibration,
    holdout_start_ms: Option<i64>,
) -> serde_json::Value {
    let mut rows = Vec::new();
    let (mut model_brier, mut baseline_brier) = (0.0, 0.0);
    for (game, (completed, outcome)) in &with_prior.outcomes {
        let Some(outcome) = outcome else {
            continue;
        };
        let (Some(&(entry, decision, model)), Some(&(baseline_entry, baseline_decision, score))) =
            (with_prior.forecasts.get(game), baseline.forecasts.get(game))
        else {
            continue;
        };
        if (entry, decision) != (baseline_entry, baseline_decision) || decision >= *completed {
            continue;
        }
        model_brier += (model - f64::from(*outcome)).powi(2);
        baseline_brier += (score - f64::from(*outcome)).powi(2);
        rows.push(serde_json::json!({
            "event_key": game, "decision_at_ms": decision, "timeline_entry": entry,
            "completed_at_ms": completed, "home_won": outcome,
            "sportsbook_prior": model, "scoreboard_only": score,
        }));
    }
    let n = rows.len();
    serde_json::json!({
        "holdout_start_ms": holdout_start_ms,
        "selection": "first_prior_backed_fresh_in_game_forecast_matched_by_timeline_entry",
        "completed_games_without_prior_backed_forecast": with_prior.outcomes.keys()
            .filter(|game| !with_prior.forecasts.contains_key(*game)).count(),
        "completed_games_observed": with_prior.outcomes.len(),
        "paired_completed_games": n,
        "unscored_completed_games": with_prior.outcomes.len() - n,
        "sportsbook_prior_brier": (n > 0).then_some(model_brier / n as f64),
        "scoreboard_only_brier": (n > 0).then_some(baseline_brier / n as f64),
        "rows": rows,
    })
}

pub(crate) fn compare_signals(path: &Path, holdout_start_ms: Option<i64>) -> BundleResult<String> {
    let manifest = read_manifest(path)?;
    let expected = completed_summary(path)?;
    let holdout = holdout_start_ms.unwrap_or(manifest.started_at_ms);
    let mut with_calibration = Calibration::default();
    let mut base_calibration = Calibration::default();
    let recorded = replay_observed(
        path,
        &manifest,
        ReplayMode::Verify,
        |engine, id, clock, keys| with_calibration.observe(engine, id, clock, keys, holdout, None),
    )?;
    let with_prior = recorded.final_summary(&expected)?;
    if with_prior != expected {
        return Err("replay summary differs from recording".into());
    }
    if !manifest.sportsbook_prior || recorded.prior_coverage.usable_matches == 0 {
        let reason = if manifest.sportsbook_prior {
            "no_usable_sportsbook_matches"
        } else {
            "sportsbook_prior_not_recorded"
        };
        return Ok(serde_json::to_string_pretty(&serde_json::json!({
            "run_id": manifest.run_id,
            "status": "insufficient_data",
            "reason": reason,
            "matched_bookmaker_quotes": recorded.prior_coverage.usable_matches,
            "sportsbook_coverage": recorded.prior_coverage,
            "calibration": prior_calibration(&with_calibration, &base_calibration, Some(holdout)),
            "holdout_economics": null,
            "delta_mark_to_market_pnl_usd": null,
        }))?);
    }
    let baseline = replay_observed(
        path,
        &manifest,
        ReplayMode::WithoutSportsbook,
        |engine, id, clock, keys| {
            base_calibration.observe(engine, id, clock, keys, holdout, Some(&with_calibration))
        },
    )?
    .final_summary(&expected)?;
    let calibration = prior_calibration(&with_calibration, &base_calibration, Some(holdout));
    let paired_games = calibration["paired_completed_games"]
        .as_u64()
        .unwrap_or_default();
    let delta = with_prior.total_pnl_usd - baseline.total_pnl_usd;
    let economics = if expected.status != "completed" {
        serde_json::json!({"status": "insufficient_data", "reason": "session_did_not_complete"})
    } else if holdout > manifest.started_at_ms {
        serde_json::json!({"status": "insufficient_data", "reason": "bundle_includes_pre_holdout_execution"})
    } else if paired_games == 0 {
        serde_json::json!({"status": "insufficient_data", "reason": "no_paired_completed_games"})
    } else {
        serde_json::json!({
            "status": "reported",
            "scope": "entire_holdout_session_mark_to_market",
            "delta_mark_to_market_pnl_usd": delta,
        })
    };
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "run_id": manifest.run_id,
        "matched_bookmaker_quotes": recorded.prior_coverage.usable_matches,
        "sportsbook_coverage": recorded.prior_coverage,
        "status": if paired_games > 0 { "comparison_available" } else { "insufficient_data" },
        "calibration": calibration,
        "holdout_economics": economics,
        "delta_mark_to_market_pnl_usd": delta,
        "delta_scope": "entire_session",
        "sportsbook_prior": with_prior,
        "scoreboard_only": baseline,
    }))?)
}

fn completed_summary(path: &Path) -> BundleResult<Summary> {
    let expected = read_summary(path)?.ok_or("bundle is incomplete: summary.json is missing")?;
    if expected.dashboard_controls_changed {
        return Err(
            "dashboard controls changed during the recording; deterministic replay is unavailable"
                .into(),
        );
    }
    Ok(expected)
}

/// Reprice a fixed input timeline, including the original discovery choices
/// and venue results. The alternative run cannot invent missing settlements.
pub(crate) fn compare_quote_history(path: &Path) -> BundleResult<String> {
    let _lock = stopped_recording(path)?;
    let (mut manifest, recorded, summary) = verified_recovery(path)?;
    if recorded.had_processing_error {
        return Err("cannot compare a capture with processing errors".into());
    }
    let Markets::Sports {
        isolate_quote_history,
        mean_reversion,
        fair_value,
        ..
    } = &mut manifest.markets
    else {
        return Err("quote history comparison requires a sports capture".into());
    };
    if !mean_reversion.unwrap_or(!*fair_value) {
        return Err("mean reversion was not enabled".into());
    }
    let original = *isolate_quote_history;
    *isolate_quote_history = !original;
    let alternative = replay_observed(
        path,
        &manifest,
        ReplayMode::CompareQuoteHistory,
        |_, _, _, _| {},
    )?;
    if let Some(summary) = &summary {
        alternative.final_summary(summary)?;
    }
    let metrics = |run: &RecoveredRun| {
        let snapshot = run.engine.snapshot();
        serde_json::json!({
            "fills": run.total_fills,
            "net_pnl_usd": snapshot.total_pnl_usd,
            "realized_pnl_usd": snapshot.realized_pnl_usd,
            "unrealized_pnl_usd": snapshot.unrealized_pnl_usd,
            "fees_usd": snapshot.total_fees_usd,
            "open_positions": snapshot.positions.iter().filter(|p| p.quantity > 1e-9).count(),
            "exposure_usd": snapshot.total_exposure_usd,
        })
    };
    let (legacy, isolated) = if original {
        (&alternative, &recorded)
    } else {
        (&recorded, &alternative)
    };
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1, "run_id": manifest.run_id, "recorded_quote_isolation": original,
        "verified_through_entry": recorded.entries, "final_summary_present": summary.is_some(),
        "scope": "fixed_recorded_subscriptions_and_marks", "legacy": metrics(legacy),
        "isolated": metrics(isolated),
        "delta_mark_to_market_pnl_usd": isolated.engine.total_pnl_usd() - legacy.engine.total_pnl_usd()
    }))?)
}

fn simulate(
    path: &Path,
    manifest: &Manifest,
    expected: &Summary,
    verify_recorded: bool,
) -> BundleResult<(Summary, usize)> {
    let recovered = replay_timeline(path, manifest, verify_recorded)?;
    let actual = recovered.final_summary(expected)?;
    if verify_recorded && &actual != expected {
        return Err("replay summary differs from recording".into());
    }
    Ok((actual, recovered.observations))
}

struct RecoveredRun {
    engine: EngineHandle,
    entries: u64,
    total_fills: u64,
    observations: usize,
    prior_coverage: PriorCoverage,
    had_processing_error: bool,
    latest_receipt_ms: Option<i64>,
    coverage: RecordingCoverage,
    nfl_experiment: nfl_prior::Trace,
}

impl RecoveredRun {
    fn final_summary(&self, expected: &Summary) -> BundleResult<Summary> {
        self.engine
            .finish_shadow_session_at(&expected.status, expected.finished_at_ms);
        Summary::from_engine(&self.engine, false, self.entries, self.total_fills)
    }
}

pub(crate) fn stopped_recording(path: &Path) -> BundleResult<File> {
    let lock = File::open(path.join("writer.lock"))?;
    lock.try_lock_shared()
        .map_err(|_| "the recorder is still active or its lock is unavailable")?;
    Ok(lock)
}

fn verified_recovery(path: &Path) -> BundleResult<(Manifest, RecoveredRun, Option<Summary>)> {
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?;
    if summary
        .as_ref()
        .is_some_and(|summary| summary.dashboard_controls_changed)
    {
        return Err(
            "dashboard controls changed during the recording; state cannot be reconstructed".into(),
        );
    }
    let recovered = replay_timeline(path, &manifest, true)?;
    if let Some(expected) = &summary {
        if &recovered.final_summary(expected)? != expected {
            return Err("replay summary differs from recording".into());
        }
    }
    Ok((manifest, recovered, summary))
}

pub(crate) fn recover_run(path: &Path) -> BundleResult<String> {
    let (manifest, recovered, summary) = verified_recovery(path)?;
    let snapshot = recovered.engine.snapshot();
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "recovery_mode": "offline",
        "automatic_routing_resume": false,
        "final_summary_present": summary.is_some(),
        "verified_through_entry": recovered.entries,
        "last_received_at_ms": recovered.latest_receipt_ms,
        "recording_coverage": recovered.coverage.report(summary.as_ref().map(|s| s.finished_at_ms)),
        "processing_error_recorded": recovered.had_processing_error,
        "market_events": snapshot.events_processed,
        "fills": recovered.total_fills,
        "cash_usd": snapshot.cash_usd,
        "total_pnl_usd": snapshot.total_pnl_usd,
        "realized_pnl_usd": snapshot.realized_pnl_usd,
        "unrealized_pnl_usd": snapshot.unrealized_pnl_usd,
        "exposure_usd": snapshot.total_exposure_usd,
        "fees_usd": snapshot.total_fees_usd,
        "positions": snapshot.positions,
    }))?)
}

pub(crate) fn replay_with_game_updates(
    path: &Path,
    manifest: &Manifest,
    observe: impl FnMut(&EngineHandle, u64, i64, &[String]),
) -> BundleResult<Vec<strathub_core::Position>> {
    let expected = completed_summary(path)?;
    if expected.status != "completed" {
        return Err(format!("bundle session ended with status {:?}", expected.status).into());
    }
    let run = replay_observed(path, manifest, ReplayMode::Verify, observe)?;
    if run.had_processing_error || run.final_summary(&expected)? != expected {
        return Err("bundle has processing errors or differs from recorded accounting".into());
    }
    Ok(run.engine.snapshot().positions)
}

fn replay_timeline(
    path: &Path,
    manifest: &Manifest,
    verify_recorded: bool,
) -> BundleResult<RecoveredRun> {
    let mode = if verify_recorded {
        ReplayMode::Verify
    } else {
        ReplayMode::WithoutSportsbook
    };
    replay_observed(path, manifest, mode, |_, _, _, _| {})
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplayMode {
    Verify,
    WithoutSportsbook,
    CompareQuoteHistory,
    NflScoreClock,
    NflPregameMidpoint,
}

fn replay_observed(
    path: &Path,
    manifest: &Manifest,
    mode: ReplayMode,
    mut observe: impl FnMut(&EngineHandle, u64, i64, &[String]),
) -> BundleResult<RecoveredRun> {
    let verify_recorded = mode == ReplayMode::Verify;
    let engine = manifest.engine()?;
    let mut entries = 0;
    let mut total_fills = 0;
    let mut observations = 0;
    let mut prior_coverage = PriorCoverage::default();
    let mut nfl_experiment = nfl_prior::Trace::default();
    let mut books =
        (mode == ReplayMode::NflPregameMidpoint).then(|| nfl_prior::PregameBooks::new(manifest));
    let mut had_processing_error = false;
    let mut latest_receipt_ms = None;
    let mut coverage = RecordingCoverage::new(manifest);
    for line in timeline(path)? {
        let entry = line?;
        if let Some((pair, quote)) = books.as_mut().and_then(|b| b.observe(&entry)) {
            engine.apply_replay_midpoint(pair, quote);
        }
        let Entry {
            id,
            received_at_ms,
            event,
        } = entry;
        entries = id;
        coverage.observe(received_at_ms);
        latest_receipt_ms = latest_receipt_ms.max(Some(received_at_ms));
        match event {
            Event::Market {
                event,
                fills,
                execution_reports,
                pnl_usd,
                processing_error,
                ..
            } => {
                let actual = apply_market(&engine, event, received_at_ms);
                if matches!(
                    mode,
                    ReplayMode::NflScoreClock | ReplayMode::NflPregameMidpoint
                ) {
                    nfl_experiment.record(id, received_at_ms, &actual);
                }
                had_processing_error |= actual.error.is_some();
                let different_routes = execution_reports.is_some_and(|expected| {
                    expected.len() != actual.execution_reports.len()
                        || expected.into_iter().zip(&actual.execution_reports).any(
                            |(mut expected, actual)| {
                                // CPU timing is diagnostic; routing decisions use the receipt clock.
                                expected.latency_ms = actual.latency_ms;
                                &expected != actual
                            },
                        )
                });
                if verify_recorded
                    && (actual.fills != fills
                        || actual.error != processing_error
                        || engine.total_pnl_usd() != pnl_usd
                        || different_routes)
                {
                    return Err(format!("replay mismatch at timeline entry {id}").into());
                }
                if !verify_recorded {
                    if let Some(error) = actual.error {
                        return Err(
                            format!("baseline processing error at entry {id}: {error}").into()
                        );
                    }
                }
                total_fills += actual.fills.len() as u64;
            }
            Event::GameStates { keys, states } => {
                engine.update_game_states(&keys, &states);
                observe(&engine, id, received_at_ms, &keys);
            }
            Event::Sportsbook { quotes, quota } => {
                if let Some(quota) = quota {
                    if let Some(cost) = quota.cost {
                        prior_coverage.credits_with_reported_cost = Some(
                            prior_coverage
                                .credits_with_reported_cost
                                .unwrap_or(0)
                                .saturating_add(cost),
                        );
                        prior_coverage.refreshes_with_reported_cost += 1;
                    }
                    if quota.remaining.is_some() {
                        prior_coverage.last_reported_credits_remaining = quota.remaining;
                    }
                }
                observations += quotes.len();
                prior_coverage.refresh_events += 1;
                prior_coverage
                    .first_refresh_at_ms
                    .get_or_insert(received_at_ms);
                prior_coverage.last_refresh_at_ms = Some(received_at_ms);
                prior_coverage.received_quotes += quotes.len();
                for quote in &quotes {
                    prior_coverage.earliest_source_at_ms = prior_coverage
                        .earliest_source_at_ms
                        .min(Some(quote.source_at_ms))
                        .or(Some(quote.source_at_ms));
                    prior_coverage.latest_source_at_ms = prior_coverage
                        .latest_source_at_ms
                        .max(Some(quote.source_at_ms));
                }
                if matches!(mode, ReplayMode::Verify | ReplayMode::CompareQuoteHistory) {
                    engine.update_sportsbook_quotes(&quotes);
                    let matches = engine.usable_sportsbook_matches_at(received_at_ms);
                    prior_coverage.usable_matches += matches;
                    prior_coverage.refreshes_with_usable_matches += usize::from(matches > 0);
                }
            }
            Event::SportsbookQuotaExhausted => {
                prior_coverage.quota_exhausted = true;
                engine.stop_sportsbook_for_quota();
            }
            Event::Gap { source } if source == POLYMARKET_RESET => {
                engine.invalidate_shadow_venue(strathub_core::Venue::Polymarket, received_at_ms);
            }
            Event::Gap { .. } | Event::CollegeDiscovery { .. } => {}
            Event::Control { control } => {
                // Rejected requests were journaled before applying, too.
                let _ = engine.apply_shadow_control(control, received_at_ms);
            }
            Event::Restart => engine.prepare_shadow_restart(received_at_ms),
            Event::MarketsUpdated { pairs } => engine.replace_shadow_games(pairs),
            Event::FeedHealth => engine.check_shadow_feed_health_at(received_at_ms),
            Event::Activity { .. } => {}
            Event::Exit { sample } => {
                let actual = engine.sample_shadow_exit_at(received_at_ms);
                if verify_recorded && actual.as_ref() != Some(&sample) {
                    return Err(format!("exit replay mismatch at timeline entry {id}").into());
                }
            }
        }
    }
    Ok(RecoveredRun {
        engine,
        coverage,
        nfl_experiment,
        entries,
        total_fills,
        observations,
        prior_coverage,
        had_processing_error,
        latest_receipt_ms,
    })
}

pub(crate) struct MarketResult {
    pub fills: Vec<Fill>,
    pub execution_reports: Vec<ExecutionReport>,
    pub error: Option<String>,
}

pub(crate) fn apply_market(
    engine: &EngineHandle,
    event: FeedEvent,
    received_at_ms: i64,
) -> MarketResult {
    match engine.process_feed_event_with_reports_at(event, received_at_ms) {
        Ok((fills, execution_reports)) => MarketResult {
            fills,
            execution_reports,
            error: None,
        },
        Err(error) => MarketResult {
            fills: Vec::new(),
            execution_reports: Vec::new(),
            error: Some(error.to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{OrderBook, Outcome, Price, PriceLevel, Venue};

    #[test]
    fn explicit_sports_strategy_selection_reconstructs_both_strategies() -> BundleResult<()> {
        let markets: Markets = serde_json::from_value(serde_json::json!({
            "type": "sports",
            "pairs": [],
            "fair_value": true,
            "paper_fills": true,
            "mean_reversion": true
        }))?;
        let summary = markets.engine(EngineConfig::default())?.strategies();
        assert_eq!(summary.len(), 2);
        assert!(summary.iter().all(|strategy| strategy.enabled));
        assert_eq!(summary[0].id, "mean_reversion_mm");
        assert_eq!(summary[1].id, "nfl_fair_value");
        Ok(())
    }

    #[test]
    fn replays_in_game_entry_exit_and_reentry() -> BundleResult<()> {
        use serde_json::json;
        use strathub_core::OrderSide;

        let kickoff = 1_000_000;
        let mut manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            run_id: String::new(),
            engine_version: strathub_core::VERSION.to_string(),
            git_revision: None,
            started_at_ms: kickoff - 1_000,
            duration_ms: 60_000,
            initial_cash_usd: 1_000.0,
            max_exposure_usd: 500.0,
            max_drawdown_pct: 0.25,
            risk_limits: Some(RiskLimits::default()),
            delay_ms: 250,
            shared_execution_depth: true,
            max_quote_age_ms: 5_000,
            slippage_bps: 50.0,
            kalshi_poll_interval_ms: 1_000,
            polymarket_depth_sample_ms: None,
            sportsbook_prior: true,
            markets: serde_json::from_value(json!({
                "type": "sports",
                "pairs": [{
                    "event_key": "fixture", "away_team": "NYJ", "home_team": "BUF",
                    "kickoff_ms": kickoff, "kalshi_market_id": "kalshi",
                    "kalshi_yes_team": "BUF", "polymarket_market_id": "poly",
                    "polymarket_yes_token_id": "yes", "polymarket_no_token_id": "no"
                }],
                "fair_value": false, "paper_fills": false,
                "mean_reversion": false, "in_game": true
            }))?,
        };
        let temp = std::env::temp_dir().join(format!(
            "strathub-in-game-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let engine = manifest.engine()?;
        let mut writer = BundleWriter::create(&temp.join("in-game.ndjson.gz"), &mut manifest)?;
        let quotes = vec![SportsbookQuote {
            bookmaker: "draftkings".into(),
            event_id: "fixture".into(),
            kickoff_ms: kickoff,
            away_team: "NYJ".into(),
            home_team: "BUF".into(),
            source_at_ms: kickoff - 1_000,
            received_at_ms: kickoff - 1_000,
            home_probability: 0.72,
        }];
        engine.update_sportsbook_quotes(&quotes);
        writer.append(
            kickoff - 1_000,
            Event::Sportsbook {
                quotes,
                quota: None,
            },
        )?;

        let mut sides = Vec::new();
        for (offset, status, score, bid, ask) in [
            (-900, "scheduled", 0, 0.55, 0.58),
            (0, "in_progress", 0, 0.55, 0.58),
            (1_000, "in_progress", 0, 0.65, 0.67),
            (2_000, "in_progress", 7, 0.62, 0.65),
            (3_000, "in_progress", 7, 0.35, 0.38),
            (4_000, "in_progress", 7, 0.44, 0.46),
        ] {
            let now = kickoff + offset;
            if offset == 4_000 {
                // With the prior still applied, this bid would not qualify for a sale.
                writer.append(now, Event::SportsbookQuotaExhausted)?;
                engine.stop_sportsbook_for_quota();
            }
            let keys = vec!["fixture".into()];
            let states = vec![serde_json::from_value(json!({
                "provider_id": "fixture", "scheduled_start_ms": kickoff,
                "observed_at_ms": now, "away_team": "NYJ", "home_team": "BUF",
                "status": status, "period": 1, "clock_seconds": 900,
                "away_score": score, "home_score": 0
            }))?];
            engine.update_game_states(&keys, &states);
            writer.append(now, Event::GameStates { keys, states })?;
            for received_at_ms in [now, now + 249, now + 250] {
                let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
                    Venue::Kalshi,
                    "kalshi",
                    Outcome::Yes,
                    received_at_ms,
                    vec![PriceLevel::new(Price::new(bid)?, 20.0)?],
                    vec![PriceLevel::new(Price::new(ask)?, 20.0)?],
                )?);
                let result = apply_market(&engine, event.clone(), received_at_ms);
                assert!(result.error.is_none());
                for fill in &result.fills {
                    assert_eq!(fill.strategy_id, "nfl_in_game");
                    assert_eq!(received_at_ms, now + 250);
                    assert_eq!(fill.outcome, Outcome::Yes);
                    sides.push(fill.side);
                }
                writer.append(
                    received_at_ms,
                    Event::Market {
                        event,
                        source_at_ms: received_at_ms,
                        fills: result.fills,
                        execution_reports: Some(result.execution_reports),
                        pnl_usd: engine.total_pnl_usd(),
                        processing_error: result.error,
                    },
                )?;
            }
        }
        assert_eq!(
            sides,
            [
                OrderSide::Buy,
                OrderSide::Sell,
                OrderSide::Buy,
                OrderSide::Sell
            ]
        );
        engine.finish_shadow_session_at("completed", kickoff + 5_000);
        let path = writer.finish(Summary::from_engine(&engine, false, 0, sides.len() as u64)?)?;
        let position_exit: serde_json::Value = serde_json::from_str(
            &crate::position_exit_compare::compare(&path, "nfl_in_game", 0.10)?,
        )?;
        assert_eq!(position_exit["exits"].as_array().unwrap().len(), 1);
        assert_eq!(position_exit["counterfactual"]["open_contracts"], 0.0);
        assert_eq!(
            position_exit["later_fills_suppressed_for_exited_positions"],
            3
        );
        let comparison: serde_json::Value =
            serde_json::from_str(&nfl_prior::compare(&path, None)?)?;
        assert_eq!(comparison["matched_games"], 1);
        assert_eq!(comparison["scored_games"], 0);
        let game = &comparison["games"][0];
        assert_eq!(game["pregame_midpoint"]["received_at_ms"], kickoff - 650);
        assert_eq!(game["score_clock_home_probability"], 0.5);
        assert!((game["midpoint_home_probability"].as_f64().unwrap() - 0.565).abs() < 1e-12);
        assert!(comparison["holdout_delta_closed_pnl_usd"].is_null());
        let late: serde_json::Value =
            serde_json::from_str(&nfl_prior::compare(&path, Some(kickoff + 1))?)?;
        assert_eq!(late["matched_games"], 0);
        assert!(late["session_delta_marked_pnl_usd"].is_null());
        replay(&path)?;
        fs::remove_dir_all(temp)?;
        Ok(())
    }
    #[test]
    fn replays_fills_and_rejects_a_truncated_timeline() -> BundleResult<()> {
        let now = 1_000_000;
        let mut manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            run_id: String::new(),
            engine_version: strathub_core::VERSION.to_string(),
            git_revision: None,
            started_at_ms: now,
            duration_ms: 60_000,
            initial_cash_usd: 10_000.0,
            max_exposure_usd: 5_000.0,
            max_drawdown_pct: 0.25,
            risk_limits: Some(RiskLimits::default()),
            delay_ms: 250,
            shared_execution_depth: true,
            max_quote_age_ms: 5_000,
            slippage_bps: 50.0,
            kalshi_poll_interval_ms: 1_000,
            polymarket_depth_sample_ms: None,
            sportsbook_prior: false,
            markets: Markets::Manual {
                kalshi: "kalshi-game".into(),
                polymarket: "poly-game".into(),
                yes_token: "yes".into(),
                no_token: "no".into(),
            },
        };
        let temp = std::env::temp_dir().join(format!(
            "strathub-bundle-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let engine = manifest.engine()?;
        let mut writer = BundleWriter::create(&temp.join("test.ndjson.gz"), &mut manifest)?;
        let mut fill_count = 0;
        for (venue, market, bid, ask) in [
            (Venue::Kalshi, "kalshi-game", 0.20, 0.22),
            (Venue::Polymarket, "poly-game", 0.70, 0.72),
        ] {
            let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
                venue,
                market,
                Outcome::Yes,
                now,
                vec![PriceLevel::new(Price::new(bid)?, 20.0)?],
                vec![PriceLevel::new(Price::new(ask)?, 20.0)?],
            )?);
            let result = apply_market(&engine, event.clone(), now);
            fill_count += result.fills.len() as u64;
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
        assert!(fill_count > 0);
        // The writer remains unfinalized, as it would after a process interruption.
        let recovered: serde_json::Value = serde_json::from_str(&recover_run(&writer.path)?)?;
        assert_eq!(recovered["fills"], fill_count);
        assert_eq!(recovered["market_events"], 2);
        assert_eq!(recovered["final_summary_present"], false);
        assert_eq!(recovered["automatic_routing_resume"], false);
        assert!(recovered["positions"]
            .as_array()
            .is_some_and(|positions| !positions.is_empty()));

        let exit = engine.sample_shadow_exit_at(now + 100).unwrap();
        writer.append(now + 100, Event::Exit { sample: exit })?;
        engine.finish_shadow_session_at("completed", now + 200);
        let path = writer.finish(Summary::from_engine(&engine, false, 0, fill_count)?)?;
        let verified: serde_json::Value = serde_json::from_str(&replay(&path)?)?;
        assert_eq!(verified["verified"], true);
        let audit: serde_json::Value = serde_json::from_str(&crate::run_audit::audit(&path)?)?;
        assert_eq!(audit["activity"], "order_attempts_recorded");
        assert_eq!(audit["reconstructed_account"]["fills"], fill_count);
        assert_eq!(audit["quotes_by_venue"]["kalshi"]["quotes"], 1);

        let metrics: serde_json::Value = serde_json::from_str(&analytics(&path)?)?;
        assert_eq!(metrics["replay_verified"], true);
        assert_eq!(metrics["execution"]["attempt_coverage_complete"], true);
        assert_eq!(
            metrics["execution"]["recorded_counts"]["orders_with_fills"],
            fill_count
        );
        assert!(metrics["risk"]["deployed_usd"].as_f64().unwrap() > 0.0);
        assert!(
            metrics["risk"]["unmapped_event_exposure_usd"]
                .as_f64()
                .unwrap()
                > 0.0
        );
        let performance = &metrics["performance"];
        let net = performance["net_pnl_usd"].as_f64().unwrap();
        let gross = performance["gross_pnl_usd"].as_f64().unwrap();
        let fees = performance["fees_usd"].as_f64().unwrap();
        assert!((gross - fees - net).abs() < 1e-9);

        let comparison = serde_json::to_value(crate::exit_compare::compare(&path, 0.0, 0)?)?;
        assert_eq!(comparison["policies"].as_array().unwrap().len(), 3);
        assert_eq!(comparison["policies"][0]["policy"]["kind"], "hold");
        assert_eq!(
            comparison["policies"][1]["policy"]["kind"],
            "edge_triggered"
        );
        assert_eq!(comparison["policies"][2]["policy"]["kind"], "cutoff");
        assert_eq!(comparison["schema_version"], 1);
        assert_eq!(comparison["policies"][0]["closed_contracts"], 0.0);
        assert!(
            comparison["policies"][2]["closed_contracts"]
                .as_f64()
                .unwrap()
                > 0.0
        );
        assert!(
            comparison["policies"][2]["net_exit_proceeds_usd"]
                .as_f64()
                .unwrap()
                > 0.0
        );

        let timeline = path.join("timeline.jsonl");
        let text = fs::read_to_string(&timeline)?;
        let first = text.lines().next().unwrap();
        fs::write(timeline, first)?;
        let error = replay(&path).unwrap_err();
        fs::remove_dir_all(temp)?;
        assert!(error.to_string().contains("summary differs"));
        Ok(())
    }

    #[test]
    fn legacy_bundle_without_risk_limits_keeps_the_new_overlay_disabled() -> BundleResult<()> {
        let value = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "run_id": "legacy-run",
            "engine_version": strathub_core::VERSION,
            "git_revision": null,
            "started_at_ms": 1_000_000,
            "duration_ms": 60_000,
            "initial_cash_usd": 10_000.0,
            "max_exposure_usd": 5_000.0,
            "max_drawdown_pct": 0.25,
            "delay_ms": 250,
            "max_quote_age_ms": 5_000,
            "slippage_bps": 50.0,
            "kalshi_poll_interval_ms": 1_000,
            "markets": {
                "type": "manual",
                "kalshi": "kalshi-game",
                "polymarket": "poly-game",
                "yes_token": "yes",
                "no_token": "no"
            }
        });
        let manifest: Manifest = serde_json::from_value(value)?;
        assert!(manifest.risk_limits.is_none());
        let engine = manifest.engine()?;
        let check = engine
            .demo_readiness()
            .checks
            .into_iter()
            .find(|check| check.name == "risk_limits_valid")
            .expect("risk limit readiness check");
        assert!(!check.passed);
        assert!(check.detail.contains("disabled"));
        Ok(())
    }

    #[test]
    fn scores_only_paired_forecasts_recorded_before_the_outcome() {
        let mut model = Calibration::default();
        let mut baseline = Calibration::default();
        for key in [
            "paired",
            "different_entry",
            "after_final",
            "missing_baseline",
        ] {
            model.outcomes.insert(key.into(), (100, Some(true)));
        }
        model.forecasts.insert("paired".into(), (12, 90, 0.75));
        baseline.forecasts.insert("paired".into(), (12, 90, 0.5));
        model
            .forecasts
            .insert("different_entry".into(), (12, 90, 0.9));
        baseline
            .forecasts
            .insert("different_entry".into(), (13, 90, 0.1));
        model.forecasts.insert("after_final".into(), (18, 101, 0.9));
        baseline
            .forecasts
            .insert("after_final".into(), (18, 101, 0.5));
        let report = prior_calibration(&model, &baseline, Some(0));
        assert_eq!(report["paired_completed_games"], 1);
        assert_eq!(report["unscored_completed_games"], 3);
        assert_eq!(report["completed_games_without_prior_backed_forecast"], 1);
        assert_eq!(report["sportsbook_prior_brier"], 0.0625);
        assert_eq!(report["scoreboard_only_brier"], 0.25);
    }

    #[test]
    fn compares_sportsbook_and_scoreboard_on_the_same_inputs() -> BundleResult<()> {
        let now = 1_000_000;
        let kickoff = now + 60_000;
        let pair = serde_json::from_value::<SportsMarketPair>(serde_json::json!({
            "event_key": "fixture",
            "away_team": "NYJ",
            "home_team": "BUF",
            "kickoff_ms": kickoff,
            "kalshi_market_id": "kalshi",
            "kalshi_yes_team": "BUF",
            "polymarket_market_id": "poly",
            "polymarket_yes_token_id": "yes",
            "polymarket_no_token_id": "no"
        }))?;
        let mut unbacked_pair = pair.clone();
        unbacked_pair.event_key = "no-prior".into();
        unbacked_pair.home_team = "KC".into();
        unbacked_pair.away_team = "NE".into();
        unbacked_pair.kalshi_yes_team = "KC".into();
        unbacked_pair.kalshi_market_id = "kalshi-no-prior".into();
        unbacked_pair.polymarket = None;
        let mut manifest = Manifest {
            schema_version: SCHEMA_VERSION,
            run_id: String::new(),
            engine_version: strathub_core::VERSION.to_string(),
            git_revision: None,
            started_at_ms: now,
            duration_ms: 120_000,
            initial_cash_usd: 1_000.0,
            max_exposure_usd: 500.0,
            max_drawdown_pct: 0.25,
            risk_limits: None,
            delay_ms: 0,
            shared_execution_depth: true,
            max_quote_age_ms: 5_000,
            slippage_bps: 0.0,
            kalshi_poll_interval_ms: 1_000,
            polymarket_depth_sample_ms: None,
            sportsbook_prior: true,
            markets: serde_json::from_value(serde_json::json!({
                "type": "sports",
                "pairs": [pair, unbacked_pair],
                "fair_value": true,
                "in_game": true,
                "paper_fills": true,
                "nfl_require_pregame_prior": true
            }))?,
        };
        let temp = std::env::temp_dir().join(format!(
            "strathub-sportsbook-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let engine = manifest.engine()?;
        let mut writer = BundleWriter::create(&temp.join("sportsbook.ndjson.gz"), &mut manifest)?;
        let keys = vec!["fixture".into()];
        let states = vec![serde_json::from_value(serde_json::json!({
            "provider_id": "fixture",
            "scheduled_start_ms": kickoff,
            "observed_at_ms": now,
            "away_team": "NYJ",
            "home_team": "BUF",
            "status": "scheduled"
        }))?];
        engine.update_game_states(&keys, &states);
        writer.append(now, Event::GameStates { keys, states })?;
        let quotes = vec![SportsbookQuote {
            bookmaker: "draftkings".into(),
            event_id: "fixture".into(),
            kickoff_ms: kickoff,
            away_team: "NYJ".into(),
            home_team: "BUF".into(),
            source_at_ms: now - 1,
            received_at_ms: now,
            home_probability: 0.72,
        }];
        engine.update_sportsbook_quotes(&quotes);
        writer.append(
            now,
            Event::Sportsbook {
                quotes,
                quota: None,
            },
        )?;
        let mut fills = 0;
        for received_at_ms in [now + 1, now + 2] {
            let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
                Venue::Kalshi,
                "kalshi",
                Outcome::Yes,
                received_at_ms,
                vec![PriceLevel::new(Price::new(0.44)?, 20.0)?],
                vec![PriceLevel::new(Price::new(0.60)?, 20.0)?],
            )?);
            let result = apply_market(&engine, event.clone(), received_at_ms);
            fills += result.fills.len() as u64;
            writer.append(
                received_at_ms,
                Event::Market {
                    event,
                    source_at_ms: received_at_ms,
                    fills: result.fills,
                    execution_reports: Some(result.execution_reports),
                    pnl_usd: engine.total_pnl_usd(),
                    processing_error: result.error,
                },
            )?;
        }
        for (observed, status) in [(kickoff + 1_000, "in_progress"), (kickoff + 2_000, "final")] {
            let keys = vec!["fixture".into(), "no-prior".into()];
            let game = |id, away, home| {
                serde_json::from_value(serde_json::json!({
                    "provider_id": id,
                    "scheduled_start_ms": kickoff,
                    "observed_at_ms": observed,
                    "away_team": away,
                    "home_team": home,
                    "status": status,
                    "period": 1,
                    "clock_seconds": 899,
                    "home_score": 7,
                    "away_score": 0,
                }))
            };
            let states = vec![
                game("fixture", "NYJ", "BUF")?,
                game("no-prior", "NE", "KC")?,
            ];
            engine.update_game_states(&keys, &states);
            writer.append(observed, Event::GameStates { keys, states })?;
        }
        engine.finish_shadow_session_at("completed", kickoff + 3_000);
        let path = writer.finish(Summary::from_engine(&engine, false, 0, fills)?)?;
        let comparison: serde_json::Value = serde_json::from_str(&compare_signals(&path, None)?)?;
        let mid_session: serde_json::Value =
            serde_json::from_str(&compare_signals(&path, Some(manifest.started_at_ms + 1))?)?;
        assert_eq!(
            mid_session["holdout_economics"]["reason"],
            "bundle_includes_pre_holdout_execution"
        );
        assert_eq!(mid_session["delta_scope"], "entire_session");
        assert_eq!(
            comparison["sportsbook_coverage"]["refreshes_with_usable_matches"],
            1
        );
        let no_midpoint: serde_json::Value =
            serde_json::from_str(&nfl_prior::compare(&path, None)?)?;
        assert_eq!(no_midpoint["matched_games"], 0);
        assert_eq!(no_midpoint["score_clock"], no_midpoint["with_midpoint"]);
        assert_eq!(no_midpoint["score_clock"]["fills"], 0);
        assert!(no_midpoint["games"]
            .as_array()
            .unwrap()
            .iter()
            .all(|game| game["pregame_midpoint"].is_null()));
        fs::remove_dir_all(temp)?;
        assert_eq!(comparison["sportsbook_prior"]["fills"], 1);
        assert_eq!(comparison["scoreboard_only"]["fills"], 0);
        let calibration = &comparison["calibration"];
        assert_eq!(calibration["completed_games_observed"], 2);
        assert_eq!(
            calibration["completed_games_without_prior_backed_forecast"],
            1
        );
        assert_eq!(calibration["paired_completed_games"], 1);
        assert_eq!(calibration["rows"][0]["event_key"], "fixture");
        assert!(
            calibration["rows"][0]["sportsbook_prior"].as_f64().unwrap()
                > calibration["rows"][0]["scoreboard_only"].as_f64().unwrap()
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "shadow_restart_tests.rs"]
mod restart_tests;

#[cfg(test)]
#[path = "shadow_48h_tests.rs"]
mod unattended_tests;
