use strathub_feeds::game_state::{EspnScoreboard, GameStateProvider, Sport};
use strathub_feeds::sportsbook::{SportsbookClient, SPORTSBOOK_POLL_MS};
mod backtest_cmd;
mod cross_venue_benchmark;
mod demo_checkpoint;
mod demo_smoke;
mod demo_strategy;
mod exit_compare;
mod ncaa_audit;
mod nfl_holdout;
mod nfl_model_benchmark;
mod rolling_games;
mod run_activity;
mod run_audit;
mod run_review;
mod shadow_bundle;
mod shadow_inputs;

use shadow_bundle::{
    BundleWriter, Event as BundleEvent, Manifest, Markets, Summary as BundleSummary,
};

use backtest_cmd::{run_backtest_cmd, run_optimize_cmd, CliStrategy};
use clap::{ArgGroup, Parser, Subcommand, ValueEnum};
use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, ExitCode};
use std::time::Duration;
use strathub_core::Outcome;
use strathub_engine::{EngineConfig, EngineHandle};
use strathub_feeds::{
    fetch_kalshi_history, fetch_paired_history, fetch_polymarket_history_range,
    load_recorded_events, record_feed, DatasetWriter, FeedEvent, KalshiClient, KalshiPollingFeed,
    PolymarketClient, PolymarketWsFeed, RetryPolicy, KALSHI_DEFAULT_BASE_URL, POLYMARKET_CLOB_URL,
    POLYMARKET_DATA_API_URL, POLYMARKET_GAMMA_URL, POLYMARKET_WS_URL,
};

mod polymarket_us_rehearsal;
mod position_exit_compare;
mod scorecard;
mod scorecard_export;
mod sportsbook_research;

mod live_settlement;

#[derive(Debug, Parser)]
#[command(name = "strathub", about = "StratHub v3 prediction-market CLI", version = strathub_core::VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliVenue {
    Kalshi,
    Polymarket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliSport {
    Football,
    Basketball,
    Baseball,
    Hockey,
    Soccer,
    Nfl,
    Nba,
    Nhl,
    Mls,
}

impl CliSport {
    fn leagues(self) -> Vec<Sport> {
        use strathub_feeds::game_state::SportFamily;
        let family = match self {
            Self::Football => SportFamily::Football,
            Self::Basketball => SportFamily::Basketball,
            Self::Baseball => SportFamily::Baseball,
            Self::Hockey => SportFamily::Hockey,
            Self::Soccer => SportFamily::Soccer,
            Self::Nfl => return vec![Sport::Nfl],
            Self::Nba => return vec![Sport::Nba],
            Self::Nhl => return vec![Sport::Nhl],
            Self::Mls => return vec![Sport::Mls],
        };
        Sport::ALL
            .into_iter()
            .filter(|league| league.family() == family)
            .collect()
    }
}

