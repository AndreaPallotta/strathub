import type { PnlPoint } from '../../types/engine';

const MAX_CHART_POINTS = 1000;

export function chartPoints(points: PnlPoint[]): [number, number][] {
  if (points.length <= MAX_CHART_POINTS) return points.map(({ t, pnl }) => [t, pnl]);

  // Keep both ends and each bucket's high and low in time order.
  const buckets = (MAX_CHART_POINTS - 2) / 2;
  const result: [number, number][] = [[points[0].t, points[0].pnl]];
  for (let i = 0; i < buckets; i++) {
    const start = 1 + Math.floor(i * (points.length - 2) / buckets);
    const end = 1 + Math.floor((i + 1) * (points.length - 2) / buckets);
    let low = start;
    let high = start;
    for (let j = start + 1; j < end; j++) {
      if (points[j].pnl < points[low].pnl) low = j;
      if (points[j].pnl > points[high].pnl) high = j;
    }
    for (const index of low === high ? [low] : [Math.min(low, high), Math.max(low, high)]) {
      result.push([points[index].t, points[index].pnl]);
    }
  }
  const latest = points[points.length - 1];
  result.push([latest.t, latest.pnl]);
  return result;
}
