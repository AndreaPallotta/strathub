use crate::run_activity::{Activity, ActivitySample};
use crate::shadow_bundle::{
    read_manifest, read_summary, recover_run, timeline, Entry, Event, Manifest,
};
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};
use strathub_feeds::FeedEvent;
mod input_coverage;

pub(crate) const HEARTBEAT_INTERVAL_MS: u64 = 5_000;
// Allow scheduler jitter and a missed heartbeat without declaring a recording gap.
const RECORDING_GAP_MS: i64 = 3 * HEARTBEAT_INTERVAL_MS as i64;

pub(crate) fn recording_gap(last_ms: i64, until_ms: i64) -> bool {
    until_ms.saturating_sub(last_ms) > RECORDING_GAP_MS
}

#[derive(Clone, Copy)]
pub(crate) struct RecordingCoverage {
    started_at_ms: i64,
    deadline_ms: i64,
    last_recorded_at_ms: Option<i64>,
    longest_gap_ms: i64,
    longest_gap_started_at_ms: Option<i64>,
    long_gap_count: u64,
    time_in_long_gaps_ms: i64,
}

#[derive(Serialize)]
pub(crate) struct RecordingReport {
    pub status: &'static str,
    scheduled_deadline_at_ms: i64,
    last_recorded_at_ms: Option<i64>,
    pub longest_gap_ms: i64,
    longest_gap_started_at_ms: Option<i64>,
    pub trailing_gap_ms: i64,
    pub gap_count: u64,
    gap_threshold_ms: i64,
    pub time_in_long_gaps_ms: i64,
    pub scheduled_window_ms: i64,
    pub finalization_delay_ms: i64,
}

impl RecordingReport {
    pub(crate) fn description(&self) -> String {
        use std::fmt::Write;
        let mut note = format!(
            "Scheduled for {:.1} minutes.",
            self.scheduled_window_ms as f64 / 60_000.0
        );
        if self.gap_count > 0 {
            let _ = write!(
                note,
                " Partial recording. {} {} totaling {:.1} minutes. The longest lasted {:.1} minutes.",
                self.gap_count,
                if self.gap_count == 1 { "gap" } else { "gaps" },
                self.time_in_long_gaps_ms as f64 / 60_000.0,
                self.longest_gap_ms as f64 / 60_000.0
            );
        } else if self.status != "covered" {
            note.push_str(" Partial recording.");
        }
        if self.finalization_delay_ms > RECORDING_GAP_MS {
            let _ = write!(
                note,
                " Finalized {:.1} minutes after the deadline.",
                self.finalization_delay_ms as f64 / 60_000.0
            );
        }
        note
    }
}

impl RecordingCoverage {
    pub(crate) fn new(manifest: &Manifest) -> Self {
        Self::window(manifest.started_at_ms, manifest.duration_ms)
    }

    fn window(started_at_ms: i64, duration_ms: u64) -> Self {
        Self {
            started_at_ms,
            deadline_ms: started_at_ms
                .saturating_add(i64::try_from(duration_ms).unwrap_or(i64::MAX)),
            last_recorded_at_ms: None,
            longest_gap_ms: 0,
            longest_gap_started_at_ms: None,
            long_gap_count: 0,
            time_in_long_gaps_ms: 0,
        }
    }

    fn record_interval(&mut self, from: i64, to: i64) {
        let elapsed = to.saturating_sub(from);
        if elapsed > self.longest_gap_ms {
            self.longest_gap_ms = elapsed;
            self.longest_gap_started_at_ms = Some(from);
        }
        if recording_gap(from, to) {
            self.long_gap_count += 1;
            self.time_in_long_gaps_ms = self.time_in_long_gaps_ms.saturating_add(elapsed);
        }
    }

    pub(crate) fn observe(&mut self, now: i64) {
        let previous = self.last_recorded_at_ms.unwrap_or(self.started_at_ms);
        if now < previous || now > self.deadline_ms {
            return;
        }
        self.record_interval(previous, now);
        self.last_recorded_at_ms = Some(now);
    }

