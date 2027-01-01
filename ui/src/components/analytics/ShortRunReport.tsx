import { useState, type ReactNode } from 'react';
import {
  Alert, Badge, Box, Button, Group, Paper, SegmentedControl, SimpleGrid, Stack, Table, Text, Title,
} from '@mantine/core';
import { leagueLabel } from '../filters/leagues';
import { type PaperReport, summarizeGames } from './paperReports';

const money = new Intl.NumberFormat(undefined, { style: 'currency', currency: 'USD' });
const dollars = (amount: number) => money.format(Math.abs(amount) < 0.000001 ? 0 : amount);
const color = (amount: number | null) => amount && Math.abs(amount) > 0.000001
  ? amount < 0 ? 'red.4' : 'teal.4' : undefined;
const label = (id: string) => id.replaceAll('_', ' ');

function Metric({ title, children, detail, tone }: {
  title: string; children: ReactNode; detail: string; tone?: string;
}) {
  return (
    <Paper withBorder p="md" radius="md">
      <Text size="xs" c="dimmed" fw={600} tt="uppercase">{title}</Text>
      <Text fw={650} fz="xl" c={tone} my={4} style={{ fontVariantNumeric: 'tabular-nums' }}>{children}</Text>
      <Text size="xs" c="dimmed">{detail}</Text>
    </Paper>
  );
}

function Net({ amount }: { amount: number | null }) {
  if (amount === null) return <Text size="sm" c="dimmed">Pending</Text>;
  return <Text size="sm" fw={600} c={color(amount)}>{dollars(amount)}</Text>;
}

type Report = Exclude<PaperReport, { kind: 'metrics' }>;

function LeagueFilter({ leagues, value, onChange }: {
  leagues: string[]; value: string[]; onChange: (leagues: string[]) => void;
}) {
  const options = Array.from(new Set(leagues)).sort();
  if (options.length < 2) return null;
  return (
    <Group gap="xs" role="group" aria-label="Filter report by league">
      <Button size="compact-sm" variant={value.length ? 'subtle' : 'light'} aria-pressed={!value.length}
        onClick={() => onChange([])}>All leagues</Button>
      {options.map((league) => {
        const active = value.includes(league);
        return (
          <Button key={league} size="compact-sm" variant={active ? 'light' : 'default'} aria-pressed={active}
            onClick={() => onChange(active ? value.filter((key) => key !== league) : [...value, league])}>
            {leagueLabel(league)}
          </Button>
        );
      })}
    </Group>
  );
}

