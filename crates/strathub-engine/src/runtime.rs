use crate::metrics::{ProcessMetrics, ProcessMonitor};
use crate::nfl_fair::{Candidate, Inputs, NflFair, IN_GAME_ID, STRATEGY_ID};
use crate::risk;
use crate::shadow_exits::{self, ShadowExitComparison, ShadowExitSample};
use crate::sports::TrackedGame;
use crate::types::{
    EngineConfig, EngineEvent, EngineSnapshot, ExecutionReport, LogEntry, PaperFill, PnlBreakdown,
    RoutingHold, ShadowSessionStatus, StrategySummary, TradingMode,
};
use crate::webhooks::{WebhookConfig, WebhookNotifier, WebhookPlatform};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use strathub_core::{
    BacktestConfig, CoreError, CrossVenueArbStrategy, DrawdownKillSwitch, ExecutionSimulator,
    FeeSchedule, Fill, MeanReversionMmStrategy, OrderBook, OrderSide, Outcome, PositionKey,
    Strategy, StrategyContext, StrategyParams, Venue,
};
use strathub_feeds::{FeedError, FeedEvent, MarketFeed, Sport};
use tokio::sync::broadcast;

const MAX_RECENT_FILLS: usize = 200;
const MAX_RECENT_LOGS: usize = 300;
const MAX_RECENT_EXECUTION_REPORTS: usize = 200;
const EVENT_CHANNEL_CAPACITY: usize = 512;

struct RegisteredStrategy {
    strategy: Box<dyn Strategy>,
    enabled: bool,
}

struct EngineInner {
    config: EngineConfig,
    running: bool,
    events_processed: u64,
    pnl_timestamp_ms: Option<i64>,
    market_sports: BTreeMap<(Venue, String), strathub_feeds::Sport>,
    market_events: BTreeMap<(Venue, String), Option<String>>,
    control_revision: u64,
    simulator: ExecutionSimulator,
    kill_switch: DrawdownKillSwitch,
    strategies: BTreeMap<String, RegisteredStrategy>,
    routing_holds: BTreeMap<String, RoutingHold>,
    accounting_hold: Option<RoutingHold>,
    feed_watchdog_enabled: bool,
    market_feed_hold: Option<RoutingHold>,
    nfl_feed_hold: Option<RoutingHold>,
    latest_books: BTreeMap<(Venue, String, Outcome), OrderBook>,
    execution_books: BTreeMap<(Venue, String, Outcome), OrderBook>,
    shared_execution_depth: bool,
    recent_fills: VecDeque<PaperFill>,
    recent_logs: VecDeque<LogEntry>,
    recent_execution_reports: VecDeque<ExecutionReport>,
    monitor: ProcessMonitor,
    shadow_session: Option<ShadowSessionStatus>,
    shadow_restart_at_ms: Option<i64>,
    shadow_exits: VecDeque<ShadowExitSample>,
    tracked_games: Vec<TrackedGame>,
    sportsbook_quota_exhausted: bool,
    nfl_require_pregame_prior: bool,
    finished_sports_games: BTreeSet<(strathub_feeds::Sport, String)>,
    nfl_venue_local_exits: bool,
    nfl_strategies: BTreeMap<&'static str, NflFair>,
    shadow_execution_delay_ms: u64,
    shadow_max_quote_age_ms: u64,
    shadow_slippage_bps: f64,
    risk_day: Option<i64>,
    risk_day_start_equity_usd: f64,
}

/// Removes the depth used by a paper fill from its source quote.
pub fn consume_executed_depth(book: &mut OrderBook, fill: &Fill, complementary: bool) {
    let levels = match (fill.side, complementary) {
        (OrderSide::Buy, false) | (OrderSide::Sell, true) => &mut book.asks,
        (OrderSide::Sell, false) | (OrderSide::Buy, true) => &mut book.bids,
    };
    let mut remaining = fill.filled_quantity;
    for level in levels.iter_mut() {
        let consumed = remaining.min(level.size);
        level.size -= consumed;
        remaining -= consumed;
        if remaining <= 1e-9 {
            break;
        }
    }
    levels.retain(|level| level.size > 1e-9);
}

fn set_feed_hold(hold: &mut Option<RoutingHold>, reason: Option<&str>, now_ms: i64) -> bool {
    if hold.as_ref().map(|hold| hold.reason.as_str()) == reason {
        return false;
    }
    *hold = reason.map(|reason| RoutingHold {
        since_ms: now_ms,
        reason: reason.into(),
        requires_review: false,
    });
    true
}

impl EngineInner {
    fn sample_shadow_exit(&mut self, timestamp_ms: i64) {
        let sample = shadow_exits::estimate(
            &self.simulator,
            if self.shared_execution_depth {
                &self.execution_books
            } else {
                &self.latest_books
            },
            timestamp_ms,
            self.shadow_execution_delay_ms,
            self.shadow_max_quote_age_ms,
            self.shadow_slippage_bps,
        );
        if self.shadow_exits.len() == shadow_exits::MAX_SAMPLES {
            self.shadow_exits.pop_front();
        }
        self.shadow_exits.push_back(sample);
    }

    fn pnl_breakdown(&self) -> Vec<PnlBreakdown> {
        let mut groups = BTreeMap::new();
        for position in self.simulator.ledger().all_positions() {
            let sport = self
                .market_sports
                .get(&(position.key.venue, position.key.market_id.clone()))
                .copied();
            let amount = groups
                .entry((&position.key.strategy_id, sport))
                .or_insert(0.0);
            *amount += position.realized_pnl_usd + position.unrealized_pnl();
        }
        groups
            .into_iter()
            .map(|((strategy_id, sport), pnl_usd)| PnlBreakdown {
                strategy_id: strategy_id.clone(),
                sport,
                pnl_usd,
            })
            .collect()
    }

    fn track_market_event(&mut self, venue: Venue, market: &str, event: &str) {
        self.market_events
            .entry((venue, market.to_owned()))
            .and_modify(|known| {
                if known.as_deref() != Some(event) {
                    *known = None;
                }
            })
            .or_insert_with(|| Some(event.to_owned()));
    }

    fn scoped_risk_rejection(&self, intent: &strathub_core::OrderIntent) -> Option<String> {
        let limits = &self.config.risk_limits;
        if intent.side != strathub_core::OrderSide::Buy
            || (limits.max_market_exposure_usd.is_none() && limits.max_event_exposure_usd.is_none())
        {
            return None;
        }
        let key = (intent.venue, intent.market_id.clone());
        let event = self.market_events.get(&key).and_then(Option::as_ref);
        let mut market_exposure = 0.0;
        let mut event_exposure = event.map(|_| 0.0);
        for position in self.simulator.ledger().all_positions() {
            if position.cost_basis_usd <= 0.0 {
                continue;
            }
            let venue = position.key.venue;
            let market = &position.key.market_id;
            if venue == intent.venue && market == &intent.market_id {
                market_exposure += position.cost_basis_usd;
            }
            if let Some(exposure) = event_exposure.as_mut() {
                match self
                    .market_events
                    .get(&(venue, market.clone()))
                    .and_then(Option::as_ref)
                {
                    Some(position_event) if Some(position_event) == event => {
                        *exposure += position.cost_basis_usd;
                    }
                    Some(_) => {}
                    None => {
                        // An unmapped open position cannot safely be allocated to an event.
                        event_exposure = None;
                    }
                }
            }
        }
        risk::scoped_rejection(intent, limits, market_exposure, event_exposure)
    }

    fn push_execution_report(&mut self, report: &ExecutionReport) {
        if self.recent_execution_reports.len() >= MAX_RECENT_EXECUTION_REPORTS {
            self.recent_execution_reports.pop_front();
        }
        self.recent_execution_reports.push_back(report.clone());
    }

    fn push_log(&mut self, level: &str, message: impl Into<String>) -> LogEntry {
        let entry = LogEntry {
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            level: level.to_string(),
            message: message.into(),
        };
        if self.recent_logs.len() >= MAX_RECENT_LOGS {
            self.recent_logs.pop_front();
        }
        self.recent_logs.push_back(entry.clone());
        entry
    }

    fn strategy_summary(reg: &RegisteredStrategy) -> StrategySummary {
        StrategySummary {
            id: reg.strategy.id().to_string(),
            name: reg.strategy.name().to_string(),
            enabled: reg.enabled,
            shadow_only: false,
            routing_hold: None,
            params: reg.strategy.params().clone(),
            param_schema: reg.strategy.param_schema(),
        }
    }
    fn sticky_routing_hold(&self, id: &str) -> Option<&RoutingHold> {
        self.accounting_hold
            .as_ref()
            .or_else(|| self.routing_holds.get(id))
    }

    fn routing_hold(&self, id: &str) -> Option<&RoutingHold> {
        self.sticky_routing_hold(id)
            .or(self.market_feed_hold.as_ref())
            .or(self
                .nfl_feed_hold
                .as_ref()
                .filter(|_| self.nfl_strategies.contains_key(id)))
    }

    fn intent_routing_hold(&self, intent: &strathub_core::OrderIntent) -> Option<&RoutingHold> {
        if self.nfl_venue_local_exits
            && intent.strategy_id == IN_GAME_ID
            && intent.side == OrderSide::Sell
        {
            self.sticky_routing_hold(&intent.strategy_id)
        } else {
            self.routing_hold(&intent.strategy_id)
        }
    }

    fn required_shadow_venues(&self) -> impl Iterator<Item = Venue> {
        let needs_polymarket = self.tracked_games.is_empty()
            || self
                .tracked_games
                .iter()
                .any(|game| game.pair.requires_polymarket());
        [Venue::Kalshi, Venue::Polymarket]
            .into_iter()
            .filter(move |venue| *venue == Venue::Kalshi || needs_polymarket)
    }