    pub(crate) fn report(mut self, finished_at_ms: Option<i64>) -> RecordingReport {
        let last = self.last_recorded_at_ms.unwrap_or(self.started_at_ms);
        let end = finished_at_ms.unwrap_or(last).min(self.deadline_ms);
        self.record_interval(last, end);
        let status = if self.long_gap_count > 0 {
            "recording_gaps"
        } else if self.last_recorded_at_ms.is_none() {
            "no_recorded_observations"
        } else if finished_at_ms.is_none() {
            "not_finalized"
        } else if end < self.deadline_ms {
            "ended_before_deadline"
        } else {
            "covered"
        };
        RecordingReport {
            status,
            scheduled_deadline_at_ms: self.deadline_ms,
            last_recorded_at_ms: self.last_recorded_at_ms,
            longest_gap_ms: self.longest_gap_ms,
            longest_gap_started_at_ms: self.longest_gap_started_at_ms,
            trailing_gap_ms: end.saturating_sub(last).max(0),
            gap_count: self.long_gap_count,
            gap_threshold_ms: RECORDING_GAP_MS,
            time_in_long_gaps_ms: self.time_in_long_gaps_ms,
            scheduled_window_ms: self.deadline_ms.saturating_sub(self.started_at_ms),
            finalization_delay_ms: finished_at_ms
                .unwrap_or(end)
                .saturating_sub(self.deadline_ms)
                .max(0),
        }
    }
}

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
    Ok(serde_json::to_string_pretty(&report(path, |_| {})?)?)
}

pub(crate) fn audit_stopped(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let _lock = crate::shadow_bundle::stopped_recording(path)?;
    Ok(serde_json::to_string_pretty(&audit_entries(
        path,
        true,
        |_| {},
    )?)?)
}

pub(crate) fn report(
    path: &Path,
    observe: impl FnMut(&Entry),
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    audit_entries(path, false, observe)
}

