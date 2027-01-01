use crate::{demo_checkpoint::write_new_json, demo_smoke};
pub(crate) mod paper;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};
use strathub_core::{
    AccountLedger, FeeSchedule, MeanReversionMmStrategy, OrderBook, OrderIntent, OrderSide,
    Outcome, Price, Strategy, StrategyContext, StrategyParams, Venue,
};
use strathub_feeds::{
    kalshi_demo::{DemoMarketIdentity, KalshiDemoMarketData},
    Sport,
};

const STRATEGY: &str = "mean_reversion_mm";
const MAX_QUOTE_AGE_MS: i64 = 5_000;
const PASSIVE_JOURNAL_VERSION: u32 = 2;
const REVISION: Option<&str> = match option_env!("STRATHUB_GIT_REVISION") {
    Some(revision) => Some(revision),
    None => option_env!("GITHUB_SHA"),
};

fn candidate(revision: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "strategy_id": STRATEGY,
        "model_version": revision,
        "venue": "kalshi",
        "execution_profile": "post_only_yes_one_contract_v1",
    })
}

#[derive(Serialize, Deserialize)]
struct Journal {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_version: Option<String>,
    session_id: String,
    strategy: String,
    league: Sport,
    ticker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    market: Option<DemoMarketIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_bid_cents: Option<u8>,
    samples: Vec<Sample>,
}

#[derive(Serialize, Deserialize)]
struct Sample {
    received_at_ms: i64,
    book: OrderBook,
    decision: Decision,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Decision {
    signal_id: String,
    intent: Option<OrderIntent>,
    bid_cents: Option<u8>,
    reason: String,
}

struct Evaluation {
    version: u32,
    strategy: MeanReversionMmStrategy,
    ledger: AccountLedger,
    max_bid_cents: Option<u8>,
}

impl Evaluation {
    fn new(version: u32, max_bid_cents: Option<u8>) -> Result<Self, String> {
        if max_bid_cents.is_some_and(|cap| !(1..=99).contains(&cap)) {
            return Err("Demo approval cap must be between 1 and 99 cents".into());
        }
        let params = StrategyParams::new().with_param("order_size", 1.0);
        Ok(Self {
            version,
            strategy: MeanReversionMmStrategy::new(STRATEGY, params)
                .map_err(|error| error.to_string())?,
            // This runner only handles one entry from a flat account. All
            // actual balance, position and loss checks are in the demo router.
            ledger: AccountLedger::new(100.0, 1.0).map_err(|error| error.to_string())?,
            max_bid_cents,
        })
    }

    fn check_book(book: &OrderBook, ticker: &str, now: i64) -> Result<(), &'static str> {
        if book.venue != Venue::Kalshi || book.outcome != Outcome::Yes || book.market_id != ticker {
            return Err("demo book identity does not match the selected YES contract");
        }
        if !(0..=MAX_QUOTE_AGE_MS).contains(&now.saturating_sub(book.timestamp_ms)) {
            return Err("demo book is stale or future-dated");
        }
        let (Some(bid), Some(ask)) = (book.best_bid(), book.best_ask()) else {
            return Err("demo book has no two-sided quote");
        };
        if bid.price.value() >= ask.price.value() || bid.size < 1.0 || ask.size < 1.0 {
            return Err("demo quote is crossed or has less than one contract of depth");
        }
        Ok(())
    }

