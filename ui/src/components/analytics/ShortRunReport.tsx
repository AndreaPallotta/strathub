import { useState, type ReactNode } from 'react';
import {
  Alert, Badge, Box, Button, Group, Paper, SegmentedControl, SimpleGrid, Stack, Table, Text, Title,
} from '@mantine/core';
import { leagueLabel } from '../filters/leagues';
import { type PaperReport, passiveBrier, summarizeGames } from './paperReports';
import { NcaaCohortReport } from './NcaaCohortReport';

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
        <Badge variant="light" color={report.partial ? 'yellow' : 'teal'}>{report.partial ? 'Partial coverage' : label(report.status)}</Badge>
        <Text size="sm" c="dimmed" style={{ overflowWrap: 'anywhere' }}>
          {report.runId}{report.lastAt !== null && ' · Last recorded ' + new Date(report.lastAt).toLocaleString()}
        </Text>
      </Group>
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

type NflReport = Extract<Report, { kind: 'nfl' }>;
type NflRow = NflReport['rows'][number];
const contracts = (n: number) => n.toLocaleString(undefined, { maximumFractionDigits: 2 });
const cents = (n: number) => (n * 100).toLocaleString(undefined, { maximumFractionDigits: 2 }) + '¢';
const percent = (n: number) => (n * 100).toFixed(1) + '%';

function ReplaySide({ row, adjusted, title }: { row: NflRow; adjusted: boolean; title: string }) {
  const metrics = adjusted ? row.market : row.score;
  const { first } = metrics;
  const team = first?.outcome === 'yes' ? row.yes : row.yes === row.home ? row.away : row.home;
  const forecast = adjusted ? row.adjusted : row.base;
  return (
    <Paper withBorder p="sm" radius="md" style={{ display: 'flex', flexDirection: 'column' }}>
      <Text size="sm" fw={600}>{title}</Text>
      <Group align="baseline" gap="sm">
        <Text fz="xl" fw={650}>{forecast === null ? 'Unpaired' : row.home + ' ' + percent(forecast)}</Text>
        {forecast !== null && <Text size="sm" c="dimmed">{row.away} {percent(1 - forecast)}</Text>}
      </Group>
      <Text size="sm" mt="xs" fw={500}>
        {first ? [first.side === 'buy' ? 'Bought' : 'Sold', contracts(first.quantity), team, 'at', cents(first.price)].join(' ')
          : metrics.attempts ? 'No fills' : 'No orders'}
      </Text>
      {first && <Text size="xs" c="dimmed" title={first.ticker}>
        First fill · {first.venue === 'polymarket' ? 'Polymarket' : 'Kalshi'} · {new Date(first.at).toLocaleTimeString()} · {cents(first.fee)} fee
      </Text>}
      {row.play && first && row.forecast !== null && first.at < row.forecast &&
        <Text size="xs" c="dimmed">This fill preceded the first complete play input.</Text>}
      <Group justify="space-between" mt="auto" pt="sm" gap="xs">
        <Text size="sm">Net at last mark</Text><Net amount={metrics.marked} />
      </Group>
      <Text size="xs" c="dimmed">
        {metrics.fills} {metrics.fills === 1 ? 'fill' : 'fills'} · {dollars(metrics.fees)} fees · {contracts(metrics.open)} open
      </Text>
    </Paper>
  );
}

const reasonText: Record<string, string> = {
  no_eligible_pregame_midpoint: 'No usable quote before kickoff',
  no_paired_forecast: 'Missing a matching live forecast',
  incomplete_game_capture: 'Incomplete game coverage',
  no_verified_final: 'No verified final score',
  residual_exposure: 'Open contracts remain',
  before_holdout: 'Kickoff before cutoff',
  no_synchronized_live_books: 'No simultaneous live quotes',
  session_started_before_holdout: 'Recording started before cutoff',
  incomplete_session: 'Recording ended early',
  no_usable_play_context: 'No complete play input',
  changed_market_mapping: 'Contract mapping changed during the recording',
  recording_gap_before_final: 'Gap before the final score',
  recording_gaps: 'Recording gaps',
};

