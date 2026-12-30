use crate::error::CoreError;
use crate::fees::LiquidityRole;
use crate::ledger::SettlementRecord;
use crate::strategy::{ParamSpec, Strategy, StrategyContext, StrategyParams};
use crate::types::{Fill, OrderBook, OrderIntent, OrderSide, Outcome, Price, Venue};
use std::collections::BTreeMap;

/// Cross-venue binary arbitrage strategy matching YES on one venue with NO on the other.
///
/// Accounts explicitly for both venues' taker fees, slippage buffer, position caps,
/// time-to-expiry guard, and the global drawdown kill switch.
#[derive(Debug, Clone)]
pub struct CrossVenueArbStrategy {
    id: String,
    kalshi_market_id: String,
    polymarket_market_id: String,
    expiry_ms: Option<i64>,
    params: StrategyParams,
    kalshi_yes_book: Option<OrderBook>,
    polymarket_yes_book: Option<OrderBook>,
    fills_seen: u64,
    settlements_seen: u64,
}

impl CrossVenueArbStrategy {
    pub fn new(
        id: impl Into<String>,
        kalshi_market_id: impl Into<String>,
        polymarket_market_id: impl Into<String>,
        expiry_ms: Option<i64>,
        params: StrategyParams,
    ) -> Result<Self, CoreError> {
        let strategy = Self {
            id: id.into(),
            kalshi_market_id: kalshi_market_id.into(),
            polymarket_market_id: polymarket_market_id.into(),
            expiry_ms,
            params,
            kalshi_yes_book: None,
            polymarket_yes_book: None,
            fills_seen: 0,
            settlements_seen: 0,
        };
        strategy.params.validate_against(&strategy.param_schema())?;
        Ok(strategy)
    }

    pub fn fills_seen(&self) -> u64 {
        self.fills_seen
    }

    pub fn settlements_seen(&self) -> u64 {
        self.settlements_seen
    }

    #[allow(clippy::too_many_arguments)]
    fn try_pair(
        &self,
        ctx: &StrategyContext<'_>,
        leg_a_venue: Venue,
        leg_a_market: &str,
        leg_a_book: &OrderBook,
        leg_b_venue: Venue,
        leg_b_market: &str,
        leg_b_book: &OrderBook,
    ) -> Vec<OrderIntent> {
        let Some(ask_a) = leg_a_book.best_ask() else {
            return Vec::new();
        };
        let b_no = leg_b_book.complement_book();
        let Some(ask_b_no) = b_no.best_ask() else {
            return Vec::new();
        };

        let min_edge = self.params.get("min_edge_usd", 0.02);
        let slippage = self.params.get("slippage_buffer", 0.005);
        let order_size = self.params.get("order_size", 10.0);
        let max_position = self.params.get("max_position", 50.0);

        let held_a = ctx.held_quantity(&self.id, leg_a_venue, leg_a_market, Outcome::Yes);
        let held_b = ctx.held_quantity(&self.id, leg_b_venue, leg_b_market, Outcome::No);
        let room = (max_position - held_a.max(held_b)).max(0.0);
        let qty = order_size.min(room).min(ask_a.size).min(ask_b_no.size);
        if qty <= 1e-9 {
            return Vec::new();
        }

        let fee_a = ctx
            .fee_for(leg_a_venue)
            .calculate_fee(LiquidityRole::Taker, ask_a.price, qty);
        let fee_b =
            ctx.fee_for(leg_b_venue)
                .calculate_fee(LiquidityRole::Taker, ask_b_no.price, qty);
        let fee_per_unit = (fee_a + fee_b) / qty;
        let combined_cost = ask_a.price.value() + ask_b_no.price.value();
        let net_edge = 1.0 - combined_cost - fee_per_unit - slippage;
        if net_edge < min_edge {
            return Vec::new();
        }

        let reason =
            format!("arb edge={net_edge:.4} cost={combined_cost:.4} fees/u={fee_per_unit:.4}");
        let mut intents = Vec::with_capacity(2);
        if let Ok(a) = OrderIntent::new(
            &self.id,
            leg_a_venue,
            leg_a_market,
            Outcome::Yes,
            OrderSide::Buy,
            qty,
            Some(ask_a.price),
            &reason,
        ) {
            intents.push(a);
        }
        if let Ok(b) = OrderIntent::new(
            &self.id,
            leg_b_venue,
            leg_b_market,
            Outcome::No,
            OrderSide::Buy,
            qty,
            Some(ask_b_no.price),
            &reason,
        ) {
            intents.push(b);
        }
        intents
    }
}

