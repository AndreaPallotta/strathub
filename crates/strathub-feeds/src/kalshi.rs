use crate::error::FeedError;
use crate::retry::{get_text_with_retry, RetryPolicy};
use crate::types::{CandlePoint, FeedEvent, MarketFeed, MarketMetadata, TradeTick};
use async_trait::async_trait;
use chrono::DateTime;
use serde::Deserialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::time::Duration;
use strathub_core::{OrderBook, OrderSide, Outcome, Price, PriceLevel, Venue};

/// Public Kalshi Trade API v2 base URL (zero auth required for public market data).
pub const KALSHI_DEFAULT_BASE_URL: &str = "https://api.elections.kalshi.com/trade-api/v2";

fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn cents_to_price(cents: f64) -> Result<Price, FeedError> {
    Ok(Price::new((cents / 100.0).clamp(0.0, 1.0))?)
}

fn number(value: &Value, name: &str) -> Result<f64, FeedError> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| FeedError::InvalidPayload(format!("invalid {name}"))),
        Value::String(s) => s
            .parse()
            .map_err(|_| FeedError::InvalidPayload(format!("invalid {name}: {s}"))),
        _ => Err(FeedError::InvalidPayload(format!(
            "missing or invalid {name}"
        ))),
    }
}

fn cents_or_dollars(value: &Value, dollars: bool, name: &str) -> Result<Price, FeedError> {
    let n = number(value, name)?;
    Price::new(if dollars { n } else { n / 100.0 }).map_err(Into::into)
}

#[derive(Deserialize)]
struct KalshiMarketsResponse {
    #[serde(default)]
    markets: Vec<KalshiMarketRaw>,
}

#[derive(Deserialize)]
struct KalshiMarketRaw {
    ticker: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    close_time: Option<String>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    rules_primary: Option<String>,
    #[serde(default)]
    rules_secondary: Option<String>,
}

/// Parses a Kalshi `/markets` JSON response into normalized [`MarketMetadata`].
pub fn parse_markets_response(json: &str) -> Result<Vec<MarketMetadata>, FeedError> {
    let parsed: KalshiMarketsResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    Ok(parsed
        .markets
        .into_iter()
        .map(|m| {
            let settled_outcome = match m.result.as_deref().map(str::to_ascii_lowercase).as_deref()
            {
                Some("yes") => Some(Outcome::Yes),
                Some("no") => Some(Outcome::No),
                _ => None,
            };
            MarketMetadata {
                venue: Venue::Kalshi,
                market_id: m.ticker,
                title: m.title,
                event_title: None,
                group_item_title: None,
                description: m.rules_primary.or(m.rules_secondary),
                status: m.status,
                yes_token_id: None,
                no_token_id: None,
                game_start_ms: None,
                outcome_labels: vec!["Yes".into(), "No".into()],
                close_time_ms: m.close_time.as_deref().and_then(parse_rfc3339_ms),
                settled_outcome,
            }
        })
        .collect())
}

fn parse_final_outcome(body: &str, expected_ticker: &str) -> Result<Option<Outcome>, FeedError> {
    #[derive(Deserialize)]
    struct MarketResponse {
        market: KalshiMarketRaw,
    }
    let market = serde_json::from_str::<MarketResponse>(body)
        .map_err(|error| FeedError::Json(error.to_string()))?
        .market;
    if market.ticker != expected_ticker {
        return Err(FeedError::InvalidPayload(
            "Kalshi settlement ticker mismatch".into(),
        ));
    }
    Ok(match (market.status.as_str(), market.result.as_deref()) {
        ("finalized", Some("yes")) => Some(Outcome::Yes),
        ("finalized", Some("no")) => Some(Outcome::No),
        _ => None,
    })
}

#[cfg(test)]
#[test]
fn only_finalized_binary_kalshi_outcomes_are_accepted() {
    assert_eq!(
        parse_final_outcome(
            r#"{"market":{"ticker":"GAME","status":"determined","result":"yes"}}"#,
            "GAME"
        )
        .unwrap(),
        None
    );
    assert_eq!(
        parse_final_outcome(
            r#"{"market":{"ticker":"GAME","status":"finalized","result":"yes"}}"#,
            "GAME"
        )
        .unwrap(),
        Some(Outcome::Yes)
    );
    assert_eq!(
        parse_final_outcome(
            r#"{"market":{"ticker":"GAME","status":"finalized","result":"scalar"}}"#,
            "GAME"
        )
        .unwrap(),
        None
    );
}

