use crate::error::FeedError;
use crate::retry::{get_text_with_retry, RetryPolicy};
use crate::types::{CandlePoint, FeedEvent, MarketFeed, MarketMetadata, TradeTick};
use async_trait::async_trait;
use chrono::DateTime;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use strathub_core::{OrderBook, OrderSide, Outcome, Price, PriceLevel, Venue};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

/// Public Polymarket Gamma metadata API base URL.
pub const POLYMARKET_GAMMA_URL: &str = "https://gamma-api.polymarket.com";
/// Public Polymarket CLOB orderbook & price history REST base URL.
pub const POLYMARKET_CLOB_URL: &str = "https://clob.polymarket.com";
/// Public Polymarket Data API v2 base URL for historical price series.
pub const POLYMARKET_DATA_API_URL: &str = "https://data-api.polymarket.com";
/// Public Polymarket CLOB market WebSocket endpoint.
pub const POLYMARKET_WS_URL: &str = "wss://ws-subscriptions-clob.polymarket.com/ws/market";

fn parse_string_or_array(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(raw)) => serde_json::from_str::<Vec<Value>>(raw)
            .ok()
            .map(|items| {
                items
                    .into_iter()
                    .filter_map(|v| match v {
                        Value::String(s) => Some(s),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn final_binary_outcome(market: &Value, yes_token: &str, no_token: &str) -> Option<Outcome> {
    if market["umaResolutionStatus"].as_str() != Some("resolved") {
        return None;
    }
    closed_binary_prices(market, yes_token, no_token)
}

fn closed_binary_prices(market: &Value, yes_token: &str, no_token: &str) -> Option<Outcome> {
    if market["closed"].as_bool() != Some(true)
        || yes_token == no_token
        || yes_token.is_empty()
        || no_token.is_empty()
    {
        return None;
    }
    let tokens = parse_string_or_array(market.get("clobTokenIds"));
    let prices = parse_string_or_array(market.get("outcomePrices"));
    let [first, second] = tokens.as_slice() else {
        return None;
    };
    if !((first == yes_token && second == no_token) || (first == no_token && second == yes_token)) {
        return None;
    }
    let [first_price, second_price] = prices.as_slice() else {
        return None;
    };
    let winner = match (
        first_price.parse::<f64>().ok()?,
        second_price.parse::<f64>().ok()?,
    ) {
        (1.0, 0.0) => first,
        (0.0, 1.0) => second,
        _ => return None,
    };
    Some(if winner == yes_token {
        Outcome::Yes
    } else {
        Outcome::No
    })
}

// Some sports results have no UMA status. Require an exact binary close in
// Gamma and independent winner flags for both recorded tokens on the CLOB.
fn corroborate_winner(
    book: &Value,
    condition: &str,
    yes_token: &str,
    no_token: &str,
    expected: Outcome,
) -> Option<Outcome> {
    if book["condition_id"].as_str() != Some(condition)
        || book["closed"].as_bool() != Some(true)
        || book["accepting_orders"].as_bool() != Some(false)
        || yes_token == no_token
    {
        return None;
    }
    let tokens = book["tokens"].as_array()?;
    if tokens.len() != 2 {
        return None;
    }
    let won =
        |id: &str| tokens.iter().find(|t| t["token_id"].as_str() == Some(id))?["winner"].as_bool();
    (won(yes_token)? == (expected == Outcome::Yes) && won(no_token)? == (expected == Outcome::No))
        .then_some(expected)
}

#[test]
fn sports_result_requires_closed_matching_condition_and_unambiguous_winner() {
    let valid = serde_json::json!({"condition_id":"condition","closed":true,"accepting_orders":false,
        "tokens":[{"token_id":"away","winner":true},{"token_id":"home","winner":false}]});
    let check = |book: &Value| corroborate_winner(book, "condition", "home", "away", Outcome::No);
    assert_eq!(check(&valid), Some(Outcome::No));
    assert_eq!(
        corroborate_winner(&valid, "condition", "home", "away", Outcome::Yes),
        None
    );
    for (path, value) in [
        ("/condition_id", serde_json::json!("different")),
        ("/closed", serde_json::json!(false)),
        ("/accepting_orders", serde_json::json!(true)),
        ("/tokens/0/token_id", serde_json::json!("wrong")),
        ("/tokens/1/winner", serde_json::json!(true)),
        ("/tokens/0/winner", serde_json::json!(null)),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert_eq!(check(&invalid), None, "{path}");
    }
}

#[cfg(test)]
#[test]
fn final_polymarket_outcome_requires_resolution_and_exact_tokens() {
    let mut market = serde_json::json!({
        "closed": true, "umaResolutionStatus": "resolved",
        "clobTokenIds": ["away", "home"], "outcomePrices": ["1", "0"]
    });
    assert_eq!(
        final_binary_outcome(&market, "home", "away"),
        Some(Outcome::No)
    );
    assert_eq!(final_binary_outcome(&market, "other", "away"), None);
    market["outcomePrices"] = serde_json::json!(["0.5", "0.5"]);
    assert_eq!(final_binary_outcome(&market, "home", "away"), None);
    market["outcomePrices"] = serde_json::json!(["0", "1"]);
    market["umaResolutionStatus"] = serde_json::json!("proposed");
    assert_eq!(final_binary_outcome(&market, "home", "away"), None);
}

fn normalize_timestamp_ms(raw: i64) -> i64 {
    if raw > 0 && raw < 10_000_000_000 {
        raw.saturating_mul(1_000)
    } else {
        raw
    }
}

fn parse_timestamp_value(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => normalize_timestamp_ms(n.as_i64().unwrap_or(0)),
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map(normalize_timestamp_ms)
            .or_else(|_| DateTime::parse_from_rfc3339(s).map(|dt| dt.timestamp_millis()))
            .unwrap_or(0),
        _ => 0,
    }
}

fn parse_f64_value(value: &Value) -> Result<f64, FeedError> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| FeedError::InvalidPayload(format!("invalid number {n}"))),
        Value::String(s) => s
            .parse::<f64>()
            .map_err(|_| FeedError::InvalidPayload(format!("invalid numeric string '{s}'"))),
        other => Err(FeedError::InvalidPayload(format!(
            "expected number or numeric string, got {other}"
        ))),
    }
}

