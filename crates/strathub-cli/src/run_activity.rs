use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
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
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unavailable_leagues: BTreeSet<Sport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_checked_at_ms: Option<i64>,
    pub strategies: BTreeMap<String, StrategyActivity>,
}

impl ActivitySample {
    pub(crate) fn dashboard_label(&self) -> &'static str {
        let has = |status| self.strategies.values().any(|s| s.status == status);
        match self.status {
            Activity::NoSignal if !self.unavailable_leagues.is_empty() => {
                "No orders signaled · some leagues unavailable"
            }
            Activity::Routing
                if !self.unavailable_leagues.is_empty() || has(Activity::FeedIssue) =>
            {
                "Paper order attempts recorded · some feeds unavailable"
            }
            Activity::FeedIssue if has(Activity::NoSignal) => {
                "Some feeds unavailable · other strategies active"
            }
            _ => self.status.dashboard_label(),
        }
    }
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
    unavailable_leagues: Option<BTreeSet<Sport>>,
    discovery_checked_at_ms: Option<i64>,
}

impl RunActivity {
    pub fn observe_discovery(&mut self, unavailable: &BTreeSet<Sport>, now_ms: i64) {
        self.unavailable_leagues = Some(unavailable.clone());
        self.discovery_checked_at_ms = Some(now_ms);
    }

    fn no_game_status(&self, nfl_only: bool) -> Activity {
        let Some(unavailable) = &self.unavailable_leagues else {
            return Activity::Discovering;
        };
        // A failed scan leaves eligibility unknown only for strategies that use that league.
        if unavailable.contains(&Sport::Nfl) || (!nfl_only && !unavailable.is_empty()) {
            Activity::FeedIssue
        } else {
            Activity::NoEligibleGames
        }
    }

    pub fn reset_quotes(&mut self) {
        self.quotes.clear();
    }

    pub fn reset_venue(&mut self, venue: Venue) {
        self.quotes.remove(&venue);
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
                } else if orders.feed_blocks > 0 {
                    Activity::FeedIssue
                } else if !has_games {
                    self.no_game_status(nfl)
                } else if !healthy || strategy.routing_hold.is_some() {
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
            unavailable_leagues: self.unavailable_leagues.clone().unwrap_or_default(),
            discovery_checked_at_ms: self.discovery_checked_at_ms,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_college_scan_does_not_mark_idle_nfl_strategies_unhealthy() {
        let mut activity = RunActivity::default();
        assert_eq!(activity.no_game_status(true), Activity::Discovering);
        activity.observe_discovery(&[Sport::NcaaBaseball].into(), 1);
        assert_eq!(activity.no_game_status(true), Activity::NoEligibleGames);
        assert_eq!(activity.no_game_status(false), Activity::FeedIssue);
        activity.observe_discovery(&[Sport::Nfl].into(), 2);
        assert_eq!(activity.no_game_status(true), Activity::FeedIssue);
        activity.observe_discovery(&BTreeSet::new(), 3);
        assert_eq!(activity.no_game_status(false), Activity::NoEligibleGames);
    }

    #[test]
    fn old_samples_round_trip_and_partial_health_is_visible() {
        let legacy = serde_json::json!({
            "status":"feed_issue","subscribed_games":1,
            "strategies":{"mm":{"status":"no_signal","hold_reason":null,
            "orders":{"attempts":0,"feed_blocks":0,"manual_blocks":0,"risk_blocks":0}}}
        });
        let sample: ActivitySample = serde_json::from_value(legacy.clone()).unwrap();
        assert!(sample.dashboard_label().contains("other strategies active"));
        assert_eq!(serde_json::to_value(sample).unwrap(), legacy);
    }
}
