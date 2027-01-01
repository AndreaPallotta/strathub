//! Read-only counterfactual for paper positions left open when a recording stopped.
use super::{stopped_recording, timeline, verified_recovery, BundleResult, Event, Markets};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use strathub_core::{OrderSide, Outcome, Position, Venue};
use strathub_feeds::{FeedEvent, KalshiClient, PolymarketClient, SportsMarketPair};

type Tokens = BTreeMap<String, BTreeSet<(String, String)>>;
type Resolutions = BTreeMap<(Venue, String), Result<Outcome, &'static str>>;

#[derive(Default)]
struct HeldMappings {
    active: Tokens,
    held: Tokens,
    quantity: BTreeMap<String, f64>,
}

impl HeldMappings {
    fn rotate(&mut self, active: Tokens) {
        self.active = active;
        // A YES token may change when the selected team changes on a flat book.
        // A change during a holding is ambiguous, even if it changes back later.
        for (id, mapping) in &mut self.held {
            if let Some(current) = self.active.get(id) {
                mapping.extend(current.iter().cloned());
            }
        }
    }

    fn fill(&mut self, id: &str, change: f64) {
        let qty = self.quantity.entry(id.into()).or_default();
        if *qty <= 1e-9 && change > 0.0 {
            let mapping = self
                .active
                .get(id)
                .cloned()
                .unwrap_or_else(|| BTreeSet::from([(String::new(), String::new())]));
            self.held.insert(id.into(), mapping);
        }
        *qty += change;
        if *qty <= 1e-9 {
            self.held.remove(id);
            *qty = 0.0;
        }
    }
}

fn include_pairs(tokens: &mut Tokens, pairs: &[SportsMarketPair]) {
    for listing in pairs.iter().filter_map(|pair| pair.polymarket.as_ref()) {
        tokens
            .entry(listing.polymarket_market_id.clone())
            .or_default()
            .insert((
                listing.polymarket_yes_token_id.clone(),
                listing.polymarket_no_token_id.clone(),
            ));
    }
}

fn token_ids<'a>(tokens: &'a Tokens, id: &str) -> Option<(&'a str, &'a str)> {
    let mappings = tokens.get(id)?;
    let (yes, no) = mappings.first()?;
    (mappings.len() == 1 && yes != no && !yes.is_empty() && !no.is_empty()).then_some((yes, no))
}

fn projection(
    positions: &[Position],
    outcomes: &Resolutions,
    cash: f64,
    starting_cash: f64,
) -> Value {
    let mut rows = vec![];
    let mut known_payout = 0.0;
    let mut unresolved = 0;
    for position in positions.iter().filter(|p| p.quantity > 1e-9) {
        let key = &position.key;
        let outcome = outcomes
            .get(&(key.venue, key.market_id.clone()))
            .copied()
            .unwrap_or(Err("missing_result"));
        let payout =
            outcome.map(|winner| position.quantity * key.outcome.settlement_price(winner).value());
        if let Ok(amount) = payout {
            known_payout += amount;
        } else {
            unresolved += 1;
        }
        rows.push(json!({
            "position": key, "quantity": position.quantity, "cost_basis_usd": position.cost_basis_usd,
            "winning_outcome": outcome.ok(), "unresolved_reason": outcome.err(),
            "payout_usd": payout.ok(), "realized_delta_usd": payout.ok().map(|p|p-position.cost_basis_usd)
        }));
    }
    // Cash already includes entry costs, fees, and every settlement captured in the timeline.
    json!({
        "open_positions": rows.len(), "unresolved_positions": unresolved, "positions": rows,
        "confirmed_payout_usd": known_payout,
        "net_pnl_if_held_to_settlement_usd": (unresolved == 0).then_some(cash + known_payout - starting_cash)
    })
}

pub(crate) struct SettlementReview {
    pub(crate) events: crate::run_review::events::Events,
    mapping: HeldMappings,
}

impl SettlementReview {
    pub(crate) fn new(markets: &Markets) -> Self {
        let mut tokens = Tokens::new();
        match markets {
            Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => {
                include_pairs(&mut tokens, pairs)
            }
            Markets::Manual {
                polymarket,
                yes_token,
                no_token,
                ..
            } => {
                tokens.insert(
                    polymarket.clone(),
                    BTreeSet::from([(yes_token.clone(), no_token.clone())]),
                );
            }
        }
        let mapping = HeldMappings {
            active: tokens,
            ..Default::default()
        };

        Self {
            events: crate::run_review::events::Events::new(markets),
            mapping,
        }
    }

    pub(crate) fn observe(&mut self, event: &Event) {
        self.events.observe(event);
        match event {
            Event::MarketsUpdated { pairs } => {
                let mut current = Tokens::new();
                include_pairs(&mut current, pairs);
                self.mapping.rotate(current);
            }
            Event::Market { event, fills, .. } => {
                for fill in fills.iter().filter(|fill| fill.venue == Venue::Polymarket) {
                    let sign = if fill.side == OrderSide::Buy {
                        1.0
                    } else {
                        -1.0
                    };
                    self.mapping
                        .fill(&fill.market_id, sign * fill.filled_quantity);
                }
                if let FeedEvent::Settlement(settlement) = event {
                    if settlement.venue == Venue::Polymarket {
                        self.mapping.held.remove(&settlement.market_id);
                        self.mapping.quantity.remove(&settlement.market_id);
                    }
                }
            }
            _ => {}
        }
    }

