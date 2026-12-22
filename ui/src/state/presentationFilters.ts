import { create } from 'zustand';
import type { PnlPoint } from '../types/engine';

const STORAGE_KEY = 'strathub_presentation_filters';

type PersistedFilters = {
  strategyIds: string[];
  leagues: string[];
};

function loadFilters(): PersistedFilters {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { strategyIds: [], leagues: [] };
    const parsed = JSON.parse(raw) as Partial<PersistedFilters>;
    return {
      strategyIds: Array.isArray(parsed.strategyIds) ? parsed.strategyIds.filter((id): id is string => typeof id === 'string') : [],
      leagues: Array.isArray(parsed.leagues) ? parsed.leagues.filter((league): league is string => typeof league === 'string') : [],
    };
  } catch {
    return { strategyIds: [], leagues: [] };
  }
}

function persist(strategyIds: string[], leagues: string[]) {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify({ strategyIds, leagues }));
  } catch {
    // Filtering remains available for this session when storage is disabled.
  }
}

interface PresentationFilterState extends PersistedFilters {
  marketSports: Record<string, string>;
  setStrategyIds: (ids: string[]) => void;
  setLeagues: (leagues: string[]) => void;
  addMarketSports: (entries: Array<{ marketId: string; sport: string }>) => void;
  clear: () => void;
}

const initial = loadFilters();

export const usePresentationFilters = create<PresentationFilterState>((set) => ({
  ...initial,
  marketSports: {},
  setStrategyIds(strategyIds) {
    set((state) => {
      persist(strategyIds, state.leagues);
      return { strategyIds };
    });
  },
  setLeagues(leagues) {
    set((state) => {
      persist(state.strategyIds, leagues);
      return { leagues };
    });
  },
  addMarketSports(entries) {
    set((state) => {
      const changes = entries.filter(({ marketId, sport }) =>
        marketId && sport && state.marketSports[marketId.toLowerCase()] !== sport.toLowerCase());
      if (changes.length === 0) return state;
      const marketSports = { ...state.marketSports };
      for (const { marketId, sport } of changes) {
        marketSports[marketId.toLowerCase()] = sport.toLowerCase();
      }
      return { marketSports };
    });
  },
  clear() {
    set({ strategyIds: [], leagues: [] });
    persist([], []);
  },
}));

export function strategyLeague(strategyId: string): string | null {
  return strategyId === 'nfl_fair_value' || strategyId === 'nfl_in_game' ? 'nfl' : null;
}

export function instrumentLeague(instrument: string | undefined, marketSports: Record<string, string>): string | null {
  if (!instrument) return null;
  const normalized = instrument.toLowerCase();
  if (Object.hasOwn(marketSports, normalized)) return marketSports[normalized];
  const marketId = normalized.split(':')[1];
  return marketId && Object.hasOwn(marketSports, marketId) ? marketSports[marketId] : null;
}

export function matchesLeague(
  leagues: string[],
  strategyId: string | undefined,
  instruments: Array<string | undefined>,
  marketSports: Record<string, string>,
): boolean {
  if (leagues.length === 0) return true;
  const direct = instruments
    .map((instrument) => instrumentLeague(instrument, marketSports))
    .filter((sport): sport is string => sport !== null);
  const strategySport = strategyId ? strategyLeague(strategyId) : null;
  const sports = direct.length > 0 ? direct : [strategySport ?? 'unclassified'];
  return sports.some((sport) => leagues.includes(sport));
}

export function matchesPnlLeague(
  leagues: string[],
  strategyId: string,
  instruments: Array<string | undefined>,
  marketSports: Record<string, string>,
): boolean {
  if (leagues.length === 0) return true;
  const known = new Set<string>();
  let unclassified = false;
  for (const instrument of instruments) {
    if (!instrument) continue;
    const sport = instrumentLeague(instrument, marketSports);
    if (sport) known.add(sport);
    else unclassified = true;
  }
  if (known.size > 1 || (known.size === 1 && unclassified)) return false;
  const [knownSport] = known;
  const sport = knownSport ?? strategyLeague(strategyId);
  return sport !== null && leagues.includes(sport);
}

export function pnlSeriesForStrategy(
  id: string,
  onlyStrategyId: string | undefined,
  strategyPnl: Record<string, PnlPoint[]>,
  portfolioPnl: PnlPoint[],
): PnlPoint[] {
  const points = strategyPnl[id];
  if (points?.length) return points;
  return id === onlyStrategyId ? portfolioPnl : [];
}

export function pnlForView(point: PnlPoint, strategyIds: string[], leagues: string[]): number | undefined {
  return point.breakdown?.reduce((sum, row) => {
    const strategyMatches = strategyIds.length === 0 || strategyIds.includes(row.strategy_id);
    const leagueMatches = leagues.length === 0 || leagues.includes(row.sport ?? 'unclassified');
    return strategyMatches && leagueMatches ? sum + row.pnl_usd : sum;
  }, 0);
}
