import { Card, Text, Group, SegmentedControl, Stack, Badge, Button } from '@mantine/core';
import { IconX } from '@tabler/icons-react';
import { useEngineStore } from '../../state/engineStore';
import ReactApexChart from '../charts/LazyChart';
import type { ApexOptions } from 'apexcharts';
import { useMemo, useState } from 'react';
import { loadPrefs, savePrefs } from '../../lib/prefs';

type TimeRange = 'all' | '5m' | '1h' | '1d';
const TIME_RANGES: TimeRange[] = ['all', '5m', '1h', '1d'];

function readRange(value?: string): TimeRange {
  return TIME_RANGES.includes(value as TimeRange) ? (value as TimeRange) : 'all';
}

function rangeToMs(range: TimeRange): number | null {
  switch (range) {
    case '5m':
      return 5 * 60 * 1000;
    case '1h':
      return 60 * 60 * 1000;
    case '1d':
      return 24 * 60 * 60 * 1000;
    default:
      return null;
  }
}

export function PnlPanel() {
  const pnlSeries = useEngineStore((s) => s.pnlSeries);
  const strategyPnl = useEngineStore((s) => s.strategyPnl);
  const selectedStrategyId = useEngineStore((s) => s.selectedStrategyId);
  const setSelectedStrategy = useEngineStore((s) => s.setSelectedStrategy);
  const strategies = useEngineStore((s) => s.strategies);

  const [range, setRange] = useState<TimeRange>(() => readRange(loadPrefs().pnlRange));

  const selectedStrat = useMemo(() => {
    return strategies.find((s) => s.id === selectedStrategyId);
  }, [strategies, selectedStrategyId]);

  const hasStrategySeries = Boolean(
    selectedStrategyId && strategyPnl[selectedStrategyId]?.length
  );
  const activeSeriesData = hasStrategySeries
    ? strategyPnl[selectedStrategyId!]
    : pnlSeries;

  const filtered = useMemo(() => {
    const windowMs = rangeToMs(range);
    if (!windowMs) return activeSeriesData;
    const latestTimestamp = activeSeriesData.at(-1)?.t;
    if (latestTimestamp === undefined) return [];
    const cutoff = latestTimestamp - windowMs;
    return activeSeriesData.filter((p) => p.t >= cutoff && p.t <= latestTimestamp);
  }, [activeSeriesData, range]);

  const options: ApexOptions = {
    chart: {
      id: 'global-pnl',
      toolbar: { show: false },
      animations: { enabled: true, speed: 180 },
    },
    xaxis: {
      type: 'datetime',
      labels: {
        datetimeUTC: false, // Display in local browser timezone (e.g. 15:23)
      },
    },
    yaxis: {
      decimalsInFloat: 2,
    },
    stroke: {
      curve: 'smooth',
      width: 2,
    },
  };

  const series = [
    {
      name: selectedStrat ? `${selectedStrat.name} PnL` : 'Global PnL',
      data: filtered.map((p) => [p.t, p.pnl] as [number, number]),
    },
  ];

  function handleRangeChange(value: string) {
    const r = value as TimeRange;
    setRange(r);
    savePrefs({ pnlRange: r });
  }

  const handleClearSelection = () => {
    setSelectedStrategy(null);
    savePrefs({ selectedStrategyId: null });
  };

  return (
    <Card withBorder radius="md" h="100%">
      <Stack gap="xs">
        <Group justify="space-between">
          <Group gap="xs">
            <Text fw={600}>
              {selectedStrat && hasStrategySeries
                ? `${selectedStrat.name} PnL`
                : 'Global Portfolio PnL'}
            </Text>
            {selectedStrat ? (
              <Badge
                size="sm"
                color="sky"
                variant="filled"
                rightSection={
                  <IconX
                    size={12}
                    style={{ cursor: 'pointer' }}
                    onClick={handleClearSelection}
                  />
                }
              >
                Strategy: {selectedStrat.id}
              </Badge>
            ) : (
              <Badge size="sm" color="teal" variant="light">
                All Active Strategies
              </Badge>
            )}
          </Group>

          <Group gap="xs">
            {selectedStrat && (
              <Button
                size="xs"
                variant="subtle"
                color="gray"
                onClick={handleClearSelection}
              >
                Show Global PnL
              </Button>
            )}
            <SegmentedControl
              size="xs"
              value={range}
              onChange={handleRangeChange}
              data={[
                { label: 'All', value: 'all' },
                { label: '5m', value: '5m' },
                { label: '1h', value: '1h' },
                { label: '1d', value: '1d' },
              ]}
            />
          </Group>
        </Group>

        <Text size="xs" c="dimmed">
          Time windows use timestamps from the engine data, so replay ranges follow the dataset clock.
        </Text>

        {selectedStrat && !hasStrategySeries && (
          <Text size="xs" c="dimmed">
            The engine does not provide per-strategy PnL yet. This chart shows the global portfolio total.
          </Text>
        )}

        {filtered.length === 0 ? (
          <Text size="xs" c="dimmed">
            {activeSeriesData.length > 0 && range !== 'all'
              ? `No PnL samples in the last ${range} of event time. Choose a wider range or All.`
              : 'Waiting for PnL updates. Start a replay dataset or connect a feed to produce market events.'}
          </Text>
        ) : (
          <ReactApexChart options={options} series={series} type="line" height={280} />
        )}
      </Stack>
    </Card>
  );
}
