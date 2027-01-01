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

export function parsePaperReport(value: unknown) {
  const data = object(value);
  requireField(data.schema_version === 1,
    'Choose a version 1 JSON file from analyze-run, review-run, review-settlements or compare-sportsbook-research.');
  if (data.mode === 'paper_research') return research(data);
  if (Array.isArray(data.by_event)) return gameReport(data);
  requireField(data.mode === 'paper' && data.replay_verified === true && typeof data.run_id === 'string'
    && typeof object(data.execution).attempt_coverage_complete === 'boolean');
  number(object(data.performance).net_pnl_usd);
  number(object(data.risk).deployed_usd);
  return { kind: 'metrics' as const, data };
}

export type PaperReport = ReturnType<typeof parsePaperReport>;
