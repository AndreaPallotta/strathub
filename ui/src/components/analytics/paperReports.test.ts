import { describe, expect, it } from 'vitest';
import { parsePaperReport, summarizeGames } from './paperReports';

const closed = {
  game: { sport: 'nba', away_team: 'HOU', home_team: 'LAL' }, fills: 4,
  fees_usd: 0.1, net_mark_to_market_pnl_usd: 0.4,
  unresolved_positions: 0, net_pnl_if_held_to_settlement_usd: 0.4,
};
const open = {
  game: { sport: 'nhl', away_team: 'SEA', home_team: 'VAN' }, fills: 2,
  fees_usd: 0.15, net_mark_to_market_pnl_usd: -0.2,
  unresolved_positions: 1, net_pnl_if_held_to_settlement_usd: null,
};
const review = {
  schema_version: 1, run: { status: 'interrupted', id: 'trial', last_recorded_at_ms: 33, market_data_coverage: 'input_outages' },
  replay: { status: 'verified_prefix', through_entry: 99, processing_error_recorded: false },
  by_event: [closed, open], accounting: { fees_usd: 0.25, total_pnl_usd: 0.20, fills: 6 },
};
const settlement = {
  schema_version: 1, run_id: 'trial', source: 'public_venue_results_after_capture', mode: 'paper',
  verified_through_entry: 99, checked_at_ms: 111, last_recorded_at_ms: 33,
  final_summary_present: false, last_recorded_pnl_usd: 0.20, fees_already_paid_usd: 0.25,
  by_event: [closed, { ...open, unresolved_positions: 0, net_pnl_if_held_to_settlement_usd: -0.4 }],
  hold_to_settlement: { unresolved_positions: 0, net_pnl_if_held_to_settlement_usd: 0 },
};

describe('local paper reviews', () => {
  it('retains verified prefixes, missing results and exact filtered values', () => {
    const parsed = parsePaperReport(review);
    if (parsed.kind !== 'games') throw new Error('wrong report type');
    expect(parsed.outage).toBe(true);
    expect(summarizeGames(parsed.rows)).toEqual({ fills: 6, marked: 0.2, fees: 0.25, held: null, pending: 1 });
    expect(summarizeGames(parsed.rows.filter((r) => r.league === 'nba'))).toEqual({
      fills: 4, marked: 0.4, fees: 0.1, held: 0.4, pending: 0,
    });
  });

  it('keeps a confirmed zero separate from pending, including older reports', () => {
    const parsed = parsePaperReport(settlement);
    if (parsed.kind !== 'games') throw new Error('wrong report type');
    expect(parsed.status).toBe('interrupted');
    expect(summarizeGames(parsed.rows).held).toBe(0);
    expect(parsed.checkedAt).toBe(111);
  });

  it('does not invent a game for an ambiguous market', () => {
    const unknown = { ...open, game: null, markets: [{ venue: 'kalshi', market_id: 'ABC' }] };
    const parsed = parsePaperReport({ ...review, by_event: [closed, unknown] });
    if (parsed.kind !== 'games') throw new Error('wrong report type');
    expect(parsed.rows[1].name).toBe('kalshi · ABC');
    expect(parsed.rows[1].league).toBe('unclassified');
  });

  it.each([
    { ...review, replay: { ...review.replay, processing_error_recorded: true } },
    { ...review, replay: { ...review.replay, status: 'unverified' } },
    { ...settlement, replay_verified: false }, { ...settlement, mode: 'live' },
    { ...settlement, fees_already_paid_usd: -0.3 }, { ...settlement, last_recorded_pnl_usd: 0.34 },
    { ...settlement, by_event: [open, closed] }, { ...review, by_event: [] },
    { ...review, by_event: [closed, { ...open, net_pnl_if_held_to_settlement_usd: 0 }] },
  ])('rejects inconsistent or unsupported financial summaries %#', (report) => {
    expect(() => parsePaperReport(report)).toThrow();
  });

  it('preserves the existing analytics importer', () => {
    const metrics = { schema_version: 1, mode: 'paper', run_id: 'original', replay_verified: true,
      execution: { attempt_coverage_complete: false }, risk: { deployed_usd: 0 }, performance: { net_pnl_usd: 0 } };
    expect(parsePaperReport(metrics)).toEqual({ kind: 'metrics', data: metrics });
  });
});

it('shows unscored research separately from a verified no-trade', () => {
  const sample = { league: 'nba', game: closed.game, market_id: 'K', market_home_probability: 0.4,
    sportsbook_home_probability: 0.41, sportsbook_execution: { status: 'no_edge', outcome: 'yes', edge_usd: -0.02, net_pnl_usd: null },
    home_won: null, label_status: 'awaiting_final_score' };
  const report = { mode: 'paper_research', schema_version: 1, verified_runs: 1, rows: [sample],
    snapshots: [{ quota: { cost: null } }], coverage: [{ pregame_fixtures: [{ league: 'nba', event_key: 'two', status: 'missing_book' }] }],
    leagues: { nba: { time_aligned_games: 1, scored_games: 0, sportsbook_brier: null,
      kalshi_midpoint_brier: null, paired_economic_games: 0, paired_delta_net_pnl_usd: null } } };
  const parsed = parsePaperReport(report);
  if (parsed.kind !== 'research') throw new Error('wrong report type');
  expect(parsed.rows[0].net).toBeNull();
  expect(parsed.credits).toBeNull();
  expect(parsed.skipped[0].name).toBe('two');
  const policy = { minimum_edge_usd: 0.02 };
  const home = { ...sample, game: { ...closed.game, kalshi_yes_team: 'HOU' },
    sportsbook_execution: { ...sample.sportsbook_execution, outcome: 'no', edge_usd: 0.0031 } };
  const threshold = parsePaperReport({ ...report, policy, rows: [home] });
  if (threshold.kind !== 'research') throw new Error('wrong report type');
  expect(threshold.minimumEdge).toBe(0.02);
  expect(threshold.rows[0].team).toBe('LAL');
  expect(() => parsePaperReport({ ...report, policy, rows: [{ ...home,
    sportsbook_execution: { ...home.sportsbook_execution, edge_usd: 0.03 } }] })).toThrow(/minimum edge/);
  expect(() => parsePaperReport({ ...report, rows: [{ ...sample, sportsbook_execution: { ...sample.sportsbook_execution, net_pnl_usd: 0 } }] })).toThrow();
});
