//! Attribute every ledger row, including flat positions, to its recorded game.
use crate::shadow_bundle::{Event, Markets};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use strathub_core::{Outcome, Position, Venue};
use strathub_feeds::{Sport, SportsMarketPair};

type Market = (Venue, String);

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Serialize)]
struct Game {
    sport: Sport,
    event_key: String,
    away_team: String,
    home_team: String,
}

#[derive(Default)]
pub(crate) struct Events {
    games: BTreeMap<Market, Option<Game>>,
    fills: BTreeMap<Market, u64>,
}

#[derive(Default)]
struct Totals {
    markets: BTreeSet<Market>,
    strategies: BTreeSet<String>,
    fees: f64,
    realized: f64,
    unrealized: f64,
    remaining: f64,
    open_positions: usize,
    open_contracts: f64,
    payout: f64,
    unresolved: usize,
}

impl Events {
    pub(crate) fn new(markets: &Markets) -> Self {
        let mut events = Events::default();
        if let Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } = markets {
            events.register(pairs);
        }
        events
    }

    fn register(&mut self, pairs: &[SportsMarketPair]) {
        for pair in pairs {
            let game = Game {
                sport: pair.sport,
                event_key: pair.event_key.clone(),
                away_team: pair.away_team.clone(),
                home_team: pair.home_team.clone(),
            };
            for (venue, id) in pair.venue_markets() {
                // If discovery ever assigned a market to two different games,
                // keep it separate instead of selecting the last assignment.
                self.games
                    .entry((venue, id.to_owned()))
                    .and_modify(|known| {
                        if known.as_ref() != Some(&game) {
                            *known = None;
                        }
                    })
                    .or_insert_with(|| Some(game.clone()));
            }
        }
    }

    pub(crate) fn observe(&mut self, event: &Event) {
        match event {
            Event::MarketsUpdated { pairs } => self.register(pairs),
            Event::Market { fills, .. } => {
                for fill in fills {
                    *self
                        .fills
                        .entry((fill.venue, fill.market_id.clone()))
                        .or_default() += 1;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn sport(&self, position: &Position) -> Option<Sport> {
        let key = &position.key;
        self.games
            .get(&(key.venue, key.market_id.clone()))?
            .as_ref()
            .map(|game| game.sport)
    }

    pub(crate) fn report(
        &self,
        positions: &[Position],
        winner: impl Fn(&Position) -> Option<Outcome>,
    ) -> Vec<Value> {
        let mut rows = BTreeMap::new();
        for position in positions {
            let market = (position.key.venue, position.key.market_id.clone());
            let game = self.games.get(&market).and_then(Option::as_ref);
            let fallback = game.is_none().then_some(market.clone());
            let totals = rows.entry((game, fallback)).or_insert_with(Totals::default);
            totals.markets.insert(market);
            totals.strategies.insert(position.key.strategy_id.clone());
            totals.fees += position.fees_paid_usd;
            totals.realized += position.realized_pnl_usd;
            totals.unrealized += position.unrealized_pnl();
            if position.quantity > 1e-9 {
                totals.open_positions += 1;
                totals.open_contracts += position.quantity;
                totals.remaining += position.cost_basis_usd;
                match winner(position) {
                    Some(result) => {
                        totals.payout += position.quantity
                            * position.key.outcome.settlement_price(result).value()
                    }
                    None => totals.unresolved += 1,
                }
            }
        }
        rows.into_iter().map(|((game, _), t)| {
            let fills: u64 = t.markets.iter().filter_map(|key| self.fills.get(key)).sum();
            let marked = t.realized + t.unrealized;
            // Realized P&L already includes the fees on contracts still held.
            let held = (t.unresolved == 0).then_some(t.realized + t.payout - t.remaining);
            let markets: Vec<_> = t.markets.iter().map(|(venue, id)| json!({
                "venue": venue, "market_id": id,
            })).collect();
            json!({
                "game": game, "markets": markets, "strategies": t.strategies, "fills": fills,
                "fees_usd": t.fees, "realized_pnl_usd": t.realized,
                "unrealized_pnl_usd": t.unrealized, "open_cost_basis_usd": t.remaining,
                "gross_mark_to_market_pnl_usd": marked + t.fees, "net_mark_to_market_pnl_usd": marked,
                "open_positions": t.open_positions, "open_contracts": t.open_contracts,
                "unresolved_positions": t.unresolved, "confirmed_payout_usd": t.payout,
                "gross_pnl_if_held_to_settlement_usd": held.map(|net| net + t.fees),
                "net_pnl_if_held_to_settlement_usd": held,
            })
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::PositionKey;

    #[test]
    fn joins_rotated_tickers_and_preserves_flat_losses_without_double_counting_fees() {
        let mut events = Events::default();
        let pair = |id: &str, key: &str| {
            serde_json::from_value::<SportsMarketPair>(json!({
            "sport":"nba", "event_key":key, "away_team":"A", "home_team":"B",
            "kickoff_ms":1, "kalshi_market_id":id, "kalshi_yes_team":id,
            "polymarket_market_id":"poly", "polymarket_yes_token_id":"1", "polymarket_no_token_id":"2",
        })).unwrap()
        };
        events.register(&[pair("A", "game")]);
        events.register(&[pair("B", "game")]);
        let pos = |venue, market: &str, qty, realized| Position {
            key: PositionKey::new("mm", venue, market, Outcome::Yes),
            quantity: qty,
            avg_entry_price: 0.5,
            cost_basis_usd: qty * 0.5,
            realized_pnl_usd: realized,
            fees_paid_usd: 0.01,
            mark_price: None,
        };
        let positions = [
            pos(Venue::Kalshi, "A", 0.0, -0.51),
            pos(Venue::Kalshi, "B", 1.0, -0.01),
            pos(Venue::Polymarket, "poly", 1.0, -0.01),
        ];
        events.fills.insert((Venue::Kalshi, "A".into()), 2);
        events.fills.insert((Venue::Kalshi, "B".into()), 1);
        events.fills.insert((Venue::Polymarket, "poly".into()), 1);
        let partial = events.report(&positions, |_| None);
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0]["unresolved_positions"], 2);
        assert_eq!(partial[0]["open_positions"], 2);
        assert_eq!(partial[0]["open_contracts"], 2.0);
        assert!(partial[0]["net_pnl_if_held_to_settlement_usd"].is_null());
        let resolved = events.report(&positions, |_| Some(Outcome::Yes));
        assert_eq!(resolved[0]["fills"], 4);
        assert_eq!(resolved[0]["confirmed_payout_usd"], 2.0);
        assert!(
            (resolved[0]["net_pnl_if_held_to_settlement_usd"]
                .as_f64()
                .unwrap()
                - 0.47)
                .abs()
                < 1e-9
        );
        assert!(
            (resolved[0]["gross_pnl_if_held_to_settlement_usd"]
                .as_f64()
                .unwrap()
                - 0.50)
                .abs()
                < 1e-9
        );
        events.register(&[pair("A", "other")]);
        assert_eq!(events.sport(&positions[0]), None);
        assert_eq!(events.sport(&positions[1]), Some(Sport::Nba));
        let ambiguous = events.report(&positions, |_| None);
        assert_eq!(ambiguous.len(), 3);
        assert_eq!(
            ambiguous.iter().filter(|row| row["game"].is_null()).count(),
            2
        );
    }
}