    async fn resolve(&self, positions: &[Position]) -> BundleResult<Resolutions> {
        let markets: BTreeSet<_> = positions
            .iter()
            .filter(|p| p.quantity > 1e-9)
            .map(|p| (p.key.venue, p.key.market_id.clone()))
            .collect();
        let kalshi = KalshiClient::new()?;
        let poly = PolymarketClient::new()?;
        let mut outcomes = Resolutions::new();
        for (venue, id) in markets {
            let result = match venue {
                Venue::Kalshi => kalshi.fetch_final_outcome(&id).await,
                Venue::Polymarket => {
                    let Some((yes, no)) = token_ids(&self.mapping.held, &id) else {
                        outcomes.insert((venue, id), Err("missing_or_ambiguous_token_mapping"));
                        continue;
                    };
                    poly.fetch_final_outcome(&id, yes, no).await
                }
            };
            outcomes.insert(
                (venue, id),
                match result {
                    Ok(Some(winner)) => Ok(winner),
                    Ok(None) => Err("final_binary_outcome_unconfirmed"),
                    Err(_) => Err("venue_lookup_failed"),
                },
            );
        }

        Ok(outcomes)
    }

    fn rows(&self, positions: &[Position], outcomes: &Resolutions) -> Vec<Value> {
        self.events.report(positions, |position| {
            outcomes
                .get(&(position.key.venue, position.key.market_id.clone()))
                .copied()?
                .ok()
        })
    }

    pub(crate) async fn check_games(&self, positions: &[Position]) -> BundleResult<Vec<Value>> {
        let outcomes = self.resolve(positions).await?;
        Ok(self.rows(positions, &outcomes))
    }
}

pub(crate) async fn review_settlements(path: &Path) -> BundleResult<String> {
    let lock = stopped_recording(path)?;
    let (manifest, recovered, summary) = verified_recovery(path)?;
    if recovered.had_processing_error {
        return Err("processing errors prevent reliable settlement review".into());
    }
    let mut review = SettlementReview::new(&manifest.markets);
    for entry in timeline(path)? {
        review.observe(&entry?.event);
    }
    let snapshot = recovered.engine.snapshot();
    drop(lock);
    let outcomes = review.resolve(&snapshot.positions).await?;
    let by_event = review.rows(&snapshot.positions, &outcomes);
    Ok(serde_json::to_string_pretty(&json!({
        "schema_version": 1,
        "mode": "paper", "source": "public_venue_results_after_capture",
        "run_id": manifest.run_id, "started_at_ms": manifest.started_at_ms, "replay_verified": true,
        "session_status": summary.as_ref().map_or("interrupted", |s| s.status.as_str()), "verified_through_entry": recovered.entries,
        "final_summary_present": summary.is_some(), "last_recorded_at_ms": recovered.latest_receipt_ms,
        "recording_coverage":recovered.coverage.report(summary.as_ref().map(|s|s.finished_at_ms)),
        "checked_at_ms": chrono::Utc::now().timestamp_millis(),
        "last_recorded_pnl_usd": snapshot.total_pnl_usd,
        "fees_already_paid_usd": snapshot.total_fees_usd,
        "by_event": by_event,
        "hold_to_settlement": projection(&snapshot.positions, &outcomes, snapshot.cash_usd, manifest.initial_cash_usd)
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::PositionKey;

    #[test]
    fn payouts_only_for_held_sides_and_no_total_without_all_results() {
        let position = |market: &str, outcome, qty| Position {
            key: PositionKey::new("mm", Venue::Kalshi, market, outcome),
            quantity: qty,
            avg_entry_price: 0.50,
            cost_basis_usd: qty * 0.50,
            realized_pnl_usd: 0.0,
            fees_paid_usd: 0.01,
            mark_price: None,
        };
        let holdings = [
            position("one", Outcome::No, 2.5),
            position("two", Outcome::Yes, 1.0),
            position("already-flat", Outcome::No, 0.0),
        ];
        let mut results = Resolutions::from([((Venue::Kalshi, "one".into()), Ok(Outcome::No))]);
        let partial = projection(&holdings, &results, 98.0, 100.0);
        assert_eq!(partial["open_positions"], 2);
        assert_eq!(partial["unresolved_positions"], 1);
        assert!(partial["net_pnl_if_held_to_settlement_usd"].is_null());
        results.insert((Venue::Kalshi, "two".into()), Ok(Outcome::No));
        let complete = projection(&holdings, &results, 98.0, 100.0);
        assert_eq!(complete["confirmed_payout_usd"], 2.5);
        assert_eq!(complete["net_pnl_if_held_to_settlement_usd"], 0.5);
        assert_eq!(complete["positions"][1]["realized_delta_usd"], -0.5);
    }

    #[test]
    fn conflicting_token_orientations_are_never_guessed() {
        let mut ids = Tokens::new();
        assert!(token_ids(&ids, "m").is_none());
        ids.entry("m".into())
            .or_default()
            .insert(("a".into(), "b".into()));
        assert_eq!(token_ids(&ids, "m"), Some(("a", "b")));
        ids.get_mut("m").unwrap().insert(("b".into(), "a".into()));
        assert!(token_ids(&ids, "m").is_none());
    }

    #[test]
    fn use_only_orientation_of_current_holding_and_detect_swaps_before_settlement() {
        let listing = |yes: &str, no: &str| {
            Tokens::from([("m".into(), BTreeSet::from([(yes.into(), no.into())]))])
        };
        let mut mapping = HeldMappings::default();
        mapping.rotate(listing("a", "b"));
        mapping.fill("m", 3.0);
        mapping.fill("m", -3.0);
        mapping.rotate(listing("b", "a"));
        mapping.fill("m", 2.0);
        assert_eq!(token_ids(&mapping.held, "m"), Some(("b", "a")));
        mapping.fill("m", -1.0);
        mapping.rotate(listing("a", "b"));
        mapping.rotate(listing("b", "a"));
        assert!(token_ids(&mapping.held, "m").is_none());
    }
}