#[derive(Deserialize)]
struct GammaMarketRaw {
    id: String,
    #[serde(default)]
    question: String,
    #[serde(default, rename = "eventTitle")]
    event_title: Option<String>,
    #[serde(default, rename = "groupItemTitle")]
    group_item_title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    closed: bool,
    #[serde(default, rename = "endDate")]
    end_date: Option<String>,
    #[serde(default, rename = "gameStartTime")]
    game_start: Option<String>,
    #[serde(default)]
    outcomes: Option<Value>,
    #[serde(default, rename = "clobTokenIds")]
    clob_token_ids: Option<Value>,
    #[serde(default, rename = "outcomePrices")]
    outcome_prices: Option<Value>,
}

/// Parses a Polymarket Gamma `/markets` array into normalized [`MarketMetadata`].
pub fn parse_gamma_markets(json: &str) -> Result<Vec<MarketMetadata>, FeedError> {
    let raw: Vec<GammaMarketRaw> =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    Ok(raw
        .into_iter()
        .map(|m| {
            let outcomes = parse_string_or_array(m.outcomes.as_ref());
            let token_ids = parse_string_or_array(m.clob_token_ids.as_ref());
            let prices: Vec<f64> = parse_string_or_array(m.outcome_prices.as_ref())
                .iter()
                .filter_map(|s| s.parse::<f64>().ok())
                .collect();

            let settled_outcome = if m.closed {
                let yes_idx = outcomes
                    .iter()
                    .position(|o| o.eq_ignore_ascii_case("yes"))
                    .unwrap_or(0);
                let no_idx = outcomes
                    .iter()
                    .position(|o| o.eq_ignore_ascii_case("no"))
                    .unwrap_or(1);
                if prices.get(yes_idx).is_some_and(|&p| p >= 0.99) {
                    Some(Outcome::Yes)
                } else if prices.get(no_idx).is_some_and(|&p| p >= 0.99) {
                    Some(Outcome::No)
                } else {
                    None
                }
            } else {
                None
            };

            let status = if m.closed {
                "closed"
            } else if m.active {
                "active"
            } else {
                "inactive"
            };
            let close_time_ms = m
                .end_date
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| dt.timestamp_millis());

            MarketMetadata {
                venue: Venue::Polymarket,
                market_id: m.id,
                title: m.question,
                event_title: m.event_title,
                group_item_title: m.group_item_title,
                description: m.description,
                status: status.to_string(),
                yes_token_id: token_ids.first().cloned(),
                no_token_id: token_ids.get(1).cloned(),
                game_start_ms: m
                    .game_start
                    .as_deref()
                    .and_then(|s| s.parse::<DateTime<chrono::Utc>>().ok())
                    .map(|dt| dt.timestamp_millis()),
                outcome_labels: outcomes,
                close_time_ms,
                settled_outcome,
            }
        })
        .collect())
}

