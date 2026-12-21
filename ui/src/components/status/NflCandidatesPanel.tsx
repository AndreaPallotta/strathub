import { useEffect, useState } from 'react';
import { Alert, Card, Table, Text } from '@mantine/core';
import { API_BASE_URL } from '../../config';

interface Candidate {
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
  }, []);

  if (!rankings) return null;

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
            {rankings.candidates.map((row) => (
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
    </Card>
  );
}