#[derive(Deserialize)]
struct KalshiOrderbookResponse {
    #[serde(default)]
    orderbook: Option<KalshiOrderbookRaw>,
    #[serde(default)]
    orderbook_fp: Option<KalshiOrderbookFpRaw>,
}

#[derive(Deserialize)]
struct KalshiOrderbookRaw {
    #[serde(default)]
    yes: Option<Vec<[f64; 2]>>,
    #[serde(default)]
    no: Option<Vec<[f64; 2]>>,
}

#[derive(Deserialize)]
struct KalshiOrderbookFpRaw {
    #[serde(default)]
    yes_dollars: Vec<[Value; 2]>,
    #[serde(default)]
    no_dollars: Vec<[Value; 2]>,
}

/// Parses a Kalshi `/markets/{ticker}/orderbook` payload into a normalized YES [`OrderBook`].
///
/// Kalshi reports bids for YES and bids for NO in cents (`[price_cents, qty]`).
/// A NO bid at `p` cents is equivalent to a YES ask at `100 - p` cents.
pub fn parse_orderbook_response(
    ticker: &str,
    json: &str,
    timestamp_ms: i64,
) -> Result<OrderBook, FeedError> {
    let parsed: KalshiOrderbookResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let mut bids = Vec::new();
    if let Some(book) = parsed.orderbook_fp {
        for [price, qty] in book.yes_dollars {
            let size = number(&qty, "yes_dollars quantity")?;
            if size > 0.0 {
                bids.push(PriceLevel::new(
                    cents_or_dollars(&price, true, "yes_dollars price")?,
                    size,
                )?);
            }
        }
        let mut asks = Vec::new();
        for [price, qty] in book.no_dollars {
            let size = number(&qty, "no_dollars quantity")?;
            if size > 0.0 {
                asks.push(PriceLevel::new(
                    Price::new(1.0 - number(&price, "no_dollars price")?)?,
                    size,
                )?);
            }
        }
        return Ok(OrderBook::new(
            Venue::Kalshi,
            ticker,
            Outcome::Yes,
            timestamp_ms,
            bids,
            asks,
        )?);
    }
    let old = parsed.orderbook.ok_or_else(|| {
        FeedError::SchemaDrift("Kalshi response has neither orderbook_fp nor orderbook".into())
    })?;
    for [price_cents, qty] in old.yes.unwrap_or_default() {
        if qty > 0.0 {
            bids.push(PriceLevel::new(cents_to_price(price_cents)?, qty)?);
        }
    }
    let mut asks = Vec::new();
    for [price_cents, qty] in old.no.unwrap_or_default() {
        if qty > 0.0 {
            asks.push(PriceLevel::new(cents_to_price(100.0 - price_cents)?, qty)?);
        }
    }
    Ok(OrderBook::new(
        Venue::Kalshi,
        ticker,
        Outcome::Yes,
        timestamp_ms,
        bids,
        asks,
    )?)
}

#[derive(Deserialize)]
struct KalshiTradesResponse {
    trades: Option<Vec<KalshiTradeRaw>>,
}

#[derive(Deserialize)]
struct KalshiTradeRaw {
    ticker: String,
    #[serde(default)]
    yes_price: Option<f64>,
    #[serde(default)]
    yes_price_dollars: Option<Value>,
    #[serde(default)]
    count: Option<f64>,
    #[serde(default)]
    count_fp: Option<Value>,
    #[serde(default)]
    taker_side: Option<String>,
    #[serde(default)]
    created_time: Option<String>,
}

