use crate::{
    select_shadow_games,
    sports_scan::{self, scan_sports_in_window},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, time::Duration};
use strathub_core::Position;
use strathub_feeds::{game_state::Sport, SportsMarketPair};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RollingDiscovery {
    pub sports: Vec<Sport>,
    pub max_games: u8,
}

pub(crate) struct DiscoveryUpdate {
    pub eligible: Vec<SportsMarketPair>,
    pub unavailable: BTreeSet<Sport>,
    pub college_scans: Vec<CollegeScan>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CollegeScan {
    pub sport: Sport,
    // An empty list is a completed scan with no matching markets.
    pub candidates: Option<Vec<CollegeCandidate>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CollegeCandidate {
    pub event_key: String,
    pub kickoff_ms: i64,
    pub kalshi_market_id: String,
    pub quote_eligible: bool,
    pub subscribed: bool,
}

impl CollegeScan {
    pub(crate) fn record_subscriptions(&mut self, pairs: &[SportsMarketPair]) {
        for candidate in self.candidates.iter_mut().flatten() {
            candidate.subscribed = pairs.iter().any(|pair| {
                pair.sport == self.sport
                    && pair.event_key == candidate.event_key
                    && pair.kalshi_market_id == candidate.kalshi_market_id
            });
        }
    }
}

const MINUTE_MS: i64 = 60_000;
pub(crate) const SUBSCRIBE_EARLY_MS: i64 = 45 * MINUTE_MS;

pub(crate) fn subscription_window(now_ms: i64) -> std::ops::RangeInclusive<i64> {
    now_ms.saturating_sub(240 * MINUTE_MS)..=now_ms.saturating_add(SUBSCRIBE_EARLY_MS)
}

pub(crate) async fn poll(config: RollingDiscovery, sender: mpsc::Sender<DiscoveryUpdate>) {
    let mut timer = tokio::time::interval(Duration::from_secs(60));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let mut update = DiscoveryUpdate {
            eligible: Vec::new(),
            unavailable: BTreeSet::new(),
            college_scans: Vec::new(),
        };
        let mut discovery = tokio::task::JoinSet::new();
        for (index, &sport) in config.sports.iter().enumerate() {
            discovery.spawn(async move {
                sports_scan::stagger(index).await;
                let window = subscription_window(chrono::Utc::now().timestamp_millis());
                let result = tokio::time::timeout(
                    sports_scan::SCAN_TIMEOUT,
                    scan_sports_in_window(
                        sport,
                        sports_scan::LISTING_PAGE,
                        sports_scan::MIN_DEPTH,
                        Some(window),
                    ),
                )
                .await;
                (sport, result)
            });
        }
        while let Some(result) = discovery.join_next().await {
            let Ok((sport, result)) = result else {
                continue;
            };
            if strathub_feeds::college::market_rules(sport).is_some() {
                let candidates = result
                    .as_ref()
                    .ok()
                    .and_then(|scan| scan.as_ref().ok())
                    .map(|rows| {
                        rows.iter()
                            .map(|row| CollegeCandidate {
                                event_key: row.pair.event_key.clone(),
                                kickoff_ms: row.pair.kickoff_ms,
                                kalshi_market_id: row.pair.kalshi_market_id.clone(),
                                quote_eligible: row.usable,
                                subscribed: false,
                            })
                            .collect()
                    });
                update.college_scans.push(CollegeScan { sport, candidates });
            }
            match result {
                Ok(Ok(rows)) => update.eligible.extend(
                    rows.into_iter()
                        .filter(|row| row.usable)
                        .map(|row| row.pair),
                ),
                _ => {
                    update.unavailable.insert(sport);
                }
            }
        }
        if sender.send(update).await.is_err() {
            return;
        }
    }
}

pub(crate) fn select(
    update: DiscoveryUpdate,
    current: &[SportsMarketPair],
    positions: &[Position],
    finished: &BTreeSet<(Sport, String)>,
    now_ms: i64,
    limit: usize,
    nfl_in_game: bool,
) -> Vec<SportsMarketPair> {
    let mut pairs: Vec<_> = current
        .iter()
        .filter(|pair| {
            positions.iter().any(|position| {
                position.quantity > 0.0
                    && pair.market_id(position.key.venue) == Some(position.key.market_id.as_str())
            })
        })
        .cloned()
        .collect();
    let mut keys: BTreeSet<_> = pairs
        .iter()
        .map(|pair| (pair.sport, pair.event_key.clone()))
        .collect();
    let window = subscription_window(now_ms);
    // A discovery scan is a point-in-time liquidity check. Losing a quote
    // must not disconnect the scoreboard, discard a pregame input or change
    // which team YES represents halfway through an NFL paper experiment.
    // Held positions stay first, even beyond the ordinary subscription window.
    if nfl_in_game {
        for pair in current.iter().filter(|p| p.sport == Sport::Nfl) {
            let key = (pair.sport, pair.event_key.clone());
            if pairs.len() < limit
                && window.contains(&pair.kickoff_ms)
                && !finished.contains(&key)
                && keys.insert(key)
            {
                pairs.push(pair.clone());
            }
        }
    }
    let mut candidates: Vec<_> = current
        .iter()
        .filter(|pair| update.unavailable.contains(&pair.sport))
        .cloned()
        .chain(update.eligible)
        .collect();
    candidates.sort_by(|a, b| {
        (
            a.kickoff_ms,
            a.sport,
            &a.event_key,
            &a.kalshi_market_id,
            a.market_id(strathub_core::Venue::Polymarket),
        )
            .cmp(&(
                b.kickoff_ms,
                b.sport,
                &b.event_key,
                &b.kalshi_market_id,
                b.market_id(strathub_core::Venue::Polymarket),
            ))
    });
    candidates.retain(|pair| {
        let key = (pair.sport, pair.event_key.clone());
        window.contains(&pair.kickoff_ms) && !finished.contains(&key) && keys.insert(key)
    });
    let represented = pairs.iter().map(|pair| pair.sport).collect();
    pairs.extend(select_shadow_games(
        candidates,
        limit.saturating_sub(pairs.len()),
        represented,
    ));
    pairs.sort_by(|a, b| {
        (a.kickoff_ms, a.sport, &a.event_key).cmp(&(b.kickoff_ms, b.sport, &b.event_key))
    });
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Outcome, PositionKey, Venue};