    fn update_feed_holds(&mut self, now_ms: i64) -> bool {
        let fresh_book = |book: &OrderBook| {
            let age = now_ms.saturating_sub(book.timestamp_ms);
            age >= 0
                && (age as u64).saturating_add(self.shadow_execution_delay_ms)
                    <= self.shadow_max_quote_age_ms
                && book.best_bid().is_some()
                && book.best_ask().is_some()
        };
        let market_reason = self
            .required_shadow_venues()
            .find(|venue| {
                !self
                    .latest_books
                    .values()
                    .any(|book| book.venue == *venue && fresh_book(book))
            })
            .map(|venue| match venue {
                Venue::Kalshi => "Waiting for fresh two-sided Kalshi quotes",
                Venue::Polymarket => "Waiting for fresh two-sided Polymarket quotes",
            });
        let nfl_ready = self.tracked_games.iter().any(|game| {
            game.pair.sport == Sport::Nfl
                && game.state.as_ref().is_some_and(|state| {
                    (0..=crate::nfl_fair::MAX_SCORE_AGE_MS)
                        .contains(&now_ms.saturating_sub(state.observed_at_ms))
                })
                && game.pair.polymarket.is_some()
                && game.pair.venue_markets().all(|(venue, market)| {
                    self.latest_books.values().any(|book| {
                        book.venue == venue && book.market_id == market && fresh_book(book)
                    })
                })
        });
        let nfl_reason = (!self.nfl_strategies.is_empty() && !nfl_ready)
            .then_some("Waiting for an NFL game with a fresh scoreboard and quotes on both venues");
        let market_changed = set_feed_hold(&mut self.market_feed_hold, market_reason, now_ms);
        let nfl_changed = set_feed_hold(&mut self.nfl_feed_hold, nfl_reason, now_ms);
        if market_changed || nfl_changed {
            for strategy in self.nfl_strategies.values_mut() {
                if self.nfl_venue_local_exits && strategy.id == IN_GAME_ID {
                    strategy.clear_pending_entries();
                } else {
                    strategy.clear_pending();
                }
            }
        }
        market_changed || nfl_changed
    }

    fn with_routing_hold(&self, mut summary: StrategySummary) -> StrategySummary {
        summary.routing_hold = self.routing_hold(&summary.id).cloned();
        summary
    }

    fn strategy_summaries(&self) -> Vec<StrategySummary> {
        self.strategies
            .values()
            .map(Self::strategy_summary)
            .chain(self.nfl_strategies.values().map(NflFair::summary))
            .map(|summary| self.with_routing_hold(summary))
            .collect()
    }
}

/// Cheaply cloneable handle to a headless StratHub v3 paper-trading engine instance.
#[derive(Clone)]
pub struct EngineHandle {
    inner: Arc<Mutex<EngineInner>>,
    events_tx: broadcast::Sender<EngineEvent>,
    notifier: WebhookNotifier,
    #[cfg(test)]
    contention_lock_wait_us: Arc<Mutex<Vec<u64>>>,
    pub(crate) shadow_controls:
        Option<tokio::sync::mpsc::Sender<crate::shadow_control::ShadowControlRequest>>,
}

impl EngineHandle {
    /// Creates a new paper-trading engine with no strategies registered yet.
    pub fn new(config: EngineConfig) -> Result<Self, CoreError> {
        risk::validate_limits(&config.risk_limits).map_err(|reason| CoreError::InvalidParam {
            name: "risk_limits".into(),
            value: 0.0,
            reason,
        })?;
        let simulator = ExecutionSimulator::new(config.initial_cash_usd, config.max_exposure_usd)?;
        let kill_switch =
            DrawdownKillSwitch::new(config.initial_cash_usd, config.max_drawdown_pct)?;
        let initial_cash_usd = config.initial_cash_usd;
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Ok(Self {
            inner: Arc::new(Mutex::new(EngineInner {
                config,
                running: true,
                events_processed: 0,
                pnl_timestamp_ms: None,
                market_sports: BTreeMap::new(),
                market_events: BTreeMap::new(),
                control_revision: 0,
                simulator,
                kill_switch,
                strategies: BTreeMap::new(),
                routing_holds: BTreeMap::new(),
                accounting_hold: None,
                feed_watchdog_enabled: false,
                market_feed_hold: None,
                nfl_feed_hold: None,
                latest_books: BTreeMap::new(),
                execution_books: BTreeMap::new(),
                shared_execution_depth: true,
                recent_fills: VecDeque::new(),
                recent_logs: VecDeque::new(),
                recent_execution_reports: VecDeque::new(),
                monitor: ProcessMonitor::new(),
                shadow_session: None,
                shadow_restart_at_ms: None,
                shadow_exits: VecDeque::new(),
                tracked_games: Vec::new(),
                sportsbook_quota_exhausted: false,
                nfl_require_pregame_prior: false,
                finished_sports_games: BTreeSet::new(),
                nfl_venue_local_exits: false,
                nfl_strategies: BTreeMap::new(),
                shadow_execution_delay_ms: 250,
                shadow_max_quote_age_ms: 5_000,
                shadow_slippage_bps: 50.0,
                risk_day: None,
                risk_day_start_equity_usd: initial_cash_usd,
            })),
            events_tx,
            notifier: WebhookNotifier::new(),
            #[cfg(test)]
            contention_lock_wait_us: Arc::new(Mutex::new(Vec::new())),
            shadow_controls: None,
        })
    }

    /// Reports the checks required before any venue demo integration can be enabled.
    pub fn demo_readiness(&self) -> crate::DemoReadiness {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        risk::demo_readiness(&inner.config)
    }

    /// Creates an engine pre-loaded with the default native arb and mean-reversion strategies.
    pub fn with_default_strategies(config: EngineConfig) -> Result<Self, CoreError> {
        Self::with_default_strategies_for_markets(config, "KXFED-25DEC-T425", "pm-fed-dec-2025")
    }

    /// Creates an engine with default strategies bound to the supplied paired markets.
    pub fn with_default_strategies_for_markets(
        config: EngineConfig,
        kalshi_market_id: impl Into<String>,
        polymarket_market_id: impl Into<String>,
    ) -> Result<Self, CoreError> {
        let handle = Self::new(config)?;
        let arb = CrossVenueArbStrategy::new(
            "cross_venue_arb",
            kalshi_market_id,
            polymarket_market_id,
            None,
            StrategyParams::new().with_param("min_edge_usd", 0.01),
        )?;
        let mm = MeanReversionMmStrategy::new(
            "mean_reversion_mm",
            StrategyParams::new().with_param("min_edge", 0.02),
        )?;
        handle.register_strategy(Box::new(arb), true);
        handle.register_strategy(Box::new(mm), true);
        Ok(handle)
    }

    pub fn enable_nfl_fair_value(&self, paper_fills: bool) {
        self.enable_nfl_strategy(STRATEGY_ID, paper_fills);
    }

    pub fn enable_nfl_in_game(&self) {
        self.enable_nfl_strategy(IN_GAME_ID, true);
    }

    /// Keeps NFL In-Game reductions available when a separate venue feed is stale.
    pub fn enable_nfl_venue_local_exits(&self) {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .nfl_venue_local_exits = true;
    }

    fn enable_nfl_strategy(&self, id: &'static str, paper_fills: bool) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        inner
            .nfl_strategies
            .insert(id, NflFair::new(id, paper_fills));
        inner.simulator.set_venue_fee(
            Venue::Polymarket,
            FeeSchedule::BinaryVariance {
                maker_rate: 0.0,
                taker_rate: 0.05,
                round_up_cent: false,
            },
        );
    }

    /// Requires independently sourced team strength for new pregame entries.
    pub fn require_nfl_pregame_prior(&self) {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .nfl_require_pregame_prior = true;
    }

    pub(crate) fn nfl_candidates(&self) -> Option<(bool, bool, Vec<Candidate>)> {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        let strategy = inner.nfl_strategies.get(STRATEGY_ID)?;
        let inputs = Inputs {
            games: &inner.tracked_games,
            books: &inner.latest_books,
            simulator: &inner.simulator,
            now_ms: chrono::Utc::now().timestamp_millis(),
            delay_ms: inner.shadow_execution_delay_ms,
            max_age_ms: inner.shadow_max_quote_age_ms,
            slippage_bps: inner.shadow_slippage_bps,
            sportsbook_quota_exhausted: inner.sportsbook_quota_exhausted,
            require_pregame_prior: inner.nfl_require_pregame_prior,
        };
        Some((
            strategy.enabled,
            strategy.paper_fills,
            NflFair::rank(&inputs),
        ))
    }

    pub fn nfl_candidate_report(&self) -> Option<String> {
        let (_, _, candidates) = self.nfl_candidates()?;
        let mut report = String::from("NFL fair-value estimates at session end");
        for candidate in candidates {
            use std::fmt::Write;
            let edge = candidate
                .edge
                .map_or_else(|| "—".into(), |edge| format!("{:+.1}¢", edge * 100.0));
            let _ = write!(
                report,
                "\n{:?} {} {} · estimated edge {} · {}",
                candidate.venue, candidate.market_id, candidate.proposition, edge, candidate.reason
            );
        }
        Some(report)
    }

