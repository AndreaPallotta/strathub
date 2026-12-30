//! Distinguish a live recorder from a live source of market data.
use crate::{
    run_activity::Activity,
    shadow_bundle::{Entry, Event, Manifest, Markets},
};
use serde_json::{json, Value};
use strathub_feeds::FeedEvent;

// Discovery normally runs every minute. Allow a missed scan and scheduler jitter.
// This is a run qualification threshold, independent of the much tighter trade checks.
const OUTAGE_MS: i64 = 125_000;

#[derive(Default)]
struct Clock {
    since: Option<i64>,
    longest_ms: i64,
    outages: u64,
    outage_ms: i64,
    longest_start_ms: Option<i64>,
}

impl Clock {
    fn watch(&mut self, now: i64) {
        self.since.get_or_insert(now);
    }

    fn close(&mut self, now: i64) {
        let Some(since) = self.since.take() else {
            return;
        };
        let silence = now.saturating_sub(since);
        if silence > self.longest_ms {
            self.longest_ms = silence;
            self.longest_start_ms = Some(since);
        }
        if silence > OUTAGE_MS {
            self.outages += 1;
            self.outage_ms = self.outage_ms.saturating_add(silence);
        }
    }

    fn tick(&mut self, now: i64) {
        if self.since.is_some_and(|since| now >= since) {
            self.close(now);
            self.watch(now);
        }
    }

    fn report(&self) -> Value {
        json!({
            "outages": self.outages,
            "time_in_long_gaps_ms": self.outage_ms,
            "longest_gap_ms": self.longest_ms,
            "longest_gap_started_at_ms": self.longest_start_ms,
        })
    }
}

pub(super) struct InputCoverage {
    active: Clock,
    discovery: Clock,
    rolling_leagues: usize,
    max_quote_age_ms: u64,
    last_book_ms: Option<i64>,
    last_market_ms: Option<i64>,
}

impl InputCoverage {
    pub(super) fn new(manifest: &Manifest) -> Self {
        let (subscribed, leagues) = match &manifest.markets {
            Markets::Manual { .. } => (true, 0),
            Markets::Nfl { pairs, .. } => (!pairs.is_empty(), 0),
            Markets::Sports { pairs, rolling, .. } => (
                !pairs.is_empty(),
                rolling.as_ref().map_or(0, |config| config.sports.len()),
            ),
        };
        let mut coverage = Self {
            active: Clock::default(),
            discovery: Clock::default(),
            rolling_leagues: leagues,
            max_quote_age_ms: manifest.max_quote_age_ms,
            last_book_ms: None,
            last_market_ms: None,
        };
        coverage.subscriptions(subscribed, manifest.started_at_ms);
        coverage
    }

    fn subscriptions(&mut self, active: bool, now: i64) {
        if active {
            self.discovery.close(now);
            // Rotating one active set into another does not reset a quote outage.
            self.active.watch(now);
        } else {
            self.active.close(now);
            if self.rolling_leagues > 0 {
                self.discovery.watch(now);
            }
        }
    }

    pub(super) fn observe(&mut self, entry: &Entry) {
        let now = entry.received_at_ms;
        match &entry.event {
            Event::MarketsUpdated { pairs } => self.subscriptions(!pairs.is_empty(), now),
            Event::Market { event, .. } => {
                self.last_market_ms = Some(self.last_market_ms.map_or(now, |t| t.max(now)));
                if let FeedEvent::OrderBookSnapshot(book) = event {
                    if u64::try_from(now.saturating_sub(book.timestamp_ms))
                        .is_ok_and(|age| age <= self.max_quote_age_ms)
                    {
                        self.active.tick(now);
                        self.last_book_ms = Some(self.last_book_ms.map_or(now, |t| t.max(now)));
                    }
                }
            }
            Event::Activity { sample } if self.discovery.since.is_some() => {
                if let Some(scan) = sample.discovery_checked_at_ms {
                    if scan <= now && sample.unavailable_leagues.len() < self.rolling_leagues {
                        self.discovery.tick(scan);
                    }
                } else if sample.status == Activity::NoEligibleGames {
                    // Older captures recorded the successful empty scan as activity only.
                    self.discovery.tick(now);
                }
            }
            _ => {}
        }
    }

    pub(super) fn finish(mut self, through: i64) -> Value {
        self.active.close(through);
        self.discovery.close(through);
        let healthy = self.active.outages == 0 && self.discovery.outages == 0;
        json!({
            "status": if healthy { "covered" } else { "input_outages" },
            "gap_threshold_ms": OUTAGE_MS,
            "last_market_event_at_ms": self.last_market_ms,
            "last_fresh_book_at_ms": self.last_book_ms,
            "subscribed_books": self.active.report(),
            "idle_discovery": self.discovery.report(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_activity::ActivitySample;
    use strathub_feeds::Sport;

    fn coverage() -> InputCoverage {
        InputCoverage {
            active: Clock::default(),
            discovery: Clock::default(),
            rolling_leagues: 1,
            max_quote_age_ms: 5_000,
            last_book_ms: None,
            last_market_ms: None,
        }
    }

    #[test]
    fn heartbeats_restarts_and_rotation_do_not_hide_a_feed_outage() {
        let mut coverage = coverage();
        coverage.subscriptions(true, 0);
        for t in 1..=60 {
            let now = t * 5000;
            coverage.observe(&Entry {
                id: t as u64,
                received_at_ms: now,
                event: Event::FeedHealth,
            });
            if t % 12 == 0 {
                coverage.subscriptions(true, now);
            }
        }
        coverage.observe(&Entry {
            id: 61,
            received_at_ms: 300_001,
            event: Event::Restart,
        });
        let report = coverage.finish(300_002);
        assert_eq!(report["status"], "input_outages");
        assert_eq!(report["subscribed_books"]["longest_gap_ms"], 300_002);
        assert_eq!(report["subscribed_books"]["outages"], 1);
    }

    #[test]
    fn healthy_quiet_periods_need_repeated_successful_scans() {
        for (frozen, unavailable, expected) in [
            (false, false, "covered"),
            (true, false, "input_outages"),
            (false, true, "input_outages"),
        ] {
            let mut coverage = coverage();
            coverage.subscriptions(false, 0);
            for t in 1..=10 {
                let now = t * 60_000;
                let sample = ActivitySample {
                    status: if unavailable {
                        Activity::FeedIssue
                    } else {
                        Activity::NoEligibleGames
                    },
                    subscribed_games: 0,
                    discovery_checked_at_ms: Some(if frozen { 0 } else { now }),
                    unavailable_leagues: if unavailable {
                        [Sport::Nfl].into()
                    } else {
                        Default::default()
                    },
                    strategies: Default::default(),
                };
                coverage.observe(&Entry {
                    id: t as u64,
                    received_at_ms: now,
                    event: Event::Activity { sample },
                });
            }
            assert_eq!(coverage.finish(600_001)["status"], expected);
        }
    }
}
