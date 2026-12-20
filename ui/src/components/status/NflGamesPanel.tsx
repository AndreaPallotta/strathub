import { useEffect, useState } from 'react';
import { Alert, Card, Table, Text } from '@mantine/core';
import { API_BASE_URL } from '../../config';

interface TrackedGame {
  pair: { event_key: string; away_team: string; home_team: string; kickoff_ms: number };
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
  }, []);

  if (!games.length) return null;

  return (
    <Card withBorder radius="md" p="md">
      <Text fw={600} mb="xs">NFL games</Text>
      {failed && <Alert color="yellow">Game updates are temporarily unavailable.</Alert>}
      <Table.ScrollContainer minWidth={420}>
        <Table>
          <Table.Thead>
            <Table.Tr><Table.Th>Matchup</Table.Th><Table.Th>Score</Table.Th><Table.Th>Game state</Table.Th></Table.Tr>
          </Table.Thead>
          <Table.Tbody>
            {games.map(({ pair, state, mapping }) => {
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
