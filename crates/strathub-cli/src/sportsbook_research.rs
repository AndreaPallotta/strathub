//! Pair existing moneyline snapshots with information available at receipt time.
mod execution;
mod results;
mod sampler;
pub(crate) use sampler::Sampler;
#[cfg(test)]
mod tests;

use crate::shadow_bundle::{
    read_manifest, read_summary, replay, timeline, Event, Manifest, Markets,
};
use execution::Execution;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use strathub_core::{OrderBook, Outcome, Venue};
use strathub_feeds::{
    sportsbook::{SportsbookQuota, SportsbookQuote},
    FeedEvent, GameState, GameStatus, OutcomeSemantics, SettlementSemantics, Sport,
    SportsMarketPair,
};

type ResearchResult<T> = Result<T, Box<dyn std::error::Error>>;
const TIME_TOLERANCE_MS: u64 = 15 * 60_000;
const LEAGUES: [Sport; 3] = [Sport::Nfl, Sport::Nba, Sport::Nhl];

#[derive(Deserialize)]
struct Snapshot {
    schema_version: u32,
    provider: String,
    league: Sport,
    recorded_at_ms: i64,
    run_id: Option<String>,
    #[serde(default)]
    quota: SportsbookQuota,
    quotes: Vec<SportsbookQuote>,
}

#[derive(Serialize)]
struct PairedForecast {
    league: Sport,
    event_id: String,
    market_id: String,
    source_at_ms: i64,
    decision_at_ms: i64,
    market_at_ms: i64,
    market_received_at_ms: i64,
    kickoff_difference_ms: u64,
    sportsbook_home_probability: f64,
    market_home_probability: f64,
    home_won: Option<bool>,
    run_id: String,
    game: SportsMarketPair,
    #[serde(skip)]
    quote: SportsbookQuote,
    label_status: &'static str,
    evidence: results::Evidence,
    sportsbook_execution: Execution,
    market_execution: Execution,
}

fn same_fixture(state: &GameState, pair: &SportsMarketPair) -> bool {
    state.sport == pair.sport
        && state.home_team == pair.home_team
        && state.away_team == pair.away_team
        && state.scheduled_start_ms.abs_diff(pair.kickoff_ms) <= TIME_TOLERANCE_MS
}

fn compatible(game: &SportsMarketPair) -> bool {
    game.outcome_semantics == OutcomeSemantics::TwoWayMatchWinner
        && matches!(
            (game.sport, game.settlement_semantics),
            (
                Sport::Nfl | Sport::Nba,
                SettlementSemantics::GameWinnerIncludingOvertime
            ) | (
                Sport::Nhl,
                SettlementSemantics::GameWinnerIncludingOvertimeAndShootout
            )
        )
}

fn market_home_probability(book: &OrderBook, game: &SportsMarketPair) -> Option<f64> {
    let (bid, ask) = (book.best_bid()?, book.best_ask()?);
    let spread = ask.price.value() - bid.price.value();
    if bid.price.value() <= 0.0
        || ask.price.value() >= 1.0
        || spread <= 0.0
        || spread > 0.10 + 1e-9
        || bid.size < 1.0
        || ask.size < 1.0
    {
        return None;
    }
    let mid = book.mid_price()?.value();
    if game.kalshi_yes_team == game.home_team {
        Some(mid)
    } else if game.kalshi_yes_team == game.away_team {
        Some(1.0 - mid)
    } else {
        None
    }
}

type GameKey = (Sport, String);
type QuoteKey = (i64, Sport, String, String, Option<String>);

#[derive(Default)]
struct Inputs {
    quotes: BTreeMap<QuoteKey, Vec<SportsbookQuote>>,
    snapshots: Vec<Value>,
}

