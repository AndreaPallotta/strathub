use super::{Evidence, Intent, RouteMeta, Terminal};
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::BTreeMap;
use strathub_core::{OrderBook, Outcome, Price, Venue};
use strathub_feeds::kalshi_demo::DemoCheckpoint;

const ORDER_QUANTITY: i64 = 100; // hundredths of a contract
const MARKET_LIMIT: i64 = 200;
const TOTAL_LIMIT: i64 = 500;
const MAX_DAILY_RISK_CENTS: i64 = 300;
pub(super) const FEE_RESERVE_CENTS: i64 = 5;
const MIN_ROUTE_INTERVAL_MS: i64 = 2_000;

#[derive(serde::Serialize)]
pub(super) struct HistoricalRiskSummary {
    status: &'static str,
    limits: RiskLimits,
    last_observed_utc_reservation_day: Option<chrono::NaiveDate>,
    reserved_cents_in_last_observed_day: Option<i64>,
    remaining_cents_in_last_observed_day: Option<i64>,
    largest_daily_reserved_cents: Option<i64>,
    unresolved_intent_reserved_cents: Option<i64>,
    historical_only: bool,
}

#[derive(serde::Serialize)]
struct RiskLimits {
    order_quantity_hundredths_of_contract: i64,
    order_price_min_cents: i64,
    order_price_max_cents: i64,
    market_exposure_hundredths_of_contract: i64,
    total_exposure_hundredths_of_contract: i64,
    daily_worst_case_risk_cents: i64,
    fee_reserve_cents_per_attempt: i64,
    minimum_route_interval_milliseconds: i64,
}

pub(super) fn historical_summary(
    journal: &[Terminal],
    active: Option<&RouteMeta>,
) -> HistoricalRiskSummary {
    let unresolved = active.map(|route| route.reserve_cents);
    let mut days = BTreeMap::<chrono::NaiveDate, i64>::new();
    for route in journal.iter().map(|row| &row.route).chain(active) {
        let value = days
            .get(&route.day)
            .copied()
            .unwrap_or(route.opening_risk_cents);
        let Some(total) = value.checked_add(route.reserve_cents) else {
            return unavailable(risk_limits(), unresolved);
        };
        days.insert(route.day, total);
    }
    let last = days.last_key_value().map(|(day, amount)| (*day, *amount));
    let largest = days.values().copied().max();
    HistoricalRiskSummary {
        status: if last.is_some() {
            "available"
        } else {
            "unavailable"
        },
        limits: risk_limits(),
        last_observed_utc_reservation_day: last.map(|(day, _)| day),
        reserved_cents_in_last_observed_day: last.map(|(_, amount)| amount),
        remaining_cents_in_last_observed_day: last
            .map(|(_, amount)| MAX_DAILY_RISK_CENTS.saturating_sub(amount).max(0)),
        largest_daily_reserved_cents: largest,
        unresolved_intent_reserved_cents: unresolved,
        historical_only: true,
    }
}

fn unavailable(limits: RiskLimits, unresolved: Option<i64>) -> HistoricalRiskSummary {
    HistoricalRiskSummary {
        status: "unavailable",
        limits,
        last_observed_utc_reservation_day: None,
        reserved_cents_in_last_observed_day: None,
        remaining_cents_in_last_observed_day: None,
        largest_daily_reserved_cents: None,
        unresolved_intent_reserved_cents: unresolved,
        historical_only: true,
    }
}

fn risk_limits() -> RiskLimits {
    RiskLimits {
        order_quantity_hundredths_of_contract: ORDER_QUANTITY,
        order_price_min_cents: 1,
        order_price_max_cents: 99,
        market_exposure_hundredths_of_contract: MARKET_LIMIT,
        total_exposure_hundredths_of_contract: TOTAL_LIMIT,
        daily_worst_case_risk_cents: MAX_DAILY_RISK_CENTS,
        fee_reserve_cents_per_attempt: FEE_RESERVE_CENTS,
        minimum_route_interval_milliseconds: MIN_ROUTE_INTERVAL_MS,
    }
}

pub(super) fn unavailable_summary() -> HistoricalRiskSummary {
    unavailable(risk_limits(), None)
}

