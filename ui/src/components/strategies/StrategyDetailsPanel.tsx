import { Badge, Card, Divider, Group, Stack, Table, Text } from '@mantine/core';
import { useEngineStore } from '../../state/engineStore';
import { StrategyParamTweaker } from './StrategyParamTweaker';

export function StrategyDetailsPanel() {
  const selectedStrategyId = useEngineStore((s) => s.selectedStrategyId);
  const strategies = useEngineStore((s) => s.strategies);
  const positions = useEngineStore((s) => s.positions);
  const trades = useEngineStore((s) => s.trades);

  if (!selectedStrategyId) {
    return (
      <Card withBorder radius="md" h="100%">
        <Text fw={500} mb="xs">Strategy details</Text>
        <Text size="xs" c="dimmed">
          Select a strategy from the list to see details and live parameter controls.
        </Text>
      </Card>
    );
  }

  const strategy = strategies.find((item) => item.id === selectedStrategyId);
  const allStrategyPositions = positions.filter((position) => position.strategy_id === selectedStrategyId);
  const openPositions = allStrategyPositions.filter((position) => Math.abs(position.size) > 1e-9);
  const strategyTrades = trades.filter((trade) => trade.strategy_id === selectedStrategyId);
  const exposure = openPositions.reduce((total, position) => total + Math.abs(position.size), 0);
  const unrealizedPnl = openPositions.reduce((total, position) => total + (position.unrealized_pnl ?? 0), 0);
  const realizedPnl = allStrategyPositions.reduce((total, position) => total + (position.realized_pnl ?? 0), 0);

  return (
    <Card withBorder radius="md" h="100%">
      <Group justify="space-between" mb="xs">
        <Text fw={500}>Strategy details</Text>
        <Badge size="sm" variant="light">{selectedStrategyId}</Badge>
      </Group>

      {!strategy ? (
        <Text size="sm" c="dimmed">
          This strategy is no longer registered with the engine. Clear the selection or refresh engine state.
        </Text>
      ) : (
        <>
          <Stack gap="xs" mb="md">
            <Group gap="xs"><Text size="sm" fw={500}>Name:</Text><Text size="sm">{strategy.name}</Text></Group>
            <Group gap="xs">
              <Text size="sm" fw={500}>Status:</Text>
              <Badge size="sm" color={strategy.enabled ? 'green' : 'red'} variant="filled">
                {strategy.enabled ? 'Enabled' : 'Disabled'}
              </Badge>
            </Group>
            <Group gap="xs"><Text size="sm" fw={500}>Exposure:</Text><Text size="sm">{exposure}</Text></Group>
            <Group gap="xs">
              <Text size="sm" fw={500}>Unrealized PnL:</Text>
              <Text size="sm" c={unrealizedPnl > 0 ? 'green' : unrealizedPnl < 0 ? 'red' : 'dimmed'}>
                {unrealizedPnl.toFixed(2)}
              </Text>
            </Group>
            <Group gap="xs">
              <Text size="sm" fw={500}>Realized PnL:</Text>
              <Text size="sm" c={realizedPnl > 0 ? 'green' : realizedPnl < 0 ? 'red' : 'dimmed'}>
                {realizedPnl.toFixed(2)}
              </Text>
            </Group>
          </Stack>

          <StrategyParamTweaker strategyId={selectedStrategyId} />
          <Divider my="md" />

          {openPositions.length > 0 && (
            <>
              <Text fw={500} size="sm" mb={4}>Positions</Text>
              <Table striped highlightOnHover withTableBorder mb="sm">
                <Table.Thead>
                  <Table.Tr>
                    <Table.Th>Instrument</Table.Th>
                    <Table.Th>Size</Table.Th>
                    <Table.Th>Avg price</Table.Th>
                    <Table.Th>Unrealized PnL</Table.Th>
                  </Table.Tr>
                </Table.Thead>
                <Table.Tbody>
                  {openPositions.map((position, index) => (
                    <Table.Tr key={`${position.instrument}-${index}`}>
                      <Table.Td>{position.instrument}</Table.Td>
                      <Table.Td>{position.size}</Table.Td>
                      <Table.Td>{position.avg_price.toFixed(4)}</Table.Td>
                      <Table.Td>{position.unrealized_pnl?.toFixed(2) ?? '—'}</Table.Td>
                    </Table.Tr>
                  ))}
                </Table.Tbody>
              </Table>
            </>
          )}

          {strategyTrades.length > 0 && (
            <>
              <Text fw={500} size="sm" mb={4}>Recent trades</Text>
              <Table striped highlightOnHover withTableBorder>
                <Table.Thead>
                  <Table.Tr>
                    <Table.Th>Time</Table.Th>
                    <Table.Th>Instrument</Table.Th>
                    <Table.Th>Side</Table.Th>
                    <Table.Th>Size</Table.Th>
                    <Table.Th>Price</Table.Th>
                    <Table.Th>PnL</Table.Th>
                  </Table.Tr>
                </Table.Thead>
                <Table.Tbody>
                  {strategyTrades.slice(0, 10).map((trade, index) => (
                    <Table.Tr key={trade.id ?? `${trade.ts}-${trade.instrument}-${index}`}>
                      <Table.Td>
                        <Text size="xs" c="dimmed">
                          {trade.ts ? new Date(trade.ts).toLocaleString() : '—'}
                        </Text>
                      </Table.Td>
                      <Table.Td>{trade.instrument}</Table.Td>
                      <Table.Td>
                        <Badge size="xs" color={trade.side === 'buy' ? 'green' : 'red'} variant="filled">
                          {trade.side.toUpperCase()}
                        </Badge>
                      </Table.Td>
                      <Table.Td>{trade.size}</Table.Td>
                      <Table.Td>{trade.price.toFixed(4)}</Table.Td>
                      <Table.Td>
                        <Text size="xs" c={trade.pnl == null ? 'dimmed' : trade.pnl > 0 ? 'green' : trade.pnl < 0 ? 'red' : 'dimmed'}>
                          {trade.pnl?.toFixed(2) ?? '—'}
                        </Text>
                      </Table.Td>
                    </Table.Tr>
                  ))}
                </Table.Tbody>
              </Table>
            </>
          )}
        </>
      )}
    </Card>
  );
}
