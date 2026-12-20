use crate::error::FeedError;
use crate::recorder::RecordedEvent;
use crate::types::{FeedEvent, MarketFeed};
use async_trait::async_trait;
use flate2::read::GzDecoder;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use strathub_core::BacktestEvent;

/// Converts recorded feed events into backtest events (orderbook snapshots and settlements).
pub fn to_backtest_events(records: &[RecordedEvent]) -> Vec<BacktestEvent> {
    records
        .iter()
        .filter_map(|rec| match &rec.event {
            FeedEvent::OrderBookSnapshot(book) => {
                Some(BacktestEvent::OrderBookSnapshot(book.clone()))
            }
            FeedEvent::Settlement(ev) => Some(BacktestEvent::Settlement(ev.clone())),
            FeedEvent::TradeTick(_) => None,
        })
        .collect()
}

/// Loads recorded events from a plain `.ndjson` or gzip-compressed `.ndjson.gz` file
/// and sorts them stably by `(timestamp_ms, seq)` for deterministic replay.
pub fn load_recorded_events(path: impl AsRef<Path>) -> Result<Vec<RecordedEvent>, FeedError> {
    let path = path.as_ref();
    let file = File::open(path).map_err(|e| FeedError::Io(e.to_string()))?;
    let is_gzip = path.extension().is_some_and(|ext| ext == "gz");
    let reader: Box<dyn BufRead> = if is_gzip {
        Box::new(BufReader::new(GzDecoder::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };

    let mut events = Vec::new();
    for (idx, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|e| FeedError::Io(e.to_string()))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: RecordedEvent = serde_json::from_str(trimmed)
            .map_err(|e| FeedError::Json(format!("line {}: {e}", idx + 1)))?;
        events.push(rec);
    }

    events.sort_by_key(|e| (e.timestamp_ms, e.seq));
    Ok(events)
}

/// Deterministic chronological [`MarketFeed`] backed by recorded historical events.
#[derive(Debug, Clone)]
pub struct ReplayFeed {
    name: String,
    events: Vec<RecordedEvent>,
    cursor: usize,
}

impl ReplayFeed {
    /// Loads a recorded dataset from disk into a deterministic replay feed.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, FeedError> {
        let path_ref = path.as_ref();
        let events = load_recorded_events(path_ref)?;
        Ok(Self {
            name: path_ref.display().to_string(),
            events,
            cursor: 0,
        })
    }

    /// Constructs a replay feed directly from recorded events, sorting stably by `(timestamp_ms, seq)`.
    pub fn from_events(name: impl Into<String>, mut events: Vec<RecordedEvent>) -> Self {
        events.sort_by_key(|e| (e.timestamp_ms, e.seq));
        Self {
            name: name.into(),
            events,
            cursor: 0,
        }
    }

    /// Total number of events in this dataset.
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Returns `true` when the dataset contains no events.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Number of events remaining before EOF.
    pub fn remaining(&self) -> usize {
        self.events.len().saturating_sub(self.cursor)
    }

    /// Rewinds the replay cursor back to the beginning of the dataset.
    pub fn reset(&mut self) {
        self.cursor = 0;
    }

    /// Read-only slice of all chronologically sorted recorded events.
    pub fn events(&self) -> &[RecordedEvent] {
        &self.events
    }
}

#[async_trait]
impl MarketFeed for ReplayFeed {
    fn name(&self) -> &str {
        &self.name
    }

    async fn next_event(&mut self) -> Result<Option<FeedEvent>, FeedError> {
        if let Some(rec) = self.events.get(self.cursor) {
            self.cursor += 1;
            Ok(Some(rec.event.clone()))
        } else {
            Ok(None)
        }
    }
}
