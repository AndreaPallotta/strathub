//! Shared public market discovery for rolling subscriptions and one-shot previews.
mod preview;
pub(super) use preview::Options;
use std::{collections::BTreeSet, ops::RangeInclusive, time::Duration};
use strathub_core::Outcome;
use strathub_feeds::{
    EspnScoreboard, FeedError, GameState, GameStatus, KalshiClient, PolymarketClient, Sport,
    SportsMarketPair,
};

pub(super) const LISTING_PAGE: usize = 50;
pub(super) const MIN_DEPTH: f64 = 1.0;
pub(super) const SCAN_TIMEOUT: Duration = Duration::from_secs(45);

/// Avoid hitting the public listings endpoint once per league in the same instant.
pub(super) async fn stagger(index: usize) {
    if index > 0 {
        tokio::time::sleep(Duration::from_millis(index as u64 * 250)).await;
    }
}

fn listing_error(source: &str, error: FeedError) -> String {
    // Never copy an upstream HTTP response body into a saved report.
    let reason = match error {
        FeedError::HttpStatus { status, .. } => format!("HTTP {status}"),
        FeedError::RateLimited { retry_after_ms, .. } => {
            format!("rate limited for {retry_after_ms}ms")
        }
        FeedError::Http(_) => "HTTP request failed".into(),
        _ => "invalid response".into(),
    };
    format!("{source} listings unavailable ({reason})")
}

fn quote_problem(quote: Option<&Quote>, min_depth: f64) -> Option<&'static str> {
    match quote {
        None => Some("missing_two_sided_quote"),
        Some(q)
            if !q.bid.is_finite()
                || !q.ask.is_finite()
                || !q.ask_depth.is_finite()
                || q.ask < q.bid =>
        {
            Some("invalid_quote")
        }
        Some(q) if q.age_ms < 0 => Some("future_quote"),
        Some(q) if q.age_ms > 30_000 => Some("stale_quote"),
        Some(q) if q.ask - q.bid > 0.10 => Some("wide_spread"),
        Some(q) if q.ask_depth < min_depth => Some("thin_ask"),
        _ => None,
    }
}

#[derive(serde::Serialize)]
pub(super) struct ScanRow {
    #[serde(flatten)]
    pub(super) pair: SportsMarketPair,
    quotes: [Option<Quote>; 3],
    pub(super) usable: bool,
    #[serde(skip)]
    failed_requests: [bool; 3],
}

impl ScanRow {
    fn new(
        pair: SportsMarketPair,
        quotes: [Option<Quote>; 3],
        failed_requests: [bool; 3],
        min_depth: f64,
    ) -> Self {
        let count = if pair.polymarket.is_some() { 3 } else { 1 };
        let usable = (0..count)
            .all(|i| !failed_requests[i] && quote_problem(quotes[i].as_ref(), min_depth).is_none());
        Self {
            pair,
            quotes,
            usable,
            failed_requests,
        }
    }
}

#[derive(serde::Serialize)]
struct Quote {
    bid: f64,
    ask: f64,
    ask_depth: f64,
    age_ms: i64,
}

pub(super) async fn scan_sports_in_window(
    sport: Sport,
    limit: usize,
    min_top_depth: f64,
    window: Option<RangeInclusive<i64>>,
) -> Result<Vec<ScanRow>, String> {
    if !(1..=50).contains(&limit) {
        return Err("--limit must be between 1 and 50".into());
    }
    if !min_top_depth.is_finite() || min_top_depth <= 0.0 {
        return Err("--min-top-depth must be positive".into());
    }
    let kalshi = KalshiClient::new().map_err(|e| e.to_string())?;
    let poly = PolymarketClient::new().map_err(|e| e.to_string())?;
    let discovery = discover(&kalshi, &poly, sport, limit, window.as_ref(), false).await?;
    Ok(check_quotes(&kalshi, &poly, discovery.pairs, min_top_depth).await)
}

struct Discovery {
    kalshi_listings: usize,
    polymarket_listings: usize,
    schedule: Vec<GameState>,
    pairs: Vec<SportsMarketPair>,
}

