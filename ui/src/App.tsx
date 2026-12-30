import { useEffect, useState } from 'react';
import { Container, Grid, Card, Text, Title, Badge, Group, Stack, Paper, ThemeIcon } from '@mantine/core';
import { IconRss, IconTrendingUp, IconCpu, IconBriefcase, IconActivity } from '@tabler/icons-react';

import { AppShellLayout, type NavTab } from './components/layout/AppShellLayout';

import { RunAnalyticsPanel } from './components/analytics/RunAnalyticsPanel';
import { PnlPanel } from './components/pnl/PnlPanel';
import { StrategiesPanel } from './components/strategies/StrategiesPanel';
import { PositionsPanel } from './components/positions/PositionsPanel';
import { StrategyDetailsPanel } from './components/strategies/StrategyDetailsPanel';
import { StrategyConfigPanel } from './components/strategies/StrategyConfigPanel';
import { TradesPanel } from './components/trades/TradesPanel';
import { BacktestPanel } from './components/backtests/BacktestPanel';
import { EngineControlPanel } from './components/control/EngineControlPanel';
import { LogsPanel } from './components/logs/LogsPanel';
import { ParamOptimizerPanel } from './components/optimizer/ParamOptimizerPanel';
import { WebhookSettingsPanel } from './components/settings/WebhookSettingsPanel';
import { ShadowSessionPanel } from './components/status/ShadowSessionPanel';
import { NflGamesPanel } from "./components/status/NflGamesPanel";
import { NflCandidatesPanel } from "./components/status/NflCandidatesPanel";
import { PresentationFilters } from './components/filters/PresentationFilters';

import { useEngineStream } from './hooks/useEngineStream';
import { useEngineStore } from './state/engineStore';
import { loadPrefs, savePrefs } from './lib/prefs';
import { matchesLeague, matchesPnlLeague, pnlForView, pnlSeriesForStrategy, usePresentationFilters } from './state/presentationFilters';