fn parse_clob_levels(value: Option<&Value>) -> Result<Vec<PriceLevel>, FeedError> {
    let mut levels = Vec::new();
    let Some(Value::Array(items)) = value else {
        return Ok(levels);
    };
    for item in items {
        let price_val = item
            .get("price")
            .ok_or_else(|| FeedError::InvalidPayload("level missing 'price'".to_string()))?;
        let size_val = item
            .get("size")
            .ok_or_else(|| FeedError::InvalidPayload("level missing 'size'".to_string()))?;
        let price = Price::new(parse_f64_value(price_val)?)?;
        let size = parse_f64_value(size_val)?;
        if size.is_finite() && size > 0.0 {
            levels.push(PriceLevel::new(price, size)?);
        }
    }
    Ok(levels)
}

/// Parses a Polymarket CLOB `/book` JSON payload into a normalized [`OrderBook`].
pub fn parse_clob_orderbook(
    market_id: &str,
    outcome: Outcome,
    json: &str,
) -> Result<OrderBook, FeedError> {
    let v: Value = serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let bids = parse_clob_levels(v.get("bids"))?;
    let asks = parse_clob_levels(v.get("asks"))?;
    let timestamp_ms = parse_timestamp_value(v.get("timestamp"));
    Ok(OrderBook::new(
        Venue::Polymarket,
        market_id,
        outcome,
        timestamp_ms,
        bids,
        asks,
    )?)
}

#[derive(Deserialize)]
struct PriceHistoryResponse {
    #[serde(default)]
    data: Vec<Value>,
    #[serde(default)]
    history: Vec<Value>,
    #[serde(default)]
    pagination: Option<PriceHistoryPagination>,
}

#[derive(Deserialize, Default)]
struct PriceHistoryPagination {
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default)]
    offset: Option<u64>,
}