function GameReport({ report }: { report: Extract<Report, { kind: 'games' }> }) {
  const [selected, setSelected] = useState<string[]>([]);
  const [sort, setSort] = useState('marked');
  const rows = report.rows.filter((row) => !selected.length || selected.includes(row.league));
  const totals = summarizeGames(rows);
  const groupName = rows.some((row) => row.league === 'unclassified') ? 'group' : 'game';
  const byHeld = sort === 'held';
  const value = (row: typeof rows[number]) => byHeld ? row.held : row.marked;
  rows.sort((a, b) => (value(a) ?? Infinity) - (value(b) ?? Infinity));
  const peak = rows.reduce((max, row) => Math.max(max, Math.abs(value(row) ?? 0)), 0);
  return (
    <Stack gap="md">
      <Group gap="xs">
        <Badge variant="light" color={report.status === 'completed' ? 'teal' : 'yellow'}>{label(report.status)}</Badge>
        <Text size="sm" c="dimmed" style={{ overflowWrap: 'anywhere' }}>
          {report.runId}{report.lastAt !== null && ' · Last recorded ' + new Date(report.lastAt).toLocaleString()}
        </Text>
      </Group>
      {(report.status === 'interrupted' || report.outage) && (
        <Alert color="yellow" title="Partial recording">
          This review covers the recorded events only. {report.outage && 'The run had a market data outage.'}
        </Alert>
      )}
      <LeagueFilter leagues={report.rows.map((row) => row.league)} value={selected} onChange={setSelected} />
      <SimpleGrid cols={{ base: 2, md: 4 }}>
        <Metric title="Last marked P&L" detail="Includes open positions" tone={color(totals.marked)}>
          {dollars(totals.marked)}
        </Metric>
        <Metric title="If held to settlement" tone={color(totals.held)}
          detail={totals.pending ? totals.pending + ' unresolved position' + (totals.pending === 1 ? '' : 's') : 'After recorded fees'}>
          {totals.held === null ? 'Pending' : dollars(totals.held)}
        </Metric>
        <Metric title="Fees" detail="Included in both totals">{dollars(totals.fees)}</Metric>
        <Metric title="Paper fills" detail={rows.length + ' ' + groupName + (rows.length === 1 ? '' : 's')}>{totals.fills.toLocaleString()}</Metric>
      </SimpleGrid>
      {report.checkedAt !== null ? (
        <Text size="sm" c="dimmed">
          Public results checked {new Date(report.checkedAt).toLocaleString()}. The settlement projection assumes all open contracts were held.
        </Text>
      ) : totals.pending > 0 && (
        <Text size="sm" c="dimmed">
          To check open contracts after the games finish, run <code>strathub review-settlements BUNDLE</code> and open its JSON report.
        </Text>
      )}
      <Paper withBorder p="md" radius="md">
        <Group justify="space-between" mb="sm">
          <Title order={3}>Net results by game</Title>
          <SegmentedControl size="xs" value={sort} onChange={setSort} data={[
            { value: 'marked', label: 'Rank by last marks' }, { value: 'held', label: 'Rank if held' },
          ]} />
        </Group>
        {!rows.length ? <Text c="dimmed">No trades were recorded.</Text> : (
          <Table.ScrollContainer minWidth={270} maxHeight={500}>
            <Table striped highlightOnHover stickyHeader verticalSpacing="sm" horizontalSpacing="xs" style={{ fontVariantNumeric: 'tabular-nums' }}>
              <Table.Thead>
                <Table.Tr><Table.Th>Game</Table.Th><Table.Th ta="right" visibleFrom="sm">Fills</Table.Th>
                  <Table.Th ta="right" visibleFrom="sm">Fees</Table.Th><Table.Th ta="right">Last marks</Table.Th>
                  <Table.Th ta="right">If held</Table.Th><Table.Th w="20%" visibleFrom="sm">Relative P&amp;L</Table.Th>
                </Table.Tr>
              </Table.Thead>
              <Table.Tbody>
                {rows.map((row, i) => {
                  const net = value(row);
                  const width = peak && net !== null ? 50 * Math.abs(net) / peak : 0;
                  return (
                    <Table.Tr key={i}>
                      <Table.Td title={row.markets.join(', ')}>
                        <Text size="sm" fw={600}>{row.name}</Text>
                        <Text size="xs" c="dimmed">{leagueLabel(row.league)}</Text>
                        <Text size="xs" c="dimmed" hiddenFrom="sm">
                          {row.fills} {row.fills === 1 ? 'fill' : 'fills'} · {dollars(row.fees)} fees
                        </Text>
                      </Table.Td>
                      <Table.Td ta="right" visibleFrom="sm">{row.fills}</Table.Td>
                      <Table.Td ta="right" visibleFrom="sm">{dollars(row.fees)}</Table.Td>
                      <Table.Td ta="right"><Net amount={row.marked} /></Table.Td>
                      <Table.Td ta="right"><Net amount={row.held} /></Table.Td>
                      <Table.Td visibleFrom="sm">
                        {net !== null && (
                          <Box pos="relative" h={18} aria-hidden>
                            <Box pos="absolute" left="50%" w={1} h="100%" bg="gray.6" />
                            <Box pos="absolute" left={(net < 0 ? 50 - width : 50) + '%'} top={5}
                              w={width + '%'} h={8} bg={color(net)} style={{ borderRadius: 3 }} />
                          </Box>
                        )}
                      </Table.Td>
                    </Table.Tr>
                  );
                })}
              </Table.Tbody>
            </Table>
          </Table.ScrollContainer>
        )}
      </Paper>
    </Stack>
  );
}

