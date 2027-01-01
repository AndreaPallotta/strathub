import { useRef, useState } from 'react';
import { Alert, Button, FileButton, Group, Paper, SimpleGrid, Stack, Table, Text, Title } from '@mantine/core';
import { object, parsePaperReport, type PaperReport } from './paperReports';
import { ShortRunReport } from './ShortRunReport';

type Format = 'money' | 'percent' | 'count' | 'milliseconds' | 'cents';
type Metric = readonly [key: string, label: string, format: Format];
type Value = Record<string, unknown>;

const performance: Metric[] = [
  ['net_pnl_usd', 'Net PnL', 'money'],
  ['realized_pnl_usd', 'Realized PnL', 'money'],
  ['unrealized_pnl_usd', 'Unrealized PnL', 'money'],
  ['gross_pnl_usd', 'Gross PnL', 'money'],
  ['fees_usd', 'Fees', 'money'],
  ['max_drawdown_usd', 'Maximum drawdown', 'money'],
  ['return_on_peak_deployed', 'Return on peak capital', 'percent'],
  ['win_rate', 'Closed-trade win rate', 'percent'],
];
const risk: Metric[] = [
  ['capital_at_risk_usd', 'Capital at risk', 'money'],
  ['peak_capital_at_risk_usd', 'Peak capital at risk', 'money'],
  ['open_settlement_pnl_floor_usd', 'Open settlement PnL floor', 'money'],
  ['global_exposure_utilization', 'Global exposure utilization', 'percent'],
  ['peak_daily_loss_utilization', 'Peak daily loss utilization', 'percent'],
];
const execution: Metric[] = [
  ['fill_rate', 'Fill rate', 'percent'],
  ['partial_fill_rate', 'Partial fill rate', 'percent'],
  ['estimated_adverse_cost_per_contract_usd', 'Adverse cost per contract', 'cents'],
  ['mean_quote_age_ms', 'Mean quote age', 'milliseconds'],
  ['mean_local_processing_ms', 'Mean local processing', 'milliseconds'],
];

const usd = new Intl.NumberFormat(undefined, { style: 'currency', currency: 'USD' });
const percent = new Intl.NumberFormat(undefined, { style: 'percent', maximumFractionDigits: 2 });

function format(value: unknown, unit: Format) {
  if (typeof value !== 'number' || !Number.isFinite(value)) return '—';
  switch (unit) {
    case 'money': return usd.format(value);
    case 'percent': return percent.format(value);
    case 'count': return value.toLocaleString();
    case 'milliseconds': return `${value.toFixed(1)} ms`;
    case 'cents': return `${(value * 100).toFixed(2)}¢`;
  }
}

function MetricGroup({ title, data, metrics }: { title: string; data: Value; metrics: Metric[] }) {
  return (
    <Stack gap="xs">
      <Title order={3}>{title}</Title>
      <SimpleGrid cols={{ base: 2, md: 3, xl: 4 }}>
        {metrics.map(([key, label, unit]) => (
          <Paper key={key} p="sm" withBorder>
            <Text size="sm" c="dimmed">{label}</Text>
            <Text size="lg" fw={600}>{format(data[key], unit)}</Text>
          </Paper>
        ))}
      </SimpleGrid>
    </Stack>
  );
}

function exposureRows(value: unknown, kind: 'market' | 'event' | 'strategy') {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry: unknown) => {
    const row = object(entry);
    const id = row[`${kind}_id`];
    if (typeof id !== 'string') return [];
    const venue = typeof row.venue === 'string' ? row.venue : null;
    return [{
      label: venue ? `${venue} · ${id}` : id,
      event: typeof row.event_id === 'string' ? row.event_id : '—',
      deployed: kind === 'market' ? object(row.exposure).deployed_usd : row.deployed_usd,
      utilization: row.utilization,
    }];
  });
}

function duration(ms: number) {
  const seconds = Math.round(ms / 1_000);
  const hours = Math.floor(seconds / 3_600);
  const minutes = Math.floor(seconds % 3_600 / 60);
  return [hours && hours + 'h', minutes && minutes + 'm', seconds % 60 && seconds % 60 + 's']
    .filter(Boolean).join(' ') || '0s';
}

function CoverageNotice({ report }: { report: PaperReport }) {
  const { partial, coverage } = report;
  const late = coverage && coverage.delay > coverage.threshold;
  if (!partial && !late) return null;
  return <Alert color={partial ? 'yellow' : 'blue'} title={partial ? 'Partial recording' : 'Delayed finalization'}>
    <Stack gap={4}>
      {partial && <Text size="sm">{report.kind === 'passive'
        ? 'The replay uses only recorded quotes. A gap may hide a signal or prevent a bid recheck.'
        : 'P&L covers recorded events only. Missing time can change which orders would have filled.'}</Text>}
      {report.kind === 'games' && report.outage && <Text size="sm">Market data was unavailable during the run.</Text>}
      {coverage && coverage.gaps > 0 && <Text size="sm">
        {duration(coverage.missing)} missing from {duration(coverage.scheduled)} scheduled
        {' · '}{coverage.gaps} {coverage.gaps === 1 ? 'gap' : 'gaps'} · Longest {duration(coverage.longest)}
        {coverage.trailing > coverage.threshold && ' · Last ' + duration(coverage.trailing) + ' missing'}
      </Text>}
      {late && <Text size="sm">Finalized {duration(coverage.delay)} after the deadline. This delay is outside the recording window.</Text>}
    </Stack>
  </Alert>;
}