    fn evaluate(
        &mut self,
        book: &OrderBook,
        ticker: &str,
        now: i64,
        signal_id: String,
    ) -> Decision {
        let reject = |reason: &str| Decision {
            signal_id: signal_id.clone(),
            intent: None,
            bid_cents: None,
            reason: reason.into(),
        };
        if let Err(reason) = Self::check_book(book, ticker, now) {
            return reject(reason);
        }
        let bid = book.best_bid().expect("validated two-sided book");
        let context = StrategyContext {
            ledger: &self.ledger,
            now_ms: now,
            kill_switch_triggered: false,
            fee_kalshi: FeeSchedule::kalshi_default(),
            fee_polymarket: FeeSchedule::polymarket_default(),
        };
        let passive_cents = (bid.price.value() * 100.0 + 1e-8).floor() as u8;
        let intents = if self.version == 1 {
            self.strategy.on_tick(&context, book)
        } else {
            if !(1..=99).contains(&passive_cents) {
                return reject("invalid passive YES price");
            }
            let limit = Price::from_cents(passive_cents).expect("validated whole-cent price");
            self.strategy.on_passive_entry_tick(&context, book, limit)
        };
        let Some(intent) = intents.into_iter().next() else {
            return reject("strategy produced no signal");
        };
        let supported = intent.strategy_id == STRATEGY
            && intent.venue == Venue::Kalshi
            && intent.market_id == ticker
            && intent.outcome == Outcome::Yes
            && intent.side == OrderSide::Buy
            && intent.quantity == 1.0
            && (1..=99).contains(&passive_cents)
            && intent
                .limit_price
                .is_some_and(|limit| f64::from(passive_cents) / 100.0 <= limit.value());
        let above_cap = self.max_bid_cents.is_some_and(|cap| passive_cents > cap);
        let (bid_cents, reason) = match (supported, above_cap) {
            (false, _) => (None, "unsupported demo intent"),
            (true, true) => (None, "passive demo bid exceeds approved cap"),
            (true, false) => (Some(passive_cents), "eligible passive demo bid"),
        };
        Decision {
            signal_id,
            intent: Some(intent),
            bid_cents,
            reason: reason.into(),
        }
    }
}

fn league_for(ticker: &str) -> Result<Sport, String> {
    let valid = !ticker.is_empty()
        && ticker.len() <= 40
        && ticker
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'-');
    if valid {
        if let Some((series, _)) = ticker.split_once('-') {
            if let Some(league) = Sport::ALL
                .into_iter()
                .find(|league| league.kalshi_game_series() == series)
            {
                return Ok(league);
            }
        }
    }
    Err("Use an exact Kalshi demo sports game ticker from a supported winner series".into())
}