async fn discover(
    kalshi: &KalshiClient,
    poly: &PolymarketClient,
    sport: Sport,
    limit: usize,
    window: Option<&RangeInclusive<i64>>,
    include_schedule: bool,
) -> Result<Discovery, String> {
    let (ks, ps) = tokio::try_join!(
        async {
            kalshi
                .list_series_markets(sport.kalshi_game_series(), Some("open"), 1_000)
                .await
                .map_err(|e| listing_error("Kalshi", e))
        },
        async {
            poly.list_sports_game_markets(sport, limit)
                .await
                .map_err(|e| listing_error("Polymarket", e))
        },
    )?;
    let mut schedule = Vec::new();
    let mut pairs = if let Some(rules) = strathub_feeds::college::market_rules(sport) {
        let mut dates: BTreeSet<_> = ps
            .iter()
            .filter_map(|market| market.game_start_ms)
            .filter(|kickoff| window.is_none_or(|range| range.contains(kickoff)))
            .filter_map(chrono::DateTime::from_timestamp_millis)
            .flat_map(|start| {
                [4, 5].map(|hours| (start - chrono::TimeDelta::hours(hours)).date_naive())
            })
            .collect();
        if include_schedule || (rules.allow_kalshi_only && !ks.is_empty()) {
            let now = chrono::Utc::now().timestamp_millis();
            let endpoints = window.map_or([now, now], |window| [*window.start(), *window.end()]);
            dates.extend(
                endpoints
                    .into_iter()
                    .filter_map(chrono::DateTime::from_timestamp_millis)
                    .flat_map(|date| {
                        [4, 5].map(|hours| (date - chrono::TimeDelta::hours(hours)).date_naive())
                    }),
            );
        }
        if include_schedule {
            if let (Some(first), Some(last)) = (dates.first().copied(), dates.last().copied()) {
                dates.extend(first.iter_days().take_while(|date| date <= &last));
            }
        }
        let mut games = Vec::new();
        if !dates.is_empty() {
            match sport {
                Sport::NcaaSoccer => {
                    let scoreboard = strathub_feeds::ncaa_soccer::NcaaSoccerScoreboard::new()
                        .map_err(|error| format!("scoreboard unavailable: {error}"))?;
                    for date in dates {
                        games.extend(
                            scoreboard
                                .games(date)
                                .await
                                .map_err(|error| format!("scoreboard unavailable: {error}"))?,
                        );
                    }
                }
                _ => {
                    let scoreboard = EspnScoreboard::new(sport)
                        .map_err(|error| format!("scoreboard unavailable: {error}"))?;
                    for date in dates {
                        games.extend(
                            scoreboard
                                .college_games(date)
                                .await
                                .map_err(|error| format!("scoreboard unavailable: {error}"))?,
                        );
                    }
                }
            }
        }
        if include_schedule {
            schedule.extend(
                games
                    .iter()
                    .map(|game| game.state())
                    .filter(|game| {
                        matches!(game.status, GameStatus::Scheduled | GameStatus::InProgress)
                            && window
                                .is_some_and(|window| window.contains(&game.scheduled_start_ms))
                    })
                    .cloned(),
            );
            schedule.sort_by_key(|game| game.scheduled_start_ms);
        }
        strathub_feeds::college::pair_college_markets(sport, &ks, &ps, &games)
    } else {
        strathub_feeds::pair_sports_markets(sport, &ks, &ps)
    };
    pairs.retain(|pair| window.is_none_or(|range| range.contains(&pair.kickoff_ms)));
    pairs.sort_by_key(|pair| pair.kickoff_ms);
    Ok(Discovery {
        kalshi_listings: ks.len(),
        polymarket_listings: ps.len(),
        schedule,
        pairs,
    })
}

async fn check_quotes(
    kalshi: &KalshiClient,
    poly: &PolymarketClient,
    pairs: Vec<SportsMarketPair>,
    min_top_depth: f64,
) -> Vec<ScanRow> {
    let mut rows = Vec::new();
    for pair in pairs {
        let kalshi_book = kalshi.fetch_orderbook(
            &pair.kalshi_market_id,
            chrono::Utc::now().timestamp_millis(),
        );
        let poly_books = async {
            let market = pair.polymarket.as_ref()?;
            let (yes, no) = tokio::join!(
                poly.fetch_orderbook(
                    &market.polymarket_market_id,
                    &market.polymarket_yes_token_id,
                    Outcome::Yes
                ),
                poly.fetch_orderbook(
                    &market.polymarket_market_id,
                    &market.polymarket_no_token_id,
                    Outcome::No
                ),
            );
            Some((yes, no))
        };
        let (kalshi_book, poly_books) = tokio::join!(kalshi_book, poly_books);
        let mut failed_requests = [kalshi_book.is_err(), false, false];
        let (y, n) = poly_books.map_or((None, None), |(y, n)| {
            failed_requests[1] = y.is_err();
            failed_requests[2] = n.is_err();
            (y.ok(), n.ok())
        });
        let now = chrono::Utc::now().timestamp_millis();
        let quotes = [kalshi_book.ok(), y, n].map(|book| {
            let book = book?;
            let ask = book.best_ask()?;
            Some(Quote {
                bid: book.best_bid()?.price.value(),
                ask: ask.price.value(),
                ask_depth: ask.size,
                age_ms: now.saturating_sub(book.timestamp_ms),
            })
        });
        rows.push(ScanRow::new(pair, quotes, failed_requests, min_top_depth));
    }
    rows
}

pub(super) async fn run_nfl_scan(
    limit: usize,
    min_top_depth: f64,
    json: bool,
) -> Result<String, String> {
    let rows = scan_sports_in_window(Sport::Nfl, limit, min_top_depth, None).await?;
    if json {
        return serde_json::to_string_pretty(&rows).map_err(|e| e.to_string());
    }
    if rows.is_empty() {
        return Ok("No matching open NFL game markets found.".into());
    }
    let mut output = String::from("KALSHI MARKET                      POLY ID   ASK/DEPTH (Kalshi YES | Poly YES | Poly NO)    STATUS\n");
    for row in rows {
        let quotes = row
            .quotes
            .map(|q| match q {
                Some(q) => format!("{:.3}/{:.1}", q.ask, q.ask_depth),
                None => "unavailable".into(),
            })
            .join(" | ");
        output.push_str(&format!(
            "{:<34} {:<9} {:<42} {}\n",
            row.pair.kalshi_market_id,
            row.pair
                .market_id(strathub_core::Venue::Polymarket)
                .unwrap_or("—"),
            quotes,
            if row.usable {
                "eligible"
            } else {
                "thin, stale, or unavailable"
            }
        ));
    }
    Ok(output)
}
