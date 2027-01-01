//! Bound paper feed traffic without delaying top price changes or reductions
//! in displayed top size. The unsampled recorder uses an interval of zero.
use super::{FeedEvent, OrderBook, Outcome, PriceLevel};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct Samples {
    interval: Duration,
    slots: BTreeMap<(String, Outcome), Slot>,
}

struct Slot {
    bid: Option<PriceLevel>,
    ask: Option<PriceLevel>,
    due: Instant,
    pending: Option<OrderBook>,
}

fn urgent(last: Option<PriceLevel>, new: Option<PriceLevel>) -> bool {
    match (last, new) {
        (Some(last), Some(new)) => last.price != new.price || new.size < last.size,
        _ => last != new,
    }
}

impl Slot {
    fn published(book: &OrderBook, due: Instant) -> Self {
        Self {
            bid: book.best_bid().copied(),
            ask: book.best_ask().copied(),
            due,
            pending: None,
        }
    }
}

impl Samples {
    pub(super) fn new(interval: Duration) -> Self {
        Self {
            interval,
            ..Self::default()
        }
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
    }

    pub(super) fn observe(&mut self, event: FeedEvent, now: Instant) -> Option<FeedEvent> {
        if self.interval.is_zero() {
            return Some(event);
        }
        let FeedEvent::OrderBookSnapshot(book) = event else {
            return Some(event);
        };
        let key = (book.market_id.clone(), book.outcome);
        if let Some(slot) = self.slots.get_mut(&key) {
            if now < slot.due
                && !urgent(slot.bid, book.best_bid().copied())
                && !urgent(slot.ask, book.best_ask().copied())
            {
                slot.pending = Some(book);
                return None;
            }
        }
        self.slots
            .insert(key, Slot::published(&book, now + self.interval));
        Some(FeedEvent::OrderBookSnapshot(book))
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.slots
            .values()
            .filter(|slot| slot.pending.is_some())
            .map(|slot| slot.due)
            .min()
    }

    pub(super) fn take_due(&mut self, now: Instant) -> Option<FeedEvent> {
        let slot = self
            .slots
            .values_mut()
            .filter(|slot| slot.pending.is_some() && slot.due <= now)
            .min_by_key(|slot| slot.due)?;
        let book = slot.pending.take()?;
        *slot = Slot::published(&book, now + self.interval);
        Some(FeedEvent::OrderBookSnapshot(book))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Price, Venue};

    fn book(time: i64, price: f64, size: f64, side: Outcome) -> FeedEvent {
        let level = |p| PriceLevel::new(Price::new(p).unwrap(), size).unwrap();
        FeedEvent::OrderBookSnapshot(
            OrderBook::new(
                Venue::Polymarket,
                "test",
                side,
                time,
                vec![level(price)],
                vec![level(0.72)],
            )
            .unwrap(),
        )
    }

    #[test]
    fn emits_the_latest_depth_without_inventing_a_new_quote_time() {
        let interval = Duration::from_millis(250);
        let start = Instant::now();
        let mut samples = Samples::new(interval);
        let publish = |ms| book(ms, 0.5, ms as f64, Outcome::Yes);
        assert!(samples.observe(publish(10), start).is_some());
        assert!(samples.observe(publish(11), start).is_none());
        assert!(samples.observe(publish(20), start).is_none());
        assert!(samples
            .observe(book(21, 0.5, 4.0, Outcome::No), start)
            .is_some());
        assert_eq!(samples.deadline(), Some(start + interval));
        assert!(samples
            .take_due(start + Duration::from_millis(249))
            .is_none());
        assert_eq!(samples.take_due(start + interval), Some(publish(20)));
        assert_eq!(samples.deadline(), None);
        assert_eq!(samples.take_due(start + interval * 2), None);
    }

    #[test]
    fn withdrawals_price_moves_and_disconnects_supersede_pending_depth() {
        let mut samples = Samples::new(Duration::from_millis(250));
        let now = Instant::now();
        for (time, price, size, immediate) in [
            (1, 0.50, 5.0, true),
            (2, 0.50, 10.0, false),
            (3, 0.50, 3.0, true),
            (4, 0.50, 6.0, false),
            (5, 0.52, 7.0, true),
            (6, 0.52, 8.0, false),
        ] {
            let out = samples.observe(book(time, price, size, Outcome::Yes), now);
            assert_eq!(out.is_some(), immediate);
            assert_eq!(samples.deadline().is_none(), immediate);
        }
        samples.clear();
        assert!(samples.take_due(now + Duration::from_secs(1)).is_none());
        assert!(samples
            .observe(book(7, 0.52, 8.0, Outcome::Yes), now)
            .is_some());
    }
}