pub(crate) fn audit_entries(
    path: &Path,
    allow_interrupted: bool,
    mut observe: impl FnMut(&Entry),
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let manifest = read_manifest(path)?;
    let summary = read_summary(path)?;
    if summary.is_none() && !allow_interrupted {
        return Err(
            "audit-run requires a final summary. Use --allow-interrupted on a stopped capture."
                .into(),
        );
    }
    let accounting: serde_json::Value = serde_json::from_str(&recover_run(path)?)?;
    let (session_status, end_ms) = match &summary {
        Some(summary) => (summary.status.as_str(), summary.finished_at_ms),
        None => (
            "interrupted",
            accounting["last_received_at_ms"]
                .as_i64()
                .unwrap_or(manifest.started_at_ms),
        ),
    };
    let mut quotes = BTreeMap::<_, (QuoteActivity, std::collections::BTreeSet<_>)>::new();
    let mut routes = BTreeMap::<String, RoutingActivity>::new();
    let mut gaps = BTreeMap::<String, u64>::new();
    let mut settlement_events = 0;
    let mut sportsbook_quota_exhausted = false;
    let mut activity_windows = BTreeMap::<Activity, u64>::new();
    let mut strategy_windows = BTreeMap::<String, BTreeMap<Activity, u64>>::new();
    let mut last_activity = None::<ActivitySample>;
    let mut subscription_changes = 0;
    let mut events_without_routing_reports = 0;
    let mut attempted_orders = 0;
    let deadline_ms = manifest
        .started_at_ms
        .saturating_add(i64::try_from(manifest.duration_ms).unwrap_or(i64::MAX));
    let mut post_deadline_market_events = 0_u64;
    let coverage_end_ms = deadline_ms.min(end_ms);
    let mut coverage = RecordingCoverage::new(&manifest);
    let mut inputs = input_coverage::InputCoverage::new(&manifest);
    for entry in timeline(path)? {
        let entry = entry?;
        observe(&entry);
        if entry.received_at_ms <= coverage_end_ms {
            coverage.observe(entry.received_at_ms);
            inputs.observe(&entry);
        }
        match entry.event {
            Event::Gap { source } => *gaps.entry(source).or_default() += 1,
            Event::Restart => *gaps.entry("process_restart".into()).or_default() += 1,
            Event::MarketsUpdated { .. } => subscription_changes += 1,
            Event::SportsbookQuotaExhausted => sportsbook_quota_exhausted = true,
            Event::Activity { sample } => {
                *activity_windows.entry(sample.status).or_default() += 1;
                for (id, activity) in &sample.strategies {
                    *strategy_windows
                        .entry(id.clone())
                        .or_default()
                        .entry(activity.status)
                        .or_default() += 1;
                }
                last_activity = Some(sample);
            }
            Event::Market {
                event,
                execution_reports,
                ..
            } => {
                if entry.received_at_ms >= deadline_ms {
                    post_deadline_market_events += 1;
                }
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
                .map(|last| end_ms.saturating_sub(last).max(0));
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
    let elapsed_ms = end_ms.saturating_sub(manifest.started_at_ms).max(0);
    let restart_count = gaps.get("process_restart").copied().unwrap_or_default();
    let recording = coverage.report(summary.as_ref().map(|s| s.finished_at_ms));
    let input_coverage = inputs.finish(coverage_end_ms);
    Ok(serde_json::json!({
        "schema_version": 1,
        "run_id": manifest.run_id,
        "git_revision": manifest.git_revision,
        "started_at_ms": manifest.started_at_ms,
        "duration_ms": manifest.duration_ms,
        "session_status": session_status,
        "final_summary_present": summary.is_some(),
        "market_data_coverage": input_coverage,
        "activity": activity,
        "quotes_by_venue": quotes,
        "feed_gap_events_by_source": gaps,
        "routing_by_strategy": routes,
        "events_without_routing_reports": events_without_routing_reports,
        "settlement_events": settlement_events,
        "sportsbook_quota_exhausted": sportsbook_quota_exhausted,
        "subscription_changes": subscription_changes,
        "activity_windows": activity_windows,
        "activity_windows_by_strategy": strategy_windows,
        "last_activity": last_activity,
        "elapsed_ms": elapsed_ms,
        "recording_coverage": recording,
        "restart_count": restart_count,
        "post_deadline_market_events": post_deadline_market_events,
        "completed_48h_with_restart": session_status == "completed"
            && post_deadline_market_events == 0
            && manifest.duration_ms >= 48 * 60 * 60 * 1_000
            && recording.status == "covered"
            && input_coverage["status"] == "covered"
            && accounting["processing_error_recorded"] == false
            && restart_count > 0,
        "reconstructed_account": accounting,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measure_gaps_inside_the_window_separately_from_late_finalization() {
        let mut coverage = RecordingCoverage::window(0, 120_000);
        for time in [5_000, 15_000, 14_000, 85_000, 95_000, 121_000, 300_000] {
            coverage.observe(time);
        }
        let prefix = coverage.report(None);
        assert_eq!(prefix.gap_count, 1);
        assert_eq!(prefix.time_in_long_gaps_ms, 70_000);
        assert_eq!(prefix.trailing_gap_ms, 0);
        let final_report = coverage.report(Some(300_000));
        assert_eq!(final_report.status, "recording_gaps");
        assert_eq!(final_report.gap_count, 2);
        assert_eq!(final_report.longest_gap_started_at_ms, Some(15_000));
        assert_eq!(final_report.longest_gap_ms, 70_000);
        assert_eq!(final_report.time_in_long_gaps_ms, 95_000);
        assert_eq!(final_report.trailing_gap_ms, 25_000);
        assert_eq!(final_report.finalization_delay_ms, 180_000);
        assert_eq!(final_report.last_recorded_at_ms, Some(95_000));
        assert!(final_report.description().contains("2 gaps"));
        assert!(final_report
            .description()
            .contains("3.0 minutes after the deadline"));
    }

    #[test]
    fn an_early_stop_does_not_invent_gaps_after_the_operator_stopped() {
        let mut coverage = RecordingCoverage::window(0, 60_000);
        coverage.observe(RECORDING_GAP_MS);
        let early = coverage.report(Some(2 * RECORDING_GAP_MS));
        assert_eq!(early.status, "ended_before_deadline");
        assert_eq!(early.gap_count, 0);
        assert!(early.description().contains("Partial recording"));
        coverage.observe(30_000);
        coverage.observe(45_000);
        let late = coverage.report(Some(120_000));
        assert_eq!(late.status, "covered");
        assert_eq!(late.gap_count, 0);
        assert_eq!(late.finalization_delay_ms, 60_000);
    }
}
