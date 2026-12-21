import { useEffect, useState } from 'react';
import { Alert, Card, Table, Text } from '@mantine/core';
import { API_BASE_URL } from '../../config';
import { usePresentationFilters } from '../../state/presentationFilters';

interface TrackedGame {
  pair: {
    event_key: string;
    away_team: string;
    home_team: string;
    kickoff_ms: number;
    sport?: string;
    kalshi_market_id?: string | null;
    polymarket_market_id?: string | null;
    polymarket_yes_token_id?: string | null;
    polymarket_no_token_id?: string | null;
  };
  sport?: string;
  mapping: string;
  state: {
    status: string;
    period: number | null;
    clock_seconds: number | null;
    away_score: number | null;
    home_score: number | null;
    observed_at_ms: number;
  } | null;
}

export function NflGamesPanel() {
  const [games, setGames] = useState<TrackedGame[]>([]);
  const [failed, setFailed] = useState(false);
  const leagues = usePresentationFilters((state) => state.leagues);
  const addMarketSports = usePresentationFilters((state) => state.addMarketSports);

  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function refresh() {
      try {
        const response = await fetch(`${API_BASE_URL}/games`, { signal: controller.signal });
        if (!response.ok) throw new Error('Game state request failed');
        const next: TrackedGame[] = await response.json();
        if (!controller.signal.aborted) {
          setGames(next);
          addMarketSports(next.flatMap((game) => {
            const sport = game.sport ?? game.pair.sport ?? 'nfl';
            return [game.pair.kalshi_market_id, game.pair.polymarket_market_id,
              game.pair.polymarket_yes_token_id, game.pair.polymarket_no_token_id]
              .filter((marketId): marketId is string => typeof marketId === 'string' && marketId.length > 0)
              .map((marketId) => ({ marketId, sport }));
          }));
          setFailed(false);
        }
      } catch {
        if (!controller.signal.aborted) setFailed(true);
      } finally {
        if (!controller.signal.aborted) timer = window.setTimeout(refresh, 5_000);
      }
    }
    void refresh();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [addMarketSports]);

  const filteredGames = games.filter((game) => leagues.length === 0 || leagues.includes(game.sport ?? game.pair.sport ?? 'nfl'));
  if (!games.length || filteredGames.length === 0) return null;

  return (
    <Card withBorder radius="md" p="md">
      <Text fw={600} mb="xs">Tracked games</Text>
      {failed && <Alert color="yellow">Game updates are temporarily unavailable.</Alert>}
      <Table.ScrollContainer minWidth={420}>
        <Table>
          <Table.Thead>
            <Table.Tr><Table.Th>Matchup</Table.Th><Table.Th>Score</Table.Th><Table.Th>Game state</Table.Th></Table.Tr>
          </Table.Thead>
          <Table.Tbody>
            {filteredGames.map(({ pair, state, mapping }) => {
              const stale = state && Date.now() - state.observed_at_ms > 30_000;
              const seconds = state?.clock_seconds;
              const clock = seconds == null ? '' : ` · ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
              return (
                <Table.Tr key={pair.event_key}>
                  <Table.Td>{pair.away_team} at {pair.home_team}</Table.Td>
                  <Table.Td>{state?.away_score != null && state.home_score != null
                    ? `${state.away_score}–${state.home_score}` : '—'}</Table.Td>
                  <Table.Td>{!state ? mapping : stale ? 'Scoreboard update overdue'
                    : state.status === 'in_progress' ? `Period ${state.period ?? '—'}${clock}`
                    : state.status === 'scheduled' ? new Date(pair.kickoff_ms).toLocaleString() : state.status}</Table.Td>
                </Table.Tr>
              );
            })}
          </Table.Tbody>
        </Table>
      </Table.ScrollContainer>
    </Card>
  );
}
