import { describe, expect, it } from 'vitest';
import { chartPoints } from './chartPoints';

describe('chartPoints', () => {
  it('keeps small windows intact', () => {
    expect(chartPoints([])).toEqual([]);
    expect(chartPoints([{ t: 10, pnl: -1 }, { t: 20, pnl: 2 }])).toEqual([[10, -1], [20, 2]]);
  });

  it('bounds a full history while preserving endpoints, spikes and chronological order', () => {
    const points = Array.from({ length: 20_000 }, (_, t) => ({ t, pnl: Math.sin(t) }));
    points[6000].pnl = 15;
    points[6001].pnl = -18;
    const sampled = chartPoints(points);

    expect(sampled.length).toBeLessThanOrEqual(1000);
    expect(sampled.at(0)).toEqual([0, points[0].pnl]);
    expect(sampled.at(-1)).toEqual([19_999, points[19_999].pnl]);
    expect(sampled).toContainEqual([6000, 15]);
    expect(sampled).toContainEqual([6001, -18]);
    expect(sampled.every(([t], i) => i === 0 || sampled[i - 1][0] < t)).toBe(true);
  });
});