function ResearchReport({ report }: { report: Extract<Report, { kind: 'research' }> }) {
  const [selected, setSelected] = useState<string[]>([]);
  const visible = (row: { league: string }) => !selected.length || selected.includes(row.league);
  const rows = report.rows.filter(visible);
  const skipped = report.skipped.filter(visible);
  const scored = rows.filter((row) => row.label === 'corroborated').length;
  const percent = (n: number) => (n * 100).toFixed(1) + '%';
  return (
    <Stack gap="md">
      <Group><Title order={3}>Pregame forecast comparison</Title><Badge variant="light">Paper research</Badge></Group>
      <LeagueFilter leagues={[...report.rows, ...report.skipped].map((row) => row.league)}
        value={selected} onChange={setSelected} />
      <SimpleGrid cols={{ base: 2, md: 4 }}>
        <Metric title="Matched" detail={skipped.length + ' unpaired fixture observations'}>{rows.length}</Metric>
        <Metric title="Scored" detail="Venue and final score agree">{scored}</Metric>
        <Metric title="Simulated fills" detail="One contract per entry">{rows.filter((row) => row.status === 'filled').length}</Metric>
        <Metric title="Credits used" detail={report.verified === 1 ? '1 verified run' : 'All ' + report.verified + ' verified runs'}>{report.credits ?? 'Unknown'}</Metric>
      </SimpleGrid>
      {rows.length > 0 && <Paper withBorder radius="md" p="md">
        <Title order={4} mb="xs">Forecasts and outcomes</Title>
        <Text size="sm" c="dimmed" mb="xs">
          Probabilities refer to the home team at the first paired observation. Edge includes taker fees and slippage.
          {report.minimumEdge !== null && ' An entry requires at least ' + (report.minimumEdge * 100).toFixed(2) + '¢ per contract.'}
        </Text>
        <Table.ScrollContainer minWidth={690} maxHeight={420}>
          <Table stickyHeader highlightOnHover>
            <Table.Thead>
              <Table.Tr>{['Game', 'DraftKings', 'Kalshi midpoint', 'Best edge', 'Paper entry', 'Net P&L'].map((name) => <Table.Th key={name}>{name}</Table.Th>)}</Table.Tr>
            </Table.Thead>
            <Table.Tbody>
              {rows.map((row) => (
                <Table.Tr key={row.ticker}>
                  <Table.Td title={row.ticker}><Text size="sm" fw={600}>{row.name}</Text><Text size="xs" c="dimmed">{leagueLabel(row.league)}</Text></Table.Td>
                  <Table.Td>{percent(row.forecast)}</Table.Td><Table.Td>{percent(row.midpoint)}</Table.Td>
                  <Table.Td>{(row.edge * 100).toFixed(2)}¢</Table.Td>
                  <Table.Td>{row.status === 'filled' ? 'Bought ' + (row.team ?? row.outcome.toUpperCase())
                    : row.status === 'no_edge' ? 'Below threshold' : label(row.status)}</Table.Td>
                  <Table.Td>{row.net === null
                    ? <Text size="xs" c={row.label === 'conflicting_results' ? 'red.4' : 'dimmed'}>
                        {row.label === 'corroborated' ? 'Missing execution data' : label(row.label)}
                      </Text>
                    : <Net amount={row.net} />}</Table.Td>
                </Table.Tr>
              ))}
            </Table.Tbody>
          </Table>
        </Table.ScrollContainer>
      </Paper>}
      {scored > 0 && <Paper withBorder radius="md" p="md">
        <Title order={4}>Scored games</Title>
        <Text size="sm" c="dimmed" my="xs">Lower Brier scores are better. Net difference compares DraftKings with the midpoint strategy on games with both execution results.</Text>
        <Table.ScrollContainer minWidth={570}>
          <Table>
            <Table.Thead><Table.Tr>{['League', 'Scored', 'DraftKings Brier', 'Kalshi Brier', 'Paired', 'Net difference'].map((name) => <Table.Th key={name}>{name}</Table.Th>)}</Table.Tr></Table.Thead>
            <Table.Tbody>{report.leagues.filter(visible).filter((l) => l.scored > 0).map((league) => (
              <Table.Tr key={league.league}>
                <Table.Td>{leagueLabel(league.league)}</Table.Td><Table.Td>{league.scored}</Table.Td>
                <Table.Td>{league.prior?.toFixed(4) ?? '—'}</Table.Td><Table.Td>{league.market?.toFixed(4) ?? '—'}</Table.Td>
                <Table.Td>{league.paired}</Table.Td>
                <Table.Td>{league.delta === null ? '—' : <Net amount={league.delta} />}</Table.Td>
              </Table.Tr>
            ))}</Table.Tbody>
          </Table>
        </Table.ScrollContainer>
      </Paper>}
      {scored < rows.length && <Text c="dimmed" size="sm">Refresh missing results after the games with <code>compare-sportsbook-research --check-results</code>.</Text>}
      {!rows.length && <Text c="dimmed">No eligible sportsbook and Kalshi snapshots lined up in this recording.</Text>}
      {skipped.length > 0 && <Paper withBorder radius="md" p="md">
        <Title order={4} mb="xs">Unpaired fixtures</Title>
        {skipped.map((row, i) => <Text size="sm" key={i}>{leagueLabel(row.league)} · {row.name} · {label(row.status)}</Text>)}
      </Paper>}
    </Stack>
  );
}

export function ShortRunReport({ report }: { report: Report }) {
  return report.kind === 'games' ? <GameReport report={report} /> : <ResearchReport report={report} />;
}
