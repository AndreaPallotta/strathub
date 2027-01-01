type ObjectValue = Record<string, unknown>;

function requireField(test: unknown, message = 'The paper report is incomplete or unsupported.'): asserts test {
  if (!test) throw new Error(message);
}

export function object(value: unknown): ObjectValue {
  return value !== null && typeof value === 'object' && !Array.isArray(value) ? value as ObjectValue : {};
}

function text(value: unknown) {
  requireField(typeof value === 'string' && value.length > 0);
  return value;
}

function number(value: unknown) {
  requireField(typeof value === 'number' && Number.isFinite(value));
  return value;
}

function count(value: unknown) {
  const n = number(value);
  requireField(Number.isSafeInteger(n) && n >= 0);
  return n;
}

function optional(value: unknown) {
  return value === null ? null : number(value);
}

function sameMoney(a: number | null, b: number | null) {
  return a === b || (a !== null && b !== null && Math.abs(a - b) < 0.00001);
}

function matchup(value: unknown) {
  const game = object(value);
  return { league: text(game.sport), name: text(game.away_team) + ' at ' + text(game.home_team) };
}

function gameRow(value: unknown) {
  const row = object(value);
  const market = object(Array.isArray(row.markets) ? row.markets[0] : null);
  const id = row.game === null
    ? { league: 'unclassified', name: text(market.venue) + ' · ' + text(market.market_id) }
    : matchup(row.game);
  const held = optional(row.net_pnl_if_held_to_settlement_usd);
  const pending = count(row.unresolved_positions);
  requireField((held === null) === (pending > 0), 'An unresolved position has an inconsistent settlement result.');
  return {
    ...id, fills: count(row.fills), fees: number(row.fees_usd),
    marked: number(row.net_mark_to_market_pnl_usd), held, pending,
    markets: Array.isArray(row.markets) ? row.markets.map((m) => text(object(m).market_id)) : [],
  };
}

export type GameRow = ReturnType<typeof gameRow>;

export function summarizeGames(rows: GameRow[]) {
  let fees = 0, marked = 0, held = 0, fills = 0, pending = 0;
  for (const row of rows) {
    fees += row.fees;
    marked += row.marked;
    held += row.held ?? 0;
    fills += row.fills;
    pending += row.pending;
  }
  return { fees, marked, held: pending > 0 ? null : held, fills, pending };
}

function gameReport(data: ObjectValue) {
  const run = object(data.run), account = object(data.accounting), replay = object(data.replay);
  const settlement = data.source === 'public_venue_results_after_capture';
  const projection = object(data.hold_to_settlement);
  if (settlement) {
    requireField(data.mode === 'paper' && data.replay_verified !== false
      && typeof data.final_summary_present === 'boolean');
    count(data.verified_through_entry);
  } else {
    requireField((replay.status === 'verified' || replay.status === 'verified_prefix')
      && replay.processing_error_recorded === false, 'This review lacks a clean replay.');
    count(replay.through_entry);
  }
  requireField(Array.isArray(data.by_event));
  const rows = data.by_event.map(gameRow);
  const totals = summarizeGames(rows);
  requireField(sameMoney(totals.fees, number(settlement ? data.fees_already_paid_usd : account.fees_usd))
    && sameMoney(totals.marked, number(settlement ? data.last_recorded_pnl_usd : account.total_pnl_usd))
    && (settlement
      ? totals.pending === count(projection.unresolved_positions)
        && sameMoney(totals.held, optional(projection.net_pnl_if_held_to_settlement_usd))
      : totals.fills === count(account.fills)),
  'Per-game results do not reconcile with the reported portfolio.');
  return {
    kind: 'games' as const,
    runId: text(settlement ? data.run_id : run.id),
    status: settlement
      ? text(data.session_status ?? (data.final_summary_present ? 'finalized' : 'interrupted'))
      : text(run.status),
    lastAt: optional(settlement ? data.last_recorded_at_ms : run.last_recorded_at_ms),
    checkedAt: settlement ? number(data.checked_at_ms) : null,
    outage: run.market_data_coverage === 'input_outages',
    rows,
  };
}

function probability(value: unknown) {
  const n = number(value);
  requireField(n >= 0 && n <= 1);
  return n;
}