    pub fn track_sports_games(&self, games: Vec<strathub_feeds::SportsMarketPair>) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        for pair in &games {
            for (venue, market) in pair.venue_markets() {
                inner
                    .market_sports
                    .insert((venue, market.to_owned()), pair.sport);
                inner.track_market_event(venue, market, &pair.event_key);
            }
        }
        inner.tracked_games = games.into_iter().map(TrackedGame::new).collect();
    }

    /// Applies a recorded subscription change without dropping the state of retained games.
    pub fn replace_shadow_games(&self, pairs: Vec<strathub_feeds::SportsMarketPair>) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let mut old_games = std::mem::take(&mut inner.tracked_games);
        if old_games.iter().map(|game| &game.pair).eq(pairs.iter()) {
            inner.tracked_games = old_games;
            return;
        }
        inner.latest_books.clear();
        inner.execution_books.clear();
        for strategy in inner.nfl_strategies.values_mut() {
            strategy.clear_pending();
        }
        // The same Polymarket ID can represent the opposite YES team after
        // matching a different Kalshi listing. Compare the full pair first.
        let retained: Vec<_> = pairs
            .iter()
            .filter(|pair| old_games.iter().any(|game| &game.pair == *pair))
            .flat_map(|pair| pair.venue_markets())
            .collect();
        for registration in inner.strategies.values_mut() {
            registration.strategy.on_market_rotation(&retained);
        }
        inner.tracked_games = pairs
            .into_iter()
            .map(|pair| {
                for (venue, market) in pair.venue_markets() {
                    inner
                        .market_sports
                        .insert((venue, market.to_owned()), pair.sport);
                    inner.track_market_event(venue, market, &pair.event_key);
                }
                match old_games.iter().position(|game| game.pair == pair) {
                    Some(index) => old_games.swap_remove(index),
                    None => TrackedGame::new(pair),
                }
            })
            .collect();
    }

    /// Backward-compatible NFL-specific wrapper for existing callers.
    pub fn track_nfl_games(&self, games: Vec<strathub_feeds::NflMarketPair>) {
        self.track_sports_games(games);
    }

    pub fn update_game_states(
        &self,
        event_keys: &[String],
        states: &[strathub_feeds::game_state::GameState],
    ) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let restart = inner.shadow_restart_at_ms;
        let mut finished = Vec::new();
        for game in &mut inner.tracked_games {
            if event_keys.contains(&game.pair.event_key) {
                game.update(states);
                if restart.is_some_and(|cutoff| {
                    game.state
                        .as_ref()
                        .is_some_and(|state| state.observed_at_ms < cutoff)
                }) {
                    game.state = None;
                    game.mapping = "waiting for scoreboard after restart";
                }
                if game.state.as_ref().is_some_and(|state| {
                    matches!(state.status, strathub_feeds::game_state::GameStatus::Final)
                }) {
                    finished.push((game.pair.sport, game.pair.event_key.clone()));
                }
            }
        }
        inner.finished_sports_games.extend(finished);
    }

    /// Used only by the isolated NFL paper replay. Full pair equality matters
    /// because rotating a listing can change the orientation of the YES side.
    pub fn apply_replay_midpoint(
        &self,
        pair: &strathub_feeds::SportsMarketPair,
        quote: crate::sports::PregameMidpoint,
    ) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        if let Some(game) = inner
            .tracked_games
            .iter_mut()
            .find(|game| game.pair == *pair)
        {
            game.replay_midpoint = Some(quote);
        }
    }

    pub fn replay_midpoints(&self) -> BTreeMap<String, crate::sports::PregameMidpoint> {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .tracked_games
            .iter()
            .filter_map(|game| Some((game.pair.event_key.clone(), game.replay_midpoint?)))
            .collect()
    }

    /// Inspect fresh context at an offline replay decision. Supplying the
    /// context-only coefficients applies them to this scoreboard update alone.
    pub fn replay_nfl_context(
        &self,
        updated_keys: &[String],
        now_ms: i64,
        weights: Option<&[f64; 6]>,
    ) -> BTreeMap<String, crate::sports::NflPlayInput> {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let mut result = BTreeMap::new();
        for game in inner.tracked_games.iter_mut().filter(|game| {
            game.pair.sport == Sport::Nfl && updated_keys.contains(&game.pair.event_key)
        }) {
            game.replay_play_logit = None;
            let Some(state) = &game.state else {
                continue;
            };
            if state.observed_at_ms < game.pair.kickoff_ms
                || state.clock_seconds.is_none_or(|clock| clock > 900)
                || crate::nfl_fair::in_game_home_probability(game, now_ms).is_none()
            {
                continue;
            }
            let Some(play) = crate::sports::NflPlayInput::from_state(state) else {
                continue;
            };
            if let Some(weights) = weights {
                let offset = weights
                    .iter()
                    .zip(play.features(0.0))
                    .map(|(w, x)| w * x)
                    .sum::<f64>();
                game.replay_play_logit = offset.is_finite().then_some(offset);
            }
            result.insert(game.pair.event_key.clone(), play);
        }
        result
    }

    /// Reports the current in-game model forecasts on the caller's receipt clock.
    pub fn nfl_in_game_home_forecasts(
        &self,
        now_ms: i64,
        updated_keys: &[String],
    ) -> Vec<(String, f64, i64)> {
        self.nfl_forecasts(now_ms, updated_keys, false)
    }

    /// Reports in-game forecasts only when an observed sportsbook prior was applied.
    pub fn nfl_in_game_home_forecasts_with_sportsbook_prior(
        &self,
        now_ms: i64,
        updated_keys: &[String],
    ) -> Vec<(String, f64, i64)> {
        self.nfl_forecasts(now_ms, updated_keys, true)
    }

    fn nfl_forecasts(
        &self,
        now_ms: i64,
        updated_keys: &[String],
        require_sportsbook_prior: bool,
    ) -> Vec<(String, f64, i64)> {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        if !inner.nfl_strategies.contains_key(IN_GAME_ID) {
            return Vec::new();
        }
        inner
            .tracked_games
            .iter()
            .filter(|game| {
                game.pair.sport == strathub_feeds::Sport::Nfl
                    && game.pair.kickoff_ms <= now_ms
                    && updated_keys.contains(&game.pair.event_key)
            })
            .filter_map(|game| {
                let (probability, input_ms, has_prior) =
                    crate::nfl_fair::in_game_home_probability(game, now_ms)?;
                (!require_sportsbook_prior || (has_prior && game.nfl_kickoff_prior.is_some()))
                    .then(|| (game.pair.event_key.clone(), probability, input_ms))
            })
            .collect()
    }

    /// Final NFL outcomes visible by this receipt clock for the updated games.
    pub fn nfl_final_game_results(
        &self,
        now_ms: i64,
        updated_keys: &[String],
    ) -> Vec<(String, Option<bool>)> {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        inner
            .tracked_games
            .iter()
            .filter_map(|game| {
                let state = game.state.as_ref()?;
                (game.pair.sport == strathub_feeds::Sport::Nfl
                    && game.pair.kickoff_ms <= now_ms
                    && updated_keys.contains(&game.pair.event_key)
                    && matches!(state.status, strathub_feeds::game_state::GameStatus::Final)
                    && state.observed_at_ms <= now_ms)
                    .then(|| {
                        let outcome = state
                            .home_score
                            .zip(state.away_score)
                            .filter(|(home, away)| home != away)
                            .map(|(home, away)| home > away);
                        (game.pair.event_key.clone(), outcome)
                    })
            })
            .collect()
    }

    pub fn sportsbook_quota_exhausted(&self) -> bool {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .sportsbook_quota_exhausted
    }

    pub fn stop_sportsbook_for_quota(&self) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        if inner.sportsbook_quota_exhausted {
            return;
        }
        inner.sportsbook_quota_exhausted = true;
        for game in &mut inner.tracked_games {
            game.sportsbook_quote = None;
            game.nfl_kickoff_prior = None;
        }
        for strategy in inner.nfl_strategies.values_mut() {
            strategy.clear_pending();
        }
        let entry = inner.push_log("WARN", "Sportsbook credits exhausted. Pregame NFL entries are paused and in-game evaluation uses the scoreboard.");
        let _ = self.events_tx.send(EngineEvent::Log { entry });
    }

    pub fn update_sportsbook_quotes(&self, quotes: &[strathub_feeds::sportsbook::SportsbookQuote]) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        if inner.sportsbook_quota_exhausted {
            return;
        }
        let restart = inner.shadow_restart_at_ms;
        for game in &mut inner.tracked_games {
            game.update_sportsbook(quotes);
            if restart.is_some_and(|cutoff| {
                game.sportsbook_quote
                    .as_ref()
                    .is_some_and(|quote| quote.received_at_ms < cutoff)
            }) {
                game.sportsbook_quote = None;
            }
        }
    }

    /// How many tracked games have a uniquely matched prior usable on this clock.
    pub fn usable_sportsbook_matches_at(&self, now_ms: i64) -> usize {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        inner
            .tracked_games
            .iter()
            .filter(|game| {
                game.sportsbook_quote
                    .as_ref()
                    .is_some_and(|quote| quote.is_usable_at(now_ms))
            })
            .count()
    }

    pub fn active_shadow_games(&self) -> Vec<strathub_feeds::SportsMarketPair> {
        self.tracked_games()
            .into_iter()
            .map(|game| game.pair)
            .collect()
    }

    pub fn finished_sports_games(&self) -> BTreeSet<(strathub_feeds::Sport, String)> {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .finished_sports_games
            .clone()
    }

    pub(crate) fn tracked_games(&self) -> Vec<TrackedGame> {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .tracked_games
            .clone()
    }

    pub(crate) fn dataset_dir(&self) -> PathBuf {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .config
            .dataset_dir
            .clone()
    }

    pub(crate) fn backtest_config(&self) -> BacktestConfig {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        BacktestConfig {
            initial_cash_usd: inner.config.initial_cash_usd,
            max_exposure_usd: inner.config.max_exposure_usd,
            max_drawdown_pct: inner.config.max_drawdown_pct,
            ..BacktestConfig::default()
        }
    }

    pub fn register_strategy(&self, mut strategy: Box<dyn Strategy>, enabled: bool) {
        strategy.on_start();
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let id = strategy.id().to_string();
        let reg = RegisteredStrategy { strategy, enabled };
        let summary = EngineInner::strategy_summary(&reg);
        inner.strategies.insert(id, reg);
        let entry = inner.push_log("INFO", format!("registered strategy '{}'", summary.id));
        drop(inner);
        let _ = self
            .events_tx
            .send(EngineEvent::StrategyStatus { strategy: summary });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.events_tx.subscribe()
    }

    pub fn sample_metrics(&self) -> ProcessMetrics {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .monitor
            .sample()
    }

    pub fn strategies(&self) -> Vec<StrategySummary> {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        inner.strategy_summaries()
    }

    /// Copies the simulator state for independent offline paper analysis.
    pub fn fork_paper_simulator(&self) -> ExecutionSimulator {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .simulator
            .clone()
    }

    pub fn total_pnl_usd(&self) -> f64 {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        let ledger = inner.simulator.ledger();
        ledger.equity_usd() - ledger.initial_cash_usd()
    }

    pub fn snapshot(&self) -> EngineSnapshot {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let metrics = inner.monitor.sample();
        let ledger = inner.simulator.ledger();
        let equity = ledger.equity_usd();
        let initial = ledger.initial_cash_usd();
        EngineSnapshot {
            version: strathub_core::VERSION.to_string(),
            mode: TradingMode::Paper,
            running: inner.running,
            kill_switch_halted: inner.kill_switch.is_halted(),
            kill_switch_reason: inner.kill_switch.trigger_reason().map(str::to_string),
            events_processed: inner.events_processed,
            cash_usd: ledger.cash_usd(),
            equity_usd: equity,
            total_pnl_usd: equity - initial,
            pnl_timestamp_ms: inner.pnl_timestamp_ms,
            pnl_breakdown: inner.pnl_breakdown(),
            realized_pnl_usd: ledger.total_realized_pnl_usd(),
            unrealized_pnl_usd: ledger.total_unrealized_pnl_usd(),
            total_exposure_usd: ledger.total_exposure_usd(),
            max_exposure_usd: ledger.max_exposure_usd(),
            total_fees_usd: ledger.total_fees_usd(),
            shadow_session: inner.shadow_session.clone(),
            strategies: inner.strategy_summaries(),
            positions: ledger.all_positions().into_iter().cloned().collect(),
            recent_fills: inner.recent_fills.iter().cloned().collect(),
            recent_logs: inner.recent_logs.iter().cloned().collect(),
            recent_execution_reports: inner.recent_execution_reports.iter().cloned().collect(),
            metrics,
        }
    }

    /// Allows offline replay to reproduce captures from before shared depth accounting.
    pub fn set_shared_execution_depth(&self, enabled: bool) {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .shared_execution_depth = enabled;
    }

    pub fn configure_shadow_execution(
        &self,
        delay_ms: u64,
        max_quote_age_ms: u64,
        slippage_bps: f64,
    ) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        inner.shadow_execution_delay_ms = delay_ms;
        inner.shadow_max_quote_age_ms = max_quote_age_ms;
        inner.shadow_slippage_bps = slippage_bps;
    }

    pub fn start_shadow_session(&self, duration_ms: u64) {
        self.start_shadow_session_at(duration_ms, chrono::Utc::now().timestamp_millis());
    }

    pub fn start_shadow_session_at(&self, duration_ms: u64, started_at_ms: i64) {
        let session = {
            let mut inner = self.inner.lock().expect("engine mutex poisoned");
            let session = ShadowSessionStatus {
                started_at_ms,
                duration_ms,
                status: "running".to_string(),
                feed_events: 0,
                restart_warmup: false,
                activity: None,
                execution_delay_ms: inner.shadow_execution_delay_ms,
                max_quote_age_ms: inner.shadow_max_quote_age_ms,
                slippage_bps: inner.shadow_slippage_bps,
                stale_opportunities: 0,
                estimated_slippage_cost_usd: 0.0,
                completed_at_ms: None,
                final_total_pnl_usd: None,
                final_realized_pnl_usd: None,
                final_unrealized_pnl_usd: None,
                total_fees_usd: None,
            };
            inner.shadow_session = Some(session.clone());
            inner.shadow_exits.clear();
            inner.sample_shadow_exit(session.started_at_ms);
            let _ = inner.push_log("INFO", "live paper shadow session started");
            session
        };
        let _ = self.events_tx.send(EngineEvent::ShadowSession { session });
    }

    pub fn publish_shadow_activity(&self, activity: &str) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let Some(session) = inner.shadow_session.as_mut() else {
            return;
        };
        if session.activity.as_deref() != Some(activity) {
            session.activity = Some(activity.into());
            let _ = self.events_tx.send(EngineEvent::ShadowSession {
                session: session.clone(),
            });
        }
    }

    /// Reassesses automatic feed holds using the recorded receipt clock.
    pub fn check_shadow_feed_health_at(&self, timestamp_ms: i64) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        inner.feed_watchdog_enabled = true;
        if inner.update_feed_holds(timestamp_ms) {
            self.emit_strategy_statuses(&inner);
        }
    }

    fn emit_strategy_statuses(&self, inner: &EngineInner) {
        for strategy in inner.strategy_summaries() {
            let _ = self
                .events_tx
                .send(EngineEvent::StrategyStatus { strategy });
        }
    }

    /// Drop executable prices and pending signals after a venue loses book
    /// continuity. Preserve positions, marks, other venues and game inputs.
    pub fn invalidate_shadow_venue(&self, venue: Venue, timestamp_ms: i64) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let inner = &mut *inner;
        inner.latest_books.retain(|(v, _, _), _| *v != venue);
        inner.execution_books.retain(|(v, _, _), _| *v != venue);
        for strategy in inner.nfl_strategies.values_mut() {
            strategy.clear_venue(venue);
        }
        let retained: Vec<_> = inner
            .latest_books
            .keys()
            .map(|(v, market, _)| (*v, market.as_str()))
            .collect();
        for registration in inner.strategies.values_mut() {
            registration.strategy.on_market_rotation(&retained);
        }
        if inner.feed_watchdog_enabled && inner.update_feed_holds(timestamp_ms) {
            self.emit_strategy_statuses(inner);
        }
    }

    /// Retains paper accounting and controls but requires fresh venue quotes before routing.
    pub fn prepare_shadow_restart(&self, timestamp_ms: i64) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        inner.shadow_restart_at_ms = Some(timestamp_ms);
        inner.latest_books.clear();
        inner.execution_books.clear();
        for game in &mut inner.tracked_games {
            game.state = None;
            game.replay_play_logit = None;
            game.mapping = "waiting for scoreboard after restart";
            game.sportsbook_quote = None;
        }
        for registered in inner.strategies.values_mut() {
            registered.strategy.on_feed_reset();
        }
        for strategy in inner.nfl_strategies.values_mut() {
            strategy.clear_pending();
        }
        if let Some(session) = inner.shadow_session.as_mut() {
            session.restart_warmup = true;
        }
    }

    pub fn finish_shadow_session(&self, status: &str) {
        self.finish_shadow_session_at(status, chrono::Utc::now().timestamp_millis());
    }

    pub fn finish_shadow_session_at(&self, status: &str, completed_at_ms: i64) {
        let session = {
            let mut inner = self.inner.lock().expect("engine mutex poisoned");
            let ledger = inner.simulator.ledger();
            let final_total_pnl_usd = ledger.equity_usd() - ledger.initial_cash_usd();
            let final_realized_pnl_usd = ledger.total_realized_pnl_usd();
            let final_unrealized_pnl_usd = ledger.total_unrealized_pnl_usd();
            let total_fees_usd = ledger.total_fees_usd();
            let Some(session) = inner.shadow_session.as_mut() else {
                return;
            };
            session.status = status.to_string();
            session.completed_at_ms = Some(completed_at_ms);
            session.final_total_pnl_usd = Some(final_total_pnl_usd);
            session.final_realized_pnl_usd = Some(final_realized_pnl_usd);
            session.final_unrealized_pnl_usd = Some(final_unrealized_pnl_usd);
            session.total_fees_usd = Some(total_fees_usd);
            let session = session.clone();
            inner.sample_shadow_exit(completed_at_ms);
            let _ = inner.push_log("INFO", format!("shadow session finished: {status}"));
            session
        };
        let _ = self.events_tx.send(EngineEvent::ShadowSession { session });
    }

    pub fn sample_shadow_exit(&self) {
        self.sample_shadow_exit_at(chrono::Utc::now().timestamp_millis());
    }

    pub fn sample_shadow_exit_at(&self, timestamp_ms: i64) -> Option<ShadowExitSample> {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        if inner
            .shadow_session
            .as_ref()
            .is_some_and(|session| session.status == "running")
        {
            inner.sample_shadow_exit(timestamp_ms);
            return inner.shadow_exits.back().cloned();
        }
        None
    }

    pub fn shadow_exit_comparison(&self) -> Option<ShadowExitComparison> {
        let inner = self.inner.lock().expect("engine mutex poisoned");
        let latest = inner.shadow_exits.back()?.clone();
        let target_ms = latest
            .timestamp_ms
            .saturating_sub(shadow_exits::COMPARISON_MS);
        let earliest_ms = target_ms.saturating_sub(shadow_exits::COMPARISON_TOLERANCE_MS);
        let five_minutes_ago = inner
            .shadow_exits
            .iter()
            .rev()
            .find(|sample| (earliest_ms..=target_ms).contains(&sample.timestamp_ms))
            .cloned();
        Some(ShadowExitComparison {
            latest,
            five_minutes_ago,
        })
    }

    pub fn shadow_exit_history(&self) -> Vec<ShadowExitSample> {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .shadow_exits
            .iter()
            .cloned()
            .collect()
    }

    /// Identifies dashboard changes that affect the execution path.
    pub fn control_revision(&self) -> u64 {
        self.inner
            .lock()
            .expect("engine mutex poisoned")
            .control_revision
    }

    pub fn set_running(&self, running: bool) {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        inner.control_revision += u64::from(inner.running != running);
        inner.running = running;
        let halted = inner.kill_switch.is_halted();
        let reason = inner.kill_switch.trigger_reason().map(str::to_string);
        let entry = inner.push_log(
            "INFO",
            if running {
                "engine resumed (paper mode)"
            } else {
                "engine paused"
            },
        );
        drop(inner);
        let _ = self.events_tx.send(EngineEvent::EngineState {
            running,
            mode: TradingMode::Paper,
            kill_switch_halted: halted,
            kill_switch_reason: reason,
        });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
    }

    /// Changes paper routing independently of the strategy evaluation toggle.
    pub fn set_strategy_observe_only(
        &self,
        id: &str,
        observe_only: bool,
    ) -> Result<StrategySummary, String> {
        self.set_strategy_observe_only_at(id, observe_only, chrono::Utc::now().timestamp_millis())
    }

    pub(crate) fn set_strategy_observe_only_at(
        &self,
        id: &str,
        observe_only: bool,
        timestamp_ms: i64,
    ) -> Result<StrategySummary, String> {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let summary = inner
            .nfl_strategies
            .get(id)
            .map(NflFair::summary)
            .or_else(|| inner.strategies.get(id).map(EngineInner::strategy_summary))
            .ok_or_else(|| format!("strategy '{id}' not found"))?;
        if observe_only {
            inner
                .routing_holds
                .entry(id.to_owned())
                .or_insert_with(|| RoutingHold {
                    since_ms: timestamp_ms,
                    reason: "Paused by operator".into(),
                    requires_review: true,
                });
        } else {
            inner.routing_holds.remove(id);
        }
        if let Some(strategy) = inner.nfl_strategies.get_mut(id) {
            strategy.clear_pending();
        }
        inner.control_revision += 1;
        let summary = inner.with_routing_hold(summary);
        let _ = self.events_tx.send(EngineEvent::StrategyStatus {
            strategy: summary.clone(),
        });
        Ok(summary)
    }

    pub fn toggle_strategy(&self, id: &str, enabled: bool) -> Result<StrategySummary, String> {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        let summary = match inner.nfl_strategies.get_mut(id) {
            Some(nfl) => {
                nfl.set_enabled(enabled);
                nfl.summary()
            }
            None => {
                let reg = inner
                    .strategies
                    .get_mut(id)
                    .ok_or_else(|| format!("strategy '{id}' not found"))?;
                reg.enabled = enabled;
                EngineInner::strategy_summary(reg)
            }
        };
        let summary = inner.with_routing_hold(summary);
        inner.control_revision += 1;
        let entry = inner.push_log(
            "INFO",
            format!(
                "strategy '{id}' {}",
                if enabled { "enabled" } else { "disabled" }
            ),
        );
        drop(inner);
        let _ = self.events_tx.send(EngineEvent::StrategyStatus {
            strategy: summary.clone(),
        });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
        Ok(summary)
    }

    pub fn update_strategy_params(
        &self,
        id: &str,
        params: StrategyParams,
    ) -> Result<StrategySummary, String> {
        let mut inner = self.inner.lock().expect("engine mutex poisoned");
        if let Some(strategy) = inner.nfl_strategies.get(id) {
            return Err(format!(
                "{} has no editable strategy parameters",
                strategy.summary().name
            ));
        }
        let reg = inner
            .strategies
            .get_mut(id)
            .ok_or_else(|| format!("strategy '{id}' not found"))?;
        reg.strategy
            .update_params(params)
            .map_err(|e| e.to_string())?;
        let summary = EngineInner::strategy_summary(reg);
        let summary = inner.with_routing_hold(summary);
        inner.control_revision += 1;
        let entry = inner.push_log("INFO", format!("updated isolated params for '{id}'"));
        drop(inner);
        let _ = self.events_tx.send(EngineEvent::StrategyStatus {
            strategy: summary.clone(),
        });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
        Ok(summary)
    }

    pub fn trigger_kill_switch(&self, reason: String) {
        let (running, webhook_cfg, entry) = {
            let mut inner = self.inner.lock().expect("engine mutex poisoned");
            inner.control_revision += 1;
            inner.kill_switch.trigger_manual(reason.clone());
            let entry = inner.push_log("CRITICAL", format!("kill switch engaged: {reason}"));
            (inner.running, inner.config.webhook.clone(), entry)
        };
        let _ = self.events_tx.send(EngineEvent::EngineState {
            running,
            mode: TradingMode::Paper,
            kill_switch_halted: true,
            kill_switch_reason: Some(reason.clone()),
        });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
        self.spawn_webhook(webhook_cfg, true, "StratHub Kill Switch", reason);
    }

    pub fn reset_kill_switch(&self) {
        let (running, entry) = {
            let mut inner = self.inner.lock().expect("engine mutex poisoned");
            let eq = inner.simulator.ledger().equity_usd();
            inner.control_revision += 1;
            inner.kill_switch.reset(eq);
            let entry = inner.push_log("INFO", "kill switch reset");
            (inner.running, entry)
        };
        let _ = self.events_tx.send(EngineEvent::EngineState {
            running,
            mode: TradingMode::Paper,
            kill_switch_halted: false,
            kill_switch_reason: None,
        });
        let _ = self.events_tx.send(EngineEvent::Log { entry });
    }

    fn spawn_webhook(
        &self,
        cfg: Option<WebhookConfig>,
        is_kill: bool,
        title: &'static str,
        msg: String,
    ) {
        if let Some(c) = cfg.filter(|c| {
            if is_kill {
                c.notify_on_kill_switch
            } else {
                c.notify_on_fill
            }
        }) {
            let notifier = self.notifier.clone();
            tokio::spawn(async move {
                let _ = notifier.send_alert(&c.url, c.platform, title, &msg).await;
            });
        }
    }

    /// Processes a single normalized feed event through enabled strategies and the simulator.
    pub fn process_feed_event(&self, event: FeedEvent) -> Result<Vec<Fill>, CoreError> {
        self.process_feed_event_at(event, chrono::Utc::now().timestamp_millis())
    }

    /// Evaluates freshness and delayed intents on the supplied receipt clock.
    pub fn process_feed_event_at(
        &self,
        event: FeedEvent,
        received_at_ms: i64,
    ) -> Result<Vec<Fill>, CoreError> {
        self.process_feed_event_with_reports_at(event, received_at_ms)
            .map(|(fills, _)| fills)
    }

    /// Evaluates a feed input and returns every execution attempt from that input.
    pub fn process_feed_event_with_reports_at(
        &self,
        event: FeedEvent,
        received_at_ms: i64,
    ) -> Result<(Vec<Fill>, Vec<ExecutionReport>), CoreError> {
        let (
            emitted_fills,
            emitted_settlements,
            emitted_positions,
            execution_reports,
            kill_alert,
            pnl_event,
        ) = {
            #[cfg(test)]
            let lock_wait_started = std::time::Instant::now();
            let mut inner = self.inner.lock().expect("engine mutex poisoned");
            #[cfg(test)]
            self.contention_lock_wait_us
                .lock()
                .expect("contention sample mutex poisoned")
                .push(lock_wait_started.elapsed().as_micros() as u64);
            if !inner.running {
                return Ok((Vec::new(), Vec::new()));
            }
            inner.events_processed += 1;
            if let Some(session) = inner.shadow_session.as_mut() {
                if session.status == "running" {
                    session.feed_events = session.feed_events.saturating_add(1);
                }
            }
            if matches!(&event, FeedEvent::OrderBookSnapshot(book) if inner.shadow_restart_at_ms
                .is_some_and(|restart| book.timestamp_ms < restart))
            {
                return Ok((Vec::new(), Vec::new()));
            }
            let mut fills = Vec::new();
            let mut settlements = Vec::new();
            let mut positions = Vec::new();
            let mut execution_reports = Vec::new();

            let ts = match event {
                FeedEvent::OrderBookSnapshot(book) => {
                    let key = (book.venue, book.market_id.clone(), book.outcome);
                    inner.latest_books.insert(key.clone(), book.clone());
                    inner.execution_books.insert(key, book.clone());
                    if inner.feed_watchdog_enabled && inner.update_feed_holds(received_at_ms) {
                        self.emit_strategy_statuses(&inner);
                    }
                    let warming_up = inner
                        .shadow_session
                        .as_ref()
                        .is_some_and(|session| session.restart_warmup);
                    if warming_up
                        && inner.required_shadow_venues().all(|venue| {
                            inner.latest_books.values().any(|quote| {
                                let age = received_at_ms.saturating_sub(quote.timestamp_ms);
                                quote.venue == venue
                                    && age >= 0
                                    && (age as u64).saturating_add(inner.shadow_execution_delay_ms)
                                        <= inner.shadow_max_quote_age_ms
                                    && quote.best_bid().is_some()
                                    && quote.best_ask().is_some()
                            })
                        })
                    {
                        if let Some(session) = inner.shadow_session.as_mut() {
                            session.restart_warmup = false;
                        }
                        for strategy in inner.nfl_strategies.values_mut() {
                            strategy.clear_pending();
                        }
                    }
                    inner.simulator.update_mark(&book);
                    let feed_day = received_at_ms.div_euclid(86_400_000);
                    if inner.risk_day != Some(feed_day) {
                        inner.risk_day = Some(feed_day);
                        inner.risk_day_start_equity_usd = inner.simulator.ledger().equity_usd();
                    }
                    let ids: Vec<String> = inner
                        .strategies
                        .iter()
                        .filter(|(_, r)| r.enabled)
                        .map(|(id, _)| id.clone())
                        .collect();
                    let inner = &mut *inner;
                    let mut intents = Vec::new();
                    for id in ids {
                        let ctx = StrategyContext {
                            ledger: inner.simulator.ledger(),
                            now_ms: book.timestamp_ms,
                            kill_switch_triggered: inner.kill_switch.is_halted(),
                            fee_kalshi: inner.simulator.fee_schedule(Venue::Kalshi),
                            fee_polymarket: inner.simulator.fee_schedule(Venue::Polymarket),
                        };
                        if let Some(reg) = inner.strategies.get_mut(&id) {
                            let evaluation =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    reg.strategy.on_tick(&ctx, &book)
                                }));
                            match evaluation {
                                Ok(orders) => {
                                    intents.extend(
                                        inner.kill_switch.filter_intents(
                                            orders
                                                .into_iter()
                                                .filter(|order| order.strategy_id == id)
                                                .collect(),
                                        ),
                                    );
                                }
                                Err(_) => {
                                    inner.routing_holds.insert(
                                        id.clone(),
                                        RoutingHold {
                                            since_ms: received_at_ms,
                                            reason: "Strategy evaluation failed".into(),
                                            requires_review: true,
                                        },
                                    );
                                    if let Some(reg) = inner.strategies.get(&id) {
                                        let strategy = inner
                                            .with_routing_hold(EngineInner::strategy_summary(reg));
                                        let _ = self
                                            .events_tx
                                            .send(EngineEvent::StrategyStatus { strategy });
                                    }
                                }
                            }
                        }
                    }
                    if !inner.nfl_strategies.is_empty() && book.venue == Venue::Kalshi {
                        inner.simulator.update_mark(&book.complement_book());
                    }
                    for nfl in inner.nfl_strategies.values_mut() {
                        if nfl.enabled
                            && nfl.paper_fills
                            && !inner.kill_switch.is_halted()
                            && inner
                                .shadow_session
                                .as_ref()
                                .is_some_and(|session| session.status == "running")
                        {
                            let inputs = Inputs {
                                games: &inner.tracked_games,
                                books: &inner.latest_books,
                                simulator: &inner.simulator,
                                now_ms: received_at_ms,
                                delay_ms: inner.shadow_execution_delay_ms,
                                max_age_ms: inner.shadow_max_quote_age_ms,
                                slippage_bps: inner.shadow_slippage_bps,
                                sportsbook_quota_exhausted: inner.sportsbook_quota_exhausted,
                                require_pregame_prior: inner.nfl_require_pregame_prior,
                            };
                            intents.extend(nfl.order(&inputs, &book));
                        }
                    }
                    for intent in intents {
                        let attempt_started = std::time::Instant::now();
                        let mut source = (intent.venue, intent.market_id.clone(), intent.outcome);
                        if !inner.execution_books.contains_key(&source) {
                            source.2 = intent.outcome.complement();
                        }
                        let complementary = source.2 != intent.outcome;
                        let target = inner.execution_books.get(&source).map(|book| {
                            if complementary {
                                book.complement_book()
                            } else {
                                book.clone()
                            }
                        });
                        let mut report = ExecutionReport {
                            feed_event_index: inner.events_processed,
                            strategy_id: intent.strategy_id.clone(),
                            venue: intent.venue,
                            market_id: intent.market_id.clone(),
                            outcome: intent.outcome,
                            side: intent.side,
                            requested_quantity: intent.quantity,
                            filled_quantity: 0.0,
                            vwap_price: None,
                            status: "rejected".to_string(),
                            rejection_reason: Some("matching order book unavailable".to_string()),
                            quote_age_ms: 0,
                            quote_timestamp_ms: target.as_ref().map(|book| book.timestamp_ms),
                            complementary_book: target.is_some() && complementary,
                            intent_reason: intent.reason.clone(),
                            latency_ms: 0,
                            exposure_after_usd: inner
                                .simulator
                                .ledger()
                                .strategy_exposure_usd(&intent.strategy_id),
                        };
                        let routing_block = inner
                            .intent_routing_hold(&intent)
                            .map(|hold| hold.reason.as_str())
                            .or_else(|| {
                                inner
                                    .shadow_session
                                    .as_ref()
                                    .filter(|session| session.restart_warmup)
                                    .map(|_| {
                                        if inner
                                            .required_shadow_venues()
                                            .any(|venue| venue == Venue::Polymarket)
                                        {
                                            "Waiting for fresh books from both venues after restart"
                                        } else {
                                            "Waiting for fresh Kalshi books after restart"
                                        }
                                    })
                            });
                        if let Some(reason) = routing_block {
                            report.status = "observe_only".into();
                            report.rejection_reason = Some(reason.into());
                            inner.push_execution_report(&report);
                            execution_reports.push(report);
                            continue;
                        }
                        if let Some(exec_book) = target {
                            let is_shadow = inner
                                .shadow_session
                                .as_ref()
                                .is_some_and(|s| s.status == "running");
                            let quote_age_ms =
                                received_at_ms.saturating_sub(exec_book.timestamp_ms).max(0) as u64;
                            let effective_age =
                                quote_age_ms.saturating_add(inner.shadow_execution_delay_ms);
                            report.quote_age_ms = quote_age_ms;
                            if is_shadow && effective_age > inner.shadow_max_quote_age_ms {
                                if let Some(session) = inner.shadow_session.as_mut() {
                                    session.stale_opportunities =
                                        session.stale_opportunities.saturating_add(1);
                                }
                                report.status = "skipped_stale".to_string();
                                report.rejection_reason = Some(format!(
                                    "quote age {effective_age}ms exceeds {}ms limit",
                                    inner.shadow_max_quote_age_ms
                                ));
                                report.latency_ms = attempt_started
                                    .elapsed()
                                    .as_millis()
                                    .min(u128::from(u64::MAX))
                                    as u64;
                                inner.push_execution_report(&report);
                                execution_reports.push(report);
                                continue;
                            }
                            let mut assumed_intent = intent.clone();
                            if is_shadow
                                && !inner
                                    .nfl_strategies
                                    .contains_key(intent.strategy_id.as_str())
                            {
                                if let Some(limit) = assumed_intent.limit_price {
                                    let slip = inner.shadow_slippage_bps / 10_000.0;
                                    let adjusted = match assumed_intent.side {
                                        strathub_core::OrderSide::Buy => {
                                            limit.value() * (1.0 + slip)
                                        }
                                        strathub_core::OrderSide::Sell => {
                                            limit.value() * (1.0 - slip)
                                        }
                                    }
                                    .clamp(0.0, 1.0);
                                    assumed_intent.limit_price =
                                        strathub_core::Price::new(adjusted).ok();
                                }
                            }
                            let daily_loss = (inner.risk_day_start_equity_usd
                                - inner.simulator.ledger().equity_usd())
                            .max(0.0);
                            let risk_rejection = if is_shadow && inner.config.risk_limits_enabled {
                                risk::order_rejection(
                                    &assumed_intent,
                                    &exec_book,
                                    &inner.config.risk_limits,
                                    received_at_ms,
                                    daily_loss,
                                    inner
                                        .simulator
                                        .ledger()
                                        .strategy_exposure_usd(&intent.strategy_id),
                                )
                                .or_else(|| inner.scoped_risk_rejection(&assumed_intent))
                            } else {
                                None
                            };
                            if let Some(reason) = risk_rejection {
                                report.status = "rejected".to_string();
                                report.rejection_reason = Some(reason);
                            } else {
                                let position_key = PositionKey::new(
                                    &intent.strategy_id,
                                    intent.venue,
                                    &intent.market_id,
                                    intent.outcome,
                                );
                                let realized_before = inner
                                    .simulator
                                    .ledger()
                                    .position(&position_key)
                                    .map_or(0.0, |position| position.realized_pnl_usd);
                                match inner.simulator.execute(&assumed_intent, &exec_book) {
                                    Ok(Some(fill)) => {
                                        if inner.shared_execution_depth {
                                            if let Some(book) =
                                                inner.execution_books.get_mut(&source)
                                            {
                                                consume_executed_depth(book, &fill, complementary);
                                            }
                                        }
                                        report.filled_quantity = fill.filled_quantity;
                                        report.vwap_price = Some(fill.vwap_price.value());
                                        report.status = if fill.filled_quantity + 1e-9
                                            < fill.requested_quantity
                                        {
                                            "partial_fill"
                                        } else {
                                            "filled"
                                        }
                                        .to_string();
                                        report.rejection_reason = None;
                                        if is_shadow {
                                            if let Some(session) = inner.shadow_session.as_mut() {
                                                let reference = exec_book
                                                    .mid_price()
                                                    .or(intent.limit_price)
                                                    .unwrap_or(fill.vwap_price);
                                                let adverse = match fill.side {
                                                    strathub_core::OrderSide::Buy => {
                                                        fill.vwap_price.value() - reference.value()
                                                    }
                                                    strathub_core::OrderSide::Sell => {
                                                        reference.value() - fill.vwap_price.value()
                                                    }
                                                }
                                                .max(0.0);
                                                session.estimated_slippage_cost_usd +=
                                                    adverse * fill.filled_quantity;
                                            }
                                        }
                                        if let Some(reg) =
                                            inner.strategies.get_mut(&fill.strategy_id)
                                        {
                                            reg.strategy.on_fill(&fill);
                                        }
                                        let position =
                                            inner.simulator.ledger().position(&position_key);
                                        let realized_pnl_usd = position
                                            .map(|pos| pos.realized_pnl_usd - realized_before);
                                        if let Some(pos) = position {
                                            positions.push(pos.clone());
                                        }
                                        if inner.recent_fills.len() >= MAX_RECENT_FILLS {
                                            inner.recent_fills.pop_front();
                                        }
                                        let paper_fill = PaperFill {
                                            fill,
                                            realized_pnl_usd,
                                        };
                                        inner.recent_fills.push_back(paper_fill.clone());
                                        fills.push(paper_fill);
                                    }
                                    Ok(None) => {
                                        report.status = "no_fill".to_string();
                                        report.rejection_reason = Some(
                                            "no executable depth within limit price".to_string(),
                                        );
                                    }
                                    Err(error) => {
                                        report.status = "rejected".to_string();
                                        report.rejection_reason = Some(error.to_string());
                                    }
                                }
                            }
                            report.exposure_after_usd = inner
                                .simulator
                                .ledger()
                                .strategy_exposure_usd(&intent.strategy_id);
                        }
                        report.latency_ms = attempt_started
                            .elapsed()
                            .as_millis()
                            .min(u128::from(u64::MAX))
                            as u64;
                        inner.push_execution_report(&report);
                        execution_reports.push(report);
                    }
                    book.timestamp_ms
                }
                FeedEvent::Settlement(ev) => {
                    let records = match inner.simulator.settle_market(&ev) {
                        Ok(records) => records,
                        Err(error) => {
                            inner.accounting_hold = Some(RoutingHold {
                                since_ms: received_at_ms,
                                reason: "Shared paper settlement failed".into(),
                                requires_review: true,
                            });
                            return Err(error);
                        }
                    };
                    for rec in records {
                        if let Some(reg) = inner.strategies.get_mut(&rec.strategy_id) {
                            reg.strategy.on_settle(&rec);
                        }
                        if let Some(position) =
                            inner.simulator.ledger().position(&PositionKey::new(
                                &rec.strategy_id,
                                rec.venue,
                                &rec.market_id,
                                rec.outcome,
                            ))
                        {
                            positions.push(position.clone());
                        }
                        settlements.push(rec);
                    }
                    ev.timestamp_ms
                }
                FeedEvent::TradeTick(t) => t.timestamp_ms,
            };

            let equity = inner.simulator.ledger().equity_usd();
            let was_halted = inner.kill_switch.is_halted();
            let alert = if inner.kill_switch.observe_equity(equity) && !was_halted {
                let reason = inner
                    .kill_switch
                    .trigger_reason()
                    .unwrap_or("drawdown breached")
                    .to_string();
                inner.push_log("CRITICAL", reason.clone());
                Some((inner.config.webhook.clone(), reason))
            } else {
                None
            };
            inner.pnl_timestamp_ms = Some(ts);
            let ledger = inner.simulator.ledger();
            let pnl = EngineEvent::PnlUpdate {
                timestamp_ms: ts,
                feed_event_index: inner.events_processed,
                breakdown: inner.pnl_breakdown(),
                equity_usd: equity,
                total_pnl_usd: equity - ledger.initial_cash_usd(),
                realized_pnl_usd: ledger.total_realized_pnl_usd(),
                unrealized_pnl_usd: ledger.total_unrealized_pnl_usd(),
                exposure_usd: ledger.total_exposure_usd(),
            };
            (fills, settlements, positions, execution_reports, alert, pnl)
        };

        for pos in emitted_positions {
            let _ = self
                .events_tx
                .send(EngineEvent::PositionUpdate { position: pos });
        }
        for fill in &emitted_fills {
            let _ = self
                .events_tx
                .send(EngineEvent::Fill { fill: fill.clone() });
        }
        for record in emitted_settlements {
            let _ = self.events_tx.send(EngineEvent::Settlement { record });
        }
        for report in &execution_reports {
            let _ = self.events_tx.send(EngineEvent::ExecutionReport {
                report: report.clone(),
            });
        }
        let _ = self.events_tx.send(pnl_event);
        if let Some(session) = self
            .inner
            .lock()
            .expect("engine mutex poisoned")
            .shadow_session
            .clone()
        {
            let _ = self.events_tx.send(EngineEvent::ShadowSession { session });
        }
        if let Some((cfg, reason)) = kill_alert {
            self.spawn_webhook(cfg, true, "StratHub Drawdown Halt", reason);
        }
        Ok((
            emitted_fills
                .into_iter()
                .map(|record| record.fill)
                .collect(),
            execution_reports,
        ))
    }

    /// Streams all events from `feed` through the live paper-trading engine.
    pub async fn run_feed(
        &self,
        feed: &mut dyn MarketFeed,
        step_delay: Option<Duration>,
    ) -> Result<u64, FeedError> {
        let mut count = 0u64;
        while let Some(evt) = feed.next_event().await? {
            if let Err(e) = self.process_feed_event(evt) {
                let mut inner = self.inner.lock().expect("engine mutex poisoned");
                let entry = inner.push_log("ERROR", format!("feed event error: {e}"));
                drop(inner);
                let _ = self.events_tx.send(EngineEvent::Log { entry });
            }
            count += 1;
            if let Some(delay) = step_delay.filter(|d| !d.is_zero()) {
                tokio::time::sleep(delay).await;
            }
        }
        Ok(count)
    }

    pub async fn send_test_webhook(
        &self,
        url: &str,
        platform: WebhookPlatform,
    ) -> Result<(), String> {
        self.notifier
            .send_alert(
                url,
                platform,
                "StratHub v3 Test Alert",
                "Webhook delivery from headless strathub-engine succeeded.",
            )
            .await
    }
}