pub(crate) fn fresh(observed: DateTime<Utc>, now: DateTime<Utc>) -> Result<(), String> {
    let age = now - observed;
    if age < TimeDelta::zero() || age > TimeDelta::seconds(15) {
        return Err("Demo strategy signal is stale or future-dated".into());
    }
    Ok(())
}

pub(super) fn fresh_book(started: std::time::Instant) -> Result<(), String> {
    if started.elapsed() > std::time::Duration::from_secs(5) {
        return Err("Demo orderbook aged out before submission".into());
    }
    Ok(())
}

fn book_levels(bids: &[(String, String)]) -> impl Iterator<Item = Result<(i64, i64), String>> + '_ {
    bids.iter().map(|(price, quantity)| {
        let price = fixed(price, 4)
            .filter(|p| (1..10_000).contains(p))
            .ok_or("Invalid price in demo book")?;
        let quantity = fixed(quantity, 2).ok_or("Invalid size in demo book")?;
        Ok((price, quantity))
    })
}

fn yes_asks(no_bids: &[(String, String)]) -> impl Iterator<Item = Result<(i64, i64), String>> + '_ {
    book_levels(no_bids).map(|level| level.map(|(price, quantity)| (10_000 - price, quantity)))
}

pub(super) fn non_crossing(no_bids: &[(String, String)], bid: u8) -> Result<(), String> {
    let mut best_ask = None;
    for ask in yes_asks(no_bids) {
        let (price, quantity) = ask?;
        if quantity > 0 {
            best_ask = Some(best_ask.map_or(price, |prior: i64| prior.min(price)));
        }
    }
    let ask = best_ask.ok_or("No executable YES ask in the demo book")?;
    if i64::from(bid) * 100 >= ask {
        return Err("Strategy bid would cross the fresh demo book".into());
    }
    Ok(())
}

pub(crate) fn passive_entry(book: &OrderBook, ticker: &str, cents: u8) -> Result<(), String> {
    let limit = Price::from_cents(cents).map_err(|error| error.to_string())?;
    let (Some(bid), Some(ask)) = (book.best_bid(), book.best_ask()) else {
        return Err("Strategy entry requires a fresh two-sided demo quote".into());
    };
    if book.venue != Venue::Kalshi
        || book.outcome != Outcome::Yes
        || book.market_id != ticker
        || bid.size < 1.0
        || ask.size < 1.0
        || bid.price >= ask.price
        || limit >= ask.price
        || f64::from(cents) > bid.price.value() * 100.0 + 1e-8
    {
        return Err("The current demo quote no longer supports the passive strategy bid".into());
    }
    Ok(())
}

pub(super) fn executable_entry(no_bids: &[(String, String)], max_cents: u8) -> Result<(), String> {
    let mut depth = 0_i64;
    for ask in yes_asks(no_bids) {
        let (price, quantity) = ask?;
        if price <= i64::from(max_cents) * 100 {
            depth = depth.saturating_add(quantity);
        }
    }
    if depth < ORDER_QUANTITY {
        return Err(
            "Demo YES asks within the approved cap have less than one contract of depth".into(),
        );
    }
    Ok(())
}

pub(super) fn executable_reduction(
    yes_bids: &[(String, String)],
    floor_cents: u8,
) -> Result<u16, String> {
    let mut depth = 0_i64;
    for bid in book_levels(yes_bids) {
        let (price, quantity) = bid?;
        if price >= i64::from(floor_cents) * 100 {
            depth = depth.saturating_add(quantity);
        }
    }
    if depth == 0 {
        return Err("No executable demo YES bid at or above the approved floor".into());
    }
    Ok(depth.min(ORDER_QUANTITY) as u16)
}

fn route_rate(journal: &[Terminal], now: DateTime<Utc>) -> Result<(), String> {
    if journal
        .last()
        .and_then(|row| row.route.reserved_at_ms)
        .is_some_and(|previous| {
            now.timestamp_millis().saturating_sub(previous) < MIN_ROUTE_INTERVAL_MS
        })
    {
        return Err(
            "Demo route rate limit requires two seconds after the last reserved attempt".into(),
        );
    }
    Ok(())
}