function research(data: ObjectValue) {
  requireField(Array.isArray(data.rows) && Array.isArray(data.snapshots) && Array.isArray(data.coverage));
  const minimumEdge = optional(object(data.policy).minimum_edge_usd ?? null);
  requireField(minimumEdge === null || minimumEdge >= 0 && minimumEdge <= 1);
  const rows = data.rows.map((entry) => {
    const row = object(entry);
    const game = matchup(row.game);
    const trade = object(row.sportsbook_execution);
    const settled = row.home_won === true || row.home_won === false;
    const net = optional(trade.net_pnl_usd);
    requireField(row.league === game.league && (settled || row.home_won === null)
      && (settled || net === null) && (row.label_status === 'corroborated') === settled);
    const outcome = text(trade.outcome);
    requireField(outcome === 'yes' || outcome === 'no');
    const status = text(trade.status);
    const edge = number(trade.edge_usd);
    // Use the same rounding tolerance as the Rust paper entry check.
    requireField(minimumEdge === null || (status === 'no_edge') === (edge + 1e-9 < minimumEdge),
      'The simulated entry disagrees with the minimum edge in this report.');
    const { home_team, away_team, kalshi_yes_team } = object(row.game);
    const team = kalshi_yes_team === home_team || kalshi_yes_team === away_team
      ? text((kalshi_yes_team === home_team) === (outcome === 'yes') ? home_team : away_team)
      : null;
    return {
      ...game, forecast: probability(row.sportsbook_home_probability),
      midpoint: probability(row.market_home_probability),
      label: text(row.label_status), status, outcome, team, net, edge, ticker: text(row.market_id),
    };
  });
  const leagues = Object.entries(object(data.leagues)).map(([league, value]) => {
    const entry = object(value);
    const matches = rows.filter((row) => row.league === league);
    requireField(matches.length === count(entry.time_aligned_games)
      && matches.filter((row) => row.label === 'corroborated').length === count(entry.scored_games));
    return {
      league, matched: count(entry.time_aligned_games), scored: count(entry.scored_games),
      prior: optional(entry.sportsbook_brier), market: optional(entry.kalshi_midpoint_brier),
      paired: count(entry.paired_economic_games), delta: optional(entry.paired_delta_net_pnl_usd),
    };
  });
  const skipped = data.coverage.flatMap((run) => {
    const fixtures = object(run).pregame_fixtures;
    requireField(Array.isArray(fixtures));
    return fixtures.map((value) => {
      const game = object(value);
      return { league: text(game.league), name: text(game.event_key), status: text(game.status) };
    }).filter((row) => row.status !== 'matched');
  });
  const costs = data.snapshots.map((sample) => optional(object(object(sample).quota).cost));
  const credits = costs.some((cost) => cost === null) ? null
    : costs.reduce<number>((total, value) => total + (value ?? 0), 0);
  return { kind: 'research' as const, rows, leagues, credits, skipped, minimumEdge, verified: count(data.verified_runs) };
}

function reasons(value: unknown) {
  requireField(Array.isArray(value));
  return value.map(text);
}

function firstFill(value: unknown) {
  if (value === null) return null;
  const fill = object(value);
  const { side, outcome } = fill;
  const quantity = number(fill.quantity);
  requireField((side === 'buy' || side === 'sell') && (outcome === 'yes' || outcome === 'no') && quantity > 0);
  return {
    side, outcome, quantity, price: probability(fill.price), venue: text(fill.venue),
    fee: number(fill.fee_usd), at: count(fill.received_at_ms), ticker: text(fill.market_id),
  };
}

function replayMetrics(value: unknown) {
  const record = object(value);
  const first = firstFill(record.first_fill);
  const fills = count(record.fills), attempts = count(record.attempts);
  const open = number(record.open_contracts), fees = number(record.fees_usd);
  requireField((fills === 0) === (first === null) && open >= 0 && fees >= 0 && attempts >= fills);
  return { first, fills, attempts, open, fees, marked: number(record.net_marked_pnl_usd) };
}

function replayPlay(game: ObjectValue, paired: boolean) {
  const coverage = object(game.play_coverage);
  const complete = count(coverage.complete_play_updates), total = count(coverage.fresh_updates);
  requireField(complete <= total && (complete > 0) === (game.first_play_input !== null) && (!paired || complete > 0),
    'Inconsistent NFL play coverage.');
  if (!complete) return { complete, total, input: null };
  const input = object(game.first_play_input);
  const down = count(input.down), yards = count(input.yards_to_go), distance = count(input.yards_to_end_zone);
  const homeTimeouts = count(input.home_timeouts), awayTimeouts = count(input.away_timeouts);
  const homePossession = input.home_has_possession;
  requireField(typeof homePossession === 'boolean' && down >= 1 && down <= 4 && yards <= 100
    && distance <= 100 && homeTimeouts <= 3 && awayTimeouts <= 3);
  return { complete, total, input: { down, yards, distance, homeTimeouts, awayTimeouts, homePossession } };
}