impl Inputs {
    fn load(paths: &[PathBuf], bundles: &[PathBuf]) -> ResearchResult<Self> {
        let mut data = Self::default();
        let mut seen = BTreeSet::new();
        let mut sources: Vec<_> = paths.iter().cloned().map(|path| (path, None)).collect();
        if paths.is_empty() {
            for bundle in bundles {
                let manifest = read_manifest(bundle)?;
                for league in LEAGUES {
                    let path = bundle.join(format!("sportsbook-{}.json", league.league_key()));
                    if path.try_exists()? {
                        sources.push((path, Some((manifest.run_id.clone(), league))));
                    }
                }
            }
        }
        for (path, expected) in sources {
            let snapshot: Snapshot = serde_json::from_reader(std::fs::File::open(path)?)?;
            let league = snapshot.league;
            if snapshot.schema_version != 1
                || snapshot.provider != "the_odds_api"
                || !LEAGUES.contains(&league)
            {
                return Err("Unsupported sportsbook snapshot schema or league".into());
            }
            if expected
                .is_some_and(|(id, sport)| sport != league || snapshot.run_id.as_ref() != Some(&id))
            {
                return Err("Sportsbook sample does not match its paper run and league".into());
            }
            if snapshot.quota.remaining == Some(0) {
                return Err("Exhausted sportsbook sample cannot be used as a prior".into());
            }
            if !seen.insert((league, snapshot.recorded_at_ms)) {
                return Err("Duplicate sportsbook snapshot".into());
            }
            data.snapshots.push(json!({
                "league": league, "recorded_at_ms": snapshot.recorded_at_ms,
                "run_id": snapshot.run_id,
                "quotes": snapshot.quotes.len(), "quota": snapshot.quota,
            }));
            for quote in snapshot.quotes {
                if quote.received_at_ms > snapshot.recorded_at_ms
                    || !quote.is_usable_at(quote.received_at_ms)
                    || quote.home_team.is_empty()
                    || quote.away_team.is_empty()
                    || quote.home_team == quote.away_team
                    || quote.event_id.trim().is_empty()
                {
                    return Err(
                        "Sportsbook snapshot contains an invalid or future observation".into(),
                    );
                }
                data.quotes
                    .entry((
                        quote.received_at_ms,
                        league,
                        quote.away_team.clone(),
                        quote.home_team.clone(),
                        snapshot.run_id.clone(),
                    ))
                    .or_default()
                    .push(quote);
            }
        }
        Ok(data)
    }
}

struct CurrentBook {
    book: OrderBook,
    received: i64,
}

#[derive(Default)]
struct Capture {
    games: Vec<SportsMarketPair>,
    books: BTreeMap<String, CurrentBook>,
    live: BTreeSet<(Sport, String, String, i64)>,
    rows: BTreeMap<GameKey, PairedForecast>,
    coverage: BTreeMap<GameKey, &'static str>,
}

impl Capture {
    fn register(&mut self, pairs: Vec<SportsMarketPair>, now: i64, cutoff: i64) {
        for row in self.rows.values_mut() {
            if !pairs.contains(&row.game) {
                row.interrupt();
            }
        }
        // A newly selected team or fixture needs its own book.
        self.books.retain(|id, _| {
            self.games
                .iter()
                .any(|g| &g.kalshi_market_id == id && pairs.contains(g))
        });
        self.games = pairs
            .into_iter()
            .filter(|game| compatible(game) && game.kickoff_ms >= cutoff)
            .collect();
        for game in &self.games {
            if now < game.kickoff_ms {
                self.coverage
                    .entry((game.sport, game.event_key.clone()))
                    .or_insert("no_matching_snapshot");
            }
        }
    }

