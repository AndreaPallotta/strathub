use crate::error::FeedError;
use crate::kalshi::KalshiClient;
use crate::polymarket::PolymarketClient;
use crate::types::{CandlePoint, FeedEvent, MarketFeed};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use strathub_core::{OrderBook, Outcome, Price, PriceLevel, SettlementEvent};

/// Single recorded market-data event with monotonic sequence number and timestamp.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedEvent {
    pub seq: u64,
    pub timestamp_ms: i64,
    pub event: FeedEvent,
}

/// Extracts the venue event timestamp in milliseconds.
pub fn event_timestamp_ms(event: &FeedEvent) -> i64 {
    match event {
        FeedEvent::OrderBookSnapshot(book) => book.timestamp_ms,
        FeedEvent::TradeTick(tick) => tick.timestamp_ms,
        FeedEvent::Settlement(settlement) => settlement.timestamp_ms,
    }
}

enum WriterInner {
    Plain(BufWriter<File>),
    Gzip(GzEncoder<BufWriter<File>>),
}

impl WriterInner {
    fn write_line(&mut self, line: &str) -> Result<(), FeedError> {
        match self {
            Self::Plain(w) => writeln!(w, "{line}"),
            Self::Gzip(w) => writeln!(w, "{line}"),
        }
        .map_err(|e| FeedError::Io(e.to_string()))
    }

    fn finish(self) -> Result<(), FeedError> {
        match self {
            Self::Plain(mut w) => w.flush().map_err(|e| FeedError::Io(e.to_string())),
            Self::Gzip(w) => {
                let mut inner = w.finish().map_err(|e| FeedError::Io(e.to_string()))?;
                inner.flush().map_err(|e| FeedError::Io(e.to_string()))
            }
        }
    }
}

/// Append-only NDJSON (plain or `.gz`) dataset writer enforcing monotonic sequence and timestamps.
pub struct DatasetWriter {
    inner: WriterInner,
    next_seq: u64,
    last_timestamp_ms: i64,
}

impl DatasetWriter {
    /// Creates a writer at `path`, selecting gzip compression when the extension is `.gz`.
    pub fn create(path: impl AsRef<Path>) -> Result<Self, FeedError> {
        Self::open(path.as_ref(), false)
    }

    /// Creates a dataset without replacing an existing recording.
    pub fn create_new(path: impl AsRef<Path>) -> Result<Self, FeedError> {
        Self::open(path.as_ref(), true)
    }

    fn open(path: &Path, exclusive: bool) -> Result<Self, FeedError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| FeedError::Io(e.to_string()))?;
            }
        }
        let file = if exclusive {
            File::create_new(path)
        } else {
            File::create(path)
        }
        .map_err(|e| FeedError::Io(e.to_string()))?;
        let buf = BufWriter::new(file);
        let is_gzip = path.extension().is_some_and(|ext| ext == "gz");
        let inner = if is_gzip {
            WriterInner::Gzip(GzEncoder::new(buf, Compression::default()))
        } else {
            WriterInner::Plain(buf)
        };
        Ok(Self {
            inner,
            next_seq: 1,
            last_timestamp_ms: i64::MIN,
        })
    }

    /// Writes one event with a monotonic `seq` and non-decreasing `timestamp_ms`.
    pub fn write_event(&mut self, event: FeedEvent) -> Result<RecordedEvent, FeedError> {
        let raw_ts = event_timestamp_ms(&event);
        let timestamp_ms = if self.next_seq == 1 {
            raw_ts
        } else {
            raw_ts.max(self.last_timestamp_ms)
        };
        let recorded = RecordedEvent {
            seq: self.next_seq,
            timestamp_ms,
            event,
        };
        let line = serde_json::to_string(&recorded).map_err(|e| FeedError::Json(e.to_string()))?;
        self.inner.write_line(&line)?;
        self.next_seq += 1;
        self.last_timestamp_ms = timestamp_ms;
        Ok(recorded)
    }

    /// Number of events written so far.
    pub fn events_written(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Flushes and finalizes the output stream (including gzip trailer if compressed).
    pub fn finish(self) -> Result<u64, FeedError> {
        let count = self.events_written();
        self.inner.finish()?;
        Ok(count)
    }
}

