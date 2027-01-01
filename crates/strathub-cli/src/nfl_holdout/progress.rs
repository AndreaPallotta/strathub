//! Read-only diagnostics. An active journal cannot prove replay or closed P&L.
use super::{recording_gap, scan, Evidence, EvidenceResult, Manifest, MAX_IN_GAME_SCORE_AGE_MS};
use crate::{
    scorecard_export::check_recording,
    shadow_bundle::{read_manifest, read_summary, timeline_snapshot},
};
use serde_json::{json, Value};
use std::path::Path;
use strathub_core::Venue;

pub(crate) fn progress(path: &Path, protocol_path: &Path) -> EvidenceResult<String> {
    let manifest = read_manifest(path)?;
    let protocol = check_recording(protocol_path, &manifest)?;
    if read_summary(path)?.is_some() {
        return Err("Recording finalized. Use nfl-holdout-evidence to verify replay.".into());
    }
    let mut partial_tail = false;
    let entries = timeline_snapshot(path, &mut partial_tail)?;
    let now = chrono::Utc::now().timestamp_millis();
    let snapshot = scan(entries, &manifest, &protocol.strategy_id)?;
    let games: Vec<_> = snapshot
        .games
        .values()
        .filter(|game| game.pair.kickoff_ms >= protocol.holdout_start_ms)
        .map(|game| describe(game, &manifest, now))
        .collect();
    let deadline = manifest
        .started_at_ms
        .saturating_add(i64::try_from(manifest.duration_ms).unwrap_or(i64::MAX));
    let status = if now < snapshot.last_received_at_ms {
        "clock_mismatch"
    } else if now >= deadline {
        "past_deadline"
    } else if recording_gap(snapshot.last_received_at_ms, now) {
        "recording_stale"
    } else if snapshot.last_entry == 0 {
        "awaiting_first_entry"
    } else if games.is_empty() {
        "no_holdout_games"
    } else {
        "recent_entries"
    };
    Ok(serde_json::to_string_pretty(&json!({
        "schema_version": 1, "mode": "paper", "report": "nfl_holdout_progress",
        "bundle_run_id": manifest.run_id, "strategy_id": protocol.strategy_id,
        "recorder_revision": manifest.git_revision, "frozen_configuration_matches": true,
        "replay_verified": false, "checked_at_ms": now, "deadline_ms": deadline,
        "recording_status": status, "through_entry": snapshot.last_entry,
        "last_received_at_ms": (snapshot.last_entry > 0).then_some(snapshot.last_received_at_ms),
        "partial_tail_ignored": partial_tail, "games": games,
    }))?)
}

fn describe(game: &Evidence, manifest: &Manifest, now: i64) -> Value {
    let kickoff = game.pair.kickoff_ms;
    let score_age = game.last_score.map(|(_, time)| now.saturating_sub(time));
    let fresh_score = score_age.is_some_and(|age| (0..=MAX_IN_GAME_SCORE_AGE_MS).contains(&age));
    let subscribed = game.continuous_subscription_at_ms;
    let phase = if game.final_score_at_ms.is_some() {
        "final_seen"
    } else if subscribed.is_none() {
        "not_subscribed"
    } else if now < kickoff {
        "pregame"
    } else if game.recording_gaps_before_final > 0 || subscribed.is_some_and(|at| at > kickoff) {
        "incomplete_coverage"
    } else if !fresh_score || game.in_game_score_at_ms.is_none() {
        "awaiting_live_score"
    } else if game.synchronized_quote_samples == 0 {
        "awaiting_synchronized_books"
    } else {
        "synchronized_sample_recorded"
    };
    let book = |venue| {
        let quote = game.latest_yes_books.get(&venue);
        json!({
            "age_ms": quote.map(|time| now.saturating_sub(time.source_at_ms)),
            "fresh_after_delay": quote.is_some_and(|time| time.fresh_at(now, manifest.delay_ms, manifest.max_quote_age_ms)),
        })
    };
    json!({
        "game_id": game.pair.event_key, "kickoff_at_ms": kickoff, "phase": phase,
        "continuous_subscription_at_ms": subscribed,
        "recording_gaps_before_final": game.recording_gaps_before_final,
        "scoreboard": { "status": game.last_score.map(|(status, _)| status), "age_ms": score_age, "fresh": fresh_score },
        "two_sided_yes_books": { "kalshi": book(Venue::Kalshi), "polymarket": book(Venue::Polymarket) },
        "fresh_live_score_updates": game.live_score_updates, "updates_with_play_context": game.play_updates,
        "synchronized_quote_samples": game.synchronized_quote_samples,
        "first_synchronized_quote_at_ms": game.first_synchronized_quote_at_ms,
        "strategy_order_attempts": game.strategy_order_attempts, "strategy_fills": game.strategy_fills,
        "routing_reports_complete": game.routing_reports_complete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shadow_bundle::timeline;
    use std::{fs, io::Write};

    #[test]
    fn snapshot_is_bounded_and_ignores_only_the_unfinished_last_line() -> EvidenceResult<()> {
        let path = std::env::temp_dir().join(format!(
            "strathub-timeline-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&path)?;
        let mut writer = fs::File::create_new(path.join("timeline.jsonl"))?;
        writeln!(
            writer,
            "{}",
            json!({"id":1,"received_at_ms":30,"type":"feed_health"})
        )?;
        write!(writer, "{{\"id\":2,")?;
        let mut tail = false;
        let frozen = timeline_snapshot(&path, &mut tail)?;
        assert!(timeline(&path)?.nth(1).unwrap().is_err());
        writeln!(writer, "\"received_at_ms\":40,\"type\":\"feed_health\"}}")?;
        let entries = frozen.collect::<EvidenceResult<Vec<_>>>()?;
        assert_eq!(entries.len(), 1);
        assert!(tail);
        let mut next_tail = false;
        assert_eq!(
            timeline_snapshot(&path, &mut next_tail)?
                .collect::<EvidenceResult<Vec<_>>>()?
                .len(),
            2
        );
        assert!(!next_tail);
        writeln!(
            writer,
            "{}",
            json!({"id":4,"received_at_ms":50,"type":"feed_health"})
        )?;
        writeln!(writer, "{{")?;
        let mut broken = timeline_snapshot(&path, &mut next_tail)?;
        assert!(broken.nth(2).unwrap().is_err());
        assert!(broken.next().unwrap().is_err());
        drop(broken);
        drop(writer);
        fs::remove_dir_all(path)?;
        Ok(())
    }
}
