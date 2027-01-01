//! Polymarket market-channel depth. Each subscribed token has its own book,
//! including when two complementary outcomes share a sequence number.
use super::{
    parse_clob_levels, parse_f64_value, parse_timestamp_value, FeedError, FeedEvent, OrderBook,
    OrderSide, Outcome, Price, PriceLevel, TradeTick, Venue,
};
use serde_json::Value;
use std::collections::HashMap;

#[cfg(test)]
mod tests;

type Tokens = HashMap<String, (String, Outcome)>;

#[derive(Default)]
pub(super) struct StreamBooks(HashMap<String, State>);

struct State {
    book: OrderBook,
    cursor: Option<Cursor>,
    condition: Option<String>,
}

struct Cursor {
    epoch: String,
    seq: u64,
}

fn invalid(reason: &str) -> FeedError {
    FeedError::InvalidPayload(format!("Polymarket book: {reason}"))
}

fn cursor(item: &Value) -> Result<Option<Cursor>, FeedError> {
    if item.get("epoch").is_none() && item.get("seq").is_none() {
        return Ok(None);
    }
    let epoch = item["epoch"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("missing epoch"))?;
    let seq = item["seq"]
        .as_u64()
        .ok_or_else(|| invalid("missing sequence"))?;
    Ok(Some(Cursor {
        epoch: epoch.to_owned(),
        seq,
    }))
}

impl State {
    fn change(&mut self, change: &Value, timestamp: i64) -> Result<bool, FeedError> {
        let next = cursor(change)?;
        match (&self.cursor, &next) {
            (Some(last), Some(next)) if last.epoch == next.epoch => {
                if next.seq <= last.seq {
                    return Ok(false);
                }
                if last.seq.checked_add(1) != Some(next.seq) {
                    return Err(invalid("missed a price change"));
                }
            }
            (Some(_), _) => {
                return Err(invalid("publisher restarted or stopped numbering changes"))
            }
            (None, _) if timestamp < self.book.timestamp_ms => {
                return Err(invalid("out-of-order change"))
            }
            (None, _) => {}
        }
        let levels = match change["side"].as_str() {
            Some("BUY") => &mut self.book.bids,
            Some("SELL") => &mut self.book.asks,
            _ => return Err(invalid("unknown book side")),
        };
        let price = Price::new(parse_f64_value(&change["price"])?)?;
        let size = parse_f64_value(&change["size"])?;
        levels.retain(|level| level.price != price);
        if size != 0.0 {
            levels.push(PriceLevel::new(price, size)?);
        }
        self.cursor = next;
        self.book.timestamp_ms = timestamp;
        Ok(true)
    }

    fn finish(&mut self, last: &Value) -> Result<FeedEvent, FeedError> {
        let book = &mut self.book;
        // Changes in a batch can transiently cross. Publish only the validated
        // final depth once per outcome and preserve the source timestamp.
        *book = OrderBook::new(
            book.venue,
            book.market_id.clone(),
            book.outcome,
            book.timestamp_ms,
            std::mem::take(&mut book.bids),
            std::mem::take(&mut book.asks),
        )?;
        for (key, level, empty) in [
            ("best_bid", book.best_bid(), 0.0),
            ("best_ask", book.best_ask(), 1.0),
        ] {
            if let Some(value) = last.get(key).filter(|v| !v.is_null()) {
                let expected = Price::new(parse_f64_value(value)?)?;
                if expected.value() != level.map_or(empty, |level| level.price.value()) {
                    return Err(invalid("top of book disagrees with the feed"));
                }
            }
        }
        Ok(FeedEvent::OrderBookSnapshot(book.clone()))
    }
}

impl StreamBooks {
    pub(super) fn parse(
        &mut self,
        text: &str,
        tokens: &Tokens,
    ) -> Result<Vec<FeedEvent>, FeedError> {
        let result = self.frame(text, tokens, true);
        if result.is_err() {
            // A failed batch must never leave a partially updated book in use.
            self.0.clear();
        }
        result
    }

    pub(super) fn snapshots(
        &mut self,
        text: &str,
        tokens: &Tokens,
    ) -> Result<Vec<FeedEvent>, FeedError> {
        self.frame(text, tokens, false)
    }