/// Streams events from a live or replay [`MarketFeed`] into an NDJSON/gzip dataset file.
pub async fn record_feed(
    feed: &mut dyn MarketFeed,
    output_path: impl AsRef<Path>,
    max_events: Option<usize>,
) -> Result<u64, FeedError> {
    let mut writer = DatasetWriter::create(output_path)?;
    while max_events.is_none_or(|limit| (writer.events_written() as usize) < limit) {
        match feed.next_event().await? {
            Some(evt) => {
                writer.write_event(evt)?;
            }
            None => break,
        }
    }
    writer.finish()
}

/// Converts historical candlestick/price-history points into normalized orderbook snapshots
/// plus an optional concluding binary settlement event.
pub fn candles_to_events(
    candles: &[CandlePoint],
    settled_outcome: Option<Outcome>,
    half_spread: f64,
) -> Result<Vec<FeedEvent>, FeedError> {
    let spread = half_spread.clamp(0.0, 0.49);
    let mut events = Vec::with_capacity(candles.len() + usize::from(settled_outcome.is_some()));

    for candle in candles {
        let (bid, ask) = match (
            candle.yes_bid_close,
            candle.yes_ask_close,
            candle.last_price,
        ) {
            (Some(b), Some(a), _) if b.value() <= a.value() => (b, a),
            (_, _, Some(last)) => {
                let b = Price::new((last.value() - spread).clamp(0.01, 0.99))?;
                let a = Price::new((last.value() + spread).clamp(0.01, 0.99))?;
                if b.value() <= a.value() {
                    (b, a)
                } else {
                    (last, last)
                }
            }
            (Some(b), None, _) => (b, b),
            (None, Some(a), _) => (a, a),
            (Some(b), Some(a), None) => {
                let mid = Price::new(((b.value() + a.value()) / 2.0).clamp(0.0, 1.0))?;
                (mid, mid)
            }
            (None, None, None) => continue,
        };
        let depth = if candle.volume > 0.0 {
            candle.volume.max(10.0)
        } else {
            100.0
        };
        let book = OrderBook::new(
            candle.venue,
            candle.market_id.clone(),
            Outcome::Yes,
            candle.timestamp_ms,
            vec![PriceLevel::new(bid, depth)?],
            vec![PriceLevel::new(ask, depth)?],
        )?;
        events.push(FeedEvent::OrderBookSnapshot(book));
    }

    if let (Some(winning), Some(last)) = (settled_outcome, candles.last()) {
        events.push(FeedEvent::Settlement(SettlementEvent {
            venue: last.venue,
            market_id: last.market_id.clone(),
            winning_outcome: winning,
            timestamp_ms: last.timestamp_ms.saturating_add(1_000),
        }));
    }

    Ok(events)
}

/// Fetches Kalshi candlestick history and writes a replayable NDJSON/gzip dataset.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_kalshi_history(
    client: &KalshiClient,
    series_ticker: &str,
    ticker: &str,
    start_ts: i64,
    end_ts: i64,
    period_interval_mins: u32,
    settled_outcome: Option<Outcome>,
    output_path: impl AsRef<Path>,
) -> Result<u64, FeedError> {
    let candles = client
        .fetch_candlesticks(
            series_ticker,
            ticker,
            start_ts,
            end_ts,
            period_interval_mins,
        )
        .await?;
    if candles.is_empty() {
        return Err(FeedError::SchemaDrift(
            "Kalshi history response contained zero candlesticks".into(),
        ));
    }
    let events = candles_to_events(&candles, settled_outcome, 0.01)?;
    let mut writer = DatasetWriter::create(output_path)?;
    for evt in events {
        writer.write_event(evt)?;
    }
    writer.finish()
}

