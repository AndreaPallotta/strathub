import {
  Card,
  Text,
  Select,
  Button,
  Group,
  Stack,
  NumberInput,
  Badge,
  Paper,
  Table,
  Grid,
} from '@mantine/core';
import { notifications } from '@mantine/notifications';
import { IconFlame, IconPlayerPlay } from '@tabler/icons-react';
import { useEffect, useMemo, useState } from 'react';
import { runOptimization } from '../../api/engine';
import { useEngineStore } from '../../state/engineStore';
import type { OptimizationReport } from '../../types/engine';

function buildGridValues(start: number, end: number, step: number): number[] {
  if (!Number.isFinite(start) || !Number.isFinite(end) || !Number.isFinite(step) || step <= 0) {
    return [];
  }
  const values: number[] = [];
  const maxSteps = 20;
  for (let i = 0; i < maxSteps; i += 1) {
    const val = Number((start + i * step).toFixed(6));
    if (val > end + 1e-9) break;
    values.push(val);
  }
  return values;
}

export function ParamOptimizerPanel() {
  const allStrategies = useEngineStore((s) => s.strategies);
  const strategies = useMemo(() => allStrategies.filter((s) => !s.shadow_only), [allStrategies]);
  const datasets = useEngineStore((s) => s.datasets);
  const addLog = useEngineStore((s) => s.addLog);

  const availableDatasets = datasets.length > 0 ? datasets : ['fed_decision_dec_2026.ndjson.gz'];

  const [strategyId, setStrategyId] = useState<string | null>(strategies[0]?.id ?? null);
  const [dataset, setDataset] = useState<string | null>(availableDatasets[0]);

  const [paramAName, setParamAName] = useState<string>('min_edge_usd');
  const [paramAStart, setParamAStart] = useState<number>(0.01);
  const [paramAEnd, setParamAEnd] = useState<number>(0.05);
  const [paramAStep, setParamAStep] = useState<number>(0.01);

  const [paramBName, setParamBName] = useState<string>('order_size');
  const [paramBStart, setParamBStart] = useState<number>(5);
  const [paramBEnd, setParamBEnd] = useState<number>(20);
  const [paramBStep, setParamBStep] = useState<number>(5);

  const [trainRatio, setTrainRatio] = useState<number>(0.7);
  const [running, setRunning] = useState(false);
  const [report, setReport] = useState<OptimizationReport | null>(null);

  useEffect(() => {
    if (datasets.length > 0 && (!dataset || !datasets.includes(dataset))) {
      setDataset(datasets[0]);
    }
  }, [datasets, dataset]);

  useEffect(() => {
    if (strategies.length > 0 && (!strategyId || !strategies.some((s) => s.id === strategyId))) {
      const nextStrategy = strategies[0];
      setStrategyId(nextStrategy.id);
      if (nextStrategy.param_schema && nextStrategy.param_schema.length >= 2) {
        setParamAName(nextStrategy.param_schema[0].name);
        setParamBName(nextStrategy.param_schema[1].name);
      }
    }
  }, [strategies, strategyId]);

  const selectedStrategy = strategies.find((s) => s.id === strategyId);
  const paramOptions = (selectedStrategy?.param_schema ?? []).map((p) => ({
    value: p.name,
    label: p.name,
  }));

  const strategyOptions = strategies.map((s) => ({
    value: s.id,
    label: s.name,
  }));

  const handleStrategyChange = (nextId: string | null) => {
    setStrategyId(nextId);
    const next = strategies.find((s) => s.id === nextId);
    if (next?.param_schema && next.param_schema.length >= 2) {
      setParamAName(next.param_schema[0].name);
      setParamBName(next.param_schema[1].name);
    }
  };

  const handleRunOptimization = async () => {
    if (!strategyId || !dataset) return;
    const valuesA = buildGridValues(paramAStart, paramAEnd, paramAStep);
    const valuesB = buildGridValues(paramBStart, paramBEnd, paramBStep);
    if (valuesA.length === 0 || valuesB.length === 0 || paramAName === paramBName) {
      notifications.show({
        title: 'Invalid optimization grid',
        message: paramAName === paramBName
          ? 'Choose two different parameters for the grid axes.'
          : 'Ensure start is no greater than end and step is greater than zero for both axes.',
        color: 'red',
      });
      return;
    }

    setRunning(true);
    try {
      const res = await runOptimization({
        strategy_id: strategyId,
        dataset,
        train_ratio: trainRatio,
        grids: [
          { name: paramAName, values: valuesA },
          { name: paramBName, values: valuesB },
        ],
      });

      setReport(res);
      addLog(
        `[SUCCESS] Walk-forward optimization completed for ${strategyId} on ${dataset} (${res.candidates_evaluated} candidates, ${res.train_events} train / ${res.validation_events} val events)`
      );

      notifications.show({
        title: 'Optimization Complete',
        message: `Evaluated ${res.candidates_evaluated} walk-forward candidates`,
        color: 'green',
      });
    } catch (err) {
      notifications.show({
        title: 'Optimization Failed',
        message: String(err),
        color: 'red',
      });
    } finally {
      setRunning(false);
    }
  };

  const bestCandidate = report?.ranked[0] ?? null;

  return (
    <Card withBorder radius="md" p="md">
      <Group justify="space-between" mb="sm">
        <Group gap="xs">
          <IconFlame size={22} color="#f59e0b" />
          <Text fw={600} size="md">
            Walk-Forward Parameter Optimizer
          </Text>
        </Group>
        <Badge color="amber" variant="filled">
          Rayon Parallel Split
        </Badge>
      </Group>

      <Stack gap="md">
        <Grid>
          <Grid.Col span={{ base: 12, lg: 4 }}>
            <Stack gap="xs">
              <Select
                label="Target Strategy"
                placeholder="Select strategy"
                data={strategyOptions}
                value={strategyId}
                onChange={handleStrategyChange}
              />
              <Select
                label="Recorded Dataset"
                data={availableDatasets.map((d) => ({ value: d, label: d }))}
                value={dataset}
                onChange={setDataset}
              />
              <NumberInput
                label="Train Split Ratio"
                min={0.1}
                max={0.9}
                step={0.05}
                value={trainRatio}
                onChange={(v) => setTrainRatio(typeof v === 'number' ? v : 0.7)}
              />
            </Stack>
          </Grid.Col>

          <Grid.Col span={{ base: 12, lg: 4 }}>
            <Paper p="xs" radius="sm" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
              <Select
                size="xs"
                label="Axis A Parameter"
                data={paramOptions.length > 0 ? paramOptions : [{ value: paramAName, label: paramAName }]}
                value={paramAName}
                onChange={(v) => v && setParamAName(v)}
                mb="xs"
              />
              <Group gap={6}>
                <NumberInput size="xs" label="Start" step={0.005} value={paramAStart} onChange={(v) => setParamAStart(Number(v))} w={75} />
                <NumberInput size="xs" label="End" step={0.005} value={paramAEnd} onChange={(v) => setParamAEnd(Number(v))} w={75} />
                <NumberInput size="xs" label="Step" step={0.005} value={paramAStep} onChange={(v) => setParamAStep(Number(v))} w={75} />
              </Group>
            </Paper>
          </Grid.Col>

          <Grid.Col span={{ base: 12, lg: 4 }}>
            <Paper p="xs" radius="sm" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
              <Select
                size="xs"
                label="Axis B Parameter"
                data={paramOptions.length > 0 ? paramOptions : [{ value: paramBName, label: paramBName }]}
                value={paramBName}
                onChange={(v) => v && setParamBName(v)}
                mb="xs"
              />
              <Group gap={6}>
                <NumberInput size="xs" label="Start" step={1} value={paramBStart} onChange={(v) => setParamBStart(Number(v))} w={75} />
                <NumberInput size="xs" label="End" step={1} value={paramBEnd} onChange={(v) => setParamBEnd(Number(v))} w={75} />
                <NumberInput size="xs" label="Step" step={1} value={paramBStep} onChange={(v) => setParamBStep(Number(v))} w={75} />
              </Group>
            </Paper>
          </Grid.Col>
        </Grid>

        <Group justify="flex-end">
          <Button
            color="amber"
            leftSection={<IconPlayerPlay size={16} />}
            onClick={handleRunOptimization}
            loading={running}
            disabled={!strategyId || !dataset}
          >
            Run Walk-Forward Optimization
          </Button>
        </Group>

        {bestCandidate && (
          <Paper p="xs" radius="md" withBorder style={{ background: 'rgba(245, 158, 11, 0.1)', borderColor: '#f59e0b' }}>
            <Group justify="space-between">
              <Text size="xs" fw={700} c="amber">
                TOP OUT-OF-SAMPLE CANDIDATE
              </Text>
              <Badge color="amber" variant="light">
                Score: {bestCandidate.score.toFixed(3)}
              </Badge>
            </Group>
            <Group gap="lg" mt={4}>
              <Text size="xs">
                Params: <strong>{JSON.stringify(bestCandidate.params)}</strong>
              </Text>
              <Text size="xs">
                Val PnL: <strong>${bestCandidate.validation_metrics.total_pnl_usd.toFixed(2)}</strong>
              </Text>
              <Text size="xs">
                Val Sharpe: <strong>{bestCandidate.validation_metrics.sharpe_ratio.toFixed(2)}</strong>
              </Text>
              <Text size="xs">
                Overfitting Gap: <strong>{bestCandidate.overfitting_gap.toFixed(3)}</strong>
              </Text>
            </Group>
          </Paper>
        )}

        {report && report.ranked.length > 0 && (
          <>
            <Text fw={600} size="xs" c="dimmed">
              Ranked Candidates ({report.candidates_evaluated} evaluated | {report.train_events} train / {report.validation_events} validation events)
            </Text>
            <Table striped highlightOnHover withTableBorder>
              <Table.Thead>
                <Table.Tr>
                  <Table.Th>{paramAName}</Table.Th>
                  <Table.Th>{paramBName}</Table.Th>
                  <Table.Th>Val PnL ($)</Table.Th>
                  <Table.Th>Val Win Rate</Table.Th>
                  <Table.Th>Val Sharpe</Table.Th>
                  <Table.Th>Overfitting Gap</Table.Th>
                  <Table.Th>Score</Table.Th>
                </Table.Tr>
              </Table.Thead>
              <Table.Tbody>
                {report.ranked.map((c, idx) => (
                  <Table.Tr key={idx}>
                    <Table.Td>{c.params[paramAName] ?? '—'}</Table.Td>
                    <Table.Td>{c.params[paramBName] ?? '—'}</Table.Td>
                    <Table.Td fw={700} c={c.validation_metrics.total_pnl_usd >= 0 ? 'green' : 'red'}>
                      {c.validation_metrics.total_pnl_usd >= 0 ? '+' : ''}${c.validation_metrics.total_pnl_usd.toFixed(2)}
                    </Table.Td>
                    <Table.Td c="sky">{(c.validation_metrics.win_rate * 100).toFixed(1)}%</Table.Td>
                    <Table.Td c="teal">{c.validation_metrics.sharpe_ratio.toFixed(2)}</Table.Td>
                    <Table.Td>{c.overfitting_gap.toFixed(3)}</Table.Td>
                    <Table.Td fw={600}>{c.score.toFixed(3)}</Table.Td>
                  </Table.Tr>
                ))}
              </Table.Tbody>
            </Table>
          </>
        )}
      </Stack>
    </Card>
  );
}