impl Strategy for CrossVenueArbStrategy {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        "Cross-Venue Binary Arbitrage"
    }

    fn param_schema(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec {
                name: "min_edge_usd".to_string(),
                default_value: 0.02,
                min: 0.0,
                max: 0.50,
                step: 0.005,
                description: "Minimum net edge per contract pair after fees and slippage"
                    .to_string(),
            },
            ParamSpec {
                name: "slippage_buffer".to_string(),
                default_value: 0.005,
                min: 0.0,
                max: 0.20,
                step: 0.001,
                description: "Extra adverse execution buffer subtracted from gross arb edge"
                    .to_string(),
            },
            ParamSpec {
                name: "order_size".to_string(),
                default_value: 10.0,
                min: 1.0,
                max: 1_000.0,
                step: 1.0,
                description: "Target contracts per arbitrage leg".to_string(),
            },
            ParamSpec {
                name: "max_position".to_string(),
                default_value: 50.0,
                min: 1.0,
                max: 10_000.0,
                step: 5.0,
                description: "Maximum matched contracts held per leg".to_string(),
            },
            ParamSpec {
                name: "min_time_to_expiry_ms".to_string(),
                default_value: 60_000.0,
                min: 0.0,
                max: 86_400_000.0,
                step: 10_000.0,
                description: "Minimum remaining ms before expiry to open new arbitrage pairs"
                    .to_string(),
            },
            ParamSpec {
                name: "max_pair_age_ms".to_string(),
                default_value: 30_000.0,
                min: 1_000.0,
                max: 300_000.0,
                step: 1_000.0,
                description:
                    "Maximum timestamp difference allowed between the two live venue books"
                        .to_string(),
            },
        ]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn update_params(&mut self, params: StrategyParams) -> Result<(), CoreError> {
        params.validate_against(&self.param_schema())?;
        self.params = params;
        Ok(())
    }

    fn on_feed_reset(&mut self) {
        self.kalshi_yes_book = None;
        self.polymarket_yes_book = None;
    }

    fn on_tick(&mut self, ctx: &StrategyContext<'_>, book: &OrderBook) -> Vec<OrderIntent> {
        let yes_book = if book.outcome == Outcome::Yes {
            book.clone()
        } else {
            book.complement_book()
        };

        if book.venue == Venue::Kalshi && book.market_id == self.kalshi_market_id {
            self.kalshi_yes_book = Some(yes_book);
        } else if book.venue == Venue::Polymarket && book.market_id == self.polymarket_market_id {
            self.polymarket_yes_book = Some(yes_book);
        } else {
            return Vec::new();
        }

        if ctx.kill_switch_triggered {
            return Vec::new();
        }
        let min_tte_ms = self.params.get("min_time_to_expiry_ms", 60_000.0) as i64;
        if let Some(exp) = self.expiry_ms {
            if exp.saturating_sub(ctx.now_ms) < min_tte_ms {
                return Vec::new();
            }
        }

        let (Some(k_book), Some(p_book)) = (&self.kalshi_yes_book, &self.polymarket_yes_book)
        else {
            return Vec::new();
        };
        let max_pair_age_ms = self.params.get("max_pair_age_ms", 30_000.0) as u64;
        if k_book.timestamp_ms.abs_diff(p_book.timestamp_ms) > max_pair_age_ms {
            return Vec::new();
        }

        let leg_kp = self.try_pair(
            ctx,
            Venue::Kalshi,
            &self.kalshi_market_id,
            k_book,
            Venue::Polymarket,
            &self.polymarket_market_id,
            p_book,
        );
        if !leg_kp.is_empty() {
            return leg_kp;
        }
        self.try_pair(
            ctx,
            Venue::Polymarket,
            &self.polymarket_market_id,
            p_book,
            Venue::Kalshi,
            &self.kalshi_market_id,
            k_book,
        )
    }

    fn on_fill(&mut self, _fill: &Fill) {
        self.fills_seen += 1;
    }

    fn on_settle(&mut self, _record: &SettlementRecord) {
        self.settlements_seen += 1;
    }
}