function NflComparison({ report }: { report: NflReport }) {
  const extra = report.blockers.filter((reason) => !['incomplete_game_comparison', 'no_scored_games', report.coverage?.status].includes(reason));
  const context = report.trained !== null;
  const baseline = report.shared ? 'Score, clock and pregame price' : 'Score and clock';
  const candidate = context ? 'With play context' : 'With pregame price';
  return (
    <Stack gap="md" style={{ fontVariantNumeric: 'tabular-nums' }}>
      <Group gap="sm"><Title order={3}>NFL in-game replay</Title><Badge variant="light">Paper research</Badge></Group>
      <Text size="sm" c="dimmed">
        The same recording ran twice with NFL In-Game alone. Changes show the effect of adding {context ? 'play context' : 'the pregame price'}.
        Both runs include fees. The cutoff was {new Date(report.cutoff).toLocaleString()}.
        {report.shared && ' Both runs used the same pregame price when available.'}
      </Text>
      {report.trained && <Text size="sm" c="dimmed">
        Trained on {report.trained.games} games. Missing play inputs use the baseline forecast.
      </Text>}
      <SimpleGrid cols={{ base: 2, md: 4 }}>
        <Metric title="Paired games" detail={report.scored + ' with verified finals'}>{report.matched} of {report.rows.length}</Metric>
        <Metric title="Paper fills" detail={context ? 'Baseline → with play' : 'Baseline → with price'}>{report.score.fills} → {report.market.fills}</Metric>
        <Metric title="Marked P&L change" tone={color(report.marked)} detail="Includes open positions">
          {report.marked === null ? 'Unpaired' : dollars(report.marked)}
        </Metric>
        <Metric title="Closed P&L change" tone={color(report.closed)} detail="Complete holdout only">
          {report.closed === null ? 'Unavailable' : dollars(report.closed)}
        </Metric>
      </SimpleGrid>
      {extra.length > 0 && <Alert color="yellow">{extra.map((reason) => reasonText[reason] || label(reason)).join(' · ')}</Alert>}
      {report.baseBrier !== null && report.adjustedBrier !== null && <Text size="sm">
        Brier score across paired finals · {report.baseBrier.toFixed(4)} → {report.adjustedBrier.toFixed(4)} · Lower is better.
      </Text>}
      {!report.rows.length && <Text c="dimmed">No NFL games were tracked.</Text>}
      {report.rows.map((row) => (
        <Paper withBorder p="md" radius="md" key={row.id}>
          <Group gap="sm" justify="space-between">
            <Title order={4}>{row.away} at {row.home}</Title>
            <Badge variant="light" color={row.won === null ? 'gray' : 'teal'}>
              {row.won === null ? 'Unscored' : (row.won ? row.home : row.away) + ' won'}
            </Badge>
          </Group>
          <Text size="sm" c="dimmed" mt={4}>Kickoff {new Date(row.kickoff).toLocaleString()} · {row.synced.toLocaleString()} synchronized samples</Text>
          {row.prior && <Text size="sm" mt={4} title={row.ticker}>
            Kalshi priced {row.yes} at {percent(row.prior.midpoint)} ({cents(row.prior.bid)} bid / {cents(row.prior.ask)} ask)
            {' '}{((row.kickoff - row.prior.received) / 1000).toFixed(2)}s before kickoff.
          </Text>}
          {row.play && <Text size="sm" mt={4}>
            Play context on {row.play.complete} of {row.play.total} fresh updates.
          </Text>}
          {row.forecast !== null && <Text size="sm" c="dimmed" mt={4}>
            {context ? 'First complete input' : 'First forecast for ' + row.home} at {new Date(row.forecast).toLocaleTimeString()}.
            {row.play?.input && <> {row.play.input.homePossession ? row.home : row.away} possession
              {' · '}Down {row.play.input.down} · {row.play.input.yards} {row.play.input.yards === 1 ? 'yard' : 'yards'} to go
              {' · '}{row.play.input.distance} to the end zone
              {' · '}Timeouts {row.away} {row.play.input.awayTimeouts}, {row.home} {row.play.input.homeTimeouts}</>}
          </Text>}
          <SimpleGrid cols={{ base: 1, sm: 2 }} my="sm">
            <ReplaySide row={row} adjusted={false} title={baseline} />
            <ReplaySide row={row} adjusted title={candidate} />
          </SimpleGrid>
          {!!row.blockers.length && <Text size="sm" c="yellow.4">{row.blockers.map((reason) => reasonText[reason] || label(reason)).join(' · ')}</Text>}
        </Paper>
      ))}
    </Stack>
  );
}

const passiveStatus: Record<string, string> = {
  quote_recheck_passed: 'Quote confirmed',
  no_eligible_bid: 'No eligible bid',
  book_no_longer_supports_bid: 'Quote moved or lost depth',
  missing_recheck: 'No follow-up quote',
  invalid_recheck_time: 'Stale or future quote',
  signal_expired: 'Signal expired',
  insufficient_samples: 'Sample limit not reached',
  subscription_ended: 'Subscription ended',
  settled_before_completion: 'Settled before completion',
};

