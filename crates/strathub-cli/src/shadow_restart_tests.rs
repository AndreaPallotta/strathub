use super::*;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use strathub_core::{OrderBook, Outcome, Price, PriceLevel, Venue};

const START: i64 = 1_000_000;
const CHILD_DIRECTORY: &str = "STRATHUB_RESTART_FIXTURE_DIRECTORY";

fn manual_manifest() -> Manifest {
    Manifest {
        schema_version: SCHEMA_VERSION,
        run_id: String::new(),
        engine_version: strathub_core::VERSION.to_string(),
        git_revision: None,
        started_at_ms: START,
        duration_ms: 60_000,
        initial_cash_usd: 10_000.0,
        max_exposure_usd: 5_000.0,
        max_drawdown_pct: 0.25,
        risk_limits: None,
        delay_ms: 250,
        shared_execution_depth: true,
        max_quote_age_ms: 5_000,
        slippage_bps: 50.0,
        kalshi_poll_interval_ms: 1_000,
        polymarket_depth_sample_ms: None,
        sportsbook_prior: false,
        markets: Markets::Manual {
            kalshi: "kalshi".into(),
            polymarket: "poly".into(),
            yes_token: "yes".into(),
            no_token: "no".into(),
        },
    }
}

#[test]
fn same_filename_and_start_time_have_distinct_durable_run_ids() -> BundleResult<()> {
    let root = std::env::temp_dir().join(format!(
        "strathub-identities-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let create = |name: &str| -> BundleResult<_> {
        let mut manifest = manual_manifest();
        let writer =
            BundleWriter::create(&root.join(name).join("capture.ndjson.gz"), &mut manifest)?;
        Ok((writer.path.clone(), manifest.run_id))
    };
    let (first, one) = create("one")?;
    let (second, two) = create("two")?;
    assert_ne!(one, two);
    assert_eq!(read_manifest(&second)?.run_id, two);
    let moved = root.join("moved.bundle");
    fs::rename(first, &moved)?;
    assert_eq!(read_manifest(&moved)?.run_id, one);
    let mut pinned = read_manifest(&moved)?;
    pinned.git_revision = Some("different-from-the-running-binary".to_owned());
    fs::write(moved.join("manifest.json"), serde_json::to_vec(&pinned)?)?;
    assert!(matches!(
        BundleWriter::resume(&moved),
        Err(error) if error.to_string().contains("matching StratHub build")
    ));
    fs::remove_dir_all(root)?;
    Ok(())
}

fn record_quote(
    writer: &mut BundleWriter,
    engine: &EngineHandle,
    venue: Venue,
    time: i64,
) -> BundleResult<u64> {
    let (market, bid, ask) = match venue {
        Venue::Kalshi => ("kalshi", 0.20, 0.22),
        Venue::Polymarket => ("poly", 0.70, 0.72),
    };
    let event = FeedEvent::OrderBookSnapshot(OrderBook::new(
        venue,
        market,
        Outcome::Yes,
        time,
        vec![PriceLevel::new(Price::new(bid)?, 20.0)?],
        vec![PriceLevel::new(Price::new(ask)?, 20.0)?],
    )?);
    let result = apply_market(engine, event.clone(), time);
    let fills = result.fills.len() as u64;
    writer.append(
        time,
        Event::Market {
            source_at_ms: time,
            event,
            fills: result.fills,
            execution_reports: Some(result.execution_reports),
            pnl_usd: engine.total_pnl_usd(),
            processing_error: result.error,
        },
    )?;
    Ok(fills)
}

#[test]
fn replay_never_matches_a_cross_venue_entry_against_a_disconnected_book() -> BundleResult<()> {
    let root = std::env::temp_dir().join(format!(
        "strathub-disconnect-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let mut manifest = manual_manifest();
    let engine = manifest.engine()?;
    let mut writer = BundleWriter::create(&root.join("paper.ndjson.gz"), &mut manifest)?;
    assert_eq!(
        record_quote(&mut writer, &engine, Venue::Polymarket, START + 10)?,
        0
    );
    writer.append(
        START + 11,
        Event::Gap {
            source: POLYMARKET_RESET.into(),
        },
    )?;
    engine.invalidate_shadow_venue(Venue::Polymarket, START + 11);
    assert_eq!(
        record_quote(&mut writer, &engine, Venue::Kalshi, START + 20)?,
        0
    );
    let fills = record_quote(&mut writer, &engine, Venue::Polymarket, START + 30)?;
    assert!(fills > 0);
    engine.finish_shadow_session_at("completed", START + 60_000);
    let path = writer.finish(Summary::from_engine(&engine, false, 0, fills)?)?;
    let result: serde_json::Value = serde_json::from_str(&replay(&path)?)?;
    assert_eq!(result["verified"], true);
    let journal = path.join("timeline.jsonl");
    let without_reset = fs::read_to_string(&journal)?.replace(POLYMARKET_RESET, "legacy_gap");
    fs::write(&journal, without_reset)?;
    assert!(replay(&path).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

fn write_open_paper_positions_then_wait(directory: &Path) -> BundleResult<()> {
    let mut manifest = manual_manifest();
    let engine = manifest.engine()?;
    let mut writer = BundleWriter::create(&directory.join("paper.ndjson.gz"), &mut manifest)?;
    let mut fills = record_quote(&mut writer, &engine, Venue::Kalshi, START + 10)?;
    fills += record_quote(&mut writer, &engine, Venue::Polymarket, START + 20)?;
    assert!(fills > 0);
    let control = ShadowControl::ObserveOnly {
        id: "mean_reversion_mm".into(),
        observe_only: true,
    };
    writer.append(
        START + 30,
        Event::Control {
            control: control.clone(),
        },
    )?;
    writer.flush()?;
    engine.apply_shadow_control(control, START + 30)?;
    fs::write(directory.join("ready.tmp"), fills.to_string())?;
    fs::rename(directory.join("ready.tmp"), directory.join("ready"))?;
    loop {
        thread::park();
    }
}

#[test]
fn interrupted_process_resumes_without_reapplying_fills_or_clearing_holds() -> BundleResult<()> {
    if let Some(directory) = std::env::var_os(CHILD_DIRECTORY) {
        return write_open_paper_positions_then_wait(Path::new(&directory));
    }
    let directory = std::env::temp_dir().join(format!(
        "strathub-restart-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    fs::create_dir(&directory)?;
    let path = directory.join("paper.ndjson.gz.bundle");
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "shadow_bundle::restart_tests::interrupted_process_resumes_without_reapplying_fills_or_clearing_holds",
        ])
        .env(CHILD_DIRECTORY, &directory)
        .stdout(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let ready = directory.join("ready");
    while !ready.is_file() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let blocked_while_running = ready.is_file()
        && matches!(
            BundleWriter::resume(&path), Err(error) if error.to_string().contains("already open for writing")
        );
    child.kill()?;
    child.wait()?;
    assert!(
        blocked_while_running,
        "fixture did not reach the live writer lock"
    );

    let original_id = read_manifest(&path)?.run_id;
    let (mut writer, manifest, engine, fills) = BundleWriter::resume(&path)?;
    assert_eq!(manifest.run_id, original_id);
    assert_eq!(fills, fs::read_to_string(ready)?.parse::<u64>()?);
    assert_eq!(manifest.started_at_ms, START);
    assert_eq!(engine.snapshot().events_processed, 2);
    assert!(engine
        .snapshot()
        .positions
        .iter()
        .any(|position| position.quantity > 0.0));
    let held = engine
        .strategies()
        .into_iter()
        .find(|strategy| strategy.id == "mean_reversion_mm")
        .unwrap();
    assert!(held.enabled);
    assert_eq!(held.routing_hold.unwrap().since_ms, START + 30);

    let restart = START + 500;
    assert!(writer.record_restart(START + 5).is_err());
    writer.record_restart(restart)?;
    engine.prepare_shadow_restart(restart);
    let snapshot = engine.snapshot();
    assert!(snapshot.shadow_session.unwrap().restart_warmup);
    assert_eq!(
        record_quote(&mut writer, &engine, Venue::Polymarket, START + 100)?,
        0
    );
    assert_eq!(
        record_quote(&mut writer, &engine, Venue::Kalshi, restart + 10)?,
        0
    );
    assert!(engine.snapshot().shadow_session.unwrap().restart_warmup);
    let new_fills = record_quote(&mut writer, &engine, Venue::Polymarket, restart + 20)?;
    assert!(new_fills > 0);
    assert!(!engine.snapshot().shadow_session.unwrap().restart_warmup);

    engine.finish_shadow_session_at("completed", restart + 30);
    writer.finish(Summary::from_engine(&engine, false, 0, fills + new_fills)?)?;
    let verified: serde_json::Value = serde_json::from_str(&replay(&path)?)?;
    assert_eq!(verified["summary"]["fills"], fills + new_fills);
    assert!(BundleWriter::resume(&path).is_err());
    fs::remove_dir_all(directory)?;
    Ok(())
}
