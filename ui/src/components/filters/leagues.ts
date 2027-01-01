export const LEAGUES = [
  { group: 'Football', items: [{ value: 'nfl', label: 'NFL' }, { value: 'ncaa_football', label: 'NCAA football' }] },
  { group: 'Basketball', items: [{ value: 'nba', label: 'NBA' }, { value: 'ncaa_basketball', label: 'NCAA men’s basketball' }, { value: 'ncaa_womens_basketball', label: 'NCAA women’s basketball' }] },
  { group: 'Baseball', items: [{ value: 'ncaa_baseball', label: 'NCAA baseball' }] },
  { group: 'Hockey', items: [{ value: 'nhl', label: 'NHL' }, { value: 'ncaa_hockey', label: 'NCAA men’s hockey' }] },
  { group: 'Soccer', items: [{ value: 'mls', label: 'MLS' }, { value: 'ncaa_soccer', label: 'NCAA men’s soccer' }] },
  { value: 'unclassified', label: 'Unclassified' },
];

const labels = new Map(LEAGUES.flatMap((entry) => entry.items ?? [entry])
  .map(({ value, label }) => [value, label] as const));

export const leagueLabel = (id: string) => labels.get(id) ?? id.replaceAll('_', ' ');