/// Parses a Polymarket CLOB `/prices-history` response into [`CandlePoint`] records.
pub fn parse_clob_price_history(
    market_id: &str,
    json: &str,
) -> Result<Vec<CandlePoint>, FeedError> {
    let parsed: PriceHistoryResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let points = if parsed.data.is_empty() {
        parsed.history
    } else {
        parsed.data
    };
    if points.is_empty() && v2_has_unrecognized_payload(json) {
        return Err(FeedError::SchemaDrift(
            "Polymarket price history response has no recognized data/history records".into(),
        ));
    }
    let mut out = Vec::with_capacity(points.len());
    for pt in points {
        let timestamp = pt.get("timestamp").or_else(|| pt.get("t")).ok_or_else(|| {
            FeedError::SchemaDrift("Polymarket history point missing timestamp".into())
        })?;
        let price = pt.get("price").or_else(|| pt.get("p")).ok_or_else(|| {
            FeedError::SchemaDrift("Polymarket history point missing price".into())
        })?;
        out.push(CandlePoint {
            venue: Venue::Polymarket,
            market_id: market_id.to_string(),
            timestamp_ms: parse_timestamp_value(Some(timestamp)),
            yes_bid_close: None,
            yes_ask_close: None,
            last_price: Some(Price::new(parse_f64_value(price)?)?),
            volume: 0.0,
        });
    }
    Ok(out)
}

fn v2_has_unrecognized_payload(json: &str) -> bool {
    serde_json::from_str::<Value>(json)
        .map(|v| {
            !v.as_object()
                .is_some_and(|o| o.contains_key("data") || o.contains_key("history"))
        })
        .unwrap_or(false)
}

fn parse_history_page(
    json: &str,
    market_id: &str,
) -> Result<(Vec<CandlePoint>, Option<String>, bool), FeedError> {
    let parsed: PriceHistoryResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let candles = parse_clob_price_history(market_id, json)?;
    let pagination = parsed.pagination.unwrap_or_default();
    Ok((candles, pagination.next_cursor, pagination.has_more))
}

/// Builds the JSON subscription frame expected by the Polymarket CLOB market WebSocket.
pub fn build_clob_ws_subscribe_payload(asset_ids: &[String]) -> String {
    json!({
        "type": "market",
        "assets_ids": asset_ids,
    })
    .to_string()
}

mod books;
mod depth;

/// Parses a single public frame. Only deltas with a preceding snapshot in the
/// same frame can be reconstructed here. Live readers retain books across frames.
pub fn parse_clob_ws_message(
    text: &str,
    token_map: &HashMap<String, (String, Outcome)>,
) -> Result<Vec<FeedEvent>, FeedError> {
    books::StreamBooks::default().parse(text, token_map)
}

/// Async public REST client for Polymarket Gamma metadata and CLOB market data.
#[derive(Debug, Clone)]
pub struct PolymarketClient {
    http: reqwest::Client,
    gamma_url: String,
    clob_url: String,
    data_api_url: String,
    retry: RetryPolicy,
}

fn sports_series_id(sports: &Value, league: &str) -> Option<String> {
    sports.as_array()?.iter().find_map(|item| {
        let matches = item
            .get("sport")
            .or_else(|| item.get("slug"))
            .and_then(Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case(league));
        if !matches {
            return None;
        }
        item.get("series")
            .and_then(Value::as_str)
            .or_else(|| item.get("seriesId").and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| {
                item.get("seriesId")
                    .and_then(Value::as_u64)
                    .map(|id| id.to_string())
            })
    })
}

impl PolymarketClient {
    pub fn new() -> Result<Self, FeedError> {
        Self::with_urls(
            POLYMARKET_GAMMA_URL,
            POLYMARKET_CLOB_URL,
            RetryPolicy::default(),
        )
    }