#[cfg(test)]
mod routing_gate_tests {
    use super::*;

    /// Compare equal event batches under dashboard, blocking-job, and offline-report load.
    /// Requires local CLI/bundle paths so the test never contacts public services.
    #[test]
    #[ignore = "local contention comparison; set CLI and bundle paths"]
    fn contention_probe_workload_comparison() {
        use std::process::{Command, Stdio};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;
        use strathub_core::{ParamGridAxis, Price, PriceLevel};

        let cli = std::env::var("STRATHUB_CONTENTION_CLI").expect("local CLI path required");
        let bundle =
            std::env::var("STRATHUB_CONTENTION_BUNDLE").expect("local bundle path required");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(2)
            .build()
            .unwrap();
        let modes = [
            "baseline",
            "snapshots",
            "backtest",
            "optimizer",
            "offline_report",
        ];
        for mode in modes {
            let mut ingestion = Vec::new();
            let mut lock_wait = Vec::new();
            let mut worker_queue = Vec::new();
            let mut worker_duration = Vec::new();
            let mut total_lagged = 0u64;
            let mut total_snapshots = 0u64;
            for _ in 0..3 {
                let engine = EngineHandle::new(EngineConfig {
                    dataset_dir: PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../data/samples"),
                    ..EngineConfig::default()
                })
                .unwrap();
                let mut slow = (mode == "snapshots").then(|| engine.subscribe());
                let stop = Arc::new(AtomicBool::new(false));
                let snapshot_thread = if mode == "snapshots" {
                    let snapshot_engine = engine.clone();
                    let snapshot_stop = Arc::clone(&stop);
                    Some(std::thread::spawn(move || {
                        let mut count = 0u64;
                        while !snapshot_stop.load(Ordering::Relaxed) {
                            let _ = snapshot_engine.snapshot();
                            count += 1;
                        }
                        count
                    }))
                } else {
                    None
                };

                let mut blocking_jobs = Vec::new();
                let mut report_jobs = Vec::new();
                if mode == "backtest" || mode == "optimizer" {
                    for _ in 0..4 {
                        let job_engine = engine.clone();
                        let submitted = Instant::now();
                        let is_optimize = mode == "optimizer";
                        blocking_jobs.push(runtime.spawn_blocking(move || {
                            let started = Instant::now();
                            let request = if is_optimize {
                                let request = crate::types::OptimizeJobRequest {
                                    dataset: "fed_decision_dec_2026.ndjson.gz".into(),
                                    strategy_id: "mm".into(),
                                    kalshi_market: None,
                                    poly_market: None,
                                    grids: vec![ParamGridAxis {
                                        name: "min_edge".into(),
                                        values: vec![0.01, 0.03, 0.05, 0.07, 0.09, 0.11],
                                    }],
                                    train_ratio: Some(0.7),
                                };
                                job_engine.run_optimize_job(request).map(|_| ())
                            } else {
                                let request = crate::types::BacktestJobRequest {
                                    dataset: "fed_decision_dec_2026.ndjson.gz".into(),
                                    strategy_id: "mm".into(),
                                    kalshi_market: None,
                                    poly_market: None,
                                    params: None,
                                };
                                job_engine.run_backtest_job(request).map(|_| ())
                            };
                            (
                                started.duration_since(submitted).as_micros() as u64,
                                started.elapsed().as_micros() as u64,
                                request.map_err(|error| error.to_string()),
                            )
                        }));
                    }
                } else if mode == "offline_report" {
                    for _ in 0..3 {
                        let cli = cli.clone();
                        let bundle = bundle.clone();
                        report_jobs.push(std::thread::spawn(move || {
                            let submitted = Instant::now();
                            let output = Command::new(cli)
                                .args(["audit-run", &bundle])
                                .env_clear()
                                .env("PATH", "/usr/bin:/bin")
                                .env("LANG", "C.UTF-8")
                                .stdin(Stdio::null())
                                .stdout(Stdio::null())
                                .stderr(Stdio::null())
                                .output()
                                .unwrap();
                            (
                                0,
                                submitted.elapsed().as_micros() as u64,
                                output.status.success(),
                            )
                        }));
                    }
                }

                let level = |price| PriceLevel::new(Price::new(price).unwrap(), 100.0).unwrap();
                let mut samples = Vec::with_capacity(20_000);
                for i in 0..20_000i64 {
                    let book = OrderBook::new(
                        Venue::Kalshi,
                        "comparison-fixture",
                        Outcome::Yes,
                        1_000 + i,
                        vec![level(0.45)],
                        vec![level(0.55)],
                    )
                    .unwrap();
                    let started = Instant::now();
                    engine
                        .process_feed_event_at(FeedEvent::OrderBookSnapshot(book), 1_000 + i)
                        .unwrap();
                    samples.push(started.elapsed().as_micros() as u64);
                }
                stop.store(true, Ordering::Relaxed);
                if let Some(snapshot_thread) = snapshot_thread {
                    total_snapshots += snapshot_thread.join().unwrap();
                }
                if let Some(slow) = slow.as_mut() {
                    loop {
                        match slow.try_recv() {
                            Ok(_) => {}
                            Err(broadcast::error::TryRecvError::Lagged(n)) => total_lagged += n,
                            Err(broadcast::error::TryRecvError::Empty)
                            | Err(broadcast::error::TryRecvError::Closed) => break,
                        }
                    }
                }
                samples.sort_unstable();
                ingestion.extend(samples);
                lock_wait.extend(
                    engine
                        .contention_lock_wait_us
                        .lock()
                        .unwrap()
                        .iter()
                        .copied(),
                );
                for job in blocking_jobs {
                    let (queue_us, duration_us, result) = runtime.block_on(job).unwrap();
                    assert!(result.is_ok(), "{mode} blocking job failed: {result:?}");
                    worker_queue.push(queue_us);
                    worker_duration.push(duration_us);
                }
                for job in report_jobs {
                    let (queue_us, duration_us, succeeded) = job.join().unwrap();
                    assert!(succeeded, "offline report failed");
                    worker_queue.push(queue_us);
                    worker_duration.push(duration_us);
                }
                assert_eq!(engine.snapshot().events_processed, 20_000);
            }
            ingestion.sort_unstable();
            lock_wait.sort_unstable();
            worker_queue.sort_unstable();
            worker_duration.sort_unstable();
            let pct = |values: &[u64], p: usize| {
                if values.is_empty() {
                    0
                } else {
                    values[(values.len() - 1) * p / 100]
                }
            };
            eprintln!(
                "contention_compare mode={mode} events=60000 ingest_us={}/{}/{} lock_wait_us={}/{}/{} worker_start_wait_us_p95={} worker_duration_us_p95={} snapshots={} slow_receiver_lagged={}",
                pct(&ingestion, 50), pct(&ingestion, 95), pct(&ingestion, 99),
                pct(&lock_wait, 50), pct(&lock_wait, 95), pct(&lock_wait, 99),
                pct(&worker_queue, 95), pct(&worker_duration, 95), total_snapshots, total_lagged
            );
        }
    }