fn parse_league(value: &str) -> Result<Sport, String> {
    let key = value.to_ascii_lowercase().replace('-', "_");
    Sport::ALL
        .into_iter()
        .find(|league| league.league_key() == key)
        .ok_or_else(|| {
            format!(
                "unknown league {value:?}; expected one of {}",
                Sport::ALL.map(Sport::league_key).join(", ")
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliOutcome {
    Yes,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ShadowMode {
    /// Discover NFL games, rank fair value, and simulate qualifying paper entries.
    NflPaper,
    /// Discover all supported leagues and run all sports paper strategies.
    AllPaper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ShadowStrategy {
    MeanReversion,
    NflFairValue,
    NflInGame,
}

struct ShadowSelection {
    sports: Vec<Sport>,
    nfl_fair_value: bool,
    nfl_in_game: bool,
    nfl_paper_fills: bool,
    mean_reversion: Option<bool>,
}

impl ShadowSelection {
    fn resolve(
        mode: Option<ShadowMode>,
        nfl: bool,
        sports: Vec<CliSport>,
        leagues: &[Sport],
        strategies: &[ShadowStrategy],
        nfl_fair_value: bool,
        nfl_paper_fills: bool,
    ) -> Result<Self, String> {
        if nfl && (!sports.is_empty() || !leagues.is_empty()) {
            return Err(
                "--nfl cannot be combined with --sports or --leagues; use --leagues nfl".into(),
            );
        }
        let selected = if !sports.is_empty() {
            sports.iter().copied().flat_map(CliSport::leagues).collect()
        } else if !leagues.is_empty() {
            leagues.to_vec()
        } else if nfl || mode == Some(ShadowMode::NflPaper) {
            vec![Sport::Nfl]
        } else if mode == Some(ShadowMode::AllPaper) {
            Sport::ALL.to_vec()
        } else {
            Vec::new()
        };
        let mut seen = BTreeSet::new();
        let selected: Vec<_> = selected
            .into_iter()
            .filter(|league| leagues.is_empty() || leagues.contains(league))
            .filter(|league| seen.insert(*league))
            .collect();
        if selected.is_empty() && (!sports.is_empty() || !leagues.is_empty()) {
            return Err("No supported leagues match the selected sports and leagues".into());
        }
        let sports = selected;
        let all = mode == Some(ShadowMode::AllPaper);
        let all_paper_nfl = all && sports.contains(&Sport::Nfl);
        let preset_nfl = mode == Some(ShadowMode::NflPaper) || all_paper_nfl;
        let explicit = !strategies.is_empty();
        let selected_nfl = strategies.contains(&ShadowStrategy::NflFairValue);
        Ok(Self {
            sports,
            nfl_fair_value: selected_nfl || (!explicit && (nfl_fair_value || preset_nfl)),
            nfl_in_game: if explicit {
                strategies.contains(&ShadowStrategy::NflInGame)
            } else {
                all_paper_nfl
            },
            nfl_paper_fills: selected_nfl || (!explicit && (nfl_paper_fills || preset_nfl)),
            mean_reversion: if explicit {
                Some(strategies.contains(&ShadowStrategy::MeanReversion))
            } else {
                all.then_some(true)
            },
        })
    }
}

fn select_shadow_games(
    mut games: Vec<strathub_feeds::SportsMarketPair>,
    limit: usize,
    mut leagues: BTreeSet<Sport>,
) -> Vec<strathub_feeds::SportsMarketPair> {
    games.sort_by_key(|pair| pair.kickoff_ms);
    let (first_per_league, other_games): (Vec<_>, Vec<_>) = games
        .into_iter()
        .partition(|pair| leagues.insert(pair.sport));
    let mut selected: Vec<_> = first_per_league
        .into_iter()
        .chain(other_games)
        .take(limit)
        .collect();
    selected.sort_by_key(|pair| pair.kickoff_ms);
    selected
}

impl From<CliOutcome> for Outcome {
    fn from(value: CliOutcome) -> Self {
        match value {
            CliOutcome::Yes => Outcome::Yes,
            CliOutcome::No => Outcome::No,
        }
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show version and workspace crate info
    Version,
    /// Rehearse Polymarket US retail routing offline and write a new report.
    PolymarketUsRehearse {
        #[arg(long)]
        fixture: PathBuf,
        #[arg(long)]
        journal: PathBuf,
    },
    /// Verify a local Kalshi demo key with read-only portfolio requests.
    KalshiDemoCheck {
        /// Compare a fresh account snapshot against this local checkpoint.
        #[arg(long)]
        checkpoint: Option<PathBuf>,
        /// Create a checkpoint at a new path.
        #[arg(long, requires = "checkpoint")]
        initialize_checkpoint: bool,
    },
    /// Place and cancel one explicitly armed post-only Kalshi demo bid.
    KalshiDemoSmoke {
        #[arg(long)]
        ticker: String,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=5))]
        bid_cents: u8,
        #[arg(long)]
        journal: PathBuf,
        #[arg(long, required = true)]
        confirm_demo: bool,
    },
    /// Read the venue outcome of a journaled Kalshi demo order.
    KalshiDemoInspect {
        #[arg(long, required_unless_present = "active", conflicts_with = "active")]
        journal: Option<PathBuf>,
        /// Read the active intent from the local safety directory.
        #[arg(long)]
        active: bool,
    },
    /// Route one fresh strategy-supplied YES bid through the guarded demo account.
    KalshiDemoRoute {
        /// Stable signal ID. Reuse it when retrying the same signal.
        #[arg(long)]
        signal_id: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=99))]
        bid_cents: u8,
        /// UTC observation timestamp in RFC 3339 format.
        #[arg(long)]
        observed_at: chrono::DateTime<chrono::Utc>,
        #[arg(long, required = true)]
        confirm_demo: bool,
        /// Interrupt the command after a 1-cent demo bid is acknowledged so recovery can be tested.
        #[arg(long)]
        recovery_test: bool,
    },
    /// Supervise a single one-contract IOC YES entry for a demo lifecycle test.
    KalshiDemoEnter {
        #[arg(long)]
        signal_id: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=99))]
        max_cents: u8,
        #[arg(long, required = true)]
        confirm_demo: bool,
    },
    /// Reduce at most one reconciled YES contract with a demo-only IOC ask.
    KalshiDemoReduce {
        #[arg(long)]
        signal_id: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=99))]
        floor_cents: u8,
        #[arg(long, required = true)]
        confirm_demo: bool,
    },
    /// Observe one Kalshi demo game with mean reversion and optionally route one signal.
    KalshiDemoStrategy {
        #[arg(long)]
        ticker: String,
        #[arg(long)]
        journal: PathBuf,
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u16).range(2..=900))]
        samples: u16,
        /// Allow one guarded demo submission if the strategy produces an eligible signal.
        #[arg(long, requires = "max_bid_cents")]
        confirm_demo: bool,
        /// Operator-approved maximum price for one passive YES contract.
        #[arg(long, requires = "confirm_demo", value_parser = clap::value_parser!(u8).range(1..=99))]
        max_bid_cents: Option<u8>,
    },
    /// Replay the signal decisions from a demo strategy journal offline.
    KalshiDemoStrategyReplay {
        #[arg(long)]
        journal: PathBuf,
    },
    /// Audit observed demo recovery evidence offline and redact private account details.
    KalshiDemoRecoveryReport {
        /// Existing demo safety directory containing routes/.
        #[arg(long)]
        journal_dir: PathBuf,
        /// Original private checkpoint from before the first routed order.
        #[arg(long)]
        baseline: Option<PathBuf>,
        /// Original interrupted-after-submit receipt. Repeat for multiple tests.
        #[arg(long)]
        restart_receipt: Vec<PathBuf>,
        /// Replay a passive demo signal and match it to its terminal route.
        #[arg(long)]
        strategy_journal: Option<PathBuf>,
    },
    /// Verify a venue settlement against the last journaled demo holding.
    KalshiDemoAuditSettlement {
        #[arg(long)]
        ticker: String,
        /// Append the verified checkpoint to the halted demo routing journal.
        #[arg(long)]
        reconcile: bool,
    },
    /// Persistently stop demo submissions and cancel the recorded smoke order.
    KalshiDemoHalt,
    /// Clear the demo halt after checking the account and any recorded order.
    KalshiDemoResume {
        #[arg(long, required = true)]
        confirm_demo: bool,
    },
    /// Validate a separately configured read-only Kalshi production account and market.
    #[command(group(ArgGroup::new("bid_source").args(["bid_cents", "strategy_samples"])))]
    KalshiProductionCheck {
        #[arg(long)]
        demo_checkpoint: PathBuf,
        #[arg(long)]
        expected_key_name: String,
        #[arg(long)]
        ticker: String,
        #[arg(long, required = true)]
        confirm_production_read: bool,
        /// Rehearse a one-contract passive bid using read-only production data.
        #[arg(long, requires = "max_cost_cents", value_parser = clap::value_parser!(u8).range(1..=99))]
        bid_cents: Option<u8>,
        /// Sample the production book for a passive mean-reversion signal using GET only.
        #[arg(long, requires = "max_cost_cents", value_parser = clap::value_parser!(u16).range(2..=900))]
        strategy_samples: Option<u16>,
        /// Cap the rehearsal's modeled cost, including the maker fee.
        #[arg(long, requires = "bid_source", value_parser = clap::value_parser!(i64).range(1..))]
        max_cost_cents: Option<i64>,
    },
    /// Start the engine and the dashboard together.
    Up {
        #[arg(long)]
        dataset: Option<PathBuf>,
        #[arg(long, default_value_t = 8765)]
        port: u16,
        #[arg(long)]
        no_open: bool,
        #[arg(long)]
        dev: bool,
    },
    /// Run a duration-bounded local paper simulation from paired public market feeds.
    #[command(
        group(ArgGroup::new("nfl_source").args(["nfl", "mode", "sports", "leagues"]).multiple(true)),
        group(ArgGroup::new("fair_value_source").args(["nfl_fair_value", "mode", "strategies"]).multiple(true))
    )]
    Shadow {
        /// Apply a named set of shadow options. Explicit options can be added alongside it.
        #[arg(long, value_enum)]
        mode: Option<ShadowMode>,
        /// Discover and subscribe to eligible NFL games.
        #[arg(long)]
        nfl: bool,
        /// Select sports for discovery. Existing league names also work here.
        #[arg(long, value_enum, value_delimiter = ',')]
        sports: Vec<CliSport>,
        /// Select specific leagues, or narrow an existing sport selection.
        #[arg(long, value_parser = parse_league, value_delimiter = ',')]
        leagues: Vec<Sport>,
        /// Select which strategies can evaluate and submit paper orders.
        #[arg(long, value_enum, value_delimiter = ',', requires = "nfl_source", conflicts_with_all = ["nfl_fair_value", "nfl_paper_fills"])]
        strategies: Vec<ShadowStrategy>,
        #[command(flatten)]
        view: ShadowView,
        /// Flush a resumable paper checkpoint and exit after 30 seconds for supervised restart testing.
        #[arg(long, requires_all = ["headless", "record_to"])]
        rehearse_restart: bool,
        /// Rank NFL contracts using the scoreboard and a simple fair-value model.
        #[arg(long, requires = "nfl_source")]
        nfl_fair_value: bool,
        /// Simulate qualifying NFL fair-value entries after an execution delay.
        #[arg(long, requires = "fair_value_source")]
        nfl_paper_fills: bool,
        /// Opt in to a DraftKings NFL pregame prior using ODDS_API_KEY.
        #[arg(long, requires = "fair_value_source")]
        sportsbook_prior: bool,
        /// Save at most one research snapshot per named league (nfl,nba,nhl). No trading input.
        #[arg(long, value_delimiter = ',', value_parser = parse_league, requires = "nfl_source", conflicts_with = "sportsbook_prior")]
        sample_sportsbook: Vec<Sport>,
        #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u8).range(1..=16))]
        max_games: u8,
        #[arg(long, required_unless_present_any = ["nfl", "mode", "sports", "leagues"], conflicts_with_all = ["nfl", "mode", "sports", "leagues"])]
        kalshi_market: Option<String>,
        #[arg(long, required_unless_present_any = ["nfl", "mode", "sports", "leagues"], conflicts_with_all = ["nfl", "mode", "sports", "leagues"])]
        polymarket_market: Option<String>,
        #[arg(long, required_unless_present_any = ["nfl", "mode", "sports", "leagues"], conflicts_with_all = ["nfl", "mode", "sports", "leagues"])]
        polymarket_yes_token: Option<String>,
        #[arg(long, required_unless_present_any = ["nfl", "mode", "sports", "leagues"], conflicts_with_all = ["nfl", "mode", "sports", "leagues"])]
        polymarket_no_token: Option<String>,
        #[arg(long, default_value_t = 60)]
        duration_minutes: u64,
        #[arg(long, default_value_t = 1_000)]
        kalshi_poll_interval_ms: u64,
        /// Batch Polymarket size updates per outcome. Zero keeps every update.
        #[arg(long, default_value_t = 250, value_parser = clap::value_parser!(u64).range(..=1000))]
        polymarket_depth_sample_ms: u64,
        #[arg(long, default_value_t = 10_000.0)]
        initial_cash_usd: f64,
        #[arg(long, default_value_t = 5_000.0)]
        max_exposure_usd: f64,
        /// Gross open cost basis cap for each venue market (default $100).
        #[arg(long, default_value_t = 100.0)]
        max_market_exposure_usd: f64,
        /// Gross open cost basis cap across a discovered event (default $200 in discovery).
        #[arg(long)]
        max_event_exposure_usd: Option<f64>,
        #[arg(long)]
        record_to: Option<PathBuf>,
        #[arg(long, default_value_t = 250)]
        execution_delay_ms: u64,
        #[arg(long, default_value_t = 5_000)]
        max_quote_age_ms: u64,
        #[arg(long, default_value_t = 50.0)]
        slippage_bps: f64,
    },
    /// Discover matching, liquid NFL game-winner contracts on Kalshi and Polymarket.
    NflScan {
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long, default_value_t = 1.0)]
        min_top_depth: f64,
        #[arg(long)]
        json: bool,
    },
    /// Check the local Rust, Python and Node development tools.
    Doctor,
    /// Run development workflows.
    Dev {
        #[command(subcommand)]
        command: DevCommand,
    },
    /// Download historical market snapshots/candlesticks into NDJSON or .ndjson.gz
    Fetch {
        #[arg(long, value_enum)]
        venue: CliVenue,
        #[arg(long)]
        market: String,
        #[arg(long)]
        series: Option<String>,
        #[arg(long)]
        token_id: Option<String>,
        #[arg(long, default_value = "1d")]
        interval: String,
        #[arg(long, default_value_t = 0)]
        start_ts: i64,
        #[arg(long, default_value_t = 0)]
        end_ts: i64,
        #[arg(long, default_value_t = 60)]
        period_mins: u32,
        #[arg(long, value_enum)]
        settled: Option<CliOutcome>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Fetch and merge matching Kalshi and Polymarket histories, then append both settlements
    FetchPair {
        #[arg(long)]
        kalshi_series: String,
        #[arg(long)]
        kalshi_market: String,
        #[arg(long)]
        polymarket_market: String,
        #[arg(long)]
        polymarket_token_id: String,
        #[arg(long, value_enum)]
        kalshi_settled: CliOutcome,
        #[arg(long, value_enum)]
        polymarket_settled: CliOutcome,
        #[arg(long, default_value_t = 0)]
        start_ts: i64,
        #[arg(long, default_value_t = 0)]
        end_ts: i64,
        #[arg(long, default_value_t = 60)]
        period_mins: u32,
        #[arg(long, default_value = "1h")]
        interval: String,
        #[arg(long)]
        kalshi_base_url: Option<String>,
        #[arg(long)]
        polymarket_data_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Stream live public orderbook updates into an NDJSON or .ndjson.gz dataset
    Record {
        #[arg(long, value_enum)]
        venue: CliVenue,
        #[arg(long, value_delimiter = ',', required = true)]
        markets: Vec<String>,
        #[arg(long, default_value_t = 1_000)]
        interval_ms: u64,
        #[arg(long)]
        max_events: Option<usize>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        ws_url: Option<String>,
        #[arg(long)]
        output: PathBuf,
    },
    /// Verify a bundle and summarize market, routing, and accounting evidence.
    AuditRun {
        path: PathBuf,
        /// Audit recorded entries of an unfinished, stopped session. Never certify completion.
        #[arg(long)]
        allow_interrupted: bool,
    },
    /// Audit verified NCAA subscriptions, quote health, fills and settlement observations.
    AuditNcaaRun { path: PathBuf },
    /// Summarize coverage across replay-verified NCAA paper bundles.
    AuditNcaaCohort {
        #[arg(long, required = true)]
        bundle: Vec<PathBuf>,
        /// Read public venue results for NCAA positions still open at the end of each run.
        #[arg(long)]
        check_results: bool,
    },
    /// Export a compact, offline review package from a verified paper run.
    ReviewRun {
        path: PathBuf,
        /// Review the verified prefix of an interrupted recording after the writer stops.
        #[arg(long, conflicts_with_all = ["compare_run", "scorecard"])]
        allow_interrupted: bool,
        /// Optional verified comparison run bundle.
        #[arg(long)]
        compare_run: Option<PathBuf>,
        /// Optional strategy scorecard input that references this run.
        #[arg(long)]
        scorecard: Option<PathBuf>,
    },

    /// Benchmark executable cross-venue opportunities against recorded mean reversion.
    BenchmarkCrossVenue {
        path: PathBuf,
        /// Additional verified run bundles with the same execution assumptions.
        #[arg(long = "compare-run")]
        compare_run: Vec<PathBuf>,
        /// Allocate fills from the recorded strategies before benchmark legs.
        #[arg(long)]
        share_recorded_depth: bool,
        #[arg(long, default_value_t = 0.10)]
        minimum_edge_usd: f64,
    },
    /// Print the manifest and summary of a shadow run bundle.
    InspectRun { path: PathBuf },
    /// Reproduce paper fills and PnL from a completed shadow run bundle.
    ReplayRun { path: PathBuf },
    /// Export verified performance, exposure and execution metrics from a paper bundle.
    AnalyzeRun { path: PathBuf },
    /// Compare recorded sportsbook-assisted and scoreboard-only paper decisions.
    CompareSignals {
        path: PathBuf,
        /// First eligible game kickoff for calibration, in Unix milliseconds.
        #[arg(long)]
        holdout_start_ms: Option<i64>,
    },
    /// Replay NFL In-Game alone with and without the last usable pregame Kalshi midpoint.
    CompareNflPrior {
        path: PathBuf,
        /// First eligible kickoff, in Unix milliseconds. Defaults to the session start.
        #[arg(long)]
        holdout_start_ms: Option<i64>,
    },
    /// Replay NFL In-Game with fitted play context from an earlier benchmark.
    CompareNflContext {
        path: PathBuf,
        /// JSON report from benchmark-nfl-model with time-bounded training labels.
        #[arg(long)]
        benchmark: PathBuf,
        /// Give both sides the same recorded pregame Kalshi price.
        #[arg(long)]
        pregame_midpoint: bool,
        /// Optional stricter cutoff, in Unix milliseconds.
        #[arg(long)]
        holdout_start_ms: Option<i64>,
    },
    /// Compare hold, profit-edge, and cutoff exits from a completed paper run bundle.
    CompareRun {
        path: PathBuf,
        /// Trigger the edge exit on a sampled executable full-close PnL above this amount.
        #[arg(long, default_value_t = 0.0)]
        edge_profit_usd: f64,
        /// Attempt the cutoff exit this many seconds before the recorded session end.
        #[arg(long, default_value_t = 0)]
        cutoff_seconds_before_end: u64,
    },
    /// Compare executable profit exits for individual strategy positions.
    ComparePositionExits {
        path: PathBuf,
        #[arg(long)]
        strategy: String,
        #[arg(long)]
        profit_usd: f64,
    },
    /// Continue an interrupted paper session from its verified bundle.
    ResumeShadow {
        path: PathBuf,
        #[command(flatten)]
        view: ShadowView,
    },
    /// Reconstruct offline paper positions from an interrupted run bundle.
    RecoverRun { path: PathBuf },
    /// Check open paper positions against public venue results without changing the recording.
    ReviewSettlements { path: PathBuf },
    /// Compare mean-reversion price history across subscription changes on a fixed paper timeline.
    CompareQuoteHistory { path: PathBuf },
    /// Inspect a legacy market-data recording.
    InspectDataset {
        /// Path to recorded dataset file
        path: PathBuf,
    },
    /// Run a deterministic event-driven backtest on a recorded dataset
    Backtest {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long, value_enum, default_value_t = CliStrategy::Arb)]
        strategy: CliStrategy,
        #[arg(long, default_value = "KXFED-25DEC-T425")]
        kalshi_market: String,
        #[arg(long, default_value = "pm-fed-dec-2025")]
        poly_market: String,
        #[arg(long, default_value_t = 10_000.0)]
        initial_cash: f64,
        #[arg(long, default_value_t = 5_000.0)]
        max_exposure: f64,
        #[arg(long = "param")]
        params: Vec<String>,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Run parallel rayon walk-forward parameter optimization
    Optimize {
        #[arg(long)]
        dataset: PathBuf,
        #[arg(long, value_enum, default_value_t = CliStrategy::Arb)]
        strategy: CliStrategy,
        #[arg(long, default_value = "KXFED-25DEC-T425")]
        kalshi_market: String,
        #[arg(long, default_value = "pm-fed-dec-2025")]
        poly_market: String,
        #[arg(long = "grid", required = true)]
        grids: Vec<String>,
        #[arg(long, default_value_t = 0.70)]
        train_ratio: f64,
        #[arg(long, default_value_t = 5)]
        top: usize,
    },
    /// Check recorded NFL coverage and extract closed paper outcomes for a holdout.
    NflHoldoutEvidence {
        path: PathBuf,
        #[arg(long, default_value = "nfl_in_game")]
        strategy: String,
    },
    /// Inspect live NFL recording coverage against a frozen protocol. No replay or trading.
    NflHoldoutProgress {
        path: PathBuf,
        #[arg(long)]
        protocol: PathBuf,
    },
    /// Export chronologically labeled NFL model inputs from verified game captures.
    ExportNflModel {
        #[arg(long, required = true)]
        bundle: Vec<PathBuf>,
        #[arg(long)]
        holdout_start_ms: i64,
    },
    /// Record one opted-in sportsbook research snapshot for NFL, NBA or NHL.
    SportsbookSnapshot {
        #[arg(long, value_parser = parse_league)]
        league: Sport,
    },
    /// Compare pregame sportsbook and Kalshi forecasts against settled paper outcomes.
    CompareSportsbookResearch {
        /// Explicit snapshots instead of the one-shot files inside the supplied bundles.
        #[arg(long)]
        snapshot: Vec<PathBuf>,
        #[arg(long, required = true)]
        bundle: Vec<PathBuf>,
        #[arg(long)]
        holdout_start_ms: i64,
        /// Look up missing final scores and Kalshi results after fixing all forecasts.
        #[arg(long)]
        check_results: bool,
    },
    /// Fit and benchmark NFL play context on a chronological holdout.
    BenchmarkNflModel { path: PathBuf },
    /// Evaluate a strategy and baseline on the same held-out games.
    StrategyScorecard {
        /// Versioned JSON evaluation with one row per game.
        path: PathBuf,
        /// Optionally verify replay evidence from these shadow run bundles.
        #[arg(long)]
        bundle: Vec<PathBuf>,
    },
    /// Freeze an NFL holdout protocol and execution configuration before kickoff.
    FreezeStrategyScorecard {
        #[arg(long)]
        configuration: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        holdout_start: chrono::DateTime<chrono::Utc>,
        #[arg(long)]
        min_games: usize,
        #[arg(long)]
        max_brier_score: f64,
        #[arg(long)]
        max_settled_drawdown_usd: f64,
    },
    /// Build NFL in-game scorecard inputs from verified shadow bundles.
    ExportStrategyScorecard {
        /// Scorecard protocol frozen before the holdout.
        protocol: PathBuf,
        /// Reference bundle containing the frozen execution and strategy configuration.
        #[arg(long)]
        configuration: PathBuf,
        /// Completed holdout bundles to replay.
        #[arg(long, required = true)]
        bundle: Vec<PathBuf>,
    },
    /// Start the headless strathub-engine HTTP/WS paper-trading daemon
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8765)]
        port: u16,
        #[arg(long)]
        dataset: Option<PathBuf>,
        #[arg(long, default_value = "data/samples")]
        dataset_dir: PathBuf,
        #[arg(long, default_value_t = 250)]
        replay_delay_ms: u64,
        #[arg(long, default_value_t = 10_000.0)]
        initial_cash: f64,
        #[arg(long, default_value_t = 5_000.0)]
        max_exposure: f64,
        #[arg(long, default_value_t = 0.25)]
        max_drawdown: f64,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum DevCommand {
    /// Run the full pre-tag verification suite.
    Check,
}

fn format_version() -> String {
    let summary = strathub_engine::engine_summary();
    format!(
        "strathub {} ({}={}, {}={}, {}={}; venues: {})",
        strathub_core::VERSION,
        summary.core.name,
        summary.core.version,
        summary.feeds.name,
        summary.feeds.version,
        summary.engine.name,
        summary.engine.version,
        summary.venues.join(", "),
    )
}

