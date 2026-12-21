import { Card, Text, Group, SegmentedControl, Stack, Badge, Button } from '@mantine/core';
import { IconX } from '@tabler/icons-react';
import { useEngineStore } from '../../state/engineStore';
import ReactApexChart from '../charts/LazyChart';
import type { ApexOptions } from 'apexcharts';
import { useMemo, useState } from 'react';
import { loadPrefs, savePrefs } from '../../lib/prefs';
import { matchesPnlLeague, pnlForView, pnlSeriesForStrategy, usePresentationFilters } from '../../state/presentationFilters';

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
  const positions = useEngineStore((s) => s.positions);
  const trades = useEngineStore((s) => s.trades);
  const filterStrategyIds = usePresentationFilters((s) => s.strategyIds);
  const leagues = usePresentationFilters((s) => s.leagues);
  const marketSports = usePresentationFilters((s) => s.marketSports);

  const [range, setRange] = useState<TimeRange>(() => readRange(loadPrefs().pnlRange));

  const selectedStrat = useMemo(() => {
    return strategies.find((s) => s.id === selectedStrategyId);
  }, [strategies, selectedStrategyId]);

  const hasPresentationFilters = filterStrategyIds.length > 0 || leagues.length > 0;
  const hasBreakdown = pnlSeries.at(-1)?.breakdown !== undefined;
  const exactScope = hasBreakdown && (hasPresentationFilters || Boolean(selectedStrat));
  const attributedSeries = useMemo(() => {
    if (!exactScope) return [];
    const ids = hasPresentationFilters ? filterStrategyIds : selectedStrategyId ? [selectedStrategyId] : [];
    return pnlSeries.flatMap((point) => {
      const pnl = pnlForView(point, ids, leagues);
      return pnl === undefined ? [] : [{ t: point.t, pnl }];
    });
  }, [exactScope, filterStrategyIds, hasPresentationFilters, leagues, pnlSeries, selectedStrategyId]);
  const onlyStrategyId = strategies.length === 1 ? strategies[0].id : undefined;
  const selectedSeries = exactScope ? attributedSeries : selectedStrategyId
    ? pnlSeriesForStrategy(selectedStrategyId, onlyStrategyId, strategyPnl, pnlSeries)
    : [];
  const hasStrategySeries = selectedSeries.length > 0;
  const activeSeriesData = hasStrategySeries ? selectedSeries : pnlSeries;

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

  const filteredStrategyIds = hasPresentationFilters && !hasBreakdown ? strategies
    .filter((strategy) => filterStrategyIds.length === 0 || filterStrategyIds.includes(strategy.id))
    .filter((strategy) => {
      if (selectedStrategyId && filterStrategyIds.length === 0 && strategy.id !== selectedStrategyId) return false;
      if (leagues.length === 0) return true;
      const instruments = [
        ...positions.filter((position) => position.strategy_id === strategy.id).map((position) => position.instrument),
        ...trades.filter((trade) => trade.strategy_id === strategy.id).map((trade) => trade.instrument ?? trade.kalshi_ticker),
      ];
      // A strategy-wide PnL series cannot be split safely across multiple leagues.
      return matchesPnlLeague(leagues, strategy.id, instruments, marketSports);
    })
    .map((strategy) => strategy.id) : [];
  const scopedSeries = exactScope
    ? [{ name: hasPresentationFilters ? 'PnL in view' : selectedStrat?.name ?? 'Strategy PnL', data: filtered.map((p) => [p.t, p.pnl] as [number, number]) }]
    : hasPresentationFilters
    ? filteredStrategyIds.flatMap((id) => {
      const data = pnlSeriesForStrategy(id, onlyStrategyId, strategyPnl, pnlSeries);
      if (data.length === 0) return [];
      const windowMs = rangeToMs(range);
      const latestTimestamp = data.at(-1)?.t;
      const points = windowMs && latestTimestamp !== undefined
        ? data.filter((point) => point.t >= latestTimestamp - windowMs && point.t <= latestTimestamp)
        : data;
      return [{ name: strategies.find((strategy) => strategy.id === id)?.name ?? id, data: points.map((point) => [point.t, point.pnl] as [number, number]) }];
    })
    : [{
      name: selectedStrat && hasStrategySeries ? `${selectedStrat.name} PnL` : 'Global PnL',
      data: filtered.map((p) => [p.t, p.pnl] as [number, number]),
    }];
  const chartHasPoints = scopedSeries.some((item) => item.data.length > 0);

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
              {hasPresentationFilters
                ? 'Filtered Strategy PnL'
                : selectedStrat && hasStrategySeries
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
            ) : hasPresentationFilters ? (
              <Badge size="sm" color="blue" variant="light">Presentation filters</Badge>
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
                {hasPresentationFilters ? 'Clear drill-down' : 'Show Global PnL'}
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

        {selectedStrat && !hasStrategySeries && !hasPresentationFilters && (
          <Text size="xs" c="dimmed">
            The engine does not provide per-strategy PnL yet. This chart shows the global portfolio total.
          </Text>
        )}

        {hasPresentationFilters && !hasBreakdown && (
          <Text size="xs" c="dimmed">
            This engine session provides limited filtered PnL. Start a session with the current engine to include league attribution.
          </Text>
        )}

        {!chartHasPoints ? (
          <Text size="xs" c="dimmed">
            {!hasPresentationFilters && activeSeriesData.length > 0 && range !== 'all'
              ? `No PnL samples in the last ${range} of event time. Choose a wider range or All.`
              : hasPresentationFilters
                ? 'No per-strategy PnL series match the current filters.'
                : 'Waiting for PnL updates. Start a replay dataset or connect a feed to produce market events.'}
          </Text>
        ) : (
          <ReactApexChart options={options} series={scopedSeries} type="line" height={280} />
        )}
      </Stack>
    </Card>
  );
}
