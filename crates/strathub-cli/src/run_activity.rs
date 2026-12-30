use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use strathub_core::Venue;
use strathub_engine::{EngineSnapshot, ExecutionReport};
use strathub_feeds::{FeedEvent, Sport, SportsMarketPair};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Activity {
    Discovering,
    NoEligibleGames,
    FeedIssue,
    ObserveOnly,
    RiskBlocked,
    Routing,
    NoSignal,
    Disabled,
}

impl Activity {
    pub(crate) fn dashboard_label(self) -> &'static str {
        match self {
            Self::Discovering => "Looking for eligible games",
            Self::NoEligibleGames => "No eligible games",
            Self::FeedIssue => "Waiting for healthy feeds",
            Self::ObserveOnly => "Evaluating in observe-only mode",
            Self::RiskBlocked => "Paper routing blocked by risk limits",
            Self::Routing => "Paper order attempts recorded",
            Self::NoSignal => "Feeds healthy · no orders signaled",
            Self::Disabled => "Strategy evaluation paused",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ActivitySample {
    pub status: Activity,
    pub subscribed_games: usize,
    pub strategies: BTreeMap<String, StrategyActivity>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct OrderActivity {
    pub attempts: u64,
    pub risk_blocks: u64,
    pub feed_blocks: u64,
    pub manual_blocks: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StrategyActivity {
    pub status: Activity,
    pub hold_reason: Option<String>,
    pub orders: OrderActivity,
}

#[derive(Default)]
pub(crate) struct RunActivity {
    quotes: BTreeMap<Venue, i64>,
    orders: BTreeMap<String, OrderActivity>,
    discovery: Option<bool>,
}

impl RunActivity {
    pub fn observe_discovery(&mut self, successful: bool) {
        self.discovery = Some(successful);
    }

    pub fn reset_quotes(&mut self) {
        self.quotes.clear();
    }

    pub fn observe_market(&mut self, event: &FeedEvent, reports: &[ExecutionReport]) {
        if let FeedEvent::OrderBookSnapshot(book) = event {
            if book.best_bid().is_some() && book.best_ask().is_some() {
                self.quotes
                    .entry(book.venue)
                    .and_modify(|latest| *latest = (*latest).max(book.timestamp_ms))
                    .or_insert(book.timestamp_ms);
            }
        }
        for report in reports {
            let orders = self.orders.entry(report.strategy_id.clone()).or_default();
            orders.attempts += 1;
            match report.status.as_str() {
                "skipped_stale" => orders.feed_blocks += 1,
                "observe_only"
                    if report
                        .rejection_reason
                        .as_ref()
                        .is_some_and(|reason| reason.starts_with("Waiting for")) =>
                {
                    orders.feed_blocks += 1;
                }
                "observe_only" => orders.manual_blocks += 1,
                "rejected"
                    if report
                        .rejection_reason
                        .as_deref()
                        .is_some_and(|reason| reason.starts_with("quote age ")) =>
                {
                    orders.feed_blocks += 1;
                }
                "rejected"
                    if report
                        .rejection_reason
                        .as_deref()
                        .is_some_and(is_risk_rejection) =>
                {
                    orders.risk_blocks += 1;
                }
                _ => {}
            }
        }
    }

    pub fn sample(
        &mut self,
        snapshot: &EngineSnapshot,
        games: &[SportsMarketPair],
        manual_pair: bool,
        now_ms: i64,
    ) -> ActivitySample {
        let session = snapshot.shadow_session.as_ref();
        let needs_polymarket =
            manual_pair || games.iter().any(SportsMarketPair::requires_polymarket);
        let healthy = session.is_some_and(|session| {
            !session.restart_warmup
                && [Venue::Kalshi, Venue::Polymarket]
                    .into_iter()
                    .filter(|venue| *venue == Venue::Kalshi || needs_polymarket)
                    .all(|venue| {
                        self.quotes.get(&venue).is_some_and(|&quote| {
                            let age = now_ms.saturating_sub(quote);
                            age >= 0
                                && (age as u64).saturating_add(session.execution_delay_ms)
                                    <= session.max_quote_age_ms
                        })
                    })
        });
        let no_game_status = match self.discovery {
            Some(false) => Activity::FeedIssue,
            Some(true) => Activity::NoEligibleGames,
            None => Activity::Discovering,
        };
        let strategies: BTreeMap<_, _> = snapshot
            .strategies
            .iter()
            .map(|strategy| {
                let orders = self.orders.remove(&strategy.id).unwrap_or_default();
                let nfl = matches!(strategy.id.as_str(), "nfl_fair_value" | "nfl_in_game");
                let has_games =
                    manual_pair || games.iter().any(|game| !nfl || game.sport == Sport::Nfl);
                let status = if !snapshot.running || !strategy.enabled {
                    Activity::Disabled
                } else if snapshot.kill_switch_halted || orders.risk_blocks > 0 {
                    Activity::RiskBlocked
                } else if strategy
                    .routing_hold
                    .as_ref()
                    .is_some_and(|hold| hold.requires_review)
                    || orders.manual_blocks > 0
                {
                    Activity::ObserveOnly
                } else if !has_games {
                    no_game_status
                } else if !healthy || strategy.routing_hold.is_some() || orders.feed_blocks > 0 {
                    Activity::FeedIssue
                } else if orders.attempts > 0 {
                    Activity::Routing
                } else {
                    Activity::NoSignal
                };
                (
                    strategy.id.clone(),
                    StrategyActivity {
                        status,
                        hold_reason: strategy
                            .routing_hold
                            .as_ref()
                            .map(|hold| hold.reason.clone()),
                        orders,
                    },
                )
            })
            .collect();
        let status = [
            Activity::RiskBlocked,
            Activity::Routing,
            Activity::FeedIssue,
            Activity::ObserveOnly,
            Activity::NoSignal,
            Activity::NoEligibleGames,
            Activity::Discovering,
            Activity::Disabled,
        ]
        .into_iter()
        .find(|status| {
            strategies
                .values()
                .any(|strategy| strategy.status == *status)
        })
        .unwrap_or(Activity::Disabled);
        ActivitySample {
            status,
            subscribed_games: games.len(),
            strategies,
        }
    }
}

fn is_risk_rejection(reason: &str) -> bool {
    [
        "worst-case order notional",
        "daily loss",
        "strategy exposure",
        "market exposure",
        "event exposure",
    ]
    .into_iter()
    .any(|prefix| reason.starts_with(prefix))
}