    fn observe(
        &mut self,
        event: Event,
        now: i64,
        manifest: &Manifest,
        cutoff: i64,
    ) -> ResearchResult<()> {
        match event {
            Event::MarketsUpdated { pairs } => self.register(pairs, now, cutoff),
            Event::GameStates { states, .. } => {
                for state in states.iter().filter(|s| {
                    s.observed_at_ms <= now
                        && matches!(s.status, GameStatus::InProgress | GameStatus::Final)
                }) {
                    self.live.insert((
                        state.sport,
                        state.away_team.clone(),
                        state.home_team.clone(),
                        state.scheduled_start_ms,
                    ));
                    for row in self
                        .rows
                        .values_mut()
                        .filter(|r| same_fixture(state, &r.game))
                    {
                        row.interrupt();
                        row.evidence.observe_score(state, row.game.kickoff_ms, now);
                    }
                }
            }
            Event::Market {
                processing_error: Some(_),
                ..
            } => {
                return Err("Processing errors prevent trustworthy sportsbook comparisons".into());
            }
            Event::Market {
                event: FeedEvent::OrderBookSnapshot(book),
                ..
            } if book.venue == Venue::Kalshi && book.outcome == Outcome::Yes => {
                for row in self
                    .rows
                    .values_mut()
                    .filter(|r| r.market_id == book.market_id)
                {
                    for execution in [&mut row.sportsbook_execution, &mut row.market_execution] {
                        execution.confirm(manifest, &row.quote, &row.game, &book, now);
                    }
                }
                // A later crossed, empty or future-dated book invalidates the older book.
                if self
                    .games
                    .iter()
                    .any(|g| g.kalshi_market_id == book.market_id)
                {
                    self.books.insert(
                        book.market_id.clone(),
                        CurrentBook {
                            book,
                            received: now,
                        },
                    );
                }
            }
            Event::Market {
                event: FeedEvent::Settlement(event),
                ..
            } if event.venue == Venue::Kalshi && event.timestamp_ms <= now => {
                for row in self.rows.values_mut().filter(|row| {
                    row.market_id == event.market_id && event.timestamp_ms >= row.game.kickoff_ms
                }) {
                    row.evidence
                        .observe_winner(event.winning_outcome, event.timestamp_ms);
                }
            }
            Event::Gap { .. } | Event::Restart => {
                self.books.clear();
                for row in self.rows.values_mut() {
                    row.interrupt();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn decide(&mut self, manifest: &Manifest, league: Sport, quotes: &[SportsbookQuote]) {
        let Some(quote) = quotes.first() else { return };
        let now = quote.received_at_ms;
        let mut matches = self.games.iter().filter(|game| {
            game.sport == league
                && quote.home_team == game.home_team
                && quote.away_team == game.away_team
                && quote.kickoff_ms.abs_diff(game.kickoff_ms) <= TIME_TOLERANCE_MS
                && now < game.kickoff_ms
        });
        let Some(game) = matches.next() else { return };
        let key = (league, game.event_key.clone());
        if self.rows.contains_key(&key) {
            return;
        }
        let status = self
            .coverage
            .entry(key.clone())
            .or_insert("no_matching_snapshot");
        if matches.next().is_some() || quotes.len() != 1 {
            *status = "ambiguous_fixture";
            return;
        }
        if self.live.iter().any(|(sport, away, home, start)| {
            *sport == league
                && away == &game.away_team
                && home == &game.home_team
                && start.abs_diff(game.kickoff_ms) <= TIME_TOLERANCE_MS
        }) {
            *status = "already_in_progress";
            return;
        }
        let Some(current) = self.books.get(&game.kalshi_market_id) else {
            *status = "missing_book";
            return;
        };
        let book = &current.book;
        if book.timestamp_ms > current.received
            || current.received > now
            || now.abs_diff(book.timestamp_ms) > manifest.max_quote_age_ms
        {
            *status = "stale_or_future_book";
            return;
        }
        let Some(midpoint) = market_home_probability(book, game) else {
            *status = "unusable_book";
            return;
        };
        *status = "matched";
        let decide =
            |probability| Execution::decide(probability, game, book, manifest.slippage_bps);
        self.rows.insert(
            key,
            PairedForecast {
                league,
                event_id: quote.event_id.clone(),
                market_id: game.kalshi_market_id.clone(),
                source_at_ms: quote.source_at_ms,
                decision_at_ms: now,
                market_at_ms: book.timestamp_ms,
                market_received_at_ms: current.received,
                kickoff_difference_ms: quote.kickoff_ms.abs_diff(game.kickoff_ms),
                sportsbook_home_probability: quote.home_probability,
                market_home_probability: midpoint,
                home_won: None,
                run_id: manifest.run_id.clone(),
                game: game.clone(),
                quote: quote.clone(),
                label_status: "unscored",
                evidence: results::Evidence::default(),
                sportsbook_execution: decide(quote.home_probability),
                market_execution: decide(midpoint),
            },
        );
    }
}

impl PairedForecast {
    fn interrupt(&mut self) {
        self.sportsbook_execution.interrupt();
        self.market_execution.interrupt();
    }
}

fn capture(path: &Path, inputs: &Inputs, cutoff: i64) -> ResearchResult<Capture> {
    let manifest = read_manifest(path)?;
    let completed = read_summary(path)?
        .filter(|s| s.status == "completed")
        .ok_or("Sportsbook research requires finalized, completed paper runs")?;
    if !(0.0..=10_000.0).contains(&manifest.slippage_bps) || manifest.max_quote_age_ms == 0 {
        return Err("Invalid execution assumptions".into());
    }
    replay(path)?;
    let mut capture = Capture::default();
    let pairs = match &manifest.markets {
        Markets::Sports { pairs, .. } | Markets::Nfl { pairs, .. } => pairs.clone(),
        Markets::Manual { .. } => {
            return Err("Sportsbook research requires sports discovery".into())
        }
    };
    capture.register(pairs, manifest.started_at_ms, cutoff);
    let mut snapshots = inputs
        .quotes
        .iter()
        .filter(|((at, _, _, _, run), _)| {
            (manifest.started_at_ms..=completed.finished_at_ms).contains(at)
                && run.as_ref().is_none_or(|id| id == &manifest.run_id)
        })
        .peekable();
    let mut now = manifest.started_at_ms;
    for entry in timeline(path)? {
        let entry = entry?;
        // Concurrent receivers can deliver an older timestamp after a newer
        // one. Follow journal order and never backdate availability.
        now = now.max(entry.received_at_ms);
        if now > completed.finished_at_ms {
            break;
        }
        while let Some(((_, league, ..), quotes)) = snapshots.next_if(|((at, ..), _)| *at < now) {
            capture.decide(&manifest, *league, quotes);
        }
        capture.observe(entry.event, now, &manifest, cutoff)?;
    }
    for ((_, league, ..), quotes) in snapshots {
        capture.decide(&manifest, *league, quotes);
    }
    Ok(capture)
}

fn league_summary(rows: &[PairedForecast], league: Sport) -> Value {
    let rows: Vec<_> = rows.iter().filter(|row| row.league == league).collect();
    let (mut sportsbook, mut market, mut scored) = (0.0, 0.0, 0);
    let (mut paired, mut prior_net, mut market_net) = (0, 0.0, 0.0);
    for row in &rows {
        if let Some(won) = row.home_won {
            let target = f64::from(won);
            sportsbook += (row.sportsbook_home_probability - target).powi(2);
            market += (row.market_home_probability - target).powi(2);
            scored += 1;
            if let Some((prior, baseline)) = row
                .sportsbook_execution
                .net_pnl_usd
                .zip(row.market_execution.net_pnl_usd)
            {
                paired += 1;
                prior_net += prior;
                market_net += baseline;
            }
        }
    }
    json!({
        "time_aligned_games": rows.len(), "scored_games":scored,
        "sportsbook_brier": (scored > 0).then(|| sportsbook / f64::from(scored)),
        "kalshi_midpoint_brier": (scored > 0).then(|| market / f64::from(scored)),
        "sportsbook_simulated_fills":rows.iter().filter(|r| r.sportsbook_execution.filled()).count(),
        "kalshi_midpoint_simulated_fills":rows.iter().filter(|r| r.market_execution.filled()).count(),
        "paired_economic_games":paired,
        "sportsbook_paired_net_pnl_usd":(paired>0).then_some(prior_net),
        "kalshi_midpoint_paired_net_pnl_usd":(paired>0).then_some(market_net),
        "paired_delta_net_pnl_usd":(paired>0).then_some(prior_net-market_net),
    })
}

pub(crate) async fn compare(
    snapshots: &[PathBuf],
    bundles: &[PathBuf],
    holdout_start_ms: i64,
    check_results: bool,
) -> ResearchResult<String> {
    let inputs = Inputs::load(snapshots, bundles)?;
    let mut seen = BTreeSet::new();
    let mut seen_games = BTreeSet::new();
    let mut seen_events = BTreeSet::new();
    let mut coverage = Vec::new();
    let mut rows = Vec::new();
    for path in bundles {
        let manifest = read_manifest(path)?;
        if !seen.insert((manifest.run_id.clone(), manifest.started_at_ms)) {
            return Err("Duplicate paper capture".into());
        }
        let result = capture(path, &inputs, holdout_start_ms)?;
        for (key, row) in result.rows {
            if !seen_games.insert(key) || !seen_events.insert((row.league, row.event_id.clone())) {
                return Err("A sportsbook research game occurs in multiple replay inputs".into());
            }
            rows.push(row);
        }
        let games: Vec<_> = result
            .coverage
            .into_iter()
            .map(|((league, key), reason)| json!({"league":league,"event_key":key,"status":reason}))
            .collect();
        coverage.push(json!({
            "run_id":manifest.run_id, "started_at_ms":manifest.started_at_ms,
            "delay_ms":manifest.delay_ms,"max_quote_age_ms":manifest.max_quote_age_ms,
            "slippage_bps":manifest.slippage_bps, "pregame_fixtures":games,
        }));
    }
    rows.sort_by_key(|row| (row.game.kickoff_ms, row.league, row.event_id.clone()));
    if check_results {
        results::check(&mut rows).await?;
    }
    for row in &mut rows {
        row.score();
    }
    let stats = LEAGUES
        .map(|league| (league, league_summary(&rows, league)))
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    Ok(serde_json::to_string_pretty(&json!({
        "schema_version":1, "holdout_start_ms":holdout_start_ms,
        "mode":"paper_research", "public_result_checks_enabled":check_results,
        "policy":{"forecast":"first_aligned_pregame_snapshot","quantity":1,
            "minimum_edge_usd":execution::MIN_EDGE_USD, "venue":"kalshi",
            "entry":"first_delayed_taker_quote_no_worse_than_signal",
            "exit":"hold_to_settlement"},
        "verified_runs":coverage.len(), "snapshots":inputs.snapshots,
        "coverage":coverage, "leagues":stats,"rows":rows,
    }))?)
}