pub(super) fn authorize(
    journal: &[Terminal],
    account: &DemoCheckpoint,
    ticker: &str,
    cents: u8,
    now: DateTime<Utc>,
) -> Result<RouteMeta, String> {
    route_rate(journal, now)?;
    if !(1..=99).contains(&cents) {
        return Err(
            "Demo per-order limit requires one YES contract priced from 1 to 99 cents".into(),
        );
    }
    if now.date_naive() != (now + TimeDelta::seconds(60)).date_naive() {
        return Err(
            "Wait until the next UTC day so the order expires within its daily budget".into(),
        );
    }
    if account.has_resting_orders() {
        return Err("Demo account has unrelated resting orders".into());
    }
    let positions = positions(account)?;
    let mut total = 0_i64;
    for amount in positions.values() {
        total = total.checked_add(*amount).ok_or("Demo position overflow")?;
    }
    if positions.get(ticker).copied().unwrap_or(0) > MARKET_LIMIT - ORDER_QUANTITY {
        return Err("Demo per-market exposure limit reached".into());
    }
    if total > TOTAL_LIMIT - ORDER_QUANTITY {
        return Err("Demo total exposure limit reached".into());
    }
    let date = now.date_naive();
    if journal.last().is_some_and(|entry| entry.route.day > date) {
        return Err("Demo UTC clock moved behind the routing journal".into());
    }
    let mut today = journal
        .iter()
        .filter(|row| row.route.day == date)
        .peekable();
    // Overnight contracts can each lose their full $1 payout value today.
    let opening_risk = today
        .peek()
        .map_or(total, |row| row.route.opening_risk_cents);
    let spent = today
        .try_fold(opening_risk, |sum, row| {
            sum.checked_add(row.route.reserve_cents)
        })
        .ok_or("Demo daily risk overflow")?;
    let reserve = i64::from(cents) + FEE_RESERVE_CENTS;
    if spent
        .checked_add(reserve)
        .is_none_or(|risk| risk > MAX_DAILY_RISK_CENTS)
    {
        return Err("Demo daily worst-case loss budget exhausted".into());
    }
    if account.available_cents() < reserve {
        return Err("Insufficient demo cash for the order and fee reserve".into());
    }
    Ok(RouteMeta {
        sequence: journal.len(),
        day: date,
        reserve_cents: reserve,
        opening_risk_cents: opening_risk,
        reserved_at_ms: Some(now.timestamp_millis()),
        lifecycle_entry: false,
    })
}

pub(super) fn authorize_reduction(
    journal: &[Terminal],
    account: &DemoCheckpoint,
    ticker: &str,
    now: DateTime<Utc>,
) -> Result<(RouteMeta, u16), String> {
    route_rate(journal, now)?;
    if journal.is_empty() || account.has_resting_orders() {
        return Err(
            "A reconciled demo position and zero resting orders are required for an exit".into(),
        );
    }
    let positions = positions(account)?;
    let held = positions
        .get(ticker)
        .copied()
        .ok_or("No reconciled long YES position for this ticker")?;
    let quantity =
        u16::try_from(held.min(ORDER_QUANTITY)).map_err(|_| "Invalid reduction quantity")?;
    let day = now.date_naive();
    if journal.last().is_some_and(|entry| entry.route.day > day) {
        return Err("Demo UTC clock moved behind the routing journal".into());
    }
    let opening_risk_cents = journal
        .iter()
        .find(|entry| entry.route.day == day)
        .map_or_else(
            || positions.values().sum(),
            |entry| entry.route.opening_risk_cents,
        );
    Ok((
        RouteMeta {
            sequence: journal.len(),
            day,
            reserve_cents: FEE_RESERVE_CENTS,
            opening_risk_cents,
            reserved_at_ms: Some(now.timestamp_millis()),
            lifecycle_entry: false,
        },
        quantity,
    ))
}