export function RunAnalyticsPanel() {
  const [loaded, setLoaded] = useState<{ report: PaperReport; name: string; selection: number } | null>(null);
  const report = loaded?.report.kind === 'metrics' ? loaded.report.data : null;
  const [error, setError] = useState('');
  const latestSelection = useRef(0);
  const resetFile = useRef<() => void>(null);

  function clear() {
    latestSelection.current++;
    resetFile.current?.();
    setLoaded(null);
    setError('');
  }

  async function load(file: File | null) {
    if (!file) return;
    clear();
    const selection = latestSelection.current;
    try {
      if (!file.name.toLowerCase().endsWith('.json') && file.type !== 'application/json') {
        throw new Error('Choose a JSON report exported from the CLI. Raw recordings cannot be opened here.');
      }
      const parsed = parsePaperReport(JSON.parse(await file.text()));
      if (selection !== latestSelection.current) return;
      setLoaded({ report: parsed, name: file.name, selection });
    } catch (problem) {
      if (selection !== latestSelection.current) return;
      setError(problem instanceof SyntaxError
        ? 'The selected file is not valid JSON.'
        : problem instanceof Error ? problem.message : 'Unable to read the selected file.');
    }
  }

  const riskData = object(report?.risk);
  const executionData = object(report?.execution);
  const counts = object(executionData.recorded_counts);
  const blocks = Object.entries(object(counts.risk_blocks_by_limit));
  return (
    <Stack gap="lg" onDragOver={(event) => {
      if (event.dataTransfer.types.includes('Files')) event.preventDefault();
    }} onDrop={(event) => {
      event.preventDefault();
      if (event.dataTransfer.files.length !== 1) {
        clear();
        setError('Open one JSON report at a time.');
        return;
      }
      void load(event.dataTransfer.files[0]);
    }}>
      <Group justify="space-between">
        <Title order={2}>Paper Run Analytics</Title>
        <Group gap="xs">
          {loaded && <Button variant="subtle" color="gray" onClick={clear}>Close</Button>}
          <FileButton accept=".json,application/json" resetRef={resetFile} onChange={(file) => void load(file)}>
            {(props) => <Button {...props}>Open report</Button>}
          </FileButton>
        </Group>
      </Group>
      {loaded && <Text size="sm" c="dimmed" style={{ overflowWrap: 'anywhere' }}>{loaded.name}</Text>}
      {error && <Alert color="red" role="alert">{error}</Alert>}
      {loaded && <CoverageNotice report={loaded.report} />}
      {!loaded && <Paper withBorder p="lg" radius="md">
        <Stack gap="xs">
          <Title order={3}>Review a paper session</Title>
          <Text c="dimmed">Open a local JSON report or drop it here. Your file stays in this browser.</Text>
          <Text size="sm"><code>analyze-run</code> · Performance, risk and execution</Text>
          <Text size="sm"><code>review-run</code> · Game results, including interrupted sessions</Text>
          <Text size="sm"><code>review-settlements</code> · Last marks and projected payouts</Text>
          <Text size="sm"><code>compare-passive-entry</code> · Kalshi bids and quote rechecks by game</Text>
          <Text size="sm"><code>compare-sportsbook-research</code> · Pregame forecasts and paper entries</Text>
          <Text size="sm"><code>compare-nfl-prior</code> · Replay NFL trades with and without a pregame price</Text>
          <Text size="sm"><code>compare-nfl-context</code> · Check whether possession and field position change NFL orders</Text>
          <Text size="sm"><code>audit-ncaa-cohort</code> · NCAA recorded settlement qualification and later venue results</Text>
        </Stack>
      </Paper>}
      {loaded && loaded.report.kind !== 'metrics' && <ShortRunReport key={loaded.selection} report={loaded.report} />}
      {report && (
        <>
          <Text size="sm" c="dimmed">
            {String(report.run_id)} · {loaded?.report.partial ? 'partial coverage' : String(report.session_status)} · replay verified
          </Text>
          <MetricGroup title="Performance" data={object(report.performance)} metrics={performance} />
          <MetricGroup title="Risk" data={riskData} metrics={risk} />
          {(['event', 'market', 'strategy'] as const).map((kind) => {
            const rows = exposureRows(riskData[`by_${kind}`], kind);
            if (rows.length === 0) return null;
            return (
              <Paper key={kind} p="sm" withBorder>
                <Title order={4}>Exposure by {kind}</Title>
                <Table.ScrollContainer minWidth={460} maxHeight={320}>
                  <Table>
                    <Table.Thead>
                      <Table.Tr>
                        <Table.Th>{kind}</Table.Th>
                        {kind === 'market' && <Table.Th>Event</Table.Th>}
                        <Table.Th>Deployed</Table.Th>
                        <Table.Th>Limit used</Table.Th>
                      </Table.Tr>
                    </Table.Thead>
                    <Table.Tbody>
                      {rows.map((row) => (
                        <Table.Tr key={row.label}>
                          <Table.Td>{row.label}</Table.Td>
                          {kind === 'market' && <Table.Td>{row.event}</Table.Td>}
                          <Table.Td>{format(row.deployed, 'money')}</Table.Td>
                          <Table.Td>{format(row.utilization, 'percent')}</Table.Td>
                        </Table.Tr>
                      ))}
                    </Table.Tbody>
                  </Table>
                </Table.ScrollContainer>
              </Paper>
            );
          })}
          <MetricGroup title="Execution" data={{ ...executionData, rejected: counts.rejected }}
            metrics={[...execution, ['rejected', 'Recorded rejections', 'count']]} />
          {executionData.attempt_coverage_complete === false && (
            <Text size="sm" c="dimmed">Some order attempts are missing from this bundle.</Text>
          )}
          {blocks.length > 0 && (
            <Text size="sm">
              Risk blocks · {blocks.map(([limit, count]) =>
                `${limit.replaceAll('_', ' ')} ${format(count, 'count')}`).join(' · ')}
            </Text>
          )}
        </>
      )}
    </Stack>
  );
}