    pub fn with_urls(
        gamma_url: impl Into<String>,
        clob_url: impl Into<String>,
        retry: RetryPolicy,
    ) -> Result<Self, FeedError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| FeedError::Http(e.to_string()))?;
        Ok(Self {
            http,
            gamma_url: gamma_url.into().trim_end_matches('/').to_string(),
            clob_url: clob_url.into().trim_end_matches('/').to_string(),
            data_api_url: POLYMARKET_DATA_API_URL.to_string(),
            retry,
        })
    }

    pub fn with_data_api_url(mut self, url: impl Into<String>) -> Self {
        self.data_api_url = url.into().trim_end_matches('/').to_string();
        self
    }

    pub async fn list_gamma_markets(
        &self,
        active: Option<bool>,
        limit: usize,
    ) -> Result<Vec<MarketMetadata>, FeedError> {
        let mut url = format!("{}/markets?limit={limit}", self.gamma_url);
        if let Some(a) = active {
            url.push_str(&format!("&active={a}"));
        }
        let body = get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
        parse_gamma_markets(&body)
    }

    /// Discovers the active NFL game markets through Gamma's sports-series metadata.
    pub async fn list_nfl_game_markets(
        &self,
        limit: usize,
    ) -> Result<Vec<MarketMetadata>, FeedError> {
        self.list_sports_game_markets(crate::Sport::Nfl, limit)
            .await
    }

    /// Discovers active two-way game winner markets for a supported league.
    pub async fn list_sports_game_markets(
        &self,
        sport: crate::Sport,
        limit: usize,
    ) -> Result<Vec<MarketMetadata>, FeedError> {
        let Some(league) = crate::college::market_rules(sport)
            .map_or_else(|| Some(sport.league_key()), |rules| rules.polymarket_slug)
        else {
            return Ok(Vec::new());
        };
        let limit = limit.clamp(1, 50);
        let sports_url = format!("{}/sports", self.gamma_url);
        let sports_body =
            get_text_with_retry(&self.http, Venue::Polymarket, &sports_url, &self.retry).await?;
        let sports: Value =
            serde_json::from_str(&sports_body).map_err(|e| FeedError::Json(e.to_string()))?;
        let series = sports_series_id(&sports, league).ok_or_else(|| {
            FeedError::SchemaDrift(format!("Polymarket sports metadata has no {league} series"))
        })?;
        let mut markets = Vec::new();
        for offset in (0..200).step_by(limit) {
            let url = format!(
                "{}/events?series_id={series}&closed=false&limit={limit}&offset={offset}&order=startTime&ascending=true",
                self.gamma_url
            );
            let body =
                get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
            let events: Vec<Value> =
                serde_json::from_str(&body).map_err(|e| FeedError::Json(e.to_string()))?;
            for event in &events {
                let Some(start) = event.get("startTime").and_then(Value::as_str) else {
                    continue;
                };
                let Some(slug) = event.get("slug").and_then(Value::as_str) else {
                    continue;
                };
                let event_title = event.get("title").cloned().unwrap_or(Value::Null);
                for market in event
                    .get("markets")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if market.get("slug").and_then(Value::as_str) == Some(slug)
                        && market.get("sportsMarketType").and_then(Value::as_str)
                            == Some("moneyline")
                        && market.get("acceptingOrders").and_then(Value::as_bool) == Some(true)
                    {
                        let mut market = market.clone();
                        market["gameStartTime"] = Value::String(start.into());
                        market["eventTitle"] = event_title.clone();
                        markets.push(market);
                    }
                }
            }
            if events.len() < limit {
                break;
            }
        }
        let markets_json =
            serde_json::to_string(&markets).map_err(|e| FeedError::Json(e.to_string()))?;
        parse_gamma_markets(&markets_json)
    }

    /// Resolves a binary Gamma market against the stored CLOB token orientation.
    pub async fn fetch_final_outcome(
        &self,
        market_id: &str,
        yes_token: &str,
        no_token: &str,
    ) -> Result<Option<Outcome>, FeedError> {
        if market_id.is_empty() || !market_id.bytes().all(|c| c.is_ascii_digit()) {
            return Ok(None);
        }
        let url = format!("{}/markets/{market_id}", self.gamma_url);
        let body = get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
        let market: Value =
            serde_json::from_str(&body).map_err(|error| FeedError::Json(error.to_string()))?;
        if market["id"].as_str() != Some(market_id) {
            return Err(FeedError::InvalidPayload(
                "Polymarket settlement market mismatch".into(),
            ));
        }
        if !market["umaResolutionStatus"].is_null() {
            return Ok(final_binary_outcome(&market, yes_token, no_token));
        }
        let Some(expected) = closed_binary_prices(&market, yes_token, no_token) else {
            return Ok(None);
        };
        let Some(condition) = market["conditionId"].as_str().filter(|condition| {
            condition.len() == 66
                && condition.starts_with("0x")
                && condition[2..].bytes().all(|b| b.is_ascii_hexdigit())
        }) else {
            return Ok(None);
        };
        let url = format!("{}/markets/{condition}", self.clob_url);
        let body = get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
        let book: Value =
            serde_json::from_str(&body).map_err(|error| FeedError::Json(error.to_string()))?;
        Ok(corroborate_winner(
            &book, condition, yes_token, no_token, expected,
        ))
    }

    pub async fn fetch_orderbook(
        &self,
        market_id: &str,
        token_id: &str,
        outcome: Outcome,
    ) -> Result<OrderBook, FeedError> {
        let url = format!("{}/book?token_id={token_id}", self.clob_url);
        let body = get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
        parse_clob_orderbook(market_id, outcome, &body)
    }

    pub async fn fetch_price_history(
        &self,
        market_id: &str,
        token_id: &str,
        interval: &str,
    ) -> Result<Vec<CandlePoint>, FeedError> {
        let end = chrono::Utc::now().timestamp();
        self.fetch_price_history_range(
            market_id,
            token_id,
            interval,
            end.saturating_sub(7 * 86_400),
            end,
        )
        .await
    }

    pub async fn fetch_price_history_range(
        &self,
        market_id: &str,
        token_id: &str,
        interval: &str,
        start: i64,
        end: i64,
    ) -> Result<Vec<CandlePoint>, FeedError> {
        let bucket_seconds = match interval {
            "1m" => 60,
            "5m" => 300,
            "15m" => 900,
            "1h" => 3600,
            "4h" => 14400,
            "1d" => 86400,
            other => {
                return Err(FeedError::InvalidPayload(format!(
                    "unsupported Polymarket history interval '{other}'"
                )))
            }
        };
        let mut all = Vec::new();
        let mut window_start = start;
        while window_start <= end {
            // Data API v2 accepts at most fifteen days per request.
            let window_end = window_start.saturating_add(14 * 86_400).min(end);
            let mut cursor: Option<String> = None;
            let mut offset: Option<u64> = None;
            loop {
                let mut url = format!("{}/v2/prices-history?token_id={token_id}&bucket_seconds={bucket_seconds}&start={window_start}&end={window_end}", self.data_api_url);
                if let Some(c) = cursor.as_deref() {
                    url.push_str("&cursor=");
                    url.push_str(
                        &c.replace('+', "%2B")
                            .replace('/', "%2F")
                            .replace('=', "%3D"),
                    );
                }
                if let Some(o) = offset {
                    url.push_str(&format!("&offset={o}"));
                }
                let body =
                    get_text_with_retry(&self.http, Venue::Polymarket, &url, &self.retry).await?;
                let (mut page, next, has_more) = parse_history_page(&body, market_id)?;
                all.append(&mut page);
                if !has_more {
                    break;
                }
                if let Some(next) = next.filter(|s| !s.is_empty()) {
                    cursor = Some(next);
                } else if let Some(next) = parse_history_offset(&body) {
                    offset = Some(next);
                } else {
                    return Err(FeedError::SchemaDrift(
                        "Polymarket pagination says has_more without next_cursor/offset".into(),
                    ));
                }
            }
            if window_end == end {
                break;
            }
            window_start = window_end.saturating_add(1);
        }
        Ok(all)
    }
}