pub(super) fn verify_fill_transition(
    intent: &Intent,
    evidence: &Evidence,
    after: &DemoCheckpoint,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let before = &intent.baseline;
    if !before.same_account_as(after) || after.has_resting_orders() {
        return Err("Demo account or resting orders changed unexpectedly".into());
    }
    let Some(order) = &evidence.order else {
        if before == after && now.timestamp() >= intent.expires_at.saturating_add(30) {
            return Ok(());
        }
        return Err("Demo order is still unresolved".into());
    };
    if !matches!(order.status.as_str(), "executed" | "canceled")
        || fixed(&order.remaining_count_fp, 2) != Some(0)
        || !evidence.fills_match_order
    {
        return Err("Demo order is not terminal or fills disagree with the venue order".into());
    }
    let reducing = intent.reduce_quantity_hundredths.is_some();
    let requested = intent
        .reduce_quantity_hundredths
        .map_or(ORDER_QUANTITY, i64::from);
    if !(1..=ORDER_QUANTITY).contains(&requested) {
        return Err("Invalid journaled demo quantity".into());
    }
    let mut quantity = 0_i64;
    let mut micros = 0_i64;
    let mut fee_micros = 0_i64;
    for fill in &evidence.fills {
        let count = fixed(&fill.count_fp, 2)
            .filter(|count| (1..=100).contains(count))
            .ok_or("Invalid demo fill quantity")?;
        let price = fixed(&fill.yes_price_dollars, 4)
            .filter(|price| {
                let limit = i64::from(intent.bid_cents) * 100;
                let range = if reducing { limit..=9_999 } else { 1..=limit };
                range.contains(price)
            })
            .ok_or("Demo fill exceeds its price bound")?;
        // The venue can report fees to six decimal places. Carry them in
        // the same exact microdollars as price (four places) × quantity (two).
        let fee = fixed(&fill.fee_cost, 6)
            .filter(|fee| *fee <= FEE_RESERVE_CENTS * 10_000)
            .ok_or("Demo fill exceeds its fee reserve")?;
        if fill.book_side != if reducing { "ask" } else { "bid" }
            || fill.ticker != intent.ticker
            || (!reducing
                && !intent.route.is_some_and(|route| route.lifecycle_entry)
                && fill.is_taker)
        {
            return Err("Demo reported fill does not match the journaled YES intent".into());
        }
        quantity += count;
        fee_micros += fee;
        micros += if reducing {
            -price * count + fee
        } else {
            price * count + fee
        };
    }
    if quantity > requested || (order.status == "executed" && quantity != requested) {
        return Err("Demo terminal fill quantity disagrees with the submitted contract".into());
    }
    let reserve = intent
        .route
        .ok_or("Missing demo route allocation")?
        .reserve_cents;
    if micros > reserve * 10_000 || fee_micros > FEE_RESERVE_CENTS * 10_000 {
        return Err("Demo aggregate fill cost exceeds the order reservation".into());
    }
    if quantity == 0 && before != after {
        return Err("An unfilled demo order changed the account checkpoint".into());
    }
    let mut expected = positions(before)?;
    if quantity > 0 {
        let remaining = expected.entry(intent.ticker.clone()).or_default();
        *remaining += if reducing { -quantity } else { quantity };
        if *remaining < 0 {
            return Err("Demo reduction exceeded the reconciled position".into());
        }
        if *remaining == 0 {
            expected.remove(&intent.ticker);
        }
    }
    if expected != positions(after)? {
        return Err("Demo positions do not match the reconciled fills".into());
    }
    // The venue rounds each cash snapshot down to cents. The resulting delta
    // must be one of the adjacent cent amounts implied by the exact fill debit.
    let debit_cents = before
        .available_cents()
        .checked_sub(after.available_cents());
    if !debit_cents.is_some_and(|debit| {
        (micros.div_euclid(10_000)..=-(-micros).div_euclid(10_000)).contains(&debit)
    }) {
        return Err("Demo account cash does not match the reconciled fills".into());
    }
    Ok(())
}

fn positions(account: &DemoCheckpoint) -> Result<BTreeMap<String, i64>, String> {
    let mut result = BTreeMap::new();
    for (ticker, quantity) in account.positions() {
        let amount = fixed(quantity, 2)
            .filter(|amount| (1..=TOTAL_LIMIT).contains(amount))
            .ok_or("Unsupported demo position for the long-YES route")?;
        if result.insert(ticker.to_owned(), amount).is_some() {
            return Err("Duplicate demo market position".into());
        }
    }
    Ok(result)
}

pub(super) fn fixed(value: &str, decimals: u32) -> Option<i64> {
    let (whole, fractional) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || fractional.len() > decimals as usize
        || !whole
            .bytes()
            .chain(fractional.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let cents = whole
        .parse::<i64>()
        .ok()?
        .checked_mul(10_i64.pow(decimals))?;
    let fraction = if fractional.is_empty() {
        0
    } else {
        fractional.parse::<i64>().ok()?
    };
    cents.checked_add(fraction * 10_i64.pow(decimals - fractional.len() as u32))
}

#[cfg(test)]
mod tests;