function nflComparison(data: ObjectValue) {
  requireField(data.replay_verified === true && Array.isArray(data.games));
  const cutoff = count(data.holdout_start_ms);
  const context = data.experiment === 'nfl_play_context';
  const shared = context && data.shared_pregame_midpoint === true;
  const baselineKey = shared ? 'with_midpoint' : 'score_clock';
  const variantKey = context ? 'with_play_context' : 'with_midpoint';
  let trained = null;
  if (context) {
    const benchmark = object(data.benchmark);
    const games = count(benchmark.train_games);
    const until = count(benchmark.holdout_start_ms);
    const weights = benchmark.context_only_weights;
    requireField(typeof data.shared_pregame_midpoint === 'boolean'
      && benchmark.model === 'score_clock_with_fitted_play_context'
      && games > 0 && count(benchmark.train_rows) >= games && benchmark.training_label_timing_verified === true
      && count(benchmark.latest_training_label_bound_ms) < until && until <= cutoff
      && Array.isArray(weights) && weights.length === 6 && weights.every(Number.isFinite) && weights[1] === 0,
    'NFL play replay requires a compatible model with training labels available before the cutoff.');
    trained = { games, until };
  }
  const rows = data.games.map((entry) => {
    const game = object(entry);
    const home = text(game.home_team), away = text(game.away_team), yes = text(game.kalshi_yes_team);
    const kickoff = count(game.kickoff_ms), forecast = optional(game.forecast_at_ms);
    const base = optional(shared ? game.midpoint_home_probability : game.score_clock_home_probability);
    const adjusted = optional(context ? game.context_home_probability : game.midpoint_home_probability);
    const { paired, home_won: won } = game;
    const blockers = reasons(game.closed_comparison_blockers);
    requireField((yes === home || yes === away) && home !== away && (won === null || typeof won === 'boolean')
      && typeof paired === 'boolean' && paired === (adjusted !== null));
    if (base !== null) probability(base);
    if (adjusted !== null) probability(adjusted);
    let prior = null;
    if (game.pregame_midpoint !== null) {
      const raw = object(game.pregame_midpoint);
      const received = count(raw.received_at_ms), source = count(raw.source_at_ms);
      const bid = probability(raw.yes_bid), ask = probability(raw.yes_ask);
      const midpoint = (bid + ask) / 2;
      requireField(source <= received && received < kickoff && kickoff - source <= 300_000
        && ask > bid && ask - bid <= 0.10 + 1e-12 && number(raw.bid_size) >= 1 && number(raw.ask_size) >= 1
        && sameMoney(probability(raw.home_probability), yes === home ? midpoint : 1 - midpoint),
      'The pregame midpoint has an inconsistent quote, timestamp or team.');
      prior = { received, bid, ask, midpoint };
    }
    const play = context ? replayPlay(game, paired) : null;
    requireField(!paired || ((prior || (context && !shared)) && kickoff >= cutoff && forecast !== null && forecast >= kickoff && base !== null),
      'A paired NFL forecast is missing its pregame input or decision time.');
    const score = replayMetrics(game[baselineKey]), market = replayMetrics(game[variantKey]);
    return { id: text(game.game_id), home, away, yes, kickoff, prior, forecast, base, adjusted, paired, won, play,
      blockers, score, market, ticker: text(game.market_id), synced: count(game.synchronized_quote_samples) };
  });
  const score = replayMetrics(data[baselineKey]), market = replayMetrics(data[variantKey]);
  const matched = rows.filter((game) => game.paired);
  const scored = matched.filter((game) => game.won !== null);
  const blockers = reasons(data.closed_comparison_blockers);
  const closed = optional(data.holdout_delta_closed_pnl_usd);
  const marked = optional(data.session_delta_marked_pnl_usd);
  const status = text(data.session_status);
  const brier = (key: 'base' | 'adjusted') => scored.length
    ? scored.reduce((total, row) => total + (Number(row[key]) - Number(row.won)) ** 2, 0) / scored.length : null;
  const reconciles = (key: 'score' | 'market', totals: typeof score) =>
    (['fills', 'attempts', 'fees', 'marked', 'open'] as const).every((name) =>
      sameMoney(rows.reduce((sum, row) => sum + row[key][name], 0), totals[name]));
  requireField(matched.length === count(data.matched_games) && scored.length === count(data.scored_games)
    && sameMoney(brier('base'), optional(data[baselineKey + '_brier']))
    && sameMoney(brier('adjusted'), optional(data[variantKey + '_brier']))
    && reconciles('score', score) && reconciles('market', market)
    && sameMoney(marked, matched.length ? market.marked - score.marked : null),
  'NFL replay totals or forecasts do not reconcile with the games.');
  requireField((closed === null) === (blockers.length > 0) && (closed === null || (
    sameMoney(marked, closed) && scored.length > 0 && scored.length === rows.length && status === 'completed'
    && (data.recording_coverage === undefined || object(data.recording_coverage).status === 'covered')
    && rows.every((r) => r.blockers.length === 0 && r.synced > 0 && r.score.open <= 1e-9 && r.market.open <= 1e-9)
  )), 'A closed NFL result requires complete games and no open positions.');
  return { kind: 'nfl' as const, rows, status, blockers, closed, marked, matched: matched.length, shared, trained,
    scored: scored.length, baseBrier: brier('base'), adjustedBrier: brier('adjusted'), score, market, cutoff };
}

