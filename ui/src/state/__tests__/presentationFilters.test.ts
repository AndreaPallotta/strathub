import { describe, expect, it } from 'vitest';
import { instrumentLeague, matchesLeague, matchesPnlLeague, pnlSeriesForStrategy } from '../presentationFilters';

const markets = { 'game-123': 'nba', 'kxnflgame-a': 'nfl' };

describe('league filters', () => {
  it('identifies exact venue instruments without matching the venue or outcome', () => {
    expect(instrumentLeague('Polymarket:GAME-123:yes', markets)).toBe('nba');
    expect(instrumentLeague('GAME-123', markets)).toBe('nba');
    expect(instrumentLeague('kalshi:123:yes', { kalshi: 'nba', yes: 'nfl' })).toBeNull();
    expect(instrumentLeague('__proto__', markets)).toBeNull();
  });

  it('keeps unclassified strategies visible while withholding unsplittable PnL', () => {
    expect(matchesLeague(['unclassified'], 'generic', [], markets)).toBe(true);
    expect(matchesPnlLeague(['unclassified'], 'generic', [], markets)).toBe(false);
    expect(matchesLeague(['nfl'], 'nfl_fair_value', [], markets)).toBe(true);
    expect(matchesPnlLeague(['nfl'], 'nfl_fair_value', [], markets)).toBe(true);
    expect(matchesLeague(['nfl'], 'nfl_in_game', [], markets)).toBe(true);
    expect(matchesLeague(['nba'], 'nfl_in_game', [], markets)).toBe(false);
    expect(matchesPnlLeague(['nba'], 'generic', ['game-123', 'other-market'], markets)).toBe(false);
    expect(matchesPnlLeague(['nba'], 'generic', ['game-123', 'kxnflgame-a'], markets)).toBe(false);
  });
});

it('uses portfolio PnL only when the engine has a sole strategy', () => {
  const portfolio = [{ t: 100, pnl: 3 }];
  const strategy = [{ t: 100, pnl: 2 }];
  expect(pnlSeriesForStrategy('nfl', 'nfl', {}, portfolio)).toEqual(portfolio);
  expect(pnlSeriesForStrategy('nfl', undefined, {}, portfolio)).toEqual([]);
  expect(pnlSeriesForStrategy('nfl', 'nfl', { nfl: strategy }, portfolio)).toEqual(strategy);
});
