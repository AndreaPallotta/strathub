use crate::{FeedError, FeedEvent, MarketFeed};
use async_trait::async_trait;

/// Merges the next events from two independent venue feeds into one engine stream.
///
/// The feed does not invent a price when one venue is quiet: it forwards each
/// venue event as it arrives so the engine can keep per-market books current.
pub struct PairedMarketFeed {
    kalshi: Option<Box<dyn MarketFeed>>,
    polymarket: Option<Box<dyn MarketFeed>>,
    kalshi_errors: u32,
    polymarket_errors: u32,
}

impl PairedMarketFeed {
    pub fn new(kalshi: impl MarketFeed + 'static, polymarket: impl MarketFeed + 'static) -> Self {
        Self {
            kalshi: Some(Box::new(kalshi)),
            polymarket: Some(Box::new(polymarket)),
            kalshi_errors: 0,
            polymarket_errors: 0,
        }
    }
}

#[async_trait]
impl MarketFeed for PairedMarketFeed {
    fn name(&self) -> &str {
        "paired_live"
    }

    async fn next_event(&mut self) -> Result<Option<FeedEvent>, FeedError> {
        loop {
            if self.kalshi.is_none() && self.polymarket.is_none() {
                return Ok(None);
            }
            let (is_kalshi, result) = match (&mut self.kalshi, &mut self.polymarket) {
                (Some(kalshi), Some(polymarket)) => tokio::select! {
                    event = kalshi.next_event() => (true, event),
                    event = polymarket.next_event() => (false, event),
                },
                (Some(kalshi), None) => (true, kalshi.next_event().await),
                (None, Some(polymarket)) => (false, polymarket.next_event().await),
                (None, None) => return Ok(None),
            };
            match result {
                Ok(Some(event)) => {
                    if is_kalshi {
                        self.kalshi_errors = 0;
                    } else {
                        self.polymarket_errors = 0;
                    }
                    return Ok(Some(event));
                }
                Ok(None) => {
                    if is_kalshi {
                        self.kalshi = None;
                    } else {
                        self.polymarket = None;
                    }
                }
                Err(_error) => {
                    let failures = if is_kalshi {
                        self.kalshi_errors = self.kalshi_errors.saturating_add(1);
                        self.kalshi_errors
                    } else {
                        self.polymarket_errors = self.polymarket_errors.saturating_add(1);
                        self.polymarket_errors
                    };
                    let delay_ms = 500u64
                        .saturating_mul(2u64.saturating_pow(failures.saturating_sub(1).min(5)))
                        .min(15_000);
                    let venue = if is_kalshi { "Kalshi" } else { "Polymarket" };
                    eprintln!("{venue} live feed error; retrying in {delay_ms}ms");
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
            }
        }
    }
}