/// Parses a Kalshi `/markets/trades` JSON response into normalized [`TradeTick`] events.
pub fn parse_trades_response(json: &str) -> Result<Vec<TradeTick>, FeedError> {
    let parsed: KalshiTradesResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let trades = parsed.trades.ok_or_else(|| {
        FeedError::SchemaDrift("Kalshi trade response missing trades array".into())
    })?;
    let mut out = Vec::with_capacity(trades.len());
    for t in trades {
        let taker_side = match t
            .taker_side
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("yes") => Some(OrderSide::Buy),
            Some("no") => Some(OrderSide::Sell),
            _ => None,
        };
        out.push(TradeTick {
            venue: Venue::Kalshi,
            market_id: t.ticker,
            outcome: Outcome::Yes,
            price: match t.yes_price_dollars {
                Some(v) => cents_or_dollars(&v, true, "yes_price_dollars")?,
                None => cents_to_price(t.yes_price.ok_or_else(|| {
                    FeedError::SchemaDrift(
                        "Kalshi trade missing yes_price_dollars/yes_price".into(),
                    )
                })?)?,
            },
            size: match t.count_fp {
                Some(v) => number(&v, "count_fp")?,
                None => t.count.ok_or_else(|| {
                    FeedError::SchemaDrift("Kalshi trade missing count_fp/count".into())
                })?,
            },
            taker_side,
            timestamp_ms: t
                .created_time
                .as_deref()
                .and_then(parse_rfc3339_ms)
                .unwrap_or(0),
        });
    }
    Ok(out)
}

#[derive(Deserialize)]
struct KalshiCandlesticksResponse {
    candlesticks: Option<Vec<KalshiCandlestickRaw>>,
}

#[derive(Deserialize)]
struct KalshiCandlestickRaw {
    end_period_ts: i64,
    #[serde(default)]
    yes_bid: Option<KalshiOhlcClose>,
    #[serde(default)]
    yes_bid_dollars: Option<KalshiOhlcClose>,
    #[serde(default)]
    yes_ask: Option<KalshiOhlcClose>,
    #[serde(default)]
    yes_ask_dollars: Option<KalshiOhlcClose>,
    #[serde(default)]
    price: Option<KalshiOhlcClose>,
    #[serde(default)]
    price_dollars: Option<KalshiOhlcClose>,
    #[serde(default)]
    volume: f64,
    #[serde(default)]
    volume_fp: Option<Value>,
}

#[derive(Deserialize)]
struct KalshiOhlcClose {
    #[serde(default)]
    close: Option<f64>,
    #[serde(default)]
    close_dollars: Option<Value>,
}

fn candle_close(raw: Option<KalshiOhlcClose>, dollars: bool) -> Result<Option<Price>, FeedError> {
    raw.map(|o| match o.close_dollars {
        Some(v) => cents_or_dollars(&v, true, "close_dollars").map(Some),
        None => o
            .close
            .map(|v| {
                if dollars {
                    Price::new(v).map_err(Into::into)
                } else {
                    cents_to_price(v)
                }
            })
            .transpose(),
    })
    .transpose()
    .map(Option::flatten)
}

/// Parses a Kalshi candlestick response into normalized [`CandlePoint`] bars.
pub fn parse_candlesticks_response(
    ticker: &str,
    json: &str,
) -> Result<Vec<CandlePoint>, FeedError> {
    let parsed: KalshiCandlesticksResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let candlesticks = parsed.candlesticks.ok_or_else(|| {
        FeedError::SchemaDrift("Kalshi candlestick response missing candlesticks array".into())
    })?;
    let mut out = Vec::with_capacity(candlesticks.len());
    for c in candlesticks {
        let is_fp = c.yes_bid_dollars.is_some()
            || c.yes_ask_dollars.is_some()
            || c.price_dollars.is_some()
            || c.volume_fp.is_some();
        let yes_bid_close = candle_close(c.yes_bid_dollars.or(c.yes_bid), is_fp)?;
        let yes_ask_close = candle_close(c.yes_ask_dollars.or(c.yes_ask), is_fp)?;
        let last_price = candle_close(c.price_dollars.or(c.price), is_fp)?;
        out.push(CandlePoint {
            venue: Venue::Kalshi,
            market_id: ticker.to_string(),
            timestamp_ms: c.end_period_ts.saturating_mul(1_000),
            yes_bid_close,
            yes_ask_close,
            last_price,
            volume: c
                .volume_fp
                .as_ref()
                .map(|v| number(v, "volume_fp"))
                .transpose()?
                .unwrap_or(c.volume),
        });
    }
    Ok(out)
}

/// Async public REST client for Kalshi Trade API v2.
#[derive(Debug, Clone)]
pub struct KalshiClient {
    http: reqwest::Client,
    base_url: String,
    retry: RetryPolicy,
}

impl KalshiClient {
    /// Creates a client pointed at [`KALSHI_DEFAULT_BASE_URL`] with default retry policy.
    pub fn new() -> Result<Self, FeedError> {
        Self::with_base_url(KALSHI_DEFAULT_BASE_URL, RetryPolicy::default())
    }

