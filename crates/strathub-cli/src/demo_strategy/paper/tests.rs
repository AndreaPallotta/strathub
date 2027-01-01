use super::*;
use strathub_core::PriceLevel;

const TICKER: &str = "KXNCAAMBGAME-27JAN01TEST-HOME";

fn pair() -> SportsMarketPair {
    serde_json::from_value(json!({
        "sport":"ncaa_basketball","event_key":"espn-1","kickoff_ms":1000,
        "home_team":"HOME","away_team":"AWAY","kalshi_market_id":TICKER,
        "kalshi_yes_team":"HOME"
    }))
    .unwrap()
}

fn book(bid: u8, ask: u8, at: i64) -> OrderBook {
    let level = |price| PriceLevel::new(Price::from_cents(price).unwrap(), 2.0).unwrap();
    OrderBook::new(
        Venue::Kalshi,
        TICKER,
        Outcome::Yes,
        at,
        vec![level(bid)],
        vec![level(ask)],
    )
    .unwrap()
}

fn signal(cap: Option<u8>) -> Trial {
    let mut trial = Trial::new(&pair(), 0, cap).unwrap();
    trial.observe(&book(54, 56, 100), 150, 1, 2);
    // A quote requested too soon after receipt must not change the prior.
    trial.observe(&book(2, 5, 1100), 1149, 2, 2);
    trial.observe(&book(45, 47, 1150), 1200, 3, 2);
    assert_eq!(trial.samples, 2);
    let forecast = trial.first_forecast.as_ref().unwrap();
    assert!((forecast.prior_ema - 0.55).abs() < 1e-9);
    assert!((forecast.midpoint - 0.46).abs() < 1e-9);
    trial
}

#[test]
fn recheck_requires_the_first_independent_supported_quote() {
    let mut trial = signal(Some(45));
    assert_eq!(trial.signal.as_ref().unwrap().bid_cents, 45);
    trial.observe(&book(45, 47, 1200), 1300, 4, 2);
    assert_eq!(trial.status(), "missing_recheck");
    trial.observe(&book(44, 47, 1300), 1320, 5, 2);
    trial.observe(&book(48, 49, 1400), 1450, 6, 2);
    assert_eq!(trial.status(), "book_no_longer_supports_bid");
    assert_eq!(trial.signal.as_ref().unwrap().recheck_entry, Some(5));
    trial
        .resolve(Outcome::Yes, "recorded_settlement", 3000)
        .unwrap();
    assert_eq!(trial.if_fully_filled_net_cents, None);
    let capped = signal(Some(44));
    assert!(capped.signal.is_none());
    assert_eq!(capped.status(), "no_eligible_bid");
    assert_eq!(capped.decisions["passive demo bid exceeds approved cap"], 1);
}

#[test]
fn recheck_rejects_stale_future_and_expired_observations() {
    for (at, now, why) in [
        (2000, 7001, "invalid_recheck_time"),
        (2001, 2000, "invalid_recheck_time"),
        (16000, 16151, "signal_expired"),
    ] {
        let mut trial = signal(None);
        trial.observe(&book(45, 47, at), now, 4, 2);
        assert_eq!(trial.status(), why);
    }
}

#[test]
fn results_only_price_a_conditional_fill_and_never_change_the_signal() {
    for (result, expected) in [(Outcome::Yes, 54), (Outcome::No, -46)] {
        let mut trial = signal(None);
        trial.observe(&book(46, 47, 2000), 2100, 4, 2);
        assert_eq!(trial.status(), "quote_recheck_passed");
        assert_eq!(trial.if_fully_filled_net_cents, None);
        trial.resolve(result, "public_after_capture", 3000).unwrap();
        assert_eq!(trial.if_fully_filled_net_cents, Some(expected));
        assert_eq!(trial.signal.as_ref().unwrap().bid_cents, 45);
        assert_eq!(trial.result_source, Some("public_after_capture"));
        let mut slate = Slate::default();
        slate.games.insert(TICKER.into(), trial);
        let report = slate.report();
        assert_eq!(report["calibration"]["games"], 1);
        let outcome = f64::from(result == Outcome::Yes);
        assert!(
            (report["calibration"]["prior_ema_brier"].as_f64().unwrap() - (0.55 - outcome).powi(2))
                .abs()
                < 1e-9
        );
        assert!(report["games"][0].get("evaluation").is_none());
    }
    let mut trial = signal(None);
    assert!(trial
        .resolve(Outcome::No, "recorded_settlement", 1200)
        .is_err());
    trial
        .resolve(Outcome::Yes, "recorded_settlement", 2000)
        .unwrap();
    assert!(trial
        .resolve(Outcome::No, "recorded_settlement", 2010)
        .is_err());
}

#[test]
fn retrospective_results_leave_unfinished_observations_incomplete() {
    let mut trial = signal(None);
    trial
        .resolve(Outcome::Yes, "public_after_capture", 4_000)
        .unwrap();
    assert_eq!(trial.status(), "missing_recheck");
    assert_eq!(trial.if_fully_filled_net_cents, None);
    let mut trial = Trial::new(&pair(), 0, None).unwrap();
    trial
        .resolve(Outcome::No, "public_after_capture", 4_000)
        .unwrap();
    assert_eq!(trial.status(), "insufficient_samples");
    let mut other = pair();
    other.kalshi_market_id = "KXNCAAMBGAME-27JAN01TEST-AWAY".into();
    assert!(Slate::default()
        .subscriptions(&[pair(), other], 0, None)
        .is_err());
}

#[test]
fn gaps_substitutions_and_restarts_never_create_a_second_attempt() {
    for reason in ["restart", "recording_gap", "feed_gap"] {
        let mut slate = Slate::default();
        slate.subscriptions(&[pair()], 0, None).unwrap();
        slate.interrupt(reason);
        slate.subscriptions(&[], 2100, None).unwrap();
        let mut opposite = pair();
        opposite.kalshi_market_id = "KXNCAAMBGAME-27JAN01TEST-AWAY".into();
        opposite.kalshi_yes_team = "AWAY".into();
        slate.subscriptions(&[opposite], 2200, None).unwrap();
        slate.subscriptions(&[pair()], 2300, None).unwrap();
        assert_eq!(slate.games.len(), 1);
        assert_eq!(slate.games[TICKER].status(), reason);
        assert!(slate.report()["calibration"]["prior_ema_brier"].is_null());
        let mut changed = pair();
        changed.kalshi_yes_team = "AWAY".into();
        assert!(slate.subscriptions(&[changed], 2400, None).is_err());
    }
}