fn parse_history_offset(json: &str) -> Option<u64> {
    let parsed = serde_json::from_str::<PriceHistoryResponse>(json).ok()?;
    let pagination = parsed.pagination?;
    Some(pagination.offset?.saturating_add(parsed.data.len() as u64))
}

/// Live WebSocket [`MarketFeed`] connected to Polymarket's public CLOB market channel.
pub struct PolymarketWsFeed {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    ws_url: String,
    token_map: HashMap<String, (String, Outcome)>,
    buffer: VecDeque<FeedEvent>,
    books: books::StreamBooks,
    depth: depth::Samples,
    snapshots_only: bool,
    heartbeat: tokio::time::Instant,
    awaiting_pong: bool,
    reconnect_internally: bool,
    reconnect_attempt: u32,
}

impl PolymarketWsFeed {
    const HEARTBEAT: Duration = Duration::from_secs(10);

    pub async fn connect(
        ws_url: &str,
        token_map: HashMap<String, (String, Outcome)>,
    ) -> Result<Self, FeedError> {
        let socket = Self::open_socket(ws_url, &token_map).await?;
        Ok(Self {
            socket,
            ws_url: ws_url.to_string(),
            token_map,
            buffer: VecDeque::new(),
            books: books::StreamBooks::default(),
            depth: depth::Samples::default(),
            snapshots_only: false,
            heartbeat: tokio::time::Instant::now() + Self::HEARTBEAT,
            awaiting_pong: false,
            reconnect_internally: true,
            reconnect_attempt: 0,
        })
    }