function App() {
  useEngineStream();
  const [activeTab, setActiveTab] = useState<NavTab>('dashboard');

  const strategies = useEngineStore((s) => s.strategies);
  const selectedStrategyId = useEngineStore((s) => s.selectedStrategyId);
  const setSelectedStrategy = useEngineStore((s) => s.setSelectedStrategy);
  const datasets = useEngineStore((s) => s.datasets);
  const positions = useEngineStore((s) => s.positions);
  const pnlSeries = useEngineStore((s) => s.pnlSeries);
  const metrics = useEngineStore((s) => s.metrics);
  const trades = useEngineStore((s) => s.trades);
  const strategyPnl = useEngineStore((s) => s.strategyPnl);
  const selectedFilterStrategies = usePresentationFilters((s) => s.strategyIds);
  const selectedLeagues = usePresentationFilters((s) => s.leagues);
  const marketSports = usePresentationFilters((s) => s.marketSports);

  useEffect(() => {
    const prefs = loadPrefs();
    if (prefs.selectedStrategyId) {
      const { setSelectedStrategy } = useEngineStore.getState();
      setSelectedStrategy(prefs.selectedStrategyId);
    }
  }, []);

  useEffect(() => {
    if (
      strategies.length > 0 &&
      selectedStrategyId &&
      !strategies.some((strategy) => strategy.id === selectedStrategyId)
    ) {
      setSelectedStrategy(null);
      savePrefs({ selectedStrategyId: null });
    }
  }, [strategies, selectedStrategyId, setSelectedStrategy]);

  const instrumentsFor = (strategyId: string) => [
    ...positions.filter((position) => position.strategy_id === strategyId).map((position) => position.instrument),
    ...trades.filter((trade) => trade.strategy_id === strategyId).map((trade) => trade.instrument ?? trade.kalshi_ticker),
  ];
  const strategyInView = (strategyId: string) =>
    (selectedFilterStrategies.length === 0 || selectedFilterStrategies.includes(strategyId))
    && (selectedLeagues.length === 0 || matchesLeague(selectedLeagues, strategyId, instrumentsFor(strategyId), marketSports));
  const visibleStrategies = strategies.filter((strategy) => strategyInView(strategy.id));
  const visiblePositions = positions.filter((position) =>
    (selectedFilterStrategies.length === 0 || selectedFilterStrategies.includes(position.strategy_id ?? ''))
    && matchesLeague(selectedLeagues, position.strategy_id, [position.instrument], marketSports));
  const filteredView = selectedFilterStrategies.length > 0 || selectedLeagues.length > 0;
  const onlyStrategyId = strategies.length === 1 ? strategies[0].id : undefined;
  const latestPoint = pnlSeries.at(-1);
  const exactFilteredPnl = latestPoint && filteredView
    ? pnlForView(latestPoint, selectedFilterStrategies, selectedLeagues)
    : undefined;
  const scopedPnl = filteredView && exactFilteredPnl === undefined ? visibleStrategies
    .filter((strategy) => selectedLeagues.length === 0
      || matchesPnlLeague(selectedLeagues, strategy.id, instrumentsFor(strategy.id), marketSports))
    .map((strategy) => pnlSeriesForStrategy(strategy.id, onlyStrategyId, strategyPnl, pnlSeries).at(-1)?.pnl) : [];
  const latestPnl = !filteredView
    ? latestPoint?.pnl ?? null
    : exactFilteredPnl ?? (scopedPnl.length > 0 && scopedPnl.length === visibleStrategies.length
      && scopedPnl.every((pnl) => pnl !== undefined)
      ? scopedPnl.reduce((total, pnl) => total + pnl, 0)
      : null);
  const activeStratsCount = visibleStrategies.filter((strategy) => strategy.enabled).length;
  const totalOpenPositions = visiblePositions
    .filter((position) => Math.abs(position.size) > 1e-9)
    .reduce((sum, position) => sum + Math.abs(position.size), 0);

  return (
    <AppShellLayout activeTab={activeTab} onTabChange={setActiveTab}>
      <Container fluid p={0}>
        {activeTab !== 'analytics' && <PresentationFilters />}
        {activeTab === 'analytics' && <RunAnalyticsPanel />}
        {activeTab === 'dashboard' && (
          <Stack gap="md">
            {/* Top Row: Hero Metric Cards */}
            <Grid>
              <Grid.Col span={{ base: 12, sm: 6, md: 3 }}>
                <Paper p="sm" radius="md" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
                  <Group justify="space-between">
                    <Text size="xs" c="dimmed" fw={600} tt="uppercase">
                      {filteredView ? 'Net PnL in view' : 'Net Portfolio PnL'}
                    </Text>
                    <ThemeIcon
                      size="sm"
                      color={latestPnl === null ? 'gray' : latestPnl >= 0 ? 'green' : 'red'}
                      variant="light"
                    >
                      <IconTrendingUp size={14} />
                    </ThemeIcon>
                  </Group>
                  <Text
                    size="xl"
                    fw={700}
                    c={latestPnl === null ? 'dimmed' : latestPnl >= 0 ? 'green' : 'red'}
                    mt={2}
                  >
                    {latestPnl === null ? '—' : `${latestPnl >= 0 ? '+' : ''}$${latestPnl.toFixed(2)}`}
                  </Text>
                </Paper>
              </Grid.Col>

              <Grid.Col span={{ base: 12, sm: 6, md: 3 }}>
                <Paper p="sm" radius="md" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
                  <Group justify="space-between">
                    <Text size="xs" c="dimmed" fw={600} tt="uppercase">
                      Active Strategies
                    </Text>
                    <ThemeIcon size="sm" color="sky" variant="light">
                      <IconCpu size={14} />
                    </ThemeIcon>
                  </Group>
                  <Text size="xl" fw={700} c="sky" mt={2}>
                    {activeStratsCount} / {visibleStrategies.length}
                  </Text>
                </Paper>
              </Grid.Col>

              <Grid.Col span={{ base: 12, sm: 6, md: 3 }}>
                <Paper p="sm" radius="md" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
                  <Group justify="space-between">
                    <Text size="xs" c="dimmed" fw={600} tt="uppercase">
                      Open Contracts
                    </Text>
                    <ThemeIcon size="sm" color="blue" variant="light">
                      <IconBriefcase size={14} />
                    </ThemeIcon>
                  </Group>
                  <Text size="xl" fw={700} mt={2}>
                    {totalOpenPositions.toLocaleString(undefined, { maximumFractionDigits: 2 })} <Text component="span" size="xs" c="dimmed">contracts</Text>
                  </Text>
                </Paper>
              </Grid.Col>

              <Grid.Col span={{ base: 12, sm: 6, md: 3 }}>
                <Paper p="sm" radius="md" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
                  <Group justify="space-between">
                    <Text size="xs" c="dimmed" fw={600} tt="uppercase">
                      Engine Memory / Load
                    </Text>
                    <ThemeIcon size="sm" color="teal" variant="light">
                      <IconActivity size={14} />
                    </ThemeIcon>
                  </Group>
                  <Text size="xl" fw={700} c="teal" mt={2}>
                    {metrics ? `${metrics.lastCpu.toFixed(1)}%` : '—'}
                    <Text component="span" size="xs" c="dimmed" ml={6}>
                      ({metrics?.lastMemGb != null ? `${metrics.lastMemGb.toFixed(2)} GB` : 'no sample'})
                    </Text>
                  </Text>
                </Paper>
              </Grid.Col>
            </Grid>

            <ShadowSessionPanel />
            <NflGamesPanel />
            <NflCandidatesPanel />

            {/* Middle Section: Full-Width PnL Performance Chart (Global or Selected Strategy) */}
            <Grid>
              <Grid.Col span={{ base: 12 }}>
                <PnlPanel />
              </Grid.Col>
            </Grid>

            {/* Lower Section: Two-Column Streamlined Command Center */}
            <Grid>
              <Grid.Col span={{ base: 12, md: 6 }}>
                <Stack gap="md">
                  <PositionsPanel />
                  <TradesPanel />
                </Stack>
              </Grid.Col>

              <Grid.Col span={{ base: 12, md: 6 }}>
                <Stack gap="md">
                  <StrategiesPanel />
                  <LogsPanel />
                </Stack>
              </Grid.Col>
            </Grid>
          </Stack>
        )}

        {activeTab === 'strategies' && (
          <Grid>
            <Grid.Col span={{ base: 12, md: 5 }}>
              <StrategiesPanel />
            </Grid.Col>
            <Grid.Col span={{ base: 12, md: 7 }}>
              <StrategyDetailsPanel />
            </Grid.Col>
            <Grid.Col span={{ base: 12 }} mt="md">
              <StrategyConfigPanel />
            </Grid.Col>
          </Grid>
        )}

        {activeTab === 'positions' && (
          <Grid>
            <Grid.Col span={{ base: 12 }}>
              <PnlPanel />
            </Grid.Col>
            <Grid.Col span={{ base: 12, md: 6 }} mt="md">
              <PositionsPanel />
            </Grid.Col>
            <Grid.Col span={{ base: 12, md: 6 }} mt="md">
              <TradesPanel />
            </Grid.Col>
          </Grid>
        )}

        {activeTab === 'feeds' && (
          <Stack gap="md">
            <Card withBorder radius="md">
              <Group justify="space-between" mb="xs">
                <Group gap="xs">
                  <ThemeIcon size="lg" color="teal" variant="light">
                    <IconRss size={20} />
                  </ThemeIcon>
                  <div>
                    <Title order={4}>Data Feeds & Recorded Datasets</Title>
                    <Text size="xs" c="dimmed">
                      Kalshi & Polymarket normalized orderbook/trade datasets served by strathub-engine
                    </Text>
                  </div>
                </Group>
                <Badge size="lg" color="blue" variant="filled">
                  {datasets.length} Dataset{datasets.length === 1 ? '' : 's'} Available
                </Badge>
              </Group>

              {datasets.length === 0 ? (
                <Text size="xs" c="dimmed" mt="md">
                  No recorded datasets reported yet. Start `strathub serve` or record snapshots with `strathub record`.
                </Text>
              ) : (
                <Grid mt="md">
                  {datasets.map((name) => (
                    <Grid.Col key={name} span={{ base: 12, md: 4 }}>
                      <Paper p="md" radius="md" withBorder style={{ background: 'rgba(255,255,255,0.02)' }}>
                        <Group justify="space-between">
                          <Text fw={600} size="sm">
                            {name}
                          </Text>
                          <Badge color="teal" size="xs">
                            NDJSON
                          </Badge>
                        </Group>
                        <Text size="xs" c="dimmed" mt={4}>
                          Available for deterministic replay, backtests, and walk-forward optimization
                        </Text>
                      </Paper>
                    </Grid.Col>
                  ))}
                </Grid>
              )}
            </Card>
          </Stack>
        )}

        {activeTab === 'backtest' && (
          <Grid>
            <Grid.Col span={{ base: 12, md: 6 }}>
              <BacktestPanel />
            </Grid.Col>
            <Grid.Col span={{ base: 12, md: 6 }}>
              <EngineControlPanel />
            </Grid.Col>
          </Grid>
        )}

        {activeTab === 'optimizer' && (
          <Grid>
            <Grid.Col span={{ base: 12 }}>
              <ParamOptimizerPanel />
            </Grid.Col>
          </Grid>
        )}

        {activeTab === 'webhooks' && (
          <Grid>
            <Grid.Col span={{ base: 12 }}>
              <WebhookSettingsPanel />
            </Grid.Col>
          </Grid>
        )}

        {activeTab === 'logs' && (
          <Grid>
            <Grid.Col span={{ base: 12 }}>
              <LogsPanel />
            </Grid.Col>
          </Grid>
        )}
      </Container>
    </AppShellLayout>
  );
}

export default App;