const NCAA_LEAGUES = ['ncaa_football', 'ncaa_basketball', 'ncaa_womens_basketball', 'ncaa_baseball', 'ncaa_hockey', 'ncaa_soccer'];
const NCAA_RESULTS = new Set([
  'no_subscribed_fixture', 'discovery_unavailable', 'no_matching_markets_in_window',
  'eligible_markets_not_subscribed', 'matched_markets_failed_quote_checks', 'no_fresh_two_sided_quotes',
  'no_paper_fills', 'no_settlement_observations', 'settlements_without_matching_open_paper_position',
  'fill_and_settlement_observations',
]);

function ncaaCohort(data: ObjectValue) {
  requireField(data.replay_verified_runs !== undefined && Array.isArray(data.leagues_missing_complete_position_settlement_recording),
    'This NCAA cohort report is incomplete or unsupported.');
  const leagues = Object.entries(object(data.leagues)).map(([league, value]) => {
    requireField(NCAA_LEAGUES.includes(league), 'The NCAA cohort contains an unknown league.');
    const entry = object(value);
    requireField(Array.isArray(entry.runs), 'The NCAA cohort is missing run observations.');
    const identities = new Set<string>();
    const runs = entry.runs.map((value) => {
      const row = object(value);
      const result = text(row.result);
      const runId = text(row.run_id), startedAt = count(row.started_at_ms);
      const identity = `${runId}/${startedAt}`;
      requireField(!identities.has(identity), 'An NCAA league contains the same run more than once.');
      identities.add(identity);
      requireField(NCAA_RESULTS.has(result) && typeof row.session_status === 'string'
        && typeof row.recording_coverage === 'string' && typeof row.market_data_coverage === 'string'
        && typeof row.processing_error_recorded === 'boolean', 'An NCAA run observation is invalid.');
      const laterRaw = row.after_capture;
      let later = null;
      if (laterRaw !== undefined && laterRaw !== null) {
        const after = object(laterRaw);
        requireField(after.source === 'public_venue_results_after_capture' && Array.isArray(after.by_event),
          'Later venue results are malformed.');
        const open = count(after.open_positions_at_stop), unresolved = count(after.unresolved_positions);
        const excluded = count(after.excluded_ambiguous_positions), traded = count(after.traded_games);
        const net = optional(after.net_pnl_if_held_to_settlement_usd);
        requireField(unresolved <= open && traded === after.by_event.length
          && (net !== null) === (traded > 0 && unresolved === 0 && excluded === 0),
        'Later venue results have inconsistent settlement totals.');
        later = { checkedAt: count(after.checked_at_ms), open, unresolved, excluded, traded,
          net };
      }
      return {
        runId, startedAt, sessionStatus: row.session_status,
        recordingCoverage: row.recording_coverage, marketDataCoverage: row.market_data_coverage,
        processingError: row.processing_error_recorded, result, later,
      };
    });
    const qualified = runs.some((run) => run.sessionStatus === 'completed'
      && run.recordingCoverage === 'covered' && run.marketDataCoverage === 'covered'
      && run.processingError === false && run.result === 'fill_and_settlement_observations');
    requireField(typeof entry.position_settlement_in_complete_recording === 'boolean'
      && entry.position_settlement_in_complete_recording === qualified,
    'NCAA qualification summary disagrees with its run observations.');
    return { league, qualified, runs };
  });
  const missing = data.leagues_missing_complete_position_settlement_recording.map(text);
  const expectedMissing = leagues.filter((league) => !league.qualified).map((league) => league.league).sort();
  requireField(new Set(missing).size === missing.length && JSON.stringify([...missing].sort()) === JSON.stringify(expectedMissing),
    'The NCAA missing league list disagrees with its run observations.');
  const verifiedRuns = count(data.replay_verified_runs);
  const observedRuns = new Set(leagues.flatMap((league) => league.runs.map((run) => run.runId + '/' + run.startedAt))).size;
  requireField(verifiedRuns >= observedRuns, 'The NCAA replay run count is smaller than its observations.');
  return { kind: 'ncaa-cohort' as const, verifiedRuns, missing, leagues };
}