fn format_dataset_summary(path: &std::path::Path) -> Result<String, String> {
    let events = load_recorded_events(path).map_err(|e| e.to_string())?;
    let count = events.len();
    let (start_ms, end_ms) = match (events.first(), events.last()) {
        (Some(f), Some(l)) => (f.timestamp_ms, l.timestamp_ms),
        _ => (0, 0),
    };
    let mut venues = BTreeSet::new();
    let mut books = 0usize;
    let mut trades = 0usize;
    let mut settlements = 0usize;
    for rec in &events {
        match &rec.event {
            FeedEvent::OrderBookSnapshot(b) => {
                venues.insert(b.venue.as_str());
                books += 1;
            }
            FeedEvent::TradeTick(t) => {
                venues.insert(t.venue.as_str());
                trades += 1;
            }
            FeedEvent::Settlement(s) => {
                venues.insert(s.venue.as_str());
                settlements += 1;
            }
        }
    }
    let venue_list: Vec<&str> = venues.into_iter().collect();
    Ok(format!(
        "dataset: {}\nevents: {count} (books={books}, trades={trades}, settlements={settlements})\nvenues: {}\ntime_range_ms: {start_ms}..={end_ms}",
        path.display(),
        venue_list.join(", "),
    ))
}

fn npm_binary() -> &'static str {
    if cfg!(windows) {
        "npm.cmd"
    } else {
        "npm"
    }
}

fn build_ui() -> Result<(), String> {
    let status = ProcessCommand::new(npm_binary())
        .args(["run", "build"])
        .current_dir("ui")
        .status()
        .map_err(|e| format!("failed to run npm in ui/: {e}; install Node.js and npm first"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("UI build failed with {status}"))
    }
}

fn newest_ui_source(path: &std::path::Path) -> Option<std::time::SystemTime> {
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.is_file() {
        return metadata.modified().ok();
    }
    let mut newest = metadata.modified().ok();
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let name = entry.file_name();
        if name == "node_modules" || name == "dist" {
            continue;
        }
        if let Some(modified) = newest_ui_source(&entry.path()) {
            newest = Some(newest.map_or(modified, |current| current.max(modified)));
        }
    }
    newest
}

fn ui_build_is_stale() -> bool {
    let Some(built) = std::fs::metadata("ui/dist/index.html")
        .and_then(|m| m.modified())
        .ok()
    else {
        return true;
    };
    let ui = std::path::Path::new("ui");
    // Release archives ship a prebuilt dashboard without the npm source tree.
    ui.join("package.json").is_file() && newest_ui_source(ui).is_some_and(|source| source > built)
}

fn paired_markets_in_dataset(path: &std::path::Path) -> Result<Option<(String, String)>, String> {
    let events = load_recorded_events(path).map_err(|e| e.to_string())?;
    let mut kalshi_market = None;
    let mut polymarket_market = None;
    for recorded in events {
        let FeedEvent::OrderBookSnapshot(book) = recorded.event else {
            continue;
        };
        match book.venue {
            strathub_core::Venue::Kalshi => {
                kalshi_market.get_or_insert(book.market_id);
            }
            strathub_core::Venue::Polymarket => {
                polymarket_market.get_or_insert(book.market_id);
            }
        }
        if kalshi_market.is_some() && polymarket_market.is_some() {
            break;
        }
    }
    Ok(kalshi_market.zip(polymarket_market))
}