    fn pair(id: &str, kickoff_ms: i64) -> SportsMarketPair {
        serde_json::from_value(serde_json::json!({
            "sport": "nfl", "event_key": id, "kickoff_ms": kickoff_ms,
            "away_team": "NE", "home_team": "KC", "kalshi_yes_team": "KC",
            "kalshi_market_id": id, "polymarket_market_id": id,
            "polymarket_yes_token_id": "1", "polymarket_no_token_id": "2"
        }))
        .unwrap()
    }

    #[test]
    fn rotates_slates_and_keeps_open_positions_and_unavailable_leagues() {
        let first = pair("first", 0);
        let later = 24 * 60 * MINUTE_MS;
        let next = pair("next", later);
        let too_early = pair("future", later + 60 * MINUTE_MS);
        let held = Position {
            key: PositionKey::new("nfl_in_game", Venue::Polymarket, "first", Outcome::No),
            quantity: 5.0,
            avg_entry_price: 0.4,
            cost_basis_usd: 2.0,
            realized_pnl_usd: 0.0,
            fees_paid_usd: 0.0,
            mark_price: None,
        };
        let discovery = || DiscoveryUpdate {
            eligible: vec![too_early.clone(), next.clone()],
            unavailable: BTreeSet::new(),
            college_scans: Vec::new(),
        };
        let mut finished = BTreeSet::from([(Sport::Nfl, first.event_key.clone())]);
        let active = select(
            discovery(),
            std::slice::from_ref(&first),
            &[held],
            &finished,
            later,
            2,
            true,
        );
        assert_eq!(active, vec![first, next.clone()]);
        assert_eq!(
            select(discovery(), &active, &[], &finished, later, 2, true),
            vec![next.clone()]
        );
        let unavailable = DiscoveryUpdate {
            eligible: vec![],
            unavailable: BTreeSet::from([Sport::Nfl]),
            college_scans: Vec::new(),
        };
        assert_eq!(
            select(unavailable, &active, &[], &finished, later, 2, true),
            vec![next.clone()]
        );
        finished.insert((Sport::Nfl, next.event_key.clone()));
        assert!(select(discovery(), &active, &[], &finished, later, 2, true).is_empty());
    }

    #[test]
    fn in_game_preserves_the_original_pair_through_quote_loss_and_opposite_listings() {
        let original = pair("event", 0);
        let mut opposite = original.clone();
        opposite.kalshi_market_id = "opposite".into();
        opposite.kalshi_yes_team = original.away_team.clone();
        let scan = |eligible| DiscoveryUpdate {
            eligible,
            unavailable: BTreeSet::new(),
            college_scans: Vec::new(),
        };
        let active = std::slice::from_ref(&original);
        let mut finals = BTreeSet::new();
        for now in [-MINUTE_MS, 5 * MINUTE_MS, 240 * MINUTE_MS] {
            assert_eq!(
                select(scan(vec![]), active, &[], &finals, now, 1, true),
                active
            );
            assert_eq!(
                select(
                    scan(vec![opposite.clone()]),
                    active,
                    &[],
                    &finals,
                    now,
                    1,
                    true
                ),
                active
            );
        }
        assert!(select(scan(vec![]), active, &[], &finals, 0, 1, false).is_empty());
        assert!(select(
            scan(vec![]),
            active,
            &[],
            &finals,
            240 * MINUTE_MS + 1,
            1,
            true
        )
        .is_empty());
        finals.insert((Sport::Nfl, original.event_key.clone()));
        assert!(select(
            scan(vec![opposite]),
            active,
            &[],
            &finals,
            10 * MINUTE_MS,
            1,
            true
        )
        .is_empty());
    }

    #[test]
    fn a_retained_nfl_game_uses_one_slot_and_gives_other_leagues_priority() {
        let active = vec![pair("active", 0)];
        let mut nba = pair("basketball", 2 * MINUTE_MS);
        nba.sport = Sport::Nba;
        let scan = DiscoveryUpdate {
            eligible: vec![pair("second", MINUTE_MS), nba.clone()],
            unavailable: BTreeSet::new(),
            college_scans: Vec::new(),
        };
        let selected = select(scan, &active, &[], &BTreeSet::new(), 0, 2, true);
        assert_eq!(selected, vec![active[0].clone(), nba]);
    }
}