/// Fetches Polymarket Data API v2 price history and writes a replayable NDJSON/gzip dataset.
pub async fn fetch_polymarket_history(
    client: &PolymarketClient,
    market_id: &str,
    token_id: &str,
    interval: &str,
    settled_outcome: Option<Outcome>,
    output_path: impl AsRef<Path>,
) -> Result<u64, FeedError> {
    let end = chrono::Utc::now().timestamp();
    fetch_polymarket_history_range(
        client,
        market_id,
        token_id,
        interval,
        end.saturating_sub(7 * 86_400),
        end,
        settled_outcome,
        output_path,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn fetch_polymarket_history_range(
    client: &PolymarketClient,
    market_id: &str,
    token_id: &str,
    interval: &str,
    start_ts: i64,
    end_ts: i64,
    settled_outcome: Option<Outcome>,
    output_path: impl AsRef<Path>,
) -> Result<u64, FeedError> {
    let candles = client
        .fetch_price_history_range(market_id, token_id, interval, start_ts, end_ts)
        .await?;
    if candles.is_empty() {
        return Err(FeedError::SchemaDrift(
            "Polymarket history response contained zero price points".into(),
        ));
    }
    let events = candles_to_events(&candles, settled_outcome, 0.01)?;
    let mut writer = DatasetWriter::create(output_path)?;
    for evt in events {
        writer.write_event(evt)?;
    }
    writer.finish()
}

/// Fetches both venue histories, merges them by time, then appends both settlements.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_paired_history(
    kalshi: &KalshiClient,
    polymarket: &PolymarketClient,
    kalshi_series: &str,
    kalshi_ticker: &str,
    polymarket_market_id: &str,
    polymarket_token_id: &str,
    start_ts: i64,
    end_ts: i64,
    period_interval_mins: u32,
    polymarket_interval: &str,
    kalshi_settled: Outcome,
    polymarket_settled: Outcome,
    output_path: impl AsRef<Path>,
) -> Result<u64, FeedError> {
    let kalshi_candles = kalshi
        .fetch_candlesticks(
            kalshi_series,
            kalshi_ticker,
            start_ts,
            end_ts,
            period_interval_mins,
        )
        .await?;
    let polymarket_candles = polymarket
        .fetch_price_history_range(
            polymarket_market_id,
            polymarket_token_id,
            polymarket_interval,
            start_ts,
            end_ts,
        )
        .await?;
    if kalshi_candles.is_empty() || polymarket_candles.is_empty() {
        return Err(FeedError::InvalidPayload(format!(
            "paired fetch requires history from both venues (Kalshi={}, Polymarket={})",
            kalshi_candles.len(),
            polymarket_candles.len()
        )));
    }
    let mut events = candles_to_events(&kalshi_candles, None, 0.01)?;
    events.extend(candles_to_events(&polymarket_candles, None, 0.01)?);
    events.sort_by_key(event_timestamp_ms);
    let last_ts = events
        .iter()
        .map(event_timestamp_ms)
        .max()
        .unwrap_or(end_ts.saturating_mul(1_000));
    events.push(FeedEvent::Settlement(SettlementEvent {
        venue: strathub_core::Venue::Kalshi,
        market_id: kalshi_ticker.to_string(),
        winning_outcome: kalshi_settled,
        timestamp_ms: last_ts.saturating_add(1_000),
    }));
    events.push(FeedEvent::Settlement(SettlementEvent {
        venue: strathub_core::Venue::Polymarket,
        market_id: polymarket_market_id.to_string(),
        winning_outcome: polymarket_settled,
        timestamp_ms: last_ts.saturating_add(2_000),
    }));
    let mut writer = DatasetWriter::create(output_path)?;
    for event in events {
        writer.write_event(event)?;
    }
    writer.finish()
}