function PassiveReport({ report }: { report: Extract<Report, { kind: 'passive' }> }) {
  const [selected, setSelected] = useState<string[]>([]);
  const [view, setView] = useState('all');
  const rows = report.rows.filter((row) => !selected.length || selected.includes(row.league));
  const bids = rows.filter((row) => row.bid !== null);
  const passed = bids.filter((row) => row.passed);
  const visible = Array.from(view === 'bids' ? bids : rows).sort((a, b) =>
    Number(b.passed) - Number(a.passed) || Number(b.bid !== null) - Number(a.bid !== null));
  const scores = passiveBrier(rows);
  return (
    <Stack gap="md">
      <Group><Title order={3}>Kalshi passive bids</Title><Badge variant="light">Quote replay</Badge></Group>
      <Text size="sm" c="dimmed">
        One YES contract per game · Up to {report.limit} samples
        {report.cap !== null && ' · ' + report.cap + '¢ bid cap'}
      </Text>
      <LeagueFilter leagues={report.rows.map((row) => row.league)} value={selected} onChange={setSelected} />
      <SimpleGrid cols={{ base: 2, md: 4 }}>
        <Metric title="Games" detail={rows.filter((row) => row.outcome !== null).length + ' final results'}>{rows.length}</Metric>
        <Metric title="Bids" detail={rows.length - bids.length + ' games without a bid'}>{bids.length}</Metric>
        <Metric title="Quote confirmed" detail="Next independent quote still supports the bid">{passed.length}</Metric>
        <Metric title="Unconfirmed" detail="Quote changed, expired or missing">{bids.length - passed.length}</Metric>
      </SimpleGrid>
      <Alert color="blue" title="No orders were sent">
        Cancellation starts when the venue acknowledges a bid. Quotes cannot tell us whether it would have filled.
        The last column estimates one full fill at the bid after maker fees. An unfilled bid earns $0.
      </Alert>
      <Paper withBorder p="md" radius="md">
        <Group justify="space-between" mb="sm">
          <Title order={4}>Decisions by game</Title>
          <SegmentedControl size="xs" value={view} onChange={setView} data={[
            { value: 'all', label: 'All games' }, { value: 'bids', label: 'Bids only' },
          ]} />
        </Group>
        {!visible.length ? <Text c="dimmed">{view === 'bids' ? 'No bids in this selection.' : 'No subscribed games.'}</Text> : (
          <Table.ScrollContainer minWidth={258} maxHeight={500}>
            <Table stickyHeader highlightOnHover horizontalSpacing={5} verticalSpacing="sm" style={{ tableLayout: 'fixed' }}>
              <Table.Thead>
                <Table.Tr><Table.Th w="44%">YES contract</Table.Th><Table.Th>Bid</Table.Th>
                  <Table.Th visibleFrom="sm">Outcome</Table.Th><Table.Th ta="right">If filled</Table.Th></Table.Tr>
              </Table.Thead>
              <Table.Tbody>
                {visible.map((row) => (
                  <Table.Tr key={row.ticker}>
                    <Table.Td style={{ overflowWrap: 'anywhere' }}>
                      <Text size="sm" fw={600}>{row.name ?? row.team}</Text>
                      <Text size="xs" c="dimmed">{row.name && row.team + ' YES · '}{leagueLabel(row.league)}</Text>
                      <Text size="xs" c={row.passed ? 'teal.4' : 'dimmed'}>{passiveStatus[row.status] ?? label(row.status)}</Text>
                      <details style={{ fontSize: 'var(--mantine-font-size-xs)' }}>
                        <summary style={{ cursor: 'pointer' }}>{row.samples} samples</summary>
                        <Text size="xs" mt={4}>{row.ticker}</Text>
                        {row.entry !== null && <Text size="xs">Signal at entry {row.entry}</Text>}
                        {row.reasons.map(({ reason, n }) => <Text size="xs" key={reason}>{n} × {reason}</Text>)}
                        {row.forecast && <Text size="xs">Moving average {percent(row.forecast.model)} · Midpoint {percent(row.forecast.market)}</Text>}
                        {row.outcome !== null && <Text size="xs">{row.after ? 'Checked after capture' : 'Recorded settlement'}</Text>}
                      </details>
                    </Table.Td>
                    <Table.Td>{row.bid === null ? '—' : row.bid + '¢'}
                      <Text hiddenFrom="sm" size="xs" c="dimmed">{row.outcome ? 'Final ' + row.outcome.toUpperCase() : 'Pending'}</Text>
                    </Table.Td>
                    <Table.Td visibleFrom="sm">{row.outcome?.toUpperCase() ?? 'Pending'}
                      {row.outcome !== null && <Text size="xs" c="dimmed">{row.after ? 'Checked later' : 'Recorded'}</Text>}
                    </Table.Td>
                    <Table.Td ta="right">{row.passed ? <Net amount={row.net === null ? null : row.net / 100} /> : '—'}</Table.Td>
                  </Table.Tr>
                ))}
              </Table.Tbody>
            </Table>
          </Table.ScrollContainer>
        )}
      </Paper>
      <Paper withBorder p="md" radius="md">
        <Title order={4}>Forecast accuracy</Title>
        {scores.model === null || scores.market === null
          ? <Text size="sm">No game in this selection has both a forecast and a final result.</Text>
          : <>
            <Group gap="xl" my="xs">
              <Text fw={600}>Moving average {scores.model.toFixed(4)}</Text>
              <Text fw={600}>Midpoint {scores.market.toFixed(4)}</Text>
            </Group>
            <Text size="sm" c="dimmed">First paired forecast in {scores.games} resolved {scores.games === 1 ? 'game' : 'games'} across
              the selected leagues, including games without bids. Lower Brier scores are better.</Text>
          </>}
      </Paper>
    </Stack>
  );
}

export function ShortRunReport({ report }: { report: Report }) {
  if (report.kind === 'ncaa-cohort') return <NcaaCohortReport report={report} />;
  if (report.kind === 'passive') return <PassiveReport report={report} />;
  if (report.kind === 'nfl') return <NflComparison report={report} />;
  return report.kind === 'games' ? <GameReport report={report} /> : <ResearchReport report={report} />;
}