    fn frame(
        &mut self,
        text: &str,
        tokens: &Tokens,
        deltas: bool,
    ) -> Result<Vec<FeedEvent>, FeedError> {
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("PONG") {
            return Ok(Vec::new());
        }
        let root: Value = serde_json::from_str(text).map_err(|e| FeedError::Json(e.to_string()))?;
        let items = root
            .as_array()
            .map_or_else(|| std::slice::from_ref(&root), Vec::as_slice);
        let mut events = Vec::new();
        for item in items {
            let kind = item["event_type"].as_str();
            let timestamp = parse_timestamp_value(item.get("timestamp"));
            if kind == Some("price_change") {
                if deltas {
                    self.changes(item, timestamp, &mut events)?;
                }
                continue;
            }
            let Some(id) = item["asset_id"].as_str() else {
                continue;
            };
            let Some((market, outcome)) = tokens.get(id) else {
                continue;
            };
            match kind {
                Some("book") => {
                    let position = cursor(item)?;
                    if let Some(previous) = self.0.get(id) {
                        let older = match (&previous.cursor, &position) {
                            (Some(last), Some(current)) if last.epoch == current.epoch => {
                                current.seq < last.seq
                                    || (current.seq == last.seq
                                        && timestamp < previous.book.timestamp_ms)
                            }
                            _ => timestamp < previous.book.timestamp_ms,
                        };
                        if older {
                            continue;
                        }
                    }
                    if timestamp <= 0 || !item["bids"].is_array() || !item["asks"].is_array() {
                        return Err(invalid("incomplete snapshot"));
                    }
                    let book = OrderBook::new(
                        Venue::Polymarket,
                        market.clone(),
                        *outcome,
                        timestamp,
                        parse_clob_levels(item.get("bids"))?,
                        parse_clob_levels(item.get("asks"))?,
                    )?;
                    for levels in [&book.bids, &book.asks] {
                        if levels.windows(2).any(|pair| pair[0].price == pair[1].price) {
                            return Err(invalid("duplicate snapshot price"));
                        }
                    }
                    if self.0.get(id).is_none_or(|state| state.book != book) {
                        events.push(FeedEvent::OrderBookSnapshot(book.clone()));
                    }
                    self.0.insert(
                        id.to_owned(),
                        State {
                            book,
                            cursor: position,
                            condition: item["market"].as_str().map(str::to_owned),
                        },
                    );
                }
                Some("last_trade_price") => {
                    let Some(raw) = item.get("price") else {
                        continue;
                    };
                    let taker_side = match item["side"]
                        .as_str()
                        .map(str::to_ascii_uppercase)
                        .as_deref()
                    {
                        Some("BUY") => Some(OrderSide::Buy),
                        Some("SELL") => Some(OrderSide::Sell),
                        _ => None,
                    };
                    events.push(FeedEvent::TradeTick(TradeTick {
                        venue: Venue::Polymarket,
                        market_id: market.clone(),
                        outcome: *outcome,
                        price: Price::new(parse_f64_value(raw)?)?,
                        size: item
                            .get("size")
                            .map(parse_f64_value)
                            .transpose()?
                            .unwrap_or(0.0),
                        taker_side,
                        timestamp_ms: timestamp,
                    }));
                }
                _ => {}
            }
        }
        Ok(events)
    }

    fn changes(
        &mut self,
        item: &Value,
        timestamp: i64,
        events: &mut Vec<FeedEvent>,
    ) -> Result<(), FeedError> {
        let changes = item["price_changes"]
            .as_array()
            .ok_or_else(|| invalid("missing price changes"))?;
        let mut updated: Vec<(&str, &Value)> = Vec::new();
        for change in changes {
            let id = change["asset_id"]
                .as_str()
                .ok_or_else(|| invalid("missing asset"))?;
            // Ignore unrelated assets and updates preceding the subscription snapshot.
            let Some(state) = self.0.get_mut(id) else {
                continue;
            };
            if timestamp <= 0 || state.condition.as_deref() != item["market"].as_str() {
                return Err(invalid("missing timestamp or conflicting market"));
            }
            if state.change(change, timestamp)? {
                if let Some((_, last)) = updated.iter_mut().find(|(asset, _)| *asset == id) {
                    *last = change;
                } else {
                    updated.push((id, change));
                }
            }
        }
        for (id, last) in updated {
            events.push(
                self.0
                    .get_mut(id)
                    .expect("changed book exists")
                    .finish(last)?,
            );
        }
        Ok(())
    }
}
