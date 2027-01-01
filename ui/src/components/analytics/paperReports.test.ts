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
  it('warns on missing time even when the recorder reported completion', () => {
    const recording = { status: 'recording_gaps', scheduled_window_ms: 300_000, gap_count: 2,
      time_in_long_gaps_ms: 95_000, longest_gap_ms: 70_000, trailing_gap_ms: 25_000, gap_threshold_ms: 15_000,
      finalization_delay_ms: 900_000 };
    const data = { ...settlement, session_status: 'completed', final_summary_present: true, recording_coverage: recording };
    expect(parsePaperReport(data)).toMatchObject({ partial: true, coverage: { gaps: 2, missing: 95_000, delay: 900_000 } });
    expect(() => parsePaperReport({ ...data, recording_coverage: { ...recording, status: 'covered' } })).toThrow(/gaps/);
    expect(() => parsePaperReport({ ...data, recording_coverage: { ...recording, time_in_long_gaps_ms: 350_000 } })).toThrow(/gaps/);
    const delayed = { ...recording, status: 'covered', gap_count: 0, longest_gap_ms: 5000,
      trailing_gap_ms: 3000, time_in_long_gaps_ms: 0 };
    expect(parsePaperReport({ ...data, recording_coverage: delayed })).toMatchObject({ partial: false });
  });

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
    expect(parsePaperReport(metrics)).toEqual({ kind: 'metrics', data: metrics, coverage: null, partial: false });
  });
});