function passiveGame(value: unknown, limit: number, cap: number | null) {
  const game = object(value), status = text(game.status), samples = count(game.samples);
  const ticker = text(game.ticker), league = text(game.league);
  const reasons = Object.entries(object(game.decisions)).map(([reason, n]) => ({ reason, n: count(n) }));
  requireField(samples <= limit && reasons.reduce((sum, item) => sum + item.n, 0) === samples,
    'Passive sample counts disagree with the recorded decisions.');
  const signal = game.signal === null ? null : object(game.signal);
  const bid = signal ? count(signal.bid_cents) : null;
  const passed = status === 'quote_recheck_passed';
  if (signal && bid !== null) {
    const time = count(signal.decision_at_ms), quote = count(signal.quote_at_ms);
    requireField(bid >= 1 && bid <= (cap ?? 99) && samples >= 2 && quote <= time && time - quote <= 5000
      && time === count(game.last_sample_at_ms) && quote >= count(game.subscribed_at_ms),
    'Passive signal exceeds its cap or has inconsistent timestamps.');
    if (passed) {
      const recheck = count(signal.recheck_received_at_ms);
      requireField(count(signal.recheck_entry) > count(signal.entry) && recheck > time && recheck - quote <= 15000,
        'A qualifying bid needs an independent, timely recheck.');
    }
  } else {
    requireField(!passed, 'Missing passive bid for a successful recheck.');
  }
  const outcome = game.result;
  requireField(outcome === null || outcome === 'yes' || outcome === 'no');
  const after = game.result_source === 'public_after_capture';
  if (outcome !== null) {
    requireField(after || game.result_source === 'recorded_settlement');
    const last = passed ? signal?.recheck_received_at_ms : game.last_sample_at_ms;
    requireField(count(game.result_at_ms) > (last === null ? 0 : count(last)));
  }
  const net = optional(game.if_fully_filled_net_cents);
  requireField((net !== null) === (passed && outcome !== null),
    'Only rechecked bids with a final result can show a full-fill estimate.');
  if (net !== null && bid !== null) {
    // This profile uses the Kalshi one-contract maker schedule, rounded up to a cent.
    const price = bid / 100, fee = Math.ceil(1.75 * price * (1 - price));
    requireField(net === (outcome === 'yes' ? 100 : 0) - bid - fee, 'Passive full-fill estimate conflicts with the bid.');
  }
  const first = game.first_forecast === null ? null : object(game.first_forecast);
  const forecast = first ? { model: probability(first.prior_ema), market: probability(first.midpoint) } : null;
  const name = game.away_team === undefined && game.home_team === undefined ? null
    : text(game.away_team) + ' at ' + text(game.home_team);
  return { name, ticker, team: text(game.yes_team), league, samples, bid, passed, status, reasons, outcome, after, net,
    forecast, event: text(game.event_key), entry: signal ? count(signal.entry) : null };
}