fn engine_for_dataset(
    config: strathub_engine::EngineConfig,
    dataset: Option<&std::path::Path>,
) -> Result<strathub_engine::EngineHandle, String> {
    let markets = dataset
        .map(paired_markets_in_dataset)
        .transpose()?
        .flatten();
    if let Some((kalshi_market, polymarket_market)) = markets {
        println!(
            "cross_venue_arb configured for {kalshi_market} / {polymarket_market} from replay dataset"
        );
        strathub_engine::EngineHandle::with_default_strategies_for_markets(
            config,
            kalshi_market,
            polymarket_market,
        )
        .map_err(|e| e.to_string())
    } else {
        strathub_engine::EngineHandle::with_default_strategies(config).map_err(|e| e.to_string())
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_shadow(
    manual_pair: Option<(String, String, String, String)>,
    sports: Vec<Sport>,
    max_games: u8,
    nfl_fair_value: bool,
    nfl_in_game: bool,
    mean_reversion: Option<bool>,
    view: ShadowView,
    rehearse_restart: bool,
    nfl_paper_fills: bool,
    sportsbook_prior: bool,
    sample_sportsbook: Vec<Sport>,
    duration_minutes: u64,
    kalshi_poll_interval_ms: u64,
    polymarket_depth_sample_ms: u64,
    initial_cash_usd: f64,
    max_exposure_usd: f64,
    max_market_exposure_usd: f64,
    max_event_exposure_usd: Option<f64>,
    record_to: Option<PathBuf>,
    execution_delay_ms: u64,
    max_quote_age_ms: u64,
    slippage_bps: f64,
) -> Result<String, String> {
    if duration_minutes == 0 {
        return Err("--duration-minutes must be greater than zero".into());
    }
    if (nfl_fair_value || nfl_in_game) && !sports.contains(&Sport::Nfl) {
        return Err(
            "NFL strategies require NFL discovery. Use --sports football or --leagues nfl.".into(),
        );
    }
    if !slippage_bps.is_finite() || slippage_bps < 0.0 || slippage_bps > 10_000.0 {
        return Err("--slippage-bps must be between 0 and 10000".into());
    }

    if sportsbook_prior && !(nfl_fair_value || nfl_in_game) {
        return Err("--sportsbook-prior requires an NFL strategy".into());
    }
    let sampler = sportsbook_research::Sampler::new(&sample_sportsbook, &sports)?;
    let started_at = chrono::Utc::now();
    let output = record_to.unwrap_or_else(|| {
        PathBuf::from(format!(
            "data/shadow/shadow-{}.ndjson.gz",
            started_at.format("%Y%m%dT%H%M%SZ")
        ))
    });
    if manual_pair.is_some() && max_event_exposure_usd.is_some() {
        return Err("--max-event-exposure-usd requires verified sports discovery".into());
    }
    let event_limit = manual_pair
        .is_none()
        .then(|| max_event_exposure_usd.unwrap_or(200.0));
    let markets = if let Some((kalshi, polymarket, yes_token, no_token)) = manual_pair {
        if [&yes_token, &no_token].into_iter().any(|id| {
            id.is_empty() || id.len() > 78 || !id.bytes().all(|digit| digit.is_ascii_digit())
        }) {
            return Err("Polymarket outcome IDs must be public decimal CLOB token IDs".into());
        }
        if yes_token == no_token {
            return Err("Polymarket YES and NO token IDs must be different".into());
        }
        Markets::Manual {
            kalshi,
            polymarket,
            yes_token,
            no_token,
        }
    } else {
        let selected_sports = if sports.is_empty() {
            vec![Sport::Nfl]
        } else {
            sports.clone()
        };
        Markets::Sports {
            pairs: Vec::new(),
            rolling: Some(rolling_games::RollingDiscovery {
                sports: selected_sports,
                max_games,
            }),
            nfl_venue_local_exits: true,
            isolate_quote_history: true,
            fair_value: nfl_fair_value,
            paper_fills: nfl_paper_fills,
            mean_reversion,
            in_game: nfl_in_game,
            nfl_require_pregame_prior: true,
        }
    };
    if output.try_exists().map_err(|error| error.to_string())? {
        return Err(format!(
            "shadow recording already exists at {}",
            output.display()
        ));
    }
    let defaults = EngineConfig::default();
    let mut manifest = Manifest {
        schema_version: shadow_bundle::SCHEMA_VERSION,
        run_id: String::new(),
        engine_version: strathub_core::VERSION.to_string(),
        git_revision: option_env!("STRATHUB_GIT_REVISION")
            .or(option_env!("GITHUB_SHA"))
            .map(str::to_owned),
        started_at_ms: chrono::Utc::now().timestamp_millis(),
        duration_ms: duration_minutes
            .checked_mul(60_000)
            .ok_or("duration is too large")?,
        initial_cash_usd,
        max_exposure_usd,
        max_drawdown_pct: defaults.max_drawdown_pct,
        risk_limits: Some(strathub_engine::types::RiskLimits {
            max_market_exposure_usd: Some(max_market_exposure_usd),
            max_event_exposure_usd: event_limit,
            ..defaults.risk_limits
        }),
        delay_ms: execution_delay_ms,
        shared_execution_depth: true,
        max_quote_age_ms,
        slippage_bps,
        kalshi_poll_interval_ms,
        polymarket_depth_sample_ms: Some(polymarket_depth_sample_ms),
        markets,
        sportsbook_prior,
    };
    let engine = manifest.engine().map_err(|e| e.to_string())?;
    let bundle = BundleWriter::create(&output, &mut manifest).map_err(|e| e.to_string())?;
    drive_shadow(
        ShadowCapture {
            engine,
            manifest,
            bundle,
            output,
            fills: 0,
            resuming: false,
            rehearse_restart,
            sampler,
        },
        view,
    )
    .await
}

struct ShadowCapture {
    engine: EngineHandle,
    manifest: Manifest,
    bundle: BundleWriter,
    output: PathBuf,
    fills: u64,
    resuming: bool,
    rehearse_restart: bool,
    sampler: Option<sportsbook_research::Sampler>,
}

#[derive(Debug, clap::Args)]
struct ShadowView {
    #[arg(long, default_value_t = 8765)]
    port: u16,
    /// Serve the loopback API without building or opening a browser. Exit when capture ends.
    #[arg(long)]
    headless: bool,
    /// Also serve a prebuilt dashboard in headless mode.
    #[arg(long, requires = "headless", value_parser = prebuilt_dashboard)]
    dashboard_dir: Option<PathBuf>,
    #[arg(long)]
    no_open: bool,
}

fn prebuilt_dashboard(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if !path.join("index.html").is_file() {
        return Err("Prebuilt dashboard directory must contain index.html".into());
    }
    Ok(path)
}

async fn resume_shadow(path: PathBuf, view: ShadowView) -> Result<String, String> {
    let (bundle, manifest, engine, fills) =
        BundleWriter::resume(&path).map_err(|e| e.to_string())?;
    let output = path.join(format!("resumed-{}.ndjson.gz", bundle.entries() + 1));
    drive_shadow(
        ShadowCapture {
            engine,
            manifest,
            bundle,
            output,
            fills,
            resuming: true,
            rehearse_restart: false,
            // Research requests are opt-in for a new process only. Never
            // re-spend credits to recover a missing or interrupted request.
            sampler: None,
        },
        view,
    )
    .await
}

struct ShadowDeadline {
    wall_ms: i64,
    monotonic: tokio::time::Instant,
}

impl ShadowDeadline {
    fn new(wall_ms: i64) -> Self {
        let remaining = wall_ms
            .saturating_sub(chrono::Utc::now().timestamp_millis())
            .max(0);
        Self {
            wall_ms,
            monotonic: tokio::time::Instant::now() + Duration::from_millis(remaining as u64),
        }
    }

    fn elapsed_at(&self, wall_now_ms: i64, monotonic_now: tokio::time::Instant) -> bool {
        wall_now_ms >= self.wall_ms || monotonic_now >= self.monotonic
    }

    fn elapsed(&self) -> bool {
        self.elapsed_at(
            chrono::Utc::now().timestamp_millis(),
            tokio::time::Instant::now(),
        )
    }
}

async fn drive_shadow(capture: ShadowCapture, view: ShadowView) -> Result<String, String> {
    let ShadowCapture {
        engine,
        manifest,
        mut bundle,
        output,
        fills,
        resuming,
        rehearse_restart,
        mut sampler,
    } = capture;
    let ShadowView {
        port,
        headless,
        dashboard_dir,
        no_open,
    } = view;
    let deadline_ms = manifest
        .started_at_ms
        .checked_add(i64::try_from(manifest.duration_ms).map_err(|_| "duration is too large")?)
        .ok_or("duration is too large")?;
    if deadline_ms <= chrono::Utc::now().timestamp_millis() {
        return Err(
            "the original shadow session deadline has passed; use recover-run to inspect it".into(),
        );
    }

    let mut background_tasks = tokio::task::JoinSet::new();
    let (discovery_tx, mut discovery_rx) = tokio::sync::mpsc::channel(1);
    let rolling = match &manifest.markets {
        Markets::Sports { rolling, .. } => rolling.as_ref(),
        _ => None,
    };
    if let Some(config) = rolling {
        background_tasks.spawn(rolling_games::poll(config.clone(), discovery_tx));
    }
    let mut sportsbook = if manifest.sportsbook_prior && !engine.sportsbook_quota_exhausted() {
        let key = std::env::var("ODDS_API_KEY")
            .map_err(|_| "this run needs the ODDS_API_KEY environment variable")?;
        Some(SportsbookClient::new(key).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut active = engine.active_shadow_games();
    let mut inputs = shadow_inputs::ShadowInputs::start(
        &manifest,
        active.clone(),
        engine.clone(),
        sportsbook.as_ref(),
    )?;
    let market_summary = match &manifest.markets {
        Markets::Manual {
            kalshi, polymarket, ..
        } => format!("Kalshi {kalshi} / Polymarket {polymarket}"),
        _ if rolling.is_some() => "rolling sports discovery".into(),
        _ => active
            .iter()
            .map(|p| p.event_key.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    };
    if !headless && ui_build_is_stale() {
        build_ui()?;
    }
    let url = format!("http://127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
        .await
        .map_err(|e| format!("failed to bind shadow dashboard at {url}: {e}"))?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    if resuming {
        bundle.record_restart(now_ms).map_err(|e| e.to_string())?;
        engine.prepare_shadow_restart(now_ms);
    }
    let mut writer = DatasetWriter::create_new(&output).map_err(|e| e.to_string())?;
    if !headless && !no_open {
        let _ = open_browser(&url);
    }
    let (control_sender, mut controls) = tokio::sync::mpsc::channel(16);
    let server_engine = engine.clone().with_shadow_controls(control_sender);
    let dashboard_dir = dashboard_dir.or_else(|| (!headless).then(|| PathBuf::from("ui/dist")));
    let server_task = tokio::spawn(async move {
        if let Some(dir) = dashboard_dir {
            strathub_engine::serve_on_listener_with_static(listener, server_engine, dir).await
        } else {
            strathub_engine::serve_on_listener(listener, server_engine).await
        }
    });

    println!(
        "{} local paper shadow run {} on {}.",
        if resuming { "Resuming" } else { "Starting" },
        manifest.run_id,
        market_summary,
    );
    let deadline = ShadowDeadline::new(deadline_ms);
    let interval = Duration::from_millis(run_audit::HEARTBEAT_INTERVAL_MS);
    let mut samples = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    samples.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    bundle
        .append(now_ms, BundleEvent::FeedHealth)
        .map_err(|e| e.to_string())?;
    engine.check_shadow_feed_health_at(now_ms);
    let manual_pair = matches!(manifest.markets, Markets::Manual { .. });
    let mut activity = run_activity::RunActivity::default();
    if rolling.is_none() {
        activity.observe_discovery(&BTreeSet::new(), now_ms);
    }
    let mut stop_reason = "completed";
    let mut simulated_fills = fills;
    while !deadline.elapsed() {
        stop_exhausted_sportsbook(
            &mut sportsbook,
            &mut bundle,
            &engine,
            chrono::Utc::now().timestamp_millis(),
        )?;
        tokio::select! {
            _ = tokio::time::sleep_until(deadline.monotonic) => break,
            signal = tokio::signal::ctrl_c() => {
                if signal.is_ok() {
                    stop_reason = "interrupted";
                    break;
                }
            }
            Some(request) = controls.recv() => {
                if deadline.elapsed() { break; }
                let received_at_ms = chrono::Utc::now().timestamp_millis();
                bundle.append(received_at_ms, BundleEvent::Control { control: request.control.clone() })
                    .map_err(|e| e.to_string())?;
                bundle.flush().map_err(|e| e.to_string())?;
                let result = engine.apply_shadow_control(request.control, received_at_ms);
                let _ = request.reply.send(result);
            }
            _ = samples.tick() => {
                if deadline.elapsed() { break; }
                let received_at_ms = chrono::Utc::now().timestamp_millis();
                bundle.append(received_at_ms, BundleEvent::FeedHealth).map_err(|e| e.to_string())?;
                engine.check_shadow_feed_health_at(received_at_ms);
                let sample = activity.sample(&engine.snapshot(), &active, manual_pair, received_at_ms);
                let label = sample.dashboard_label();
                bundle.append(received_at_ms, BundleEvent::Activity { sample }).map_err(|e| e.to_string())?;
                engine.publish_shadow_activity(label);
                if let Some(sample) = engine.sample_shadow_exit_at(received_at_ms) {
                    bundle.append(received_at_ms, BundleEvent::Exit { sample }).map_err(|e| e.to_string())?;
                    bundle.flush().map_err(|e| e.to_string())?;
                }
                // Exit between complete events. Leave the bundle open for a fresh process
                // to reconstruct, without finalizing the account or resetting its deadline.
                if rehearse_restart && received_at_ms.saturating_sub(manifest.started_at_ms) >= 30_000 {
                    bundle.flush().map_err(|e| e.to_string())?;
                    writer.finish().map_err(|e| e.to_string())?;
                    server_task.abort();
                    return Ok("Paper checkpoint saved. Continue with resume-shadow.".into());
                }
            }
            Some(mut update) = discovery_rx.recv(), if rolling.is_some() => {
                if deadline.elapsed() { break; }
                let now = chrono::Utc::now().timestamp_millis();
                activity.observe_discovery(&update.unavailable, now);
                for sport in &update.unavailable {
                    bundle.append(now, BundleEvent::Gap { source: format!("discovery_{sport:?}").to_ascii_lowercase() })
                        .map_err(|error| error.to_string())?;
                }
                let college_scans = std::mem::take(&mut update.college_scans);
                let next = rolling_games::select(
                    update, &active, &engine.snapshot().positions, &engine.finished_sports_games(), now,
                    usize::from(rolling.expect("discovery is enabled").max_games),
                    matches!(manifest.markets, Markets::Sports { in_game: true, .. }),
                );
                if next != active {
                    let updated = shadow_inputs::ShadowInputs::start(
                        &manifest, next.clone(), engine.clone(), sportsbook.as_ref(),
                    )?;
                    bundle.append(now, BundleEvent::MarketsUpdated { pairs: next.clone() })
                        .map_err(|error| error.to_string())?;
                    bundle.flush().map_err(|error| error.to_string())?;
                    engine.replace_shadow_games(next.clone());
                    activity.reset_quotes();
                    active = next;
                    inputs = updated;
                    println!("Tracking {} games", active.len());
                }
                for mut scan in college_scans {
                    scan.record_subscriptions(&active);
                    bundle.append(now, BundleEvent::CollegeDiscovery { scan })
                        .map_err(|error| error.to_string())?;
                }
            }
            Some(scoreboard) = inputs.context.recv() => {
                if deadline.elapsed() { break; }
                let received_at_ms = chrono::Utc::now().timestamp_millis();
                if matches!(scoreboard, BundleEvent::SportsbookQuotaExhausted) {
                    stop_exhausted_sportsbook(&mut sportsbook, &mut bundle, &engine, received_at_ms)?;
                    continue;
                }
                match &scoreboard {
                    BundleEvent::GameStates { keys, states } => {
                        if let Some(sampler) = &mut sampler {
                            sampler.observe_states(states);
                        }
                        engine.update_game_states(keys, states)
                    }
                    BundleEvent::Sportsbook { quotes, .. } => engine.update_sportsbook_quotes(quotes),
                    _ => {}
                }
                bundle.append(received_at_ms, scoreboard).map_err(|e| e.to_string())?;
            }
            Some((received_at_ms, input)) = inputs.feed.recv() => {
                if deadline.elapsed() { break; }
                let shadow_inputs::FeedInput::Market(event) = input else {
                    bundle.append(received_at_ms, BundleEvent::Gap {
                        source: shadow_bundle::POLYMARKET_RESET.into(),
                    }).map_err(|e| e.to_string())?;
                    engine.invalidate_shadow_venue(strathub_core::Venue::Polymarket, received_at_ms);
                    activity.reset_venue(strathub_core::Venue::Polymarket);
                    eprintln!("Polymarket book continuity lost. Waiting for fresh snapshots.");
                    continue;
                };
                stop_exhausted_sportsbook(&mut sportsbook, &mut bundle, &engine, received_at_ms)?;
                let source_at_ms = strathub_feeds::event_timestamp_ms(&event);
                writer.write_event(event.clone()).map_err(|e| e.to_string())?;
                let result = shadow_bundle::apply_market(&engine, event.clone(), received_at_ms);
                activity.observe_market(&event, &result.execution_reports);
                simulated_fills = simulated_fills.saturating_add(result.fills.len() as u64);
                let failed = result.error.is_some();
                if let (Some(sampler), false, FeedEvent::OrderBookSnapshot(book)) =
                    (&mut sampler, failed, &event) {
                    sampler.observe_book(book, &active, &manifest, deadline_ms, bundle.path());
                }
                bundle.append(received_at_ms, BundleEvent::Market {
                    event, source_at_ms,
                    fills: result.fills,
                    execution_reports: Some(result.execution_reports),
                    processing_error: result.error,
                    pnl_usd: engine.total_pnl_usd(),
                }).map_err(|e| e.to_string())?;
                if failed {
                    stop_reason = "processing_error";
                    break;
                }
            }
        }
    }

    let finished_at_ms = chrono::Utc::now().timestamp_millis();
    let coverage = bundle.coverage(finished_at_ms);
    if stop_reason == "completed" && run_audit::recording_gap(0, coverage.trailing_gap_ms) {
        stop_reason = "interrupted";
        eprintln!("The shadow recorder stopped sampling before its original deadline.");
    }
    stop_exhausted_sportsbook(&mut sportsbook, &mut bundle, &engine, finished_at_ms)?;
    engine.finish_shadow_session_at(stop_reason, finished_at_ms);
    drop(controls);
    engine.set_running(false);
    drop(inputs);
    background_tasks.shutdown().await;
    if let Some(sampler) = sampler {
        sampler.finish().await;
    }
    let event_count = writer.events_written();
    writer.finish().map_err(|e| e.to_string())?;
    let bundle_summary = BundleSummary::from_engine(&engine, false, 0, simulated_fills)
        .map_err(|e| e.to_string())?;
    let bundle_path = bundle.finish(bundle_summary).map_err(|e| e.to_string())?;
    println!("Shadow run bundle: {}", bundle_path.display());
    let snapshot = engine.snapshot();
    let elapsed = finished_at_ms.saturating_sub(manifest.started_at_ms).max(0) as f64 / 60_000.0;
    let started_at = chrono::DateTime::from_timestamp_millis(manifest.started_at_ms)
        .ok_or("invalid recorded session start")?;
    let total_pnl = snapshot.total_pnl_usd;
    let pnl_sign = if total_pnl >= 0.0 { "+" } else { "" };
    let coverage_note = coverage.description();
    let report = format!(
        "Shadow session {stop_reason}\n{coverage_note}\nStarted: {}\nWall time: {:.1} minutes\nMarkets: {}\nStarting paper cash: ${:.2}\nFeed events: {}\nSimulated fills: {}\nRealized PnL: ${:.2}\nUnrealized PnL: ${:.2}\nFees: ${:.2}\nFinal mark-to-market PnL: {pnl_sign}${:.2}\nExecution assumptions: {}ms delay, {}ms max quote age, {:.1} bps adverse slippage\nStale opportunities skipped: {}\nEstimated spread/slippage cost: ${:.2}\nOpen positions: {}\nRecorded data: {} ({} events)",
        started_at.to_rfc3339(),
        elapsed,
        market_summary,
        manifest.initial_cash_usd,
        snapshot.events_processed,
        simulated_fills,
        snapshot.realized_pnl_usd,
        snapshot.unrealized_pnl_usd,
        snapshot.total_fees_usd,
        total_pnl,
        manifest.delay_ms,
        manifest.max_quote_age_ms,
        manifest.slippage_bps,
        snapshot.shadow_session.as_ref().map_or(0, |s| s.stale_opportunities),
        snapshot.shadow_session.as_ref().map_or(0.0, |s| s.estimated_slippage_cost_usd),
        snapshot.positions.iter().filter(|p| p.quantity.abs() > 1e-9).count(),
        output.display(),
        event_count,
    );
    println!("{report}");
    if let Some(exits) = engine.shadow_exit_comparison() {
        print_exit_estimate("Estimated exit at session end", &exits.latest);
        if let Some(earlier) = exits.five_minutes_ago {
            print_exit_estimate("Estimated exit about five minutes earlier", &earlier);
        }
        let mut history_path = output.as_os_str().to_os_string();
        history_path.push(".exits.json");
        let history_path = PathBuf::from(history_path);
        let saved = (|| -> Result<(), Box<dyn std::error::Error>> {
            let contents = serde_json::to_vec_pretty(&engine.shadow_exit_history())?;
            std::fs::File::create_new(&history_path)?.write_all(&contents)?;
            Ok(())
        })();
        match saved {
            Ok(()) => println!("Paper exit estimate history: {}", history_path.display()),
            Err(error) => eprintln!(
                "Could not save exit estimates to {}: {error}",
                history_path.display()
            ),
        }
    }
    if let Some(candidates) = engine.nfl_candidate_report() {
        println!("{candidates}");
    }
    if !headless {
        println!("Dashboard at {url}. Press Ctrl-C to stop it.");
        let _ = tokio::signal::ctrl_c().await;
    }
    server_task.abort();
    Ok("Shadow dashboard stopped".to_string())
}

fn print_exit_estimate(label: &str, sample: &strathub_engine::ShadowExitSample) {
    let timestamp = chrono::DateTime::from_timestamp_millis(sample.timestamp_ms)
        .map(|time| time.format("%H:%M:%S UTC").to_string())
        .unwrap_or_else(|| sample.timestamp_ms.to_string());
    if let Some(pnl) = sample.full_close_pnl_usd {
        println!(
            "{label} ({timestamp}): {pnl:+.2} USD PnL, after estimated exit fees of ${:.2}.",
            sample.exit_fees_usd
        );
    } else {
        println!(
            "{label} ({timestamp}): full close unavailable. {:.2} contracts could be sold, {:.2} remain. Gross proceeds ${:.2}, estimated exit fees ${:.2}.",
            sample.closeable_contracts, sample.unclosed_contracts, sample.proceeds_usd, sample.exit_fees_usd,
        );
    }
}

fn stop_exhausted_sportsbook(
    sportsbook: &mut Option<SportsbookClient>,
    bundle: &mut BundleWriter,
    engine: &EngineHandle,
    now_ms: i64,
) -> Result<(), String> {
    if sportsbook
        .as_ref()
        .is_some_and(SportsbookClient::quota_exhausted)
    {
        bundle
            .append(now_ms, BundleEvent::SportsbookQuotaExhausted)
            .map_err(|error| error.to_string())?;
        engine.stop_sportsbook_for_quota();
        *sportsbook = None;
        eprintln!("Sportsbook credits exhausted. Stopped polling for this session.");
    }
    Ok(())
}

async fn poll_sportsbook(
    client: SportsbookClient,
    games: Vec<strathub_feeds::SportsMarketPair>,
    sender: tokio::sync::mpsc::Sender<BundleEvent>,
) {
    let Some(last_kickoff) = games.iter().map(|game| game.kickoff_ms).max() else {
        return;
    };
    let mut interval = tokio::time::interval(Duration::from_millis(SPORTSBOOK_POLL_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut unavailable = false;
    loop {
        interval.tick().await;
        if chrono::Utc::now().timestamp_millis() >= last_kickoff {
            break;
        }
        let event = match client.nfl_refresh().await {
            Ok(refresh) => {
                let mut quotes = refresh.quotes;
                unavailable = false;
                quotes.retain(|quote| {
                    games.iter().any(|game| {
                        game.kickoff_ms.abs_diff(quote.kickoff_ms) <= 15 * 60_000
                            && game.home_team == quote.home_team
                            && game.away_team == quote.away_team
                    })
                });
                BundleEvent::Sportsbook {
                    quotes,
                    quota: Some(refresh.quota),
                }
            }
            Err(strathub_feeds::FeedError::SportsbookQuotaExhausted) => {
                let _ = sender.send(BundleEvent::SportsbookQuotaExhausted).await;
                break;
            }
            Err(error) if !unavailable => {
                unavailable = true;
                eprintln!("Sportsbook prior unavailable; using scoreboard fallback when quotes expire ({error})");
                BundleEvent::Gap {
                    source: "the_odds_api:draftkings".into(),
                }
            }
            Err(_) => continue,
        };
        if sender.send(event).await.is_err() {
            break;
        }
    }
}

async fn poll_sports_scores(
    sender: tokio::sync::mpsc::Sender<BundleEvent>,
    pairs: Vec<strathub_feeds::SportsMarketPair>,
) {
    let sports: BTreeSet<_> = pairs.iter().map(|pair| pair.sport).collect();
    let providers: Vec<_> = sports
        .into_iter()
        .filter_map(|sport| {
            let provider: Box<dyn GameStateProvider> = match sport {
                Sport::NcaaSoccer => {
                    Box::new(strathub_feeds::ncaa_soccer::NcaaSoccerScoreboard::new().ok()?)
                }
                _ => Box::new(EspnScoreboard::new(sport).ok()?),
            };
            Some((sport, provider))
        })
        .collect();
    let mut days = std::collections::BTreeMap::<_, Vec<_>>::new();
    for pair in pairs {
        if let Some(kickoff) = chrono::DateTime::from_timestamp_millis(pair.kickoff_ms) {
            let date = (kickoff - chrono::TimeDelta::hours(5)).date_naive();
            days.entry((pair.sport, date))
                .or_default()
                .push(pair.event_key);
        }
    }
    let mut interval = tokio::time::interval(Duration::from_secs(10));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut unavailable = BTreeSet::new();
    loop {
        interval.tick().await;
        for ((sport, date), keys) in &days {
            let Some((_, provider)) = providers.iter().find(|(configured, _)| configured == sport)
            else {
                continue;
            };
            let key = (*sport, *date);
            match provider.scoreboard(*date).await {
                Ok(states) => {
                    unavailable.remove(&key);
                    if sender
                        .send(BundleEvent::GameStates {
                            keys: keys.clone(),
                            states,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) if unavailable.insert(key) => {
                    let provider = if *sport == Sport::NcaaSoccer {
                        "NCAA"
                    } else {
                        "ESPN"
                    };
                    eprintln!("{provider} {} scoreboard unavailable for {date}. The next poll will retry.", sport.league_key());
                    if sender
                        .send(BundleEvent::Gap {
                            source: format!(
                                "{}_{}:{date}",
                                provider.to_ascii_lowercase(),
                                sport.league_key()
                            ),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                Err(_) => {}
            }
        }
    }
}

#[derive(serde::Serialize)]
struct NflScanRow {
    #[serde(flatten)]
    pair: strathub_feeds::NflMarketPair,
    quotes: [Option<NflQuote>; 3],
    usable: bool,
}

#[derive(serde::Serialize)]
struct NflQuote {
    bid: f64,
    ask: f64,
    ask_depth: f64,
    age_ms: i64,
}

async fn scan_nfl(limit: usize, min_top_depth: f64) -> Result<Vec<NflScanRow>, String> {
    scan_sports(Sport::Nfl, limit, min_top_depth).await
}

async fn scan_sports(
    sport: Sport,
    limit: usize,
    min_top_depth: f64,
) -> Result<Vec<NflScanRow>, String> {
    scan_sports_in_window(sport, limit, min_top_depth, None).await
}

async fn scan_sports_in_window(
    sport: Sport,
    limit: usize,
    min_top_depth: f64,
    window: Option<std::ops::RangeInclusive<i64>>,
) -> Result<Vec<NflScanRow>, String> {
    if !(1..=50).contains(&limit) {
        return Err("--limit must be between 1 and 50".into());
    }
    if !min_top_depth.is_finite() || min_top_depth <= 0.0 {
        return Err("--min-top-depth must be positive".into());
    }
    let kalshi = KalshiClient::new().map_err(|e| e.to_string())?;
    let poly = PolymarketClient::new().map_err(|e| e.to_string())?;
    let (ks, ps) = tokio::try_join!(
        kalshi.list_series_markets(sport.kalshi_game_series(), Some("open"), 1_000),
        poly.list_sports_game_markets(sport, limit),
    )
    .map_err(|e| e.to_string())?;
    let mut pairs = if let Some(rules) = strathub_feeds::college::market_rules(sport) {
        let mut dates: BTreeSet<_> = ps
            .iter()
            .filter_map(|market| market.game_start_ms)
            .filter(|kickoff| window.as_ref().is_none_or(|range| range.contains(kickoff)))
            .filter_map(chrono::DateTime::from_timestamp_millis)
            .flat_map(|start| {
                [4, 5].map(|hours| (start - chrono::TimeDelta::hours(hours)).date_naive())
            })
            .collect();
        if rules.allow_kalshi_only && !ks.is_empty() {
            let now = chrono::Utc::now().timestamp_millis();
            let endpoints = window
                .as_ref()
                .map_or([now, now], |window| [*window.start(), *window.end()]);
            dates.extend(
                endpoints
                    .into_iter()
                    .filter_map(chrono::DateTime::from_timestamp_millis)
                    .flat_map(|date| {
                        [4, 5].map(|hours| (date - chrono::TimeDelta::hours(hours)).date_naive())
                    }),
            );
        }
        let mut games = Vec::new();
        if !dates.is_empty() {
            match sport {
                Sport::NcaaSoccer => {
                    let scoreboard = strathub_feeds::ncaa_soccer::NcaaSoccerScoreboard::new()
                        .map_err(|error| error.to_string())?;
                    for date in dates {
                        games.extend(
                            scoreboard
                                .games(date)
                                .await
                                .map_err(|error| error.to_string())?,
                        );
                    }
                }
                _ => {
                    let scoreboard =
                        EspnScoreboard::new(sport).map_err(|error| error.to_string())?;
                    for date in dates {
                        games.extend(
                            scoreboard
                                .college_games(date)
                                .await
                                .map_err(|error| error.to_string())?,
                        );
                    }
                }
            }
        }
        strathub_feeds::college::pair_college_markets(sport, &ks, &ps, &games)
    } else {
        strathub_feeds::pair_sports_markets(sport, &ks, &ps)
    };
    pairs.retain(|pair| {
        window
            .as_ref()
            .is_none_or(|range| range.contains(&pair.kickoff_ms))
    });
    pairs.sort_by_key(|pair| pair.kickoff_ms);
    let mut rows = Vec::new();
    for pair in pairs {
        let kalshi_book = kalshi.fetch_orderbook(
            &pair.kalshi_market_id,
            chrono::Utc::now().timestamp_millis(),
        );
        let poly_books = async {
            let market = pair.polymarket.as_ref()?;
            let (yes, no) = tokio::join!(
                poly.fetch_orderbook(
                    &market.polymarket_market_id,
                    &market.polymarket_yes_token_id,
                    Outcome::Yes
                ),
                poly.fetch_orderbook(
                    &market.polymarket_market_id,
                    &market.polymarket_no_token_id,
                    Outcome::No
                ),
            );
            Some((yes.ok(), no.ok()))
        };
        let (kalshi_book, poly_books) = tokio::join!(kalshi_book, poly_books);
        let (y, n) = poly_books.unwrap_or((None, None));
        let now = chrono::Utc::now().timestamp_millis();
        let quotes = [kalshi_book.ok(), y, n].map(|book| {
            let book = book?;
            let ask = book.best_ask()?;
            Some(NflQuote {
                bid: book.best_bid()?.price.value(),
                ask: ask.price.value(),
                ask_depth: ask.size,
                age_ms: now.saturating_sub(book.timestamp_ms),
            })
        });
        let expected_quotes = if pair.polymarket.is_some() { 3 } else { 1 };
        let usable = quotes[..expected_quotes].iter().all(|q| {
            q.as_ref().is_some_and(|q| {
                (0..=30_000).contains(&q.age_ms)
                    && q.ask - q.bid <= 0.10
                    && q.ask_depth >= min_top_depth
            })
        });
        rows.push(NflScanRow {
            pair,
            quotes,
            usable,
        });
    }
    Ok(rows)
}

async fn run_nfl_scan(limit: usize, min_top_depth: f64, json: bool) -> Result<String, String> {
    let rows = scan_nfl(limit, min_top_depth).await?;
    if json {
        return serde_json::to_string_pretty(&rows).map_err(|e| e.to_string());
    }
    if rows.is_empty() {
        return Ok("No matching open NFL game markets found.".into());
    }
    let mut output = String::from("KALSHI MARKET                      POLY ID   ASK/DEPTH (Kalshi YES | Poly YES | Poly NO)    STATUS\n");
    for row in rows {
        let quotes = row
            .quotes
            .map(|q| match q {
                Some(q) => format!("{:.3}/{:.1}", q.ask, q.ask_depth),
                None => "unavailable".into(),
            })
            .join(" | ");
        output.push_str(&format!(
            "{:<34} {:<9} {:<42} {}\n",
            row.pair.kalshi_market_id,
            row.pair
                .market_id(strathub_core::Venue::Polymarket)
                .unwrap_or("—"),
            quotes,
            if row.usable {
                "eligible"
            } else {
                "thin, stale, or unavailable"
            }
        ));
    }
    Ok(output)
}

fn open_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut c = ProcessCommand::new("xdg-open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = ProcessCommand::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = ProcessCommand::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open browser: {e}"))
}

async fn run_server(
    host: String,
    port: u16,
    dataset: Option<PathBuf>,
    dataset_dir: PathBuf,
    replay_delay_ms: u64,
    ui_dir: Option<PathBuf>,
) -> Result<String, String> {
    let cfg = strathub_engine::EngineConfig {
        dataset_dir,
        webhook: None,
        ..strathub_engine::EngineConfig::default()
    };
    let engine = engine_for_dataset(cfg, dataset.as_deref())?;
    if let Some(path) = dataset {
        let mut feed = strathub_feeds::ReplayFeed::from_path(&path).map_err(|e| e.to_string())?;
        let bg = engine.clone();
        let delay = Duration::from_millis(replay_delay_ms);
        tokio::spawn(async move {
            let _ = bg.run_feed(&mut feed, Some(delay)).await;
        });
    }
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| format!("failed to bind {addr}: {e}"))?;
    println!("strathub-engine (paper mode) listening on http://{addr} (ws://{addr}/ws)");
    match ui_dir {
        Some(dir) => strathub_engine::serve_on_listener_with_static(listener, engine, dir)
            .await
            .map_err(|e| e.to_string())?,
        None => strathub_engine::serve_on_listener(listener, engine)
            .await
            .map_err(|e| e.to_string())?,
    }
    Ok("engine stopped".to_string())
}

async fn run_up(
    dataset: Option<PathBuf>,
    port: u16,
    no_open: bool,
    dev: bool,
) -> Result<String, String> {
    let url = if dev {
        "http://127.0.0.1:5173".to_string()
    } else {
        format!("http://127.0.0.1:{port}")
    };
    if dev {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut engine_command = ProcessCommand::new(exe);
        engine_command.args(["serve", "--host", "127.0.0.1", "--port", "8765"]);
        if let Some(path) = dataset.as_ref() {
            engine_command.arg("--dataset").arg(path);
        }
        let mut engine = engine_command
            .spawn()
            .map_err(|e| format!("failed to start engine: {e}"))?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let mut vite = match ProcessCommand::new(npm_binary())
            .args(["run", "dev", "--", "--host", "127.0.0.1", "--port", "5173"])
            .current_dir("ui")
            .spawn()
        {
            Ok(child) => child,
            Err(e) => {
                let _ = engine.kill();
                let _ = engine.wait();
                return Err(format!("failed to start Vite: {e}"));
            }
        };
        if !no_open {
            let _ = open_browser(&url);
        }
        println!(
            "Vite dashboard at {url}; engine API at http://127.0.0.1:8765. Press Ctrl-C to stop."
        );
        if let Err(e) = tokio::signal::ctrl_c().await {
            let _ = vite.kill();
            let _ = engine.kill();
            let _ = vite.wait();
            let _ = engine.wait();
            return Err(format!("failed waiting for Ctrl-C: {e}"));
        }
        let _ = vite.kill();
        let _ = engine.kill();
        let _ = vite.wait();
        let _ = engine.wait();
        return Ok("development stack stopped".into());
    }
    if ui_build_is_stale() {
        build_ui()?;
    }
    if !no_open {
        let _ = open_browser(&url);
    }
    run_server(
        "127.0.0.1".into(),
        port,
        dataset,
        PathBuf::from("data/samples"),
        250,
        Some(PathBuf::from("ui/dist")),
    )
    .await
}

fn doctor() -> String {
    let checks = [
        ("rustc", ["--version"].as_slice()),
        ("cargo", ["--version"].as_slice()),
        ("node", ["--version"].as_slice()),
        ("npm", ["--version"].as_slice()),
    ];
    checks
        .iter()
        .map(
            |(name, args)| match ProcessCommand::new(name).args(*args).output() {
                Ok(o) if o.status.success() => {
                    format!("OK   {name}: {}", String::from_utf8_lossy(&o.stdout).trim())
                }
                _ => format!("MISS {name}: install it and ensure it is on PATH"),
            },
        )
        .collect::<Vec<_>>()
        .join("\n")
}

fn dev_check() -> Result<String, String> {
    let checks: [(&str, &str, &[&str]); 6] = [
        ("Rust format", ".", &["cargo", "fmt", "--check"]),
        (
            "Rust clippy",
            ".",
            &[
                "cargo",
                "clippy",
                "--workspace",
                "--all-targets",
                "--",
                "-D",
                "warnings",
            ],
        ),
        ("Rust tests", ".", &["cargo", "test", "--workspace"]),
        (
            "Python tests",
            "sdk/python",
            &["python3", "-m", "unittest", "discover", "-s", "tests"],
        ),
        ("UI tests", "ui", &["npm", "test"]),
        ("UI build", "ui", &["npm", "run", "build"]),
    ];
    let mut rows = Vec::new();
    let mut failed = 0;
    for (label, dir, args) in checks {
        let status = ProcessCommand::new(args[0])
            .args(&args[1..])
            .current_dir(dir)
            .status()
            .map_err(|e| format!("{label} could not start: {e}"))?;
        if status.success() {
            rows.push(format!("PASS {label}"));
        } else {
            failed += 1;
            rows.push(format!("FAIL {label}: {status}"));
        }
    }
    rows.push(format!("{} of {} checks failed", failed, checks_len()));
    if failed == 0 {
        Ok(rows.join("\n"))
    } else {
        Err(rows.join("\n"))
    }
}

fn checks_len() -> usize {
    6
}

async fn run_cli(cli: Cli) -> Result<String, String> {
    match cli.command {
        Some(Command::PolymarketUsRehearse { fixture, journal }) => {
            polymarket_us_rehearsal::run(&fixture, &journal).map_err(|error| error.to_string())
        }
        Some(Command::KalshiDemoCheck {
            checkpoint,
            initialize_checkpoint,
        }) => {
            let client = demo_smoke::client_from_env()?;
            if let Some(path) = checkpoint {
                let current = client
                    .reconciliation_checkpoint()
                    .await
                    .map_err(|error| error.to_string())?;
                return demo_checkpoint::compare_or_create(&path, &current, initialize_checkpoint)
                    .map_err(|error| error.to_string());
            }
            let account = client
                .check_account()
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_string_pretty(&account).map_err(|error| error.to_string())
        }

        Some(Command::KalshiDemoSmoke {
            ticker,
            bid_cents,
            journal,
            confirm_demo: _,
        }) => demo_smoke::run(&ticker, bid_cents, &journal).await,
        Some(Command::KalshiDemoInspect { journal, active: _ }) => {
            demo_smoke::inspect(journal.as_deref()).await
        }
        Some(Command::KalshiDemoRoute {
            signal_id,
            ticker,
            bid_cents,
            observed_at,
            confirm_demo: _,
            recovery_test,
        }) => demo_smoke::route(&signal_id, &ticker, bid_cents, observed_at, recovery_test).await,
        Some(Command::KalshiDemoEnter {
            signal_id,
            ticker,
            max_cents,
            confirm_demo: _,
        }) => demo_smoke::enter(&signal_id, &ticker, max_cents).await,
        Some(Command::KalshiDemoReduce {
            signal_id,
            ticker,
            floor_cents,
            confirm_demo: _,
        }) => demo_smoke::reduce(&signal_id, &ticker, floor_cents).await,
        Some(Command::KalshiDemoStrategy {
            ticker,
            journal,
            samples,
            confirm_demo: _,
            max_bid_cents,
        }) => demo_strategy::run(&ticker, &journal, samples, max_bid_cents).await,
        Some(Command::KalshiDemoStrategyReplay { journal }) => demo_strategy::replay(&journal),
        Some(Command::KalshiDemoRecoveryReport {
            journal_dir,
            baseline,
            restart_receipt,
            strategy_journal,
        }) => demo_smoke::recovery_report(
            &journal_dir,
            baseline.as_deref(),
            &restart_receipt,
            strategy_journal.as_deref(),
        ),
        Some(Command::KalshiDemoAuditSettlement { ticker, reconcile }) => {
            demo_smoke::audit_settlement(&ticker, reconcile).await
        }
        Some(Command::KalshiDemoHalt) => demo_smoke::halt().await,
        Some(Command::KalshiDemoResume { confirm_demo: _ }) => demo_smoke::resume().await,
        None | Some(Command::Version) => Ok(format_version()),
        Some(Command::Doctor) => Ok(doctor()),
        Some(Command::KalshiProductionCheck {
            demo_checkpoint,
            expected_key_name,
            ticker,
            confirm_production_read: _,
            bid_cents,
            strategy_samples,
            max_cost_cents,
        }) => {
            let key_id = std::env::var("KALSHI_PRODUCTION_READ_KEY_ID").map_err(|_| {
                "Set KALSHI_PRODUCTION_READ_KEY_ID to a separate production read key"
            })?;
            let key_path = std::env::var_os("KALSHI_PRODUCTION_READ_PRIVATE_KEY_FILE")
                .map(PathBuf::from)
                .ok_or("Set KALSHI_PRODUCTION_READ_PRIVATE_KEY_FILE to its local PEM")?;
            let demo = std::fs::File::open(demo_checkpoint).map_err(|err| err.to_string())?;
            let demo = serde_json::from_reader(std::io::BufReader::new(demo))
                .map_err(|_| "Invalid demo account checkpoint")?;
            let client = strathub_feeds::kalshi_demo::KalshiProductionReadClient::from_key_file(
                &key_id, &key_path, &demo,
            )
            .map_err(|err| err.to_string())?;
            if let (Some(count), Some(cap)) = (strategy_samples, max_cost_cents) {
                return demo_strategy::rehearse_production(
                    &client,
                    &expected_key_name,
                    &ticker,
                    count,
                    cap,
                )
                .await;
            }
            if let (Some(bid), Some(cap)) = (bid_cents, max_cost_cents) {
                let report = client
                    .rehearse_bid(&expected_key_name, &ticker, bid, cap)
                    .await
                    .map_err(|error| error.to_string())?;
                return serde_json::to_string_pretty(&report).map_err(|error| error.to_string());
            }
            let state = client
                .check(&expected_key_name, &ticker)
                .await
                .map_err(|err| err.to_string())?;
            serde_json::to_string_pretty(&state).map_err(|err| err.to_string())
        }
        Some(Command::Dev {
            command: DevCommand::Check,
        }) => dev_check(),
        Some(Command::Up {
            dataset,
            port,
            no_open,
            dev,
        }) => run_up(dataset, port, no_open, dev).await,
        Some(Command::Shadow {
            nfl,
            sports,
            leagues,
            mode,
            max_games,
            nfl_fair_value,
            strategies,
            view,
            rehearse_restart,
            nfl_paper_fills,
            sportsbook_prior,
            sample_sportsbook,
            kalshi_market,
            polymarket_market,
            polymarket_yes_token,
            polymarket_no_token,
            duration_minutes,
            kalshi_poll_interval_ms,
            polymarket_depth_sample_ms,
            initial_cash_usd,
            max_exposure_usd,
            max_market_exposure_usd,
            max_event_exposure_usd,
            record_to,
            execution_delay_ms,
            max_quote_age_ms,
            slippage_bps,
        }) => {
            let manual_pair = kalshi_market
                .zip(polymarket_market)
                .zip(polymarket_yes_token.zip(polymarket_no_token))
                .map(|((kalshi, poly), (yes, no))| (kalshi, poly, yes, no));
            let selection = ShadowSelection::resolve(
                mode,
                nfl,
                sports,
                &leagues,
                &strategies,
                nfl_fair_value,
                nfl_paper_fills,
            )?;
            run_shadow(
                manual_pair,
                selection.sports,
                max_games,
                selection.nfl_fair_value,
                selection.nfl_in_game,
                selection.mean_reversion,
                view,
                rehearse_restart,
                selection.nfl_paper_fills,
                sportsbook_prior,
                sample_sportsbook,
                duration_minutes,
                kalshi_poll_interval_ms,
                polymarket_depth_sample_ms,
                initial_cash_usd,
                max_exposure_usd,
                max_market_exposure_usd,
                max_event_exposure_usd,
                record_to,
                execution_delay_ms,
                max_quote_age_ms,
                slippage_bps,
            )
            .await
        }
        Some(Command::NflScan {
            limit,
            min_top_depth,
            json,
        }) => run_nfl_scan(limit, min_top_depth, json).await,
        Some(Command::AuditNcaaCohort {
            bundle,
            check_results,
        }) => ncaa_audit::cohort(&bundle, check_results)
            .await
            .map_err(|error| error.to_string()),
        Some(Command::AuditNcaaRun { path }) => {
            ncaa_audit::report(&path).map_err(|e| e.to_string())
        }
        Some(Command::ReviewRun {
            path,
            compare_run,
            scorecard,
            allow_interrupted,
        }) => run_review::export(
            &path,
            compare_run.as_deref(),
            scorecard.as_deref(),
            allow_interrupted,
        )
        .map_err(|e| e.to_string()),
        Some(Command::AuditRun {
            path,
            allow_interrupted,
        }) => if allow_interrupted {
            run_audit::audit_stopped(&path)
        } else {
            run_audit::audit(&path)
        }
        .map_err(|e| e.to_string()),
        Some(Command::BenchmarkCrossVenue {
            path,
            compare_run,
            share_recorded_depth,
            minimum_edge_usd,
        }) => cross_venue_benchmark::benchmark(
            &path,
            &compare_run,
            minimum_edge_usd,
            share_recorded_depth,
        )
        .map_err(|err| err.to_string()),
        Some(Command::InspectRun { path }) => {
            shadow_bundle::inspect(&path).map_err(|e| e.to_string())
        }
        Some(Command::ReplayRun { path }) => {
            shadow_bundle::replay(&path).map_err(|e| e.to_string())
        }
        Some(Command::AnalyzeRun { path }) => {
            shadow_bundle::analytics(&path).map_err(|error| error.to_string())
        }
        Some(Command::CompareSignals {
            path,
            holdout_start_ms,
        }) => shadow_bundle::compare_signals(&path, holdout_start_ms).map_err(|e| e.to_string()),
        Some(Command::CompareNflPrior {
            path,
            holdout_start_ms,
        }) => shadow_bundle::nfl_prior::compare(&path, holdout_start_ms).map_err(|e| e.to_string()),
        Some(Command::CompareNflContext {
            path,
            benchmark,
            pregame_midpoint,
            holdout_start_ms,
        }) => shadow_bundle::nfl_prior::compare_context(
            &path,
            &benchmark,
            pregame_midpoint,
            holdout_start_ms,
        )
        .map_err(|e| e.to_string()),
        Some(Command::ComparePositionExits {
            path,
            strategy,
            profit_usd,
        }) => position_exit_compare::compare(&path, &strategy, profit_usd)
            .map_err(|error| error.to_string()),
        Some(Command::CompareRun {
            path,
            edge_profit_usd,
            cutoff_seconds_before_end,
        }) => exit_compare::compare(&path, edge_profit_usd, cutoff_seconds_before_end)
            .map_err(|error| error.to_string())
            .and_then(|report| {
                serde_json::to_string_pretty(&report).map_err(|error| error.to_string())
            }),
        Some(Command::ResumeShadow { path, view }) => resume_shadow(path, view).await,
        Some(Command::RecoverRun { path }) => {
            shadow_bundle::recover_run(&path).map_err(|error| error.to_string())
        }
        Some(Command::ReviewSettlements { path }) => shadow_bundle::review_settlements(&path)
            .await
            .map_err(|err| err.to_string()),
        Some(Command::CompareQuoteHistory { path }) => {
            shadow_bundle::compare_quote_history(&path).map_err(|err| err.to_string())
        }
        Some(Command::InspectDataset { path }) => format_dataset_summary(&path),
        Some(Command::Fetch {
            venue,
            market,
            series,
            token_id,
            interval,
            start_ts,
            end_ts,
            period_mins,
            settled,
            base_url,
            output,
        }) => {
            let outcome = settled.map(Into::into);
            let retry = RetryPolicy::default();
            let count = match venue {
                CliVenue::Kalshi => {
                    let url = base_url.unwrap_or_else(|| KALSHI_DEFAULT_BASE_URL.to_string());
                    let client =
                        KalshiClient::with_base_url(url, retry).map_err(|e| e.to_string())?;
                    let series_ticker = series.as_deref().unwrap_or(&market);
                    let end = if end_ts > 0 {
                        end_ts
                    } else {
                        chrono::Utc::now().timestamp()
                    };
                    let start = if start_ts > 0 {
                        start_ts
                    } else {
                        end.saturating_sub(86_400)
                    };
                    fetch_kalshi_history(
                        &client,
                        series_ticker,
                        &market,
                        start,
                        end,
                        period_mins,
                        outcome,
                        &output,
                    )
                    .await
                    .map_err(|e| e.to_string())?
                }
                CliVenue::Polymarket => {
                    let url = base_url.unwrap_or_else(|| POLYMARKET_CLOB_URL.to_string());
                    let client = PolymarketClient::with_urls(POLYMARKET_GAMMA_URL, url, retry)
                        .map_err(|e| e.to_string())?
                        .with_data_api_url(POLYMARKET_DATA_API_URL);
                    let tok = token_id
                        .ok_or_else(|| "--token-id is required for polymarket fetch".to_string())?;
                    let end = if end_ts > 0 {
                        end_ts
                    } else {
                        chrono::Utc::now().timestamp()
                    };
                    let start = if start_ts > 0 {
                        start_ts
                    } else {
                        end.saturating_sub(7 * 86_400)
                    };
                    fetch_polymarket_history_range(
                        &client, &market, &tok, &interval, start, end, outcome, &output,
                    )
                    .await
                    .map_err(|e| e.to_string())?
                }
            };
            Ok(format!("wrote {count} event(s) to {}", output.display()))
        }
        Some(Command::FetchPair {
            kalshi_series,
            kalshi_market,
            polymarket_market,
            polymarket_token_id,
            kalshi_settled,
            polymarket_settled,
            start_ts,
            end_ts,
            period_mins,
            interval,
            kalshi_base_url,
            polymarket_data_url,
            output,
        }) => {
            let end = if end_ts > 0 {
                end_ts
            } else {
                chrono::Utc::now().timestamp()
            };
            let start = if start_ts > 0 {
                start_ts
            } else {
                end.saturating_sub(7 * 86_400)
            };
            let kalshi = KalshiClient::with_base_url(
                kalshi_base_url.unwrap_or_else(|| KALSHI_DEFAULT_BASE_URL.to_string()),
                RetryPolicy::default(),
            )
            .map_err(|e| e.to_string())?;
            let poly = PolymarketClient::with_urls(
                POLYMARKET_GAMMA_URL,
                POLYMARKET_CLOB_URL,
                RetryPolicy::default(),
            )
            .map_err(|e| e.to_string())?
            .with_data_api_url(
                polymarket_data_url.unwrap_or_else(|| POLYMARKET_DATA_API_URL.to_string()),
            );
            let count = fetch_paired_history(
                &kalshi,
                &poly,
                &kalshi_series,
                &kalshi_market,
                &polymarket_market,
                &polymarket_token_id,
                start,
                end,
                period_mins,
                &interval,
                kalshi_settled.into(),
                polymarket_settled.into(),
                &output,
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(format!(
                "wrote {count} paired event(s) to {}",
                output.display()
            ))
        }
        Some(Command::Record {
            venue,
            markets,
            interval_ms,
            max_events,
            base_url,
            ws_url,
            output,
        }) => {
            let count = match venue {
                CliVenue::Kalshi => {
                    let url = base_url.unwrap_or_else(|| KALSHI_DEFAULT_BASE_URL.to_string());
                    let client = KalshiClient::with_base_url(url, RetryPolicy::default())
                        .map_err(|e| e.to_string())?;
                    let mut feed = KalshiPollingFeed::new(
                        client,
                        markets,
                        Duration::from_millis(interval_ms),
                        max_events,
                    );
                    record_feed(&mut feed, &output, max_events)
                        .await
                        .map_err(|e| e.to_string())?
                }
                CliVenue::Polymarket => {
                    let url = ws_url.unwrap_or_else(|| POLYMARKET_WS_URL.to_string());
                    let mut token_map = HashMap::new();
                    for tok in markets {
                        token_map.insert(tok.clone(), (tok, Outcome::Yes));
                    }
                    let mut feed = PolymarketWsFeed::connect(&url, token_map)
                        .await
                        .map_err(|e| e.to_string())?;
                    record_feed(&mut feed, &output, max_events)
                        .await
                        .map_err(|e| e.to_string())?
                }
            };
            Ok(format!("recorded {count} event(s) to {}", output.display()))
        }
        Some(Command::Backtest {
            dataset,
            strategy,
            kalshi_market,
            poly_market,
            initial_cash,
            max_exposure,
            params,
            output,
        }) => run_backtest_cmd(
            &dataset,
            strategy,
            &kalshi_market,
            &poly_market,
            initial_cash,
            max_exposure,
            &params,
            output.as_deref(),
        ),
        Some(Command::Optimize {
            dataset,
            strategy,
            kalshi_market,
            poly_market,
            grids,
            train_ratio,
            top,
        }) => run_optimize_cmd(
            &dataset,
            strategy,
            &kalshi_market,
            &poly_market,
            &grids,
            train_ratio,
            top,
        ),
        Some(Command::NflHoldoutEvidence { path, strategy }) => {
            nfl_holdout::report(&path, &strategy).map_err(|error| error.to_string())
        }
        Some(Command::NflHoldoutProgress { path, protocol }) => {
            nfl_holdout::progress(&path, &protocol).map_err(|error| error.to_string())
        }
        Some(Command::ExportNflModel {
            bundle,
            holdout_start_ms,
        }) => nfl_model_benchmark::export_bundles(&bundle, holdout_start_ms)
            .map_err(|err| err.to_string()),
        Some(Command::SportsbookSnapshot { league }) => {
            let key = std::env::var("ODDS_API_KEY")
                .map_err(|_| "Set ODDS_API_KEY in the environment for sportsbook research")?;
            let client = SportsbookClient::new(key).map_err(|error| error.to_string())?;
            let refresh = client
                .research_refresh(league)
                .await
                .map_err(|error| error.to_string())?;
            serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": 1, "league": league, "provider": "the_odds_api",
                "recorded_at_ms": chrono::Utc::now().timestamp_millis(),
                "quota": refresh.quota, "quotes": refresh.quotes,
            }))
            .map_err(|error| error.to_string())
        }
        Some(Command::CompareSportsbookResearch {
            snapshot,
            bundle,
            holdout_start_ms,
            check_results,
        }) => sportsbook_research::compare(&snapshot, &bundle, holdout_start_ms, check_results)
            .await
            .map_err(|error| error.to_string()),
        Some(Command::BenchmarkNflModel { path }) => {
            nfl_model_benchmark::benchmark(&path).map_err(|error| error.to_string())
        }
        Some(Command::FreezeStrategyScorecard {
            configuration,
            output,
            holdout_start,
            min_games,
            max_brier_score,
            max_settled_drawdown_usd,
        }) => scorecard_export::freeze(
            &configuration,
            &output,
            holdout_start.timestamp_millis(),
            min_games,
            max_brier_score,
            max_settled_drawdown_usd,
        )
        .map_err(|err| err.to_string()),
        Some(Command::ExportStrategyScorecard {
            protocol,
            configuration,
            bundle,
        }) => scorecard_export::export(&protocol, &configuration, &bundle)
            .map_err(|err| err.to_string()),
        Some(Command::StrategyScorecard { path, bundle }) => {
            scorecard::run(&path, &bundle).map_err(|e| e.to_string())
        }
        Some(Command::Serve {
            host,
            port,
            dataset,
            dataset_dir,
            replay_delay_ms,
            initial_cash,
            max_exposure,
            max_drawdown,
        }) => {
            let ui_dir = PathBuf::from("ui/dist");
            let cfg = strathub_engine::EngineConfig {
                initial_cash_usd: initial_cash,
                max_exposure_usd: max_exposure,
                max_drawdown_pct: max_drawdown,
                dataset_dir,
                webhook: None,
                risk_limits: strathub_engine::types::RiskLimits::default(),
                risk_limits_enabled: true,
            };
            let engine = engine_for_dataset(cfg, dataset.as_deref())?;
            if let Some(path) = dataset {
                let mut feed =
                    strathub_feeds::ReplayFeed::from_path(&path).map_err(|e| e.to_string())?;
                let bg = engine.clone();
                let delay = Duration::from_millis(replay_delay_ms);
                tokio::spawn(async move {
                    let _ = bg.run_feed(&mut feed, Some(delay)).await;
                });
            }
            let addr = format!("{host}:{port}");
            let listener = tokio::net::TcpListener::bind(&addr)
                .await
                .map_err(|e| format!("failed to bind {addr}: {e}"))?;
            println!("strathub-engine (paper mode) listening on http://{addr} (ws://{addr}/ws)");
            if ui_dir.join("index.html").exists() {
                strathub_engine::serve_on_listener_with_static(listener, engine, ui_dir)
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                strathub_engine::serve_on_listener(listener, engine)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Ok("engine stopped".to_string())
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run_cli(cli).await {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn supervised_shadow_requires_a_recording_and_resumes_without_another_checkpoint() {
        let start = [
            "strathub",
            "shadow",
            "--mode",
            "all-paper",
            "--rehearse-restart",
        ];
        assert!(Cli::try_parse_from(start.into_iter().chain(["--headless"])).is_err());
        assert!(Cli::try_parse_from(start.into_iter().chain(["--record-to", "paper.gz"])).is_err());
        let start = Cli::try_parse_from(start.into_iter().chain([
            "--record-to",
            "paper.gz",
            "--headless",
            "--port",
            "18766",
        ]))
        .unwrap();
        assert!(matches!(
            start.command,
            Some(Command::Shadow {
                rehearse_restart: true,
                view: ShadowView {
                    headless: true,
                    port: 18766,
                    ..
                },
                ..
            })
        ));
        let resume = ["strathub", "resume-shadow", "paper.gz.bundle", "--headless"];
        assert!(Cli::try_parse_from(resume.into_iter().chain(["--rehearse-restart"])).is_err());
        assert!(
            Cli::try_parse_from(resume.into_iter().chain(["--dashboard-dir", "missing-ui"]))
                .is_err()
        );
    }

    #[test]
    fn production_read_rehearsal_requires_one_source_and_a_cost_limit() {
        let args = [
            "strathub",
            "kalshi-production-check",
            "--ticker",
            "KXNFLGAME-TEST",
            "--demo-checkpoint",
            "demo.json",
            "--expected-key-name",
            "fixture",
        ];
        let parse =
            |extra: &[&str]| Cli::try_parse_from(args.into_iter().chain(extra.iter().copied()));
        assert!(parse(&[]).is_err());
        assert!(parse(&["--confirm-production-read"]).is_ok());
        assert!(parse(&["--confirm-production-read", "--max-cost-cents", "25"]).is_err());
        assert!(parse(&["--confirm-production-read", "--strategy-samples", "2"]).is_err());
        for source in ["--bid-cents", "--strategy-samples"] {
            assert!(parse(&[
                "--confirm-production-read",
                source,
                "2",
                "--max-cost-cents",
                "25"
            ])
            .is_ok());
            assert!(parse(&[
                "--confirm-production-read",
                source,
                "2",
                "--max-cost-cents",
                "0"
            ])
            .is_err());
        }
        assert!(parse(&[
            "--confirm-production-read",
            "--bid-cents",
            "20",
            "--strategy-samples",
            "2",
            "--max-cost-cents",
            "25"
        ])
        .is_err());
        assert!(parse(&["--confirm-production-read", "--confirm-demo"]).is_err());
    }

    #[test]
    fn kalshi_demo_strategy_arming_requires_an_explicit_price_cap() {
        let command = [
            "strathub",
            "kalshi-demo-strategy",
            "--ticker",
            "DEMO",
            "--journal",
            "log.json",
        ];
        assert!(Cli::try_parse_from(command).is_ok());
        assert!(Cli::try_parse_from(command.into_iter().chain(["--confirm-demo"])).is_err());
        assert!(Cli::try_parse_from(command.into_iter().chain(["--max-bid-cents", "25"])).is_err());
        assert!(Cli::try_parse_from(command.into_iter().chain([
            "--confirm-demo",
            "--max-bid-cents",
            "25"
        ]),)
        .is_ok());
    }

    #[test]
    fn shadow_deadline_respects_a_wall_clock_jump_without_monotonic_progress() {
        let now = tokio::time::Instant::now();
        let deadline = ShadowDeadline {
            wall_ms: 60_000,
            monotonic: now + Duration::from_secs(60),
        };
        assert!(!deadline.elapsed_at(59_999, now));
        assert!(deadline.elapsed_at(60_000, now));
        assert!(deadline.elapsed_at(120_000, now + Duration::from_secs(1)));
        assert!(deadline.elapsed_at(45_000, now + Duration::from_secs(60)));
    }

    #[test]
    fn all_paper_defaults_to_all_sports_and_honors_overrides() {
        assert!(Cli::try_parse_from(["strathub", "shadow", "--mode", "all"]).is_err());
        let default = ShadowSelection::resolve(
            Some(ShadowMode::AllPaper),
            false,
            vec![],
            &[],
            &[],
            false,
            false,
        )
        .unwrap();
        assert_eq!(default.sports, Sport::ALL.to_vec());
        assert_eq!(default.mean_reversion, Some(true));
        assert!(default.nfl_fair_value && default.nfl_paper_fills);
        assert!(default.nfl_in_game);

        let nba = ShadowSelection::resolve(
            Some(ShadowMode::AllPaper),
            false,
            vec![CliSport::Nba],
            &[],
            &[],
            false,
            false,
        )
        .unwrap();
        assert_eq!(nba.sports, vec![Sport::Nba]);
        assert_eq!(nba.mean_reversion, Some(true));
        assert!(!nba.nfl_fair_value && !nba.nfl_paper_fills);
        assert!(!nba.nfl_in_game);

        let cli = Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "all-paper",
            "--sports",
            "nba,nfl",
            "--strategies",
            "nfl-fair-value",
            "--duration-minutes",
            "120",
        ])
        .unwrap();
        let Some(Command::Shadow {
            mode,
            sports,
            strategies,
            duration_minutes,
            ..
        }) = cli.command
        else {
            panic!("expected a shadow command");
        };
        let selected =
            ShadowSelection::resolve(mode, false, sports, &[], &strategies, false, false).unwrap();
        assert_eq!(mode, Some(ShadowMode::AllPaper));
        assert_eq!(duration_minutes, 120);
        assert_eq!(selected.sports, vec![Sport::Nba, Sport::Nfl]);
        assert_eq!(selected.mean_reversion, Some(false));
        assert!(selected.nfl_paper_fills);
        assert!(!selected.nfl_in_game);
    }

    #[test]
    fn sports_expand_and_explicit_leagues_narrow_selection() {
        let run = |sports, leagues: &[Sport]| {
            ShadowSelection::resolve(None, false, sports, leagues, &[], false, false)
        };
        let mixed = run(
            vec![CliSport::Football, CliSport::Nfl, CliSport::Basketball],
            &[],
        )
        .unwrap();
        assert_eq!(mixed.sports.first(), Some(&Sport::Nfl));
        assert_eq!(
            mixed
                .sports
                .iter()
                .filter(|&&league| league == Sport::Nfl)
                .count(),
            1
        );
        assert!(mixed.sports.contains(&Sport::Nba));
        assert_eq!(
            run(
                vec![CliSport::Football, CliSport::Basketball],
                &[Sport::Nfl]
            )
            .unwrap()
            .sports,
            [Sport::Nfl]
        );
        assert_eq!(run(vec![], &[Sport::Nhl]).unwrap().sports, [Sport::Nhl]);
        assert!(run(vec![CliSport::Football], &[Sport::Nhl]).is_err());
        assert!(Cli::try_parse_from(["strathub", "shadow", "--leagues", "nfl"]).is_ok());
        assert!(Cli::try_parse_from(["strathub", "shadow", "--leagues", "football"]).is_err());
    }

    #[test]
    fn college_leagues_use_sport_groups_without_enabling_nfl_models() {
        let leagues = [
            (CliSport::Football, Sport::NcaaFootball),
            (CliSport::Basketball, Sport::NcaaBasketball),
            (CliSport::Basketball, Sport::NcaaWomensBasketball),
            (CliSport::Baseball, Sport::NcaaBaseball),
            (CliSport::Hockey, Sport::NcaaHockey),
            (CliSport::Soccer, Sport::NcaaSoccer),
        ];
        for (sport, league) in leagues {
            assert!(sport.leagues().contains(&league));
            let cli_name = league.league_key().replace('_', "-");
            assert_eq!(parse_league(&cli_name), Ok(league));
            let selection = ShadowSelection::resolve(
                Some(ShadowMode::AllPaper),
                false,
                vec![sport],
                &[league],
                &[],
                false,
                false,
            )
            .unwrap();
            assert_eq!(selection.sports, [league]);
            assert_eq!(selection.mean_reversion, Some(true));
            assert!(!selection.nfl_fair_value && !selection.nfl_in_game);
        }
    }

    #[test]
    fn shared_game_cap_reserves_a_slot_for_each_eligible_league() {
        let game = |sport, id, kickoff_ms| {
            serde_json::from_value(serde_json::json!({
                "sport": sport, "event_key": id, "away_team": "away",
                "home_team": "home", "kickoff_ms": kickoff_ms, "kalshi_market_id": id,
                "polymarket_market_id": id, "kalshi_yes_team": "home",
                "polymarket_yes_token_id": "1", "polymarket_no_token_id": "2"
            }))
            .unwrap()
        };
        let games = vec![
            game(Sport::Nba, "nba-first", 100),
            game(Sport::Nba, "nba-second", 101),
            game(Sport::Nfl, "nfl-first", 200),
        ];
        let selected = select_shadow_games(games, 2, BTreeSet::new());
        let keys: Vec<_> = selected
            .iter()
            .map(|game| game.event_key.as_str())
            .collect();
        assert_eq!(keys, vec!["nba-first", "nfl-first"]);
    }

    #[test]
    fn shadow_mode_accepts_explicit_overrides_and_keeps_manual_validation() {
        let parsed = Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "nfl-paper",
            "--max-games",
            "12",
            "--duration-minutes",
            "30",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Some(Command::Shadow {
                mode: Some(ShadowMode::NflPaper),
                max_games: 12,
                duration_minutes: 30,
                nfl_fair_value: false,
                nfl_paper_fills: false,
                sportsbook_prior: false,
                ..
            })
        ));

        assert!(Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "nfl-paper",
            "--nfl-fair-value",
            "--nfl-paper-fills",
            "--no-open",
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "nfl-paper",
            "--kalshi-market",
            "example",
        ])
        .is_err());
        assert!(Cli::try_parse_from(["strathub", "shadow", "--nfl", "--nfl-paper-fills"]).is_err());
        assert!(Cli::try_parse_from(["strathub", "shadow"]).is_err());
        assert!(Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "nfl-paper",
            "--max-games",
            "0",
        ])
        .is_err());
    }

    #[test]
    fn one_shot_sportsbook_research_is_distinct_from_strategy_polling() {
        let cli = Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "all-paper",
            "--leagues",
            "nba,nhl",
            "--sample-sportsbook",
            "nba,nhl",
        ])
        .unwrap();
        assert!(matches!(cli.command, Some(Command::Shadow {
            sportsbook_prior:false, sample_sportsbook, ..
        }) if sample_sportsbook == vec![Sport::Nba,Sport::Nhl]));
        assert!(Cli::try_parse_from([
            "strathub",
            "shadow",
            "--mode",
            "nfl-paper",
            "--sportsbook-prior",
            "--sample-sportsbook",
            "nfl"
        ])
        .is_err());
        assert!(sportsbook_research::Sampler::new(&[Sport::Nba], &[Sport::Nfl]).is_err());
        assert!(sportsbook_research::Sampler::new(&[Sport::Mls], &[Sport::Mls]).is_err());
        assert!(sportsbook_research::Sampler::new(&[], &[Sport::Nba])
            .unwrap()
            .is_none());
    }

    #[test]
    fn shadow_accepts_multiple_sports_without_enabling_the_nfl_fair_model() {
        let parsed = Cli::try_parse_from([
            "strathub",
            "shadow",
            "--sports",
            "nba,nhl,mls",
            "--max-games",
            "12",
        ])
        .unwrap();
        assert!(matches!(
            parsed.command,
            Some(Command::Shadow {
                sports,
                nfl_fair_value: false,
                ..
            }) if sports == vec![CliSport::Nba, CliSport::Nhl, CliSport::Mls]
        ));
    }

    #[tokio::test]
    async fn in_game_strategy_requires_nfl_discovery() {
        let args = |sports| {
            Cli::try_parse_from([
                "strathub",
                "shadow",
                "--sports",
                sports,
                "--strategies",
                "nfl-in-game",
                "--sportsbook-prior",
            ])
            .unwrap()
        };
        assert!(matches!(
            args("nfl").command,
            Some(Command::Shadow { strategies, sportsbook_prior: true, .. })
                if strategies == vec![ShadowStrategy::NflInGame]
        ));
        let error = run_cli(args("nba")).await.unwrap_err();
        assert!(error.contains("NFL strategies require NFL discovery"));
    }

    #[test]
    fn parses_fetch_record_and_version_commands() {
        let ver = Cli::try_parse_from(["strathub", "version"]).unwrap();
        assert!(matches!(ver.command, Some(Command::Version)));

        let fetch = Cli::try_parse_from([
            "strathub",
            "fetch",
            "--venue",
            "kalshi",
            "--market",
            "KXFED-25DEC",
            "--settled",
            "yes",
            "--output",
            "out.ndjson.gz",
        ])
        .unwrap();
        assert!(matches!(
            fetch.command,
            Some(Command::Fetch {
                venue: CliVenue::Kalshi,
                settled: Some(CliOutcome::Yes),
                ..
            })
        ));

        let rec = Cli::try_parse_from([
            "strathub",
            "record",
            "--venue",
            "polymarket",
            "--markets",
            "100001,100002",
            "--max-events",
            "10",
            "--output",
            "live.ndjson.gz",
        ])
        .unwrap();
        assert!(matches!(
            rec.command,
            Some(Command::Record {
                venue: CliVenue::Polymarket,
                max_events: Some(10),
                ..
            })
        ));

        let pair = Cli::try_parse_from([
            "strathub",
            "fetch-pair",
            "--kalshi-series",
            "KXFEDDECISION",
            "--kalshi-market",
            "KXFEDDECISION-26DEC-H25",
            "--polymarket-market",
            "3215008",
            "--polymarket-token-id",
            "111662",
            "--kalshi-settled",
            "yes",
            "--polymarket-settled",
            "yes",
            "--output",
            "fed.ndjson.gz",
        ])
        .unwrap();
        assert!(matches!(
            pair.command,
            Some(Command::FetchPair {
                kalshi_settled: CliOutcome::Yes,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["strathub", "up", "--port", "9001", "--no-open"])
                .unwrap()
                .command,
            Some(Command::Up {
                port: 9001,
                no_open: true,
                ..
            })
        ));
        assert!(matches!(
            Cli::try_parse_from(["strathub", "up", "--dev"])
                .unwrap()
                .command,
            Some(Command::Up { dev: true, .. })
        ));
        assert!(matches!(
            Cli::try_parse_from(["strathub", "doctor"]).unwrap().command,
            Some(Command::Doctor)
        ));
        assert!(matches!(
            Cli::try_parse_from(["strathub", "dev", "check"])
                .unwrap()
                .command,
            Some(Command::Dev {
                command: DevCommand::Check
            })
        ));

        assert!(Cli::try_parse_from(["strathub", "bogus"]).is_err());
        assert!(Cli::try_parse_from([
            "strathub",
            "record",
            "--venue",
            "kalshi",
            "--output",
            "live.ndjson.gz",
        ])
        .is_err());
    }

    #[test]
    fn discovers_paired_markets_from_recent_replay_dataset() {
        let dataset = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/samples/fed_decision_dec_2026.ndjson.gz");
        assert_eq!(
            paired_markets_in_dataset(&dataset).unwrap(),
            Some(("KXFEDDECISION-26DEC-H25".to_string(), "3215008".to_string()))
        );
    }

    #[tokio::test]
    async fn inspect_dataset_reads_checked_in_sample() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/fixtures/fed_rate_2025_synthetic.ndjson");
        let out = run_cli(Cli {
            command: Some(Command::InspectDataset { path: sample }),
        })
        .await
        .unwrap();
        assert!(out.contains("events: 19"));
        assert!(out.contains("books=14"));
        assert!(out.contains("trades=3"));
        assert!(out.contains("settlements=2"));
        assert!(out.contains("venues: kalshi, polymarket"));

        let ver = run_cli(Cli {
            command: Some(Command::Version),
        })
        .await
        .unwrap();
        let default_ver = run_cli(Cli { command: None }).await.unwrap();
        assert_eq!(ver, default_ver);
        assert!(ver.contains(strathub_core::VERSION));
        assert!(ver.contains("strathub-core="));
        assert!(ver.contains("strathub-feeds="));
        assert!(ver.contains("strathub-engine="));

        let err = run_cli(Cli {
            command: Some(Command::Fetch {
                venue: CliVenue::Polymarket,
                market: "512345".to_string(),
                series: None,
                token_id: None,
                interval: "1d".to_string(),
                start_ts: 0,
                end_ts: 0,
                period_mins: 60,
                settled: None,
                base_url: None,
                output: PathBuf::from("unused.ndjson"),
            }),
        })
        .await
        .unwrap_err();
        assert!(err.contains("--token-id"));
    }

    #[tokio::test]
    async fn fetch_kalshi_passes_explicit_time_range() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"candlesticks":[{"end_period_ts":150,"yes_bid":{"close":40},"yes_ask":{"close":42},"price":{"close":41},"volume":50}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
            req
        });

        let out_path =
            std::env::temp_dir().join(format!("strathub_cli_fetch_{}.ndjson", std::process::id()));
        let msg = run_cli(Cli {
            command: Some(Command::Fetch {
                venue: CliVenue::Kalshi,
                market: "KXTEST".to_string(),
                series: Some("KXSERIES".to_string()),
                token_id: None,
                interval: "1d".to_string(),
                start_ts: 100,
                end_ts: 200,
                period_mins: 60,
                settled: Some(CliOutcome::Yes),
                base_url: Some(format!("http://{addr}")),
                output: out_path.clone(),
            }),
        })
        .await
        .unwrap();
        let req = server.await.unwrap();
        let _ = std::fs::remove_file(&out_path);
        assert!(msg.contains("wrote 2 event(s)"));
        assert!(req.contains("start_ts=100"));
        assert!(req.contains("end_ts=200"));
    }

    #[tokio::test]
    async fn backtest_and_optimize_run_on_checked_in_sample() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/fixtures/fed_rate_2025_synthetic.ndjson");
        let artifact =
            std::env::temp_dir().join(format!("strathub_cli_bt_{}.json.gz", std::process::id()));

        let bt = run_cli(Cli {
            command: Some(Command::Backtest {
                dataset: sample.clone(),
                strategy: CliStrategy::Arb,
                kalshi_market: "KXFED-25DEC-T425".to_string(),
                poly_market: "pm-fed-dec-2025".to_string(),
                initial_cash: 10_000.0,
                max_exposure: 5_000.0,
                params: vec!["min_edge_usd=0.01".to_string(), "order_size=10".to_string()],
                output: Some(artifact.clone()),
            }),
        })
        .await
        .unwrap();
        assert!(bt.contains("Cross-Venue Binary Arbitrage"));
        assert!(bt.contains("artifact:"));
        assert!(artifact.exists());
        let _ = std::fs::remove_file(&artifact);

        let opt = run_cli(Cli {
            command: Some(Command::Optimize {
                dataset: sample,
                strategy: CliStrategy::Arb,
                kalshi_market: "KXFED-25DEC-T425".to_string(),
                poly_market: "pm-fed-dec-2025".to_string(),
                grids: vec![
                    "min_edge_usd:0.01:0.03:0.01".to_string(),
                    "order_size:5:10:5".to_string(),
                ],
                train_ratio: 0.70,
                top: 3,
            }),
        })
        .await
        .unwrap();
        assert!(opt.contains("6 candidate(s)"));
        assert!(opt.contains("#1 score="));

        let serve_cli = Cli::try_parse_from([
            "strathub",
            "serve",
            "--port",
            "9000",
            "--dataset",
            "data/fixtures/fed_rate_2025_synthetic.ndjson",
        ])
        .unwrap();
        assert!(matches!(
            serve_cli.command,
            Some(Command::Serve { port: 9000, .. })
        ));

        let real_dataset = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/samples/fed_decision_dec_2026.ndjson.gz");
        let real_bt = run_cli(Cli {
            command: Some(Command::Backtest {
                dataset: real_dataset.clone(),
                strategy: CliStrategy::Arb,
                kalshi_market: "KXFEDDECISION-26DEC-H25".into(),
                poly_market: "3215008".into(),
                initial_cash: 10_000.0,
                max_exposure: 5_000.0,
                params: vec!["min_edge_usd=0.01".into(), "order_size=5".into()],
                output: None,
            }),
        })
        .await
        .unwrap();
        assert!(real_bt.contains("events: 4673"));
        let real_opt = run_cli(Cli {
            command: Some(Command::Optimize {
                dataset: real_dataset,
                strategy: CliStrategy::Arb,
                kalshi_market: "KXFEDDECISION-26DEC-H25".into(),
                poly_market: "3215008".into(),
                grids: vec!["min_edge_usd:0.01:0.02:0.01".into()],
                train_ratio: 0.70,
                top: 2,
            }),
        })
        .await
        .unwrap();
        assert!(real_opt.contains("2 candidate(s)"));

        let nba_dataset = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/samples/nba_lakers_nuggets_dec_2026.ndjson.gz");
        let nba_bt = run_cli(Cli {
            command: Some(Command::Backtest {
                dataset: nba_dataset.clone(),
                strategy: CliStrategy::Arb,
                kalshi_market: "KXNBAGAME-26DEC19LALDEN-LAL".into(),
                poly_market: "7597024".into(),
                initial_cash: 10_000.0,
                max_exposure: 5_000.0,
                params: vec!["min_edge_usd=0.01".into(), "order_size=5".into()],
                output: None,
            }),
        })
        .await
        .unwrap();
        assert!(nba_bt.contains("events: 63"));
        let nba_opt = run_cli(Cli {
            command: Some(Command::Optimize {
                dataset: nba_dataset,
                strategy: CliStrategy::Arb,
                kalshi_market: "KXNBAGAME-26DEC19LALDEN-LAL".into(),
                poly_market: "7597024".into(),
                grids: vec!["min_edge_usd:0.01:0.02:0.01".into()],
                train_ratio: 0.70,
                top: 2,
            }),
        })
        .await
        .unwrap();
        assert!(nba_opt.contains("2 candidate(s)"));
    }
}
