import { useState, useEffect } from 'react';
import {
  Card,
  Text,
  Textarea,
  Group,
  Button,
  Badge,
} from '@mantine/core';
import { notifications } from '@mantine/notifications';
import { useEngineStore } from '../../state/engineStore';
import { updateStrategyConfig } from '../../api/engine';

export function StrategyConfigPanel() {
  const selectedStrategyId = useEngineStore((s) => s.selectedStrategyId);
  const strategies = useEngineStore((s) => s.strategies);

  const [rawConfig, setRawConfig] = useState<string>('');
  const [busy, setBusy] = useState(false);

  const currentStrategy = strategies.find(
    (s) => s.id === selectedStrategyId
  );

  useEffect(() => {
    setRawConfig(JSON.stringify(currentStrategy?.params ?? {}, null, 2));
  }, [selectedStrategyId, currentStrategy?.params]);

  const handleApply = async () => {
    if (!selectedStrategyId) {
      notifications.show({
        title: 'No strategy selected',
        message: 'Select a strategy from the list first.',
        color: 'red',
      });
      return;
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(rawConfig);
    } catch {
      notifications.show({
        title: 'Invalid JSON',
        message: 'Fix the JSON before applying.',
        color: 'red',
      });
      return;
    }

    setBusy(true);
    try {
      await updateStrategyConfig(selectedStrategyId, parsed);
      notifications.show({
        title: 'Config sent',
        message: `Updated config for ${selectedStrategyId}`,
        color: 'green',
      });
    } catch (err) {
      console.error('Failed to update strategy config', err);
      notifications.show({
        title: 'Failed to update config',
        message: String(err),
        color: 'red',
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card withBorder radius="md" h="100%">
      <Group justify="space-between" mb="xs">
        <Text fw={500}>Strategy parameters</Text>
        <Badge size="sm" variant="light">
          {selectedStrategyId ?? 'none selected'}
        </Badge>
      </Group>

      {!selectedStrategyId ? (
        <Text size="xs" c="dimmed">
          Select a strategy from the list to edit its parameters.
        </Text>
      ) : currentStrategy?.shadow_only ? (
        <Text size="xs" c="dimmed">This strategy has no editable parameters.</Text>
      ) : (
        <>
          <Text size="xs" c="dimmed" mb="xs">
            Edit numeric parameter overrides for{' '}
            <strong>{currentStrategy?.name ?? selectedStrategyId}</strong>.
            Parameter names and valid ranges are listed above.
          </Text>

          <Textarea
            minRows={8}
            autosize
            placeholder='e.g. { "min_edge_usd": 0.02 }'
            value={rawConfig}
            onChange={(e) => setRawConfig(e.currentTarget.value)}
            mb="xs"
          />

          <Group justify="flex-end">
            <Button
              size="xs"
              variant="light"
              onClick={handleApply}
              disabled={busy || !currentStrategy}
            >
              Apply to engine
            </Button>
          </Group>
        </>
      )}
    </Card>
  );
}