    /// Give a supervising paper recorder responsibility for logging a gap
    /// and opening a fresh connection when continuity is lost.
    /// Legacy runs without a sampling policy use only full snapshots.
    pub fn supervised(mut self, sample: Option<Duration>) -> Self {
        self.reconnect_internally = false;
        self.snapshots_only = sample.is_none();
        self.depth = depth::Samples::new(sample.unwrap_or_default());
        self
    }

    async fn receive(&mut self) -> Result<(), FeedError> {
        if tokio::time::Instant::now() >= self.heartbeat {
            if self.awaiting_pong {
                return Err(FeedError::WebSocket("Polymarket heartbeat expired".into()));
            }
            tokio::time::timeout(
                Self::HEARTBEAT,
                self.socket.send(Message::Text("PING".into())),
            )
            .await
            .map_err(|_| FeedError::WebSocket("Polymarket heartbeat timed out".into()))?
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
            self.awaiting_pong = true;
            self.heartbeat = tokio::time::Instant::now() + Self::HEARTBEAT;
        }
        let wake = self
            .depth
            .deadline()
            .map_or(self.heartbeat, |due| due.min(self.heartbeat));
        let Ok(frame) = tokio::time::timeout_at(wake, self.socket.next()).await else {
            return Ok(());
        };
        match frame {
            Some(Ok(Message::Text(text))) if text.trim().eq_ignore_ascii_case("PONG") => {
                self.awaiting_pong = false;
            }
            Some(Ok(Message::Text(text))) => {
                let events = if self.snapshots_only {
                    self.books.snapshots(text.as_str(), &self.token_map)?
                } else {
                    self.books.parse(text.as_str(), &self.token_map)?
                };
                if !events.is_empty() {
                    self.reconnect_attempt = 0;
                    let now = tokio::time::Instant::now();
                    self.buffer.extend(
                        events
                            .into_iter()
                            .filter_map(|event| self.depth.observe(event, now)),
                    );
                }
            }
            Some(Ok(Message::Ping(payload))) => self
                .socket
                .send(Message::Pong(payload))
                .await
                .map_err(|e| FeedError::WebSocket(e.to_string()))?,
            Some(Ok(Message::Close(_))) | None => {
                return Err(FeedError::WebSocket("Polymarket stream closed".into()))
            }
            Some(Err(e)) => return Err(FeedError::WebSocket(e.to_string())),
            Some(Ok(_)) => {}
        }
        Ok(())
    }