    #[test]
    fn losing_a_stream_removes_only_its_executable_depth_and_holds_new_entries() {
        use strathub_core::{Price, PriceLevel};
        let engine = EngineHandle::new(EngineConfig::default()).unwrap();
        engine.start_shadow_session_at(60_000, 1_000);
        let publish = |venue, now| {
            let level = |p| PriceLevel::new(Price::new(p).unwrap(), 10.0).unwrap();
            let book = OrderBook::new(
                venue,
                "test",
                Outcome::Yes,
                now,
                vec![level(0.45)],
                vec![level(0.55)],
            )
            .unwrap();
            engine
                .process_feed_event_at(FeedEvent::OrderBookSnapshot(book), now)
                .unwrap();
        };
        publish(Venue::Kalshi, 1_100);
        publish(Venue::Polymarket, 1_101);
        engine.check_shadow_feed_health_at(1_102);
        assert!(engine.inner.lock().unwrap().market_feed_hold.is_none());
        engine.invalidate_shadow_venue(Venue::Polymarket, 1_103);
        {
            let inner = engine.inner.lock().unwrap();
            assert!(inner.market_feed_hold.is_some());
            for books in [&inner.latest_books, &inner.execution_books] {
                assert_eq!(books.len(), 1);
                assert_eq!(books.values().next().unwrap().venue, Venue::Kalshi);
            }
        }
        publish(Venue::Polymarket, 1_104);
        assert!(engine.inner.lock().unwrap().market_feed_hold.is_none());
    }

