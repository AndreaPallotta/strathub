//! Independent, one-contract paper experiment. Never submit orders or spend the
//! shadow engine's simulated cash. Both forecasts see exactly the same books.
use super::market_home_probability;
use crate::shadow_bundle::Manifest;
use serde::Serialize;
use strathub_core::{FeeSchedule, LiquidityRole, OrderBook, Outcome, Price};
use strathub_feeds::{sportsbook::SportsbookQuote, SportsMarketPair};

pub(super) const MIN_EDGE_USD: f64 = 0.02;

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    NoEdge,
    MissingConfirmation,
    Interrupted,
    QuoteRejected,
    PriceWorsened,
    SignalExpired,
    Filled,
}

#[derive(Debug, Serialize)]
pub(super) struct Execution {
    status: Status,
    outcome: Outcome,
    entry_ask: f64,
    edge_usd: f64,
    confirm_at_ms: Option<i64>,
    fill_price: Option<f64>,
    slippage_usd: Option<f64>,
    fee_usd: Option<f64>,
    pub(super) net_pnl_usd: Option<f64>,
}

fn ask(book: &OrderBook, side: Outcome) -> Price {
    // A Kalshi NO ask is the complement of the YES bid. The caller checks
    // uncrossed, two-sided depth before using either side.
    match side {
        Outcome::Yes => book.best_ask().unwrap().price,
        Outcome::No => book.best_bid().unwrap().price.complement(),
    }
}

fn cost(price: Price, slippage_bps: f64) -> (f64, f64) {
    let adjusted = Price::new((price.value() * (1.0 + slippage_bps / 10_000.0)).min(1.0))
        .expect("validated price and slippage");
    let fee = FeeSchedule::kalshi_default().calculate_fee(LiquidityRole::Taker, adjusted, 1.0);
    (adjusted.value(), fee)
}

impl Execution {
    pub(super) fn decide(
        home_probability: f64,
        game: &SportsMarketPair,
        book: &OrderBook,
        slippage_bps: f64,
    ) -> Self {
        let yes = if game.kalshi_yes_team == game.home_team {
            home_probability
        } else {
            1.0 - home_probability
        };
        let candidate = |outcome, fair| {
            let offer = ask(book, outcome);
            let (price, fee) = cost(offer, slippage_bps);
            (outcome, offer.value(), fair - price - fee)
        };
        let yes_offer = candidate(Outcome::Yes, yes);
        let no_offer = candidate(Outcome::No, 1.0 - yes);
        let (outcome, entry_ask, edge_usd) = if yes_offer.2 >= no_offer.2 {
            yes_offer
        } else {
            no_offer
        };
        Self {
            status: if edge_usd + 1e-9 >= MIN_EDGE_USD {
                Status::MissingConfirmation
            } else {
                Status::NoEdge
            },
            outcome,
            entry_ask,
            edge_usd,
            confirm_at_ms: None,
            fill_price: None,
            slippage_usd: None,
            fee_usd: None,
            net_pnl_usd: None,
        }
    }

    pub(super) fn interrupt(&mut self) {
        if self.status == Status::MissingConfirmation {
            self.status = Status::Interrupted;
        }
    }

    pub(super) fn confirm(
        &mut self,
        manifest: &Manifest,
        quote: &SportsbookQuote,
        game: &SportsMarketPair,
        book: &OrderBook,
        now: i64,
    ) {
        if self.status != Status::MissingConfirmation {
            return;
        }
        let elapsed = now.saturating_sub(quote.received_at_ms);
        if elapsed < 0 || (elapsed as u64) < manifest.delay_ms {
            return;
        }
        // Decide on the first subsequent sample after the delay. Never search
        // later prices for a favorable fill when the first check fails.
        self.confirm_at_ms = Some(now);
        if now >= game.kickoff_ms || !quote.is_usable_at(now) {
            self.status = Status::SignalExpired;
            return;
        }
        if elapsed as u64 > manifest.max_quote_age_ms {
            self.status = Status::Interrupted;
            return;
        }
        let fresh = u64::try_from(book.timestamp_ms.saturating_sub(quote.received_at_ms))
            .is_ok_and(|age| age >= manifest.delay_ms && book.timestamp_ms <= now);
        if !fresh || market_home_probability(book, game).is_none() {
            self.status = Status::QuoteRejected;
            return;
        }
        let offer = ask(book, self.outcome);
        if offer.value() > self.entry_ask + 1e-9 {
            self.status = Status::PriceWorsened;
            return;
        }
        let (price, fee) = cost(offer, manifest.slippage_bps);
        self.fill_price = Some(price);
        self.slippage_usd = Some(price - offer.value());
        self.fee_usd = Some(fee);
        self.status = Status::Filled;
    }

    pub(super) fn score(&mut self, winner: Outcome) {
        self.net_pnl_usd = match self.status {
            Status::MissingConfirmation | Status::Interrupted => None,
            Status::Filled => self
                .fill_price
                .zip(self.fee_usd)
                .map(|(price, fee)| self.outcome.settlement_price(winner).value() - price - fee),
            _ => Some(0.0),
        };
    }

    pub(super) fn filled(&self) -> bool {
        self.status == Status::Filled
    }
}