    /// Creates a client pointed at a custom base URL (e.g. demo API or loopback mock server).
    pub fn with_base_url(
        base_url: impl Into<String>,
        retry: RetryPolicy,
    ) -> Result<Self, FeedError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| FeedError::Http(e.to_string()))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            retry,
        })
    }

    pub async fn list_markets(
        &self,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MarketMetadata>, FeedError> {
        let mut url = format!("{}/markets?limit={limit}", self.base_url);
        if let Some(st) = status {
            url.push_str(&format!("&status={st}"));
        }
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_markets_response(&body)
    }

    /// Lists markets within one Kalshi series using the public market endpoint.
    pub async fn list_series_markets(
        &self,
        series_ticker: &str,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<MarketMetadata>, FeedError> {
        let mut url = format!(
            "{}/markets?series_ticker={series_ticker}&limit={limit}",
            self.base_url
        );
        if let Some(status) = status {
            url.push_str(&format!("&status={status}"));
        }
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_markets_response(&body)
    }

    /// Reads only finalized binary outcomes from the public market endpoint.
    pub async fn fetch_final_outcome(&self, ticker: &str) -> Result<Option<Outcome>, FeedError> {
        if ticker.is_empty()
            || !ticker
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(FeedError::InvalidPayload("invalid Kalshi ticker".into()));
        }
        let url = format!("{}/markets/{ticker}", self.base_url);
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_final_outcome(&body, ticker)
    }

    pub async fn fetch_orderbook(
        &self,
        ticker: &str,
        timestamp_ms: i64,
    ) -> Result<OrderBook, FeedError> {
        let url = format!("{}/markets/{ticker}/orderbook", self.base_url);
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_orderbook_response(ticker, &body, timestamp_ms)
    }

    pub async fn fetch_trades(
        &self,
        ticker: &str,
        limit: usize,
    ) -> Result<Vec<TradeTick>, FeedError> {
        let url = format!(
            "{}/markets/trades?ticker={ticker}&limit={limit}",
            self.base_url
        );
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_trades_response(&body)
    }

    pub async fn fetch_candlesticks(
        &self,
        series_ticker: &str,
        ticker: &str,
        start_ts: i64,
        end_ts: i64,
        period_interval_mins: u32,
    ) -> Result<Vec<CandlePoint>, FeedError> {
        let url = format!(
            "{}/series/{series_ticker}/markets/{ticker}/candlesticks?start_ts={start_ts}&end_ts={end_ts}&period_interval={period_interval_mins}",
            self.base_url
        );
        let body = get_text_with_retry(&self.http, Venue::Kalshi, &url, &self.retry).await?;
        parse_candlesticks_response(ticker, &body)
    }
}

/// Polling [`MarketFeed`] emitting orderbook snapshots from public Kalshi REST endpoints.
pub struct KalshiPollingFeed {
    client: KalshiClient,
    tickers: Vec<String>,
    interval: Duration,
    max_polls: Option<usize>,
    polls_done: usize,
    buffer: VecDeque<FeedEvent>,
}

impl KalshiPollingFeed {
    pub fn new(
        client: KalshiClient,
        tickers: Vec<String>,
        interval: Duration,
        max_polls: Option<usize>,
    ) -> Self {
        Self {
            client,
            tickers,
            interval,
            max_polls,
            polls_done: 0,
            buffer: VecDeque::new(),
        }
    }
}

#[async_trait]
impl MarketFeed for KalshiPollingFeed {
    fn name(&self) -> &str {
        "kalshi_polling"
    }

    async fn next_event(&mut self) -> Result<Option<FeedEvent>, FeedError> {
        loop {
            if let Some(evt) = self.buffer.pop_front() {
                return Ok(Some(evt));
            }
            if let Some(limit) = self.max_polls {
                if self.polls_done >= limit {
                    return Ok(None);
                }
            }
            if self.polls_done > 0 && !self.interval.is_zero() {
                tokio::time::sleep(self.interval).await;
            }
            let now_ms = chrono::Utc::now().timestamp_millis();
            for ticker in &self.tickers {
                let book = self.client.fetch_orderbook(ticker, now_ms).await?;
                self.buffer.push_back(FeedEvent::OrderBookSnapshot(book));
            }
            self.polls_done += 1;
        }
    }
}