/// Inventory-skewed mean-reversion market-making strategy for binary contracts.
#[derive(Debug, Clone)]
pub struct MeanReversionMmStrategy {
    id: String,
    params: StrategyParams,
    ema_by_market: BTreeMap<(Venue, String, Outcome), f64>,
    legacy_quote_history: bool,
    fills_seen: u64,
    settlements_seen: u64,
}

impl MeanReversionMmStrategy {
    pub fn new(id: impl Into<String>, params: StrategyParams) -> Result<Self, CoreError> {
        let strategy = Self {
            id: id.into(),
            params,
            ema_by_market: BTreeMap::new(),
            legacy_quote_history: false,
            fills_seen: 0,
            settlements_seen: 0,
        };
        strategy.params.validate_against(&strategy.param_schema())?;
        Ok(strategy)
    }

    /// Preserve the original pricing decisions only when replaying older captures.
    pub fn with_legacy_quote_history(mut self) -> Self {
        self.legacy_quote_history = true;
        self
    }

    pub fn ema_for(&self, venue: Venue, market_id: &str, outcome: Outcome) -> Option<f64> {
        self.ema_by_market
            .get(&(venue, market_id.to_string(), outcome))
            .copied()
    }

    pub fn fills_seen(&self) -> u64 {
        self.fills_seen
    }

    pub fn settlements_seen(&self) -> u64 {
        self.settlements_seen
    }

    /// Evaluates the same reservation price at the limit of a post-only entry.
    /// The caller must enforce post-only routing and recheck the executable book.
    pub fn on_passive_entry_tick(
        &mut self,
        ctx: &StrategyContext<'_>,
        book: &OrderBook,
        limit: Price,
    ) -> Vec<OrderIntent> {
        self.evaluate_tick(ctx, book, Some(limit))
    }

    fn evaluate_tick(
        &mut self,
        ctx: &StrategyContext<'_>,
        book: &OrderBook,
        passive_limit: Option<Price>,
    ) -> Vec<OrderIntent> {
        let (Some(best_bid), Some(best_ask), Some(mid), Some(spread)) = (
            book.best_bid(),
            book.best_ask(),
            book.mid_price(),
            book.spread(),
        ) else {
            return Vec::new();
        };

        let alpha = self.params.get("ema_alpha", 0.25);
        let min_edge = self.params.get("min_edge", 0.02);
        let skew = self.params.get("inventory_skew", 0.002);
        let max_inv = self.params.get("max_inventory", 30.0);
        let max_spread = self.params.get("max_spread", 0.10);
        let order_size = self.params.get("order_size", 5.0);

        let key = (book.venue, book.market_id.clone(), book.outcome);
        let mid_v = mid.value();
        let Some(&prior_ema) = self.ema_by_market.get(&key) else {
            self.ema_by_market.insert(key, mid_v);
            return Vec::new();
        };

        let mut intents = Vec::new();
        if spread <= max_spread + 1e-12 {
            let held = ctx.held_quantity(&self.id, book.venue, &book.market_id, book.outcome);
            let reservation = (prior_ema - held * skew).clamp(0.01, 0.99);
            let fee_sched = ctx.fee_for(book.venue);

            if held > 1e-9 && passive_limit.is_none() {
                let sell_qty = order_size.min(held).min(best_bid.size);
                if sell_qty > 1e-9 {
                    let fee_per_u =
                        fee_sched.calculate_fee(LiquidityRole::Taker, best_bid.price, sell_qty)
                            / sell_qty;
                    let edge = best_bid.price.value() - reservation - fee_per_u;
                    if edge >= min_edge {
                        if let Ok(intent) = OrderIntent::new(
                            &self.id,
                            book.venue,
                            &book.market_id,
                            book.outcome,
                            OrderSide::Sell,
                            sell_qty,
                            Some(best_bid.price),
                            format!("mm sell edge={edge:.4} res={reservation:.4}"),
                        ) {
                            intents.push(intent);
                        }
                    }
                }
            }

            if !ctx.kill_switch_triggered && held + 1e-9 < max_inv {
                let (price, depth, role) = match passive_limit {
                    Some(limit) => (limit, best_bid.size, LiquidityRole::Maker),
                    None => (best_ask.price, best_ask.size, LiquidityRole::Taker),
                };
                let buy_qty = order_size.min(max_inv - held).min(depth);
                if buy_qty > 1e-9 && (passive_limit.is_none() || price < best_ask.price) {
                    let fee_per_u = fee_sched.calculate_fee(role, price, buy_qty) / buy_qty;
                    let edge = reservation - price.value() - fee_per_u;
                    if edge >= min_edge {
                        if let Ok(intent) = OrderIntent::new(
                            &self.id,
                            book.venue,
                            &book.market_id,
                            book.outcome,
                            OrderSide::Buy,
                            buy_qty,
                            Some(price),
                            format!("mm buy edge={edge:.4} res={reservation:.4}"),
                        ) {
                            intents.push(intent);
                        }
                    }
                }
            }
        }

        let next_ema = alpha * mid_v + (1.0 - alpha) * prior_ema;
        self.ema_by_market.insert(key, next_ema);
        intents
    }
}

