import { useEffect, useState } from 'react';
import { Alert, Card, Table, Text } from '@mantine/core';
import { API_BASE_URL } from '../../config';
import { matchesLeague, usePresentationFilters } from '../../state/presentationFilters';

interface Candidate {
  sport?: string;
  strategy_id?: string;
  game: string;
  venue: string;
  market_id: string;
  outcome: string;
  proposition: string;
  ask: number | null;
  fair: number | null;
  edge: number | null;
  quote_age_ms: number | null;
  scoreboard_age_ms: number | null;
  reason: string;
}

interface Rankings {
  strategy_id?: string;
  enabled?: boolean;
  paper_fills: boolean;
  candidates: Candidate[];
}

function cents(value: number | null) {
  return value === null ? '—' : `${(value * 100).toFixed(1)}¢`;
}

function age(value: number | null) {
  return value === null ? '—' : `${(value / 1000).toFixed(1)}s`;
}

export function NflCandidatesPanel() {
  const [rankings, setRankings] = useState<Rankings | null>(null);
  const [failed, setFailed] = useState(false);
  const strategyIds = usePresentationFilters((state) => state.strategyIds);
  const leagues = usePresentationFilters((state) => state.leagues);
  const addMarketSports = usePresentationFilters((state) => state.addMarketSports);

  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function refresh() {
      try {
        const response = await fetch(`${API_BASE_URL}/nfl-candidates`, { signal: controller.signal });
        if (!response.ok) throw new Error('Candidate request failed');
        const next: Rankings | null = await response.json();
        if (!controller.signal.aborted) {
          setRankings(next);
          addMarketSports(next?.candidates.map((candidate) => ({
            marketId: candidate.market_id,
            sport: candidate.sport ?? 'nfl',
          })) ?? []);
          setFailed(false);
        }
      } catch {
        if (!controller.signal.aborted) setFailed(true);
      } finally {
        if (!controller.signal.aborted) timer = window.setTimeout(refresh, 3_000);
      }
    }
    void refresh();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [addMarketSports]);

  if (!rankings) return null;

  const strategyId = rankings.strategy_id ?? 'nfl_fair_value';
  if (strategyIds.length > 0 && !strategyIds.includes(strategyId)) return null;
  const candidates = rankings.candidates.filter((candidate) =>
    matchesLeague(leagues, strategyId, [candidate.market_id], { [candidate.market_id.toLowerCase()]: (candidate.sport ?? 'nfl').toLowerCase() }));

  return (
    <Card withBorder radius="md" p="md">
      <Text fw={600}>NFL fair-value estimates</Text>
      <Text size="sm" c="dimmed" mb="xs">
        {rankings.enabled === false ? 'Strategy paused.' : rankings.paper_fills ? 'Paper entries enabled.' : 'Candidate list only.'} Fair value starts at 50% and adjusts
        for score and regulation time remaining. Estimated edge includes modeled taker fees and adverse slippage.
      </Text>
      {failed && <Alert color="yellow">Candidate updates are temporarily unavailable.</Alert>}
      <Table.ScrollContainer minWidth={880}>
        <Table>
          <Table.Thead>
            <Table.Tr>
              <Table.Th>Game</Table.Th><Table.Th>Venue / contract</Table.Th>
              <Table.Th>Ask</Table.Th><Table.Th>Fair</Table.Th><Table.Th>Est. edge</Table.Th>
              <Table.Th>Quote / score age</Table.Th><Table.Th>Eligibility</Table.Th>
            </Table.Tr>
          </Table.Thead>
          <Table.Tbody>
            {candidates.map((row) => (
              <Table.Tr key={`${row.venue}:${row.market_id}:${row.outcome}`}>
                <Table.Td>{row.game}</Table.Td>
                <Table.Td>{row.venue} · {row.proposition}<Text size="xs" c="dimmed">{row.market_id}</Text></Table.Td>
                <Table.Td>{cents(row.ask)}</Table.Td>
                <Table.Td>{row.fair === null ? '—' : `${(row.fair * 100).toFixed(1)}%`}</Table.Td>
                <Table.Td>{cents(row.edge)}</Table.Td>
                <Table.Td>{age(row.quote_age_ms)} / {age(row.scoreboard_age_ms)}</Table.Td>
                <Table.Td>{rankings.enabled === false ? 'Strategy paused' : row.reason}</Table.Td>
              </Table.Tr>
            ))}
          </Table.Tbody>
        </Table>
      </Table.ScrollContainer>
      {candidates.length === 0 && <Text size="xs" c="dimmed" mt="xs">No candidates match the current filters.</Text>}
    </Card>
  );
}