export function passiveBrier(rows: ReturnType<typeof passiveGame>[]) {
  const forecasts = rows.flatMap(({ forecast, outcome }) => forecast && outcome !== null
    ? [{ ...forecast, y: outcome === 'yes' ? 1 : 0 }] : []);
  const error = (side: 'model' | 'market') => forecasts.length
    ? forecasts.reduce((sum, f) => sum + (f[side] - f.y) ** 2, 0) / forecasts.length : null;
  return { games: forecasts.length, model: error('model'), market: error('market') };
}

function passiveComparison(data: ObjectValue) {
  const source = object(data.candidate), comparison = object(data.comparison);
  requireField(data.replay_verified === true && data.release_evidence === false && data.order_submitted === false
    && data.fills === null && data.net_pnl_usd === null && source.venue === 'kalshi'
    && source.strategy_id === 'mean_reversion_mm' && source.execution_profile === 'post_only_yes_one_contract_v1',
  'Expected a verified passive quote replay without orders, fills or actual P&L.');
  const limit = count(data.samples_per_fixture);
  const cap = data.max_bid_cents === null ? null : count(data.max_bid_cents);
  requireField(limit >= 2 && limit <= 900 && (cap === null || (cap > 0 && cap < 100)) && Array.isArray(comparison.games));
  const rows = comparison.games.map((row) => passiveGame(row, limit, cap));
  const brier = passiveBrier(rows), score = object(comparison.calibration);
  requireField(rows.length === count(comparison.fixtures)
    && new Set(rows.map((row) => row.ticker)).size === rows.length
    && new Set(rows.map((row) => row.league + '/' + row.event)).size === rows.length
    && rows.filter((row) => row.bid !== null).length === count(comparison.signals)
    && rows.filter((row) => row.outcome !== null).length === count(comparison.resolved)
    && brier.games === count(score.games) && sameMoney(brier.model, optional(score.prior_ema_brier))
    && sameMoney(brier.market, optional(score.midpoint_brier)),
  'Passive replay totals or calibration disagree with the listed games.');
  return { kind: 'passive' as const, limit, cap, rows };
}

function decodeReport(data: ObjectValue) {
  requireField(data.schema_version === 1,
    'Choose a version 1 JSON file from analyze-run, review-run, review-settlements, compare-nfl-prior, compare-nfl-context, compare-passive-entry or compare-sportsbook-research.');
  if (data.report === 'passive_entry_comparison') return passiveComparison(data);
  if (data.leagues_missing_complete_position_settlement_recording !== undefined) return ncaaCohort(data);
  if (data.mode === 'paper_research') {
    if (data.experiment === 'nfl_pregame_midpoint' || data.experiment === 'nfl_play_context') return nflComparison(data);
    return research(data);
  }
  if (Array.isArray(data.by_event)) return gameReport(data);
  requireField(data.mode === 'paper' && data.replay_verified === true && typeof data.run_id === 'string'
    && typeof object(data.execution).attempt_coverage_complete === 'boolean');
  number(object(data.performance).net_pnl_usd);
  number(object(data.risk).deployed_usd);
  return { kind: 'metrics' as const, data };
}

function recordingCoverage(data: ObjectValue) {
  if (data.recording_coverage === undefined) return null;
  const raw = object(data.recording_coverage);
  const status = text(raw.status), gaps = count(raw.gap_count);
  const longest = count(raw.longest_gap_ms), missing = count(raw.time_in_long_gaps_ms);
  const scheduled = count(raw.scheduled_window_ms), delay = count(raw.finalization_delay_ms);
  const threshold = count(raw.gap_threshold_ms), trailing = count(raw.trailing_gap_ms);
  requireField((gaps > 0) === (status === 'recording_gaps') && missing <= scheduled && trailing <= longest
    && (gaps > 0 ? missing >= longest && longest > threshold : missing === 0 && longest <= threshold),
  'Recording gaps conflict with the session window.');
  return { status, gaps, longest, missing, scheduled, delay, threshold, trailing };
}

export function parsePaperReport(value: unknown) {
  const data = object(value);
  const decoded = decodeReport(data);
  const coverage = recordingCoverage(data);
  const status = decoded.kind === 'games' || decoded.kind === 'nfl' ? decoded.status : data.session_status;
  const partial = status === 'interrupted' || status === 'processing_error'
    || (coverage !== null && coverage.status !== 'covered')
    || object(data.run).recording_coverage === 'recording_gaps'
    || (decoded.kind === 'games' && decoded.outage);
  return { ...decoded, coverage, partial };
}

export type PaperReport = ReturnType<typeof parsePaperReport>;