impl Strategy for MeanReversionMmStrategy {
    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        "Binary Mean-Reversion MM"
    }

    fn param_schema(&self) -> Vec<ParamSpec> {
        vec![
            ParamSpec {
                name: "ema_alpha".to_string(),
                default_value: 0.25,
                min: 0.01,
                max: 1.0,
                step: 0.05,
                description: "EMA smoothing factor applied to mid-price updates".to_string(),
            },
            ParamSpec {
                name: "min_edge".to_string(),
                default_value: 0.02,
                min: 0.0,
                max: 0.40,
                step: 0.005,
                description: "Minimum net edge over reservation price after fees".to_string(),
            },
            ParamSpec {
                name: "inventory_skew".to_string(),
                default_value: 0.002,
                min: 0.0,
                max: 0.05,
                step: 0.001,
                description: "Reservation price markdown per held contract".to_string(),
            },
            ParamSpec {
                name: "max_inventory".to_string(),
                default_value: 30.0,
                min: 1.0,
                max: 10_000.0,
                step: 5.0,
                description: "Maximum long contract inventory per market".to_string(),
            },
            ParamSpec {
                name: "max_spread".to_string(),
                default_value: 0.10,
                min: 0.01,
                max: 0.50,
                step: 0.01,
                description: "Maximum allowed bid-ask spread to quote/trade".to_string(),
            },
            ParamSpec {
                name: "order_size".to_string(),
                default_value: 5.0,
                min: 1.0,
                max: 1_000.0,
                step: 1.0,
                description: "Target order size in contracts".to_string(),
            },
        ]
    }

    fn params(&self) -> &StrategyParams {
        &self.params
    }

    fn update_params(&mut self, params: StrategyParams) -> Result<(), CoreError> {
        params.validate_against(&self.param_schema())?;
        self.params = params;
        Ok(())
    }

    fn on_feed_reset(&mut self) {
        if !self.legacy_quote_history {
            self.ema_by_market.clear();
        }
    }

    fn on_market_rotation(&mut self, retained: &[(Venue, &str)]) {
        if !self.legacy_quote_history {
            self.ema_by_market
                .retain(|(venue, market, _), _| retained.contains(&(*venue, market.as_str())));
        }
    }

    fn on_tick(&mut self, ctx: &StrategyContext<'_>, book: &OrderBook) -> Vec<OrderIntent> {
        self.evaluate_tick(ctx, book, None)
    }

    fn on_fill(&mut self, _fill: &Fill) {
        self.fills_seen += 1;
    }

    fn on_settle(&mut self, _record: &SettlementRecord) {
        self.settlements_seen += 1;
    }
}
