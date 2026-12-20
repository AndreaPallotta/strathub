import {
  Card,
  Text,
  Stack,
  Group,
  Slider,
  NumberInput,
  Badge,
  Tooltip,
  Paper,
  Button,
} from '@mantine/core';
import { notifications } from '@mantine/notifications';
import { IconAdjustments, IconDeviceFloppy } from '@tabler/icons-react';
import { useEffect, useState } from 'react';
import { updateStrategyParams } from '../../api/engine';
import { useEngineStore } from '../../state/engineStore';

type StrategyParamTweakerProps = {
  strategyId: string;
};

export function StrategyParamTweaker({ strategyId }: StrategyParamTweakerProps) {
  const strategy = useEngineStore((s) =>
    s.strategies.find((item) => item.id === strategyId)
  );
  const upsertStrategy = useEngineStore((s) => s.upsertStrategy);
  const addLog = useEngineStore((s) => s.addLog);

  const schema = strategy?.param_schema ?? [];
  const [params, setParams] = useState<Record<string, number>>(() => ({
    ...(strategy?.params ?? {}),
  }));
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    setParams({ ...(strategy?.params ?? {}) });
  }, [strategyId, strategy]);

  const handleParamChange = (key: string, val: number) => {
    setParams((prev) => ({ ...prev, [key]: val }));
  };

  const handleSaveAndApply = async () => {
    setSaving(true);
    try {
      const updated = await updateStrategyParams(strategyId, params);
      upsertStrategy(updated);
      addLog(
        `[INFO] Isolated parameters updated for ${strategyId}: ${JSON.stringify(updated.params ?? params)}`
      );

      notifications.show({
        title: 'Parameters Updated',
        message: `Updated isolated parameters for ${strategyId}`,
        color: 'green',
      });
    } catch (err) {
      notifications.show({
        title: 'Failed to update parameters',
        message: String(err),
        color: 'red',
      });
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card withBorder radius="md" p="md" style={{ background: 'rgba(255, 255, 255, 0.02)' }}>
      <Group justify="space-between" mb="sm">
        <Group gap="xs">
          <IconAdjustments size={20} color="#38bdf8" />
          <Text fw={600} size="sm">
            Parameter Tweaker
          </Text>
          <Badge size="xs" color="sky" variant="light">
            Isolated Params
          </Badge>
        </Group>
        <Button
          size="xs"
          color="sky"
          leftSection={<IconDeviceFloppy size={14} />}
          onClick={handleSaveAndApply}
          loading={saving}
          disabled={schema.length === 0}
        >
          Apply Parameters
        </Button>
      </Group>

      {schema.length === 0 ? (
        <Text size="xs" c="dimmed">
          No tunable parameter schema reported by the engine for {strategyId}.
        </Text>
      ) : (
        <Stack gap="md">
          {schema.map((meta) => {
            const currentVal = params[meta.name] ?? meta.default_value;
            return (
              <Paper
                key={meta.name}
                p="xs"
                radius="sm"
                withBorder
                style={{ background: 'rgba(0,0,0,0.15)' }}
              >
                <Group justify="space-between" mb={4}>
                  <Tooltip label={meta.description} multiline w={220}>
                    <Text size="xs" fw={500}>
                      {meta.name}
                    </Text>
                  </Tooltip>
                  <Text size="xs" fw={700} c="sky">
                    {Number.isInteger(meta.step) ? currentVal : currentVal.toFixed(4)}
                  </Text>
                </Group>

                <Group gap="md">
                  <Slider
                    size="xs"
                    min={meta.min}
                    max={meta.max}
                    step={meta.step}
                    value={currentVal}
                    onChange={(v) => handleParamChange(meta.name, v)}
                    style={{ flex: 1 }}
                    color="sky"
                  />
                  <NumberInput
                    size="xs"
                    min={meta.min}
                    max={meta.max}
                    step={meta.step}
                    value={currentVal}
                    onChange={(v) =>
                      handleParamChange(meta.name, typeof v === 'number' ? v : meta.default_value)
                    }
                    w={90}
                  />
                </Group>
              </Paper>
            );
          })}
        </Stack>
      )}
    </Card>
  );
}
