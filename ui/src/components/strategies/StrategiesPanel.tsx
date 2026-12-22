import {
  Card,
  Text,
  Table,
  Switch,
  Group,
  Badge,
  Button,
  TextInput,
  SegmentedControl,
  Stack,
  ActionIcon,
} from '@mantine/core';
import { IconX } from '@tabler/icons-react';
import { useState, useMemo } from 'react';
import { notifications } from '@mantine/notifications';
import { useEngineStore } from '../../state/engineStore';
import { setStrategyObserveOnly, toggleStrategy } from '../../api/engine';
import { savePrefs } from '../../lib/prefs';
import { instrumentLeague, matchesLeague, strategyLeague, usePresentationFilters } from '../../state/presentationFilters';

type StatusFilter = 'all' | 'enabled' | 'disabled';

export function StrategiesPanel() {
  const strategies = useEngineStore((s) => s.strategies);
  const connectionStatus = useEngineStore((s) => s.connectionStatus);
  const selectedStrategyId = useEngineStore((s) => s.selectedStrategyId);
  const setSelectedStrategy = useEngineStore((s) => s.setSelectedStrategy);
  const upsertStrategy = useEngineStore((s) => s.upsertStrategy);
  const positions = useEngineStore((s) => s.positions);
  const trades = useEngineStore((s) => s.trades);
  const strategyIds = usePresentationFilters((s) => s.strategyIds);
  const leagues = usePresentationFilters((s) => s.leagues);
  const marketSports = usePresentationFilters((s) => s.marketSports);

  const [search, setSearch] = useState('');
  const [statusFilter, setStatusFilter] = useState<StatusFilter>('all');
  const [pendingIds, setPendingIds] = useState<string[]>([]);

  async function updateStrategy(id: string, update: () => ReturnType<typeof toggleStrategy>) {
    setPendingIds((ids) => [...ids, id]);
    try {
      upsertStrategy(await update());
    } catch (e) {
      console.error('Failed to toggle strategy', e);
      notifications.show({
        title: 'Could not update strategy',
        message: String(e),
        color: 'red',
      });
    } finally {
      setPendingIds((ids) => ids.filter((pendingId) => pendingId !== id));
    }
  }

  function handleSelect(id: string) {
    const next = selectedStrategyId === id ? null : id;
    setSelectedStrategy(next);
    savePrefs({ selectedStrategyId: next });
  }

  const filtered = useMemo(() => {
    return strategies.filter((s) => {
      if (strategyIds.length > 0 && !strategyIds.includes(s.id)) return false;
      if (!matchesLeague(
        leagues,
        s.id,
        [
          ...positions.filter((position) => position.strategy_id === s.id).map((position) => position.instrument),
          ...trades.filter((trade) => trade.strategy_id === s.id).map((trade) => trade.instrument ?? trade.kalshi_ticker),
        ],
        marketSports,
      )) return false;
      if (search && !s.name.toLowerCase().includes(search.toLowerCase()) && !s.id.toLowerCase().includes(search.toLowerCase())) {
        return false;
      }
      if (statusFilter === 'enabled' && !s.enabled) return false;
      if (statusFilter === 'disabled' && s.enabled) return false;
      return true;
    }).sort((a, b) => Number(b.enabled) - Number(a.enabled) || a.name.localeCompare(b.name));
  }, [strategies, positions, trades, strategyIds, leagues, marketSports, search, statusFilter]);

  return (
    <Card withBorder radius="md" h="100%">
      <Stack gap="xs" mb="xs">
        <Group justify="space-between">
          <Text fw={500}>Registered Strategies</Text>
          <Badge size="sm" variant="light">
            {strategies.length} total
          </Badge>
        </Group>
        <Group gap="xs">
          <TextInput
            size="xs"
            placeholder="Search strategies by name or ID..."
            value={search}
            onChange={(e) => setSearch(e.currentTarget.value)}
            rightSection={
              search ? (
                <ActionIcon size="xs" variant="subtle" onClick={() => setSearch('')}>
                  <IconX size={12} />
                </ActionIcon>
              ) : null
            }
            style={{ flex: 1 }}
          />
          <SegmentedControl
            size="xs"
            value={statusFilter}
            onChange={(v) => setStatusFilter(v as StatusFilter)}
            data={[
              { label: 'All', value: 'all' },
              { label: 'On', value: 'enabled' },
              { label: 'Off', value: 'disabled' },
            ]}
          />
        </Group>
      </Stack>

      {filtered.length === 0 ? (
        <Text size="xs" c="dimmed" mt="xs">
          {strategies.length === 0
            ? connectionStatus === 'connected'
              ? 'The engine returned no strategies. Refresh engine state or restart the engine.'
              : 'Waiting for the engine connection before loading strategies.'
            : 'No strategies match the current filters.'}
        </Text>
      ) : (
        <Table striped highlightOnHover withTableBorder>
          <Table.Thead>
            <Table.Tr>
              <Table.Th>Strategy</Table.Th>
              <Table.Th>League</Table.Th>
              <Table.Th>Status</Table.Th>
            </Table.Tr>
          </Table.Thead>
          <Table.Tbody>
            {filtered.map((row) => {
              const isSelected = row.id === selectedStrategyId;
              const activeSports = new Set([
                ...positions.filter((position) => position.strategy_id === row.id).map((position) => instrumentLeague(position.instrument, marketSports)),
                ...trades.filter((trade) => trade.strategy_id === row.id).map((trade) => instrumentLeague(trade.instrument ?? trade.kalshi_ticker, marketSports)),
              ].filter((sport): sport is string => sport !== null));
              if (activeSports.size === 0 && strategyLeague(row.id)) activeSports.add(strategyLeague(row.id)!);
              const leagueLabel = activeSports.size === 0
                ? 'Unclassified'
                : [...activeSports].map((sport) => sport.toUpperCase()).join(', ');
              return (
                <Table.Tr
                  key={row.id}
                  onClick={() => handleSelect(row.id)}
                  style={{
                    cursor: 'pointer',
                    backgroundColor: isSelected
                      ? 'rgba(56, 189, 248, 0.12)'
                      : undefined,
                  }}
                >
                  <Table.Td>
                    <Group gap="xs">
                      {isSelected && (
                        <Badge size="xs" color="sky" variant="filled">
                          selected
                        </Badge>
                      )}
                      <div>
                        <Text size="xs" fw={600}>
                          {row.name}
                        </Text>
                        <Text size="11px" c="dimmed" style={{ fontFamily: 'monospace' }}>
                          {row.id}
                        </Text>
                      </div>
                    </Group>
                  </Table.Td>
                  <Table.Td>
                    <Badge size="xs" color="gray" variant="light">
                      {leagueLabel}
                    </Badge>
                  </Table.Td>
                  <Table.Td onClick={(e) => e.stopPropagation()}>
                    <Group gap="xs">
                      <Switch
                        size="xs"
                        checked={row.enabled}
                        disabled={pendingIds.includes(row.id)}
                        aria-label={`Evaluate ${row.name}`}
                        onChange={(e) => {
                          const enabled = e.currentTarget.checked;
                          void updateStrategy(row.id, () => toggleStrategy(row.id, enabled));
                        }}
                        color="green"
                      />
                      <Badge
                        size="xs"
                        color={row.enabled ? 'green' : 'gray'}
                        variant={row.enabled ? 'filled' : 'light'}
                      >
                        {row.enabled ? 'Evaluating' : 'Disabled'}
                      </Badge>
                      <Button
                        size="compact-xs"
                        variant="light"
                        disabled={pendingIds.includes(row.id) || !row.enabled}
                        onClick={() => void updateStrategy(row.id, () => setStrategyObserveOnly(row.id, !row.routing_hold?.requires_review))}
                      >
                        {row.routing_hold?.requires_review ? 'Resume routing' : 'Observe only'}
                      </Button>
                      {row.routing_hold && (
                        <Text size="xs" c="orange">
                          {row.routing_hold.reason} since {new Date(row.routing_hold.since_ms).toLocaleTimeString()}.
                          {row.routing_hold.requires_review ? ' Review before resuming.' : ' Resumes on fresh inputs.'}
                        </Text>
                      )}
                    </Group>
                  </Table.Td>
                </Table.Tr>
              );
            })}
          </Table.Tbody>
        </Table>
      )}
    </Card>
  );
}