pub(crate) async fn run(
    ticker: &str,
    path: &Path,
    count: u16,
    max_bid_cents: Option<u8>,
) -> Result<String, String> {
    let league = league_for(ticker)?;
    let mut evaluator = Evaluation::new(PASSIVE_JOURNAL_VERSION, max_bid_cents)?;
    if path.try_exists().map_err(|error| error.to_string())? {
        return Err("Demo signal journal already exists. Use replay to inspect it.".into());
    }
    let market_data = KalshiDemoMarketData::new().map_err(|err| err.to_string())?;
    let market = market_data
        .market(ticker)
        .await
        .map_err(|err| err.to_string())?;
    if max_bid_cents.is_some() {
        let account = demo_smoke::client_from_env()?
            .check_account()
            .await
            .map_err(|error| error.to_string())?;
        if account.resting_orders != 0 || account.occupied_markets != 0 {
            return Err(
                "The demo strategy runner requires a flat account without resting orders".into(),
            );
        }
    }
    let session_id = format!(
        "mm-{}-{}",
        Utc::now()
            .timestamp_nanos_opt()
            .ok_or("invalid system clock")?,
        std::process::id()
    );
    let mut journal = Journal {
        version: PASSIVE_JOURNAL_VERSION,
        model_version: REVISION.map(str::to_owned),
        session_id,
        strategy: STRATEGY.into(),
        league,
        ticker: ticker.into(),
        market: Some(market),
        max_bid_cents,
        samples: Vec::with_capacity(usize::from(count)),
    };
    let mut failure = None;
    for index in 0..count {
        let book = match market_data.orderbook(ticker).await {
            Ok(book) => book,
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        };
        let received_at_ms = Utc::now().timestamp_millis();
        let id = format!("{}-{index}", journal.session_id);
        let decision = evaluator.evaluate(&book, ticker, received_at_ms, id);
        let eligible = decision.bid_cents.is_some();
        journal.samples.push(Sample {
            received_at_ms,
            book,
            decision,
        });
        if eligible {
            break;
        }
        if index + 1 < count {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    write_new_json(path, &journal).map_err(|error| error.to_string())?;
    if let Some(error) = failure {
        return Err(format!(
            "{error}. Demo quote collection stopped. Review {}.",
            path.display()
        ));
    }
    if let Some(sample) = journal.samples.last() {
        if let Some(bid) = sample
            .decision
            .bid_cents
            .filter(|_| max_bid_cents.is_some())
        {
            let current = market_data
                .market(ticker)
                .await
                .map_err(|err| err.to_string())?;
            if journal.market.as_ref().is_none_or(|market| {
                market.rules_primary != current.rules_primary
                    || market.yes_sub_title != current.yes_sub_title
            }) {
                return Err("Demo winner market rules changed since observation".into());
            }
            let observed = DateTime::from_timestamp_millis(sample.book.timestamp_ms)
                .ok_or("invalid demo quote timestamp")?;
            return demo_smoke::route_strategy(&sample.decision.signal_id, ticker, bid, observed)
                .await;
        }
    }
    summary(&journal)
}

fn summary(journal: &Journal) -> Result<String, String> {
    serde_json::to_string_pretty(&serde_json::json!({
        "environment": "kalshi_demo", "strategy": journal.strategy, "league": journal.league,
        "market": journal.market,
        "max_bid_cents": journal.max_bid_cents,
        "ticker": journal.ticker, "samples": journal.samples.len(),
        "last_decision": journal.samples.last().map(|sample| &sample.decision)
    }))
    .map_err(|error| error.to_string())
}

pub(crate) fn replay(path: &Path) -> Result<String, String> {
    summary(&verified_journal(path)?)
}

fn verified_journal(path: &Path) -> Result<Journal, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let journal: Journal = serde_json::from_reader(file).map_err(|error| error.to_string())?;
    if !matches!(journal.version, 1 | PASSIVE_JOURNAL_VERSION)
        || journal.strategy != STRATEGY
        || league_for(&journal.ticker)? != journal.league
    {
        return Err("Unsupported demo strategy journal or market identity".into());
    }
    if journal
        .market
        .as_ref()
        .is_some_and(|market| !market.is_open_winner(&journal.ticker))
    {
        return Err("Demo journal market identity does not match the recorded winner".into());
    }
    let mut evaluator = Evaluation::new(journal.version, journal.max_bid_cents)?;
    for (index, sample) in journal.samples.iter().enumerate() {
        let actual = evaluator.evaluate(
            &sample.book,
            &journal.ticker,
            sample.received_at_ms,
            format!("{}-{index}", journal.session_id),
        );
        if actual != sample.decision {
            return Err(format!(
                "Demo strategy replay differs at sample {}",
                index + 1
            ));
        }
        if actual.bid_cents.is_some() && index + 1 != journal.samples.len() {
            return Err("Demo strategy continued past its first eligible signal".into());
        }
    }
    Ok(journal)
}

pub(crate) struct RoutedSignal {
    pub client_order_id: String,
    pub ticker: String,
    pub bid_cents: u8,
    pub observed_at_ms: i64,
    pub received_at_ms: i64,
    pub replayed_original_build: bool,
    pub candidate: serde_json::Value,
}

pub(crate) fn routed_signal(path: &Path) -> Result<RoutedSignal, String> {
    let journal = verified_journal(path)?;
    if journal.version != PASSIVE_JOURNAL_VERSION
        || journal.market.is_none()
        || journal.max_bid_cents.is_none()
    {
        return Err("Expected a capped passive strategy journal with market identity".into());
    }
    let sample = journal.samples.last().ok_or("Missing strategy sample")?;
    let revision = journal
        .model_version
        .as_deref()
        .filter(|v| v.len() == 40 && v.bytes().all(|byte| byte.is_ascii_hexdigit()));
    Ok(RoutedSignal {
        client_order_id: format!("strathub-route-{}", sample.decision.signal_id),
        ticker: journal.ticker,
        bid_cents: sample.decision.bid_cents.ok_or("No eligible demo signal")?,
        observed_at_ms: sample.book.timestamp_ms,
        received_at_ms: sample.received_at_ms,
        replayed_original_build: revision.is_some() && revision == REVISION,
        candidate: candidate(revision),
    })
}

/// No demo client, journal writes, or order methods are available on this client.
pub(crate) async fn rehearse_production(
    client: &strathub_feeds::kalshi_demo::KalshiProductionReadClient,
    expected_key_name: &str,
    ticker: &str,
    samples: u16,
    max_cost_cents: i64,
) -> Result<String, String> {
    league_for(ticker).map_err(|_| "Use a supported Kalshi game-winner ticker")?;
    let mut evaluation = Evaluation::new(PASSIVE_JOURNAL_VERSION, None)?;
    let initial = client
        .check(expected_key_name, ticker)
        .await
        .map_err(|e| e.to_string())?;
    let mut output = serde_json::json!({
        "schema_version": 1, "candidate": candidate(REVISION),
        "environment": "kalshi_production", "scope": "read",
        "production_armed": false, "order_submitted": false,
        "status": "no_signal", "samples": samples,
    });
    for index in 1..=samples {
        let book = client
            .observe_winner_book(&initial)
            .await
            .map_err(|e| e.to_string())?;
        let now = Utc::now().timestamp_millis();
        let decision = evaluation.evaluate(&book, ticker, now, format!("read-only-{index}"));
        if let Some(bid) = decision.bid_cents {
            // Repeat the account, market and depth checks without reusing the signal quote.
            let probe = client
                .rehearse_bid(expected_key_name, ticker, bid, max_cost_cents)
                .await
                .map_err(|e| e.to_string())?;
            probe
                .verify_same_winner(&initial)
                .map_err(|e| e.to_string())?;
            let checked = Utc::now().timestamp_millis();
            if !(0..=15_000).contains(&checked.saturating_sub(book.timestamp_ms)) {
                return Err("The passive signal expired during production preflight".into());
            }
            output["status"] = "rehearsed".into();
            output["samples"] = index.into();
            output["signal_quote_at_ms"] = book.timestamp_ms.into();
            output["decision_at_ms"] = now.into();
            output["checked_at_ms"] = checked.into();
            output["winner_rules_unchanged"] = true.into();
            output["rehearsal"] = serde_json::to_value(probe).map_err(|e| e.to_string())?;
            break;
        }
        if index < samples {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    serde_json::to_string_pretty(&output).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use strathub_core::{Price, PriceLevel};

    const TICKER: &str = "KXNCAAMBGAME-26DEC22DEMO-HOME";

    #[test]
    fn public_market_identity_disallows_wrong_tickers_and_non_winner_rules() {
        let mut market = DemoMarketIdentity {
            ticker: TICKER.to_owned(),
            status: "active".into(),
            market_type: "binary".into(),
            yes_sub_title: "Home Team".into(),
            rules_primary: "If Home Team wins this game, the market resolves to Yes.".into(),
        };
        assert!(market.is_open_winner(TICKER));
        assert!(!market.is_open_winner("DIFFERENT"));
        market.rules_primary = "If Home Team leads at halftime, the market resolves to Yes.".into();
        assert!(!market.is_open_winner(TICKER));
    }

    fn book(bid: f64, ask: f64, timestamp: i64) -> OrderBook {
        let level = |price| PriceLevel::new(Price::new(price).unwrap(), 5.0).unwrap();
        OrderBook::new(
            Venue::Kalshi,
            TICKER,
            Outcome::Yes,
            timestamp,
            vec![level(bid)],
            vec![level(ask)],
        )
        .unwrap()
    }

    #[test]
    fn passive_price_uses_maker_edge_while_legacy_replay_uses_taker_edge() {
        let mut passive = Evaluation::new(PASSIVE_JOURNAL_VERSION, Some(50)).unwrap();
        let mut legacy = Evaluation::new(1, Some(50)).unwrap();
        for evaluator in [&mut passive, &mut legacy] {
            let seed = evaluator.evaluate(&book(0.54, 0.56, 100), TICKER, 100, "seed".into());
            assert_eq!(seed.bid_cents, None);
        }
        let quote = book(0.51, 0.54, 101);
        let decision = passive.evaluate(&quote, TICKER, 101, "candidate".into());
        assert!(decision.intent.is_some());
        assert_eq!(decision.bid_cents, None);
        assert_eq!(decision.reason, "passive demo bid exceeds approved cap");
        passive.max_bid_cents = Some(51);
        let decision = passive.evaluate(&book(0.50, 0.54, 102), TICKER, 102, "next".into());
        assert_eq!(decision.bid_cents, Some(50));
        assert_eq!(
            decision.intent.unwrap().limit_price,
            Some(Price::from_cents(50).unwrap())
        );
        assert_eq!(
            legacy
                .evaluate(&quote, TICKER, 101, "candidate".into())
                .intent,
            None
        );
    }

    #[test]
    fn fresh_mean_reversion_signal_uses_passive_bid_and_replays() {
        let mut evaluator = Evaluation::new(1, None).unwrap();
        let mut journal = Journal {
            version: 1,
            model_version: None,
            session_id: "fixture".into(),
            strategy: STRATEGY.into(),
            league: Sport::NcaaBasketball,
            ticker: TICKER.into(),
            market: None,
            max_bid_cents: None,
            samples: Vec::new(),
        };
        for (index, (book, receipt)) in [
            (book(0.65, 0.67, 100), 100),
            (book(0.10, 0.12, 100), 5_101),
            (book(0.45, 0.47, 5_102), 5_102),
        ]
        .into_iter()
        .enumerate()
        {
            let decision = evaluator.evaluate(&book, TICKER, receipt, format!("fixture-{index}"));
            journal.samples.push(Sample {
                received_at_ms: receipt,
                book,
                decision,
            });
        }
        assert_eq!(journal.samples[0].decision.bid_cents, None);
        assert!(journal.samples[1].decision.reason.contains("stale"));
        assert_eq!(journal.samples[2].decision.bid_cents, Some(45));
        let path = std::env::temp_dir().join(format!(
            "strathub-demo-signal-{}-{}.json",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        write_new_json(&path, &journal).unwrap();
        let replayed = replay(&path).unwrap();
        let report: serde_json::Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(report["last_decision"]["signal_id"], "fixture-2");
        assert!(write_new_json(&path, &journal).is_err());
        std::fs::remove_file(&path).unwrap();
        journal.max_bid_cents = Some(44);
        assert!(write_new_json(&path, &journal).is_ok());
        assert!(replay(&path).unwrap_err().contains("differs at sample 3"));
        std::fs::remove_file(&path).unwrap();
        let mut evaluator = Evaluation::new(journal.version, journal.max_bid_cents).unwrap();
        for (index, sample) in journal.samples.iter_mut().enumerate() {
            sample.decision = evaluator.evaluate(
                &sample.book,
                TICKER,
                sample.received_at_ms,
                format!("fixture-{index}"),
            );
        }
        let decision = &journal.samples[2].decision;
        assert!(decision.intent.is_some());
        assert_eq!(decision.bid_cents, None);
        assert_eq!(decision.reason, "passive demo bid exceeds approved cap");
        write_new_json(&path, &journal).unwrap();
        replay(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(league_for("KXNCAAMBTOTAL-example").is_err());
    }
}