    async fn open_socket(
        ws_url: &str,
        token_map: &HashMap<String, (String, Outcome)>,
    ) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, FeedError> {
        let (mut socket, _) = connect_async(ws_url)
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        let asset_ids: Vec<String> = token_map.keys().cloned().collect();
        let sub = build_clob_ws_subscribe_payload(&asset_ids);
        socket
            .send(Message::Text(sub.into()))
            .await
            .map_err(|e| FeedError::WebSocket(e.to_string()))?;
        Ok(socket)
    }

    async fn reconnect(&mut self) {
        loop {
            let delay_ms = 1_000u64
                .saturating_mul(2u64.saturating_pow(self.reconnect_attempt.min(4)))
                .min(15_000);
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            self.reconnect_attempt = self.reconnect_attempt.saturating_add(1);
            match Self::open_socket(&self.ws_url, &self.token_map).await {
                Ok(socket) => {
                    self.socket = socket;
                    self.heartbeat = tokio::time::Instant::now() + Self::HEARTBEAT;
                    self.awaiting_pong = false;
                    return;
                }
                Err(_) => eprintln!("Polymarket market feed reconnect failed; retrying"),
            }
        }
    }
}

#[async_trait]
impl MarketFeed for PolymarketWsFeed {
    fn name(&self) -> &str {
        "polymarket_ws"
    }

    async fn next_event(&mut self) -> Result<Option<FeedEvent>, FeedError> {
        loop {
            if let Some(evt) = self.buffer.pop_front() {
                return Ok(Some(evt));
            }
            if let Some(event) = self.depth.take_due(tokio::time::Instant::now()) {
                return Ok(Some(event));
            }
            if let Err(error) = self.receive().await {
                self.books = books::StreamBooks::default();
                self.depth.clear();
                if !self.reconnect_internally {
                    return Err(error);
                }
                eprintln!("Polymarket market feed interrupted; reconnecting for fresh snapshots");
                self.reconnect().await;
            }
        }
    }
}

#[cfg(test)]
mod sports_metadata_tests {
    use super::{parse_gamma_markets, sports_series_id};
    use serde_json::json;

    #[test]
    fn resolves_legacy_and_current_sports_series_fields() {
        let legacy = json!([
            {"sport": "nfl", "series": "nfl-series"},
            {"sport": "nba", "series": "nba-series"}
        ]);
        assert_eq!(
            sports_series_id(&legacy, "nba").as_deref(),
            Some("nba-series")
        );

        let current = json!([
            {"slug": "nfl", "seriesId": 101},
            {"slug": "nba", "seriesId": 10345},
            {"slug": "nhl", "seriesId": "202"},
            {"slug": "mls", "series": "mls-season"}
        ]);
        assert_eq!(sports_series_id(&current, "nfl").as_deref(), Some("101"));
        assert_eq!(sports_series_id(&current, "nba").as_deref(), Some("10345"));
        assert_eq!(sports_series_id(&current, "nhl").as_deref(), Some("202"));
        assert_eq!(
            sports_series_id(&current, "mls").as_deref(),
            Some("mls-season")
        );
    }

    #[test]
    fn retains_sports_event_and_settlement_proposition_metadata() {
        let markets = parse_gamma_markets(
            r#"[{"id":"mls-yes-no","question":"Austin FC","eventTitle":"Austin FC vs. Minnesota United FC","groupItemTitle":"Austin FC","description":"This market covers the first 90 minutes of regulation time.","active":true,"closed":false,"outcomes":["Yes","No"],"clobTokenIds":["yes-token","no-token"]}]"#,
        )
        .unwrap();
        assert_eq!(
            markets[0].event_title.as_deref(),
            Some("Austin FC vs. Minnesota United FC")
        );
        assert_eq!(markets[0].group_item_title.as_deref(), Some("Austin FC"));
        assert!(markets[0]
            .description
            .as_deref()
            .unwrap()
            .contains("first 90 minutes"));
        assert_eq!(markets[0].yes_token_id.as_deref(), Some("yes-token"));
        assert_eq!(markets[0].no_token_id.as_deref(), Some("no-token"));
    }
}
