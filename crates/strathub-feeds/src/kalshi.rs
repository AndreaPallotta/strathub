use crate::error::FeedError;
use crate::retry::{get_text_with_retry, RetryPolicy};
use crate::types::{CandlePoint, FeedEvent, MarketFeed, MarketMetadata, TradeTick};
use async_trait::async_trait;
use chrono::DateTime;
use serde::Deserialize;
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
                status: m.status,
                yes_token_id: None,
                no_token_id: None,
                close_time_ms: m.close_time.as_deref().and_then(parse_rfc3339_ms),
                settled_outcome,
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct KalshiOrderbookResponse {
    orderbook: KalshiOrderbookRaw,
}

#[derive(Deserialize)]
struct KalshiOrderbookRaw {
    #[serde(default)]
    yes: Option<Vec<[f64; 2]>>,
    #[serde(default)]
    no: Option<Vec<[f64; 2]>>,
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
    for [price_cents, qty] in parsed.orderbook.yes.unwrap_or_default() {
        if qty.is_finite() && qty > 0.0 {
            bids.push(PriceLevel::new(cents_to_price(price_cents)?, qty)?);
        }
    }
    let mut asks = Vec::new();
    for [price_cents, qty] in parsed.orderbook.no.unwrap_or_default() {
        if qty.is_finite() && qty > 0.0 {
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
    #[serde(default)]
    trades: Vec<KalshiTradeRaw>,
}

#[derive(Deserialize)]
struct KalshiTradeRaw {
    ticker: String,
    yes_price: f64,
    count: f64,
    #[serde(default)]
    taker_side: Option<String>,
    #[serde(default)]
    created_time: Option<String>,
}

/// Parses a Kalshi `/markets/trades` JSON response into normalized [`TradeTick`] events.
pub fn parse_trades_response(json: &str) -> Result<Vec<TradeTick>, FeedError> {
    let parsed: KalshiTradesResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let mut out = Vec::with_capacity(parsed.trades.len());
    for t in parsed.trades {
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
            price: cents_to_price(t.yes_price)?,
            size: t.count,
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
    #[serde(default)]
    candlesticks: Vec<KalshiCandlestickRaw>,
}

#[derive(Deserialize)]
struct KalshiCandlestickRaw {
    end_period_ts: i64,
    #[serde(default)]
    yes_bid: Option<KalshiOhlcClose>,
    #[serde(default)]
    yes_ask: Option<KalshiOhlcClose>,
    #[serde(default)]
    price: Option<KalshiOhlcClose>,
    #[serde(default)]
    volume: f64,
}

#[derive(Deserialize)]
struct KalshiOhlcClose {
    close: Option<f64>,
}

/// Parses a Kalshi candlestick response into normalized [`CandlePoint`] bars.
pub fn parse_candlesticks_response(
    ticker: &str,
    json: &str,
) -> Result<Vec<CandlePoint>, FeedError> {
    let parsed: KalshiCandlesticksResponse =
        serde_json::from_str(json).map_err(|e| FeedError::Json(e.to_string()))?;
    let mut out = Vec::with_capacity(parsed.candlesticks.len());
    for c in parsed.candlesticks {
        let yes_bid_close = match c.yes_bid.and_then(|o| o.close) {
            Some(v) => Some(cents_to_price(v)?),
            None => None,
        };
        let yes_ask_close = match c.yes_ask.and_then(|o| o.close) {
            Some(v) => Some(cents_to_price(v)?),
            None => None,
        };
        let last_price = match c.price.and_then(|o| o.close) {
            Some(v) => Some(cents_to_price(v)?),
            None => None,
        };
        out.push(CandlePoint {
            venue: Venue::Kalshi,
            market_id: ticker.to_string(),
            timestamp_ms: c.end_period_ts.saturating_mul(1_000),
            yes_bid_close,
            yes_ask_close,
            last_price,
            volume: c.volume,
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
