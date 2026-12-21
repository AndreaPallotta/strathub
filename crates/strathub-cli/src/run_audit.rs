use crate::shadow_bundle::{read_manifest, read_summary, recover_run, timeline, Event};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};
use strathub_feeds::FeedEvent;

#[derive(Default, Serialize)]
struct QuoteActivity {
    quotes: u64,
    instruments: usize,
    last_received_at_ms: Option<i64>,
    age_at_end_ms: Option<i64>,
}

#[derive(Default, Serialize)]
struct RoutingActivity {
    attempts: u64,
    outcomes: BTreeMap<String, u64>,
}

pub(crate) fn audit(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?.ok_or("audit-run requires a completed bundle")?;
    let accounting: serde_json::Value = serde_json::from_str(&recover_run(path)?)?;
    let mut quotes = BTreeMap::<_, (QuoteActivity, std::collections::BTreeSet<_>)>::new();
    let mut routes = BTreeMap::<String, RoutingActivity>::new();
    let mut gaps = BTreeMap::<String, u64>::new();
    let mut settlement_events = 0;
    let mut events_without_routing_reports = 0;
    let mut attempted_orders = 0;
    for entry in timeline(path)? {
        let entry = entry?;
        match entry.event {
            Event::Gap { source } => *gaps.entry(source).or_default() += 1,
            Event::Restart => *gaps.entry("process_restart".into()).or_default() += 1,
            Event::Market {
                event,
                execution_reports,
                ..
            } => {
                match event {
                    FeedEvent::OrderBookSnapshot(book) => {
                        let (activity, instruments) = quotes.entry(book.venue).or_default();
                        activity.quotes += 1;
                        instruments.insert((book.market_id, book.outcome));
                        activity.last_received_at_ms = Some(entry.received_at_ms);
                    }
                    FeedEvent::Settlement(_) => settlement_events += 1,
                    FeedEvent::TradeTick(_) => {}
                }
                match execution_reports {
                    Some(reports) => {
                        attempted_orders += reports.len() as u64;
                        for report in reports {
                            let activity = routes.entry(report.strategy_id).or_default();
                            activity.attempts += 1;
                            *activity.outcomes.entry(report.status).or_default() += 1;
                        }
                    }
                    None => events_without_routing_reports += 1,
                }
            }
            _ => {}
        }
    }
    let quotes: BTreeMap<_, _> = quotes
        .into_iter()
        .map(|(venue, (mut activity, instruments))| {
            activity.instruments = instruments.len();
            activity.age_at_end_ms = activity
                .last_received_at_ms
                .map(|last| summary.finished_at_ms.saturating_sub(last).max(0));
            (venue, activity)
        })
        .collect();
    let venue_quotes_current = quotes.len() == 2
        && quotes.values().all(|activity| {
            activity
                .age_at_end_ms
                .is_some_and(|age| age as u64 <= manifest.max_quote_age_ms)
        });
    let activity = if attempted_orders > 0 {
        "order_attempts_recorded"
    } else if events_without_routing_reports > 0 {
        "routing_reports_unavailable"
    } else if quotes.is_empty() {
        "no_quotes"
    } else if !gaps.is_empty() || !venue_quotes_current {
        "no_order_attempts_with_feed_gap_or_old_quotes"
    } else {
        "quotes_received_no_order_attempts"
    };
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "session_status": summary.status,
        "activity": activity,
        "quotes_by_venue": quotes,
        "feed_gap_events_by_source": gaps,
        "routing_by_strategy": routes,
        "events_without_routing_reports": events_without_routing_reports,
        "settlement_events": settlement_events,
        "reconstructed_account": accounting,
    }))?)
}