    #[test]
    fn kalshi_only_baseball_warmup_does_not_wait_for_a_polymarket_book() {
        let engine = EngineHandle::new(EngineConfig::default()).unwrap();
        let game = serde_json::from_value(serde_json::json!({
            "sport": "ncaa_baseball", "event_key": "game", "away_team": "UNC",
            "home_team": "OU", "kickoff_ms": 0, "kalshi_yes_team": "OU",
            "kalshi_market_id": "KXNCAABBGAME-fixture",
        }))
        .unwrap();
        engine.track_sports_games(vec![game]);
        let inner = engine.inner.lock().unwrap();
        assert_eq!(
            inner.required_shadow_venues().collect::<Vec<_>>(),
            [Venue::Kalshi]
        );
    }

    #[test]
    fn event_risk_includes_other_venues_and_survives_subscription_changes() {
        let engine = EngineHandle::new(EngineConfig {
            risk_limits: crate::RiskLimits {
                max_market_exposure_usd: Some(4.0),
                max_event_exposure_usd: Some(5.0),
                ..crate::RiskLimits::default()
            },
            ..EngineConfig::default()
        })
        .unwrap();
        let game = serde_json::from_value(serde_json::json!({
            "event_key": "game", "away_team": "A", "home_team": "H", "kickoff_ms": 0,
            "kalshi_yes_team": "H", "kalshi_market_id": "kalshi",
            "polymarket_market_id": "poly", "polymarket_yes_token_id": "1",
            "polymarket_no_token_id": "2",
        }))
        .unwrap();
        engine.track_sports_games(vec![game]);
        engine.replace_shadow_games(vec![]);
        let mut inner = engine.inner.lock().unwrap();
        inner
            .simulator
            .apply_recorded_fill(&Fill {
                strategy_id: "first".into(),
                venue: Venue::Kalshi,
                market_id: "kalshi".into(),
                outcome: Outcome::Yes,
                side: OrderSide::Buy,
                requested_quantity: 6.0,
                filled_quantity: 6.0,
                vwap_price: strathub_core::Price::new(0.5).unwrap(),
                fee_usd: 0.0,
                slices: Vec::new(),
                timestamp_ms: 0,
            })
            .unwrap();
        let mut buy = strathub_core::OrderIntent::new(
            "second",
            Venue::Polymarket,
            "poly",
            Outcome::No,
            OrderSide::Buy,
            6.0,
            Some(strathub_core::Price::new(0.5).unwrap()),
            "fixture",
        )
        .unwrap();
        assert!(inner
            .scoped_risk_rejection(&buy)
            .unwrap()
            .starts_with("event exposure"));
        buy.venue = Venue::Kalshi;
        buy.market_id = "kalshi".into();
        assert!(inner
            .scoped_risk_rejection(&buy)
            .unwrap()
            .starts_with("market exposure"));
        buy.side = OrderSide::Sell;
        assert!(inner.scoped_risk_rejection(&buy).is_none());
        buy.side = OrderSide::Buy;
        buy.quantity = 1.0;
        inner.track_market_event(Venue::Kalshi, "kalshi", "conflicting mapping");
        assert!(inner
            .scoped_risk_rejection(&buy)
            .unwrap()
            .contains("verified event mapping"));
    }

    #[test]
    fn venue_local_reduction_preserves_review_holds() {
        let engine = EngineHandle::new(EngineConfig::default()).unwrap();
        engine.enable_nfl_in_game();
        let sell = strathub_core::OrderIntent::new(
            IN_GAME_ID,
            Venue::Kalshi,
            "game",
            Outcome::Yes,
            OrderSide::Sell,
            5.0,
            None,
            "fixture",
        )
        .unwrap();
        let mut buy = sell.clone();
        buy.side = OrderSide::Buy;
        engine.check_shadow_feed_health_at(1_000);
        {
            let inner = engine.inner.lock().unwrap();
            assert!(inner.intent_routing_hold(&sell).is_some());
        }
        engine.enable_nfl_venue_local_exits();
        {
            let inner = engine.inner.lock().unwrap();
            assert!(inner.intent_routing_hold(&sell).is_none());
            assert!(inner.intent_routing_hold(&buy).is_some());
        }
        engine.set_strategy_observe_only(IN_GAME_ID, true).unwrap();
        assert!(
            engine
                .inner
                .lock()
                .unwrap()
                .intent_routing_hold(&sell)
                .unwrap()
                .requires_review
        );
    }
}