describe('NCAA cohort qualification', () => {
  const run = {
    run_id: 'capture-1', started_at_ms: 1_800_000_000_000, session_status: 'completed',
    recording_coverage: 'covered', market_data_coverage: 'covered', processing_error_recorded: false,
    result: 'no_settlement_observations',
    after_capture: { source: 'public_venue_results_after_capture', checked_at_ms: 1_800_000_100_000,
      open_positions_at_stop: 2, unresolved_positions: 0, excluded_ambiguous_positions: 0,
      traded_games: 1, net_pnl_if_held_to_settlement_usd: 3, by_event: [{}] },
  };
  const cohort = {
    schema_version: 1, replay_verified_runs: 1, leagues_missing_complete_position_settlement_recording: ['ncaa_football'],
    leagues: { ncaa_football: { position_settlement_in_complete_recording: false, runs: [run] } },
  };

  it('keeps post-capture results separate and does not let them qualify a league', () => {
    expect(parsePaperReport(cohort)).toMatchObject({ kind: 'ncaa-cohort', missing: ['ncaa_football'],
      leagues: [{ qualified: false, runs: [{ later: { net: 3 }, result: 'no_settlement_observations' }] }] });
  });

  it('recomputes qualification and validates counts, booleans and missing leagues', () => {
    const qualifiedRun = { ...run, result: 'fill_and_settlement_observations', after_capture: null };
    const qualified = { ...cohort, leagues_missing_complete_position_settlement_recording: [],
      leagues: { ncaa_football: { position_settlement_in_complete_recording: true, runs: [qualifiedRun] } } };
    expect(parsePaperReport(qualified)).toMatchObject({ kind: 'ncaa-cohort', missing: [], leagues: [{ qualified: true }] });
    expect(() => parsePaperReport({ ...qualified, replay_verified_runs: 0 })).toThrow(/run count/);
    expect(() => parsePaperReport({ ...qualified, leagues_missing_complete_position_settlement_recording: ['ncaa_football'] })).toThrow(/missing league list/);
    expect(() => parsePaperReport({ ...qualified, leagues: { ncaa_football: {
      position_settlement_in_complete_recording: false, runs: [qualifiedRun],
    } } })).toThrow(/qualification summary/);
  });

  it('rejects duplicate league runs and inconsistent post-capture totals', () => {
    expect(() => parsePaperReport({ ...cohort, leagues: { ncaa_football: {
      position_settlement_in_complete_recording: false, runs: [run, run],
    } } })).toThrow(/same run more than once/);
    const inconsistent = { ...run, after_capture: { ...run.after_capture,
      unresolved_positions: 1, net_pnl_if_held_to_settlement_usd: 3 } };
    expect(() => parsePaperReport({ ...cohort, leagues: { ncaa_football: {
      position_settlement_in_complete_recording: false, runs: [inconsistent],
    } } })).toThrow(/settlement totals/);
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

describe('NFL midpoint replays', () => {
  const first = { side: 'buy', outcome: 'yes', venue: 'kalshi', price: 0.17, quantity: 5,
    market_id: 'K', fee_usd: 0.05, received_at_ms: 1_350 };
  const baseline = { attempts: 1, fills: 1, fees_usd: 0.05, open_contracts: 0,
    first_fill: first, net_marked_pnl_usd: -0.9 };
  const candidate = { attempts: 0, fills: 0, fees_usd: 0, open_contracts: 0,
    first_fill: null, net_marked_pnl_usd: 0 };
  const quote = { source_at_ms: 850, received_at_ms: 900, yes_bid: 0.16, yes_ask: 0.18,
    bid_size: 2, ask_size: 4, home_probability: 0.83 };
  const game = { game_id: 'game', home_team: 'CIN', away_team: 'BAL', kalshi_yes_team: 'BAL',
    market_id: 'K', kickoff_ms: 1_000, forecast_at_ms: 1_100, home_won: true, paired: true,
    score_clock_home_probability: 0.5, midpoint_home_probability: 0.83, pregame_midpoint: quote,
    score_clock: baseline, with_midpoint: candidate, synchronized_quote_samples: 5, closed_comparison_blockers: [] };
  const report = { schema_version: 1, experiment: 'nfl_pregame_midpoint', mode: 'paper_research',
    session_status: 'completed', replay_verified: true, holdout_start_ms: 100,
    score_clock: baseline, with_midpoint: candidate, games: [game], matched_games: 1, scored_games: 1,
    score_clock_brier: 0.25, with_midpoint_brier: 0.0289, closed_comparison_blockers: [],
    session_delta_marked_pnl_usd: 0.9, holdout_delta_closed_pnl_usd: 0.9 };

  it('checks chronology and compares a complete play with the correct baseline', () => {
    const model = { model: 'score_clock_with_fitted_play_context', train_games: 50, train_rows: 900,
      training_label_timing_verified: true, holdout_start_ms: 100, latest_training_label_bound_ms: 99,
      context_only_weights: [0.1, 0, 0.25, 0.2, 0.1, 0.01] };
    const row = { ...game, play_coverage: { complete_play_updates: 1, fresh_updates: 2 },
      first_play_input: { home_has_possession: true, down: 2, yards_to_go: 4, yards_to_end_zone: 30,
        home_timeouts: 1, away_timeouts: 3 },
      context_home_probability: 0.83, with_play_context: candidate };
    const plain = { ...report, experiment: 'nfl_play_context', benchmark: model, shared_pregame_midpoint: false,
      games: [{ ...row, pregame_midpoint: null }], with_play_context: candidate, with_play_context_brier: 0.0289 };
    expect(parsePaperReport(plain)).toMatchObject({ trained: { games: 50 }, shared: false,
      rows: [{ play: { complete: 1, total: 2, input: { down: 2 } } }] });
    const shared = { ...plain, shared_pregame_midpoint: true,
      session_delta_marked_pnl_usd: 0, holdout_delta_closed_pnl_usd: 0, games: [row] };
    expect(parsePaperReport(shared)).toMatchObject({ shared: true, marked: 0, closed: 0 });
    expect(() => parsePaperReport({ ...plain, shared_pregame_midpoint: true })).toThrow();
    expect(() => parsePaperReport({ ...plain, benchmark: { ...model, latest_training_label_bound_ms: 100 } })).toThrow();
    expect(() => parsePaperReport({ ...plain, games: [{ ...row, first_play_input: null }] })).toThrow(/coverage/);
  });

  it('reconciles marked and closed results and displays both sides of the same game', () => {
    const parsed = parsePaperReport(report);
    if (parsed.kind !== 'nfl') throw new Error('wrong report type');
    expect(parsed.adjustedBrier).toBeCloseTo(0.0289);
    expect(parsed.rows[0].prior?.midpoint).toBeCloseTo(0.17);
    expect(parsed.score.first?.fee).toBe(0.05);
    expect(parsed.market.first).toBeNull();
    expect(parsed.closed).toBe(0.9);
  });

  it('keeps incomplete results separate from a closed P&L change', () => {
    const open = { ...baseline, open_contracts: 5 };
    const incomplete = { ...report, score_clock: open, scored_games: 0,
      games: [{ ...game, score_clock: open, home_won: null, closed_comparison_blockers: ['residual_exposure'] }],
      closed_comparison_blockers: ['no_scored_games'], score_clock_brier: null,
      with_midpoint_brier: null, holdout_delta_closed_pnl_usd: null };
    expect(parsePaperReport(incomplete)).toMatchObject({ kind: 'nfl', closed: null, marked: 0.9 });
    expect(() => parsePaperReport({ ...incomplete, holdout_delta_closed_pnl_usd: 0.9 })).toThrow(/closed NFL/);
    expect(() => parsePaperReport({ ...report, score_clock: open, games: [{ ...game, score_clock: open }] })).toThrow(/closed NFL/);
  });

  it('accepts an unmatched replay without imputing a probability or profit difference', () => {
    const missing = { ...report, with_midpoint: baseline, matched_games: 0, scored_games: 0,
      games: [{ ...game, with_midpoint: baseline, paired: false, pregame_midpoint: null, midpoint_home_probability: null,
        closed_comparison_blockers: ['no_eligible_pregame_midpoint'] }],
      score_clock_brier: null, with_midpoint_brier: null, closed_comparison_blockers: ['no_scored_games'],
      session_delta_marked_pnl_usd: null, holdout_delta_closed_pnl_usd: null };
    expect(parsePaperReport(missing)).toMatchObject({ kind: 'nfl', matched: 0, marked: null });
    expect(() => parsePaperReport({ ...missing, session_delta_marked_pnl_usd: 0 })).toThrow();
  });

  it('rejects stale or mislabeled evidence and inconsistent totals', () => {
    for (const change of [{ home_probability: 0.17 }, { received_at_ms: 1_000 }, { bid_size: 0.5 }, { yes_bid: 0.2 }]) {
      expect(() => parsePaperReport({ ...report, games: [{ ...game, pregame_midpoint: { ...quote, ...change } }] })).toThrow(/midpoint/);
    }
    for (const change of [{ scored_games: 0 }, { score_clock_brier: 0.24 }, { score_clock: candidate },
      { replay_verified: false }, { session_delta_marked_pnl_usd: 0.89 }]) {
      expect(() => parsePaperReport({ ...report, ...change })).toThrow();
    }
  });
});

describe('passive quote replays', () => {
  const bid = {
    league: 'ncaa_football', ticker: 'KXNCAAFGAME-ABC-DEF', event_key: 'espn-123', yes_team: 'DEF',
    samples: 2, decisions: { seed: 1, eligible: 1 }, subscribed_at_ms: 100, last_sample_at_ms: 1400,
    signal: { bid_cents: 44, entry: 2, decision_at_ms: 1400, quote_at_ms: 1300, recheck_entry: 4, recheck_received_at_ms: 2600 },
    result: 'yes', result_source: 'public_after_capture', result_at_ms: 5000, if_fully_filled_net_cents: 55,
    first_forecast: { prior_ema: 0.5, midpoint: 0.6 }, status: 'quote_recheck_passed',
  };
  const report = {
    schema_version: 1, report: 'passive_entry_comparison', replay_verified: true, release_evidence: false,
    order_submitted: false, fills: null, net_pnl_usd: null, samples_per_fixture: 30, max_bid_cents: 50,
    candidate: { venue: 'kalshi', strategy_id: 'mean_reversion_mm', execution_profile: 'post_only_yes_one_contract_v1' },
    comparison: {
      games: [bid], fixtures: 1, signals: 1, resolved: 1,
      calibration: { games: 1, prior_ema_brier: 0.25, midpoint_brier: 0.16 },
    },
  };
  function withBid(fields: Record<string, unknown>) {
    return { ...report, comparison: { ...report.comparison, games: [{ ...bid, ...fields }] } };
  }

  it('keeps a conditional payout separate from a fill', () => {
    expect(parsePaperReport(report)).toMatchObject({
      kind: 'passive', rows: [{ passed: true, after: true, bid: 44, net: 55, entry: 2 }],
    });
    for (const fields of [{ fills: 1 }, { net_pnl_usd: 0.55 }, { order_submitted: true }, { release_evidence: true }]) {
      expect(() => parsePaperReport({ ...report, ...fields })).toThrow();
    }
  });

  it('rejects unsupported claims, stale rechecks and inconsistent forecast totals', () => {
    for (const fields of [
      { status: 'missing_recheck' }, { samples: 1 }, { result: 'no' }, { if_fully_filled_net_cents: 56 },
      { signal: { ...bid.signal, bid_cents: 55 } }, { signal: { ...bid.signal, recheck_entry: 2 } },
      { signal: { ...bid.signal, recheck_received_at_ms: 18000 } },
      { first_forecast: { prior_ema: 0.1, midpoint: 0.6 } },
    ]) expect(() => parsePaperReport(withBid(fields))).toThrow();
  });

  it('retains no-bid observations in calibration without showing economic results', () => {
    const quiet = withBid({ signal: null, status: 'subscription_ended', if_fully_filled_net_cents: null });
    quiet.comparison.signals = 0;
    expect(parsePaperReport(quiet)).toMatchObject({ kind: 'passive', rows: [{ bid: null, net: null, passed: false }] });
  });
});
