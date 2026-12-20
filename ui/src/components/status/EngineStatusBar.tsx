import { Badge, Group, Tooltip } from '@mantine/core';
import { useEngineStore } from '../../state/engineStore';

export function EngineStatusBar() {
  const status = useEngineStore((s) => s.connectionStatus);
  const mode = useEngineStore((s) => s.mode);
  const killSwitchHalted = useEngineStore((s) => s.killSwitchHalted);
  const killSwitchReason = useEngineStore((s) => s.killSwitchReason);

  const color =
    status === 'connected' ? 'green' : status === 'connecting' ? 'yellow' : 'red';

  return (
    <Group gap="xs">
      <Badge size="sm" radius="xl" color="blue" variant="light">
        {mode.toUpperCase()} MODE
      </Badge>
      {killSwitchHalted && (
        <Tooltip label={killSwitchReason ?? 'Engine halted by kill switch'}>
          <Badge size="sm" radius="xl" color="red" variant="filled">
            KILL SWITCH HALTED
          </Badge>
        </Tooltip>
      )}
      <Badge size="sm" radius="xl" color={color} variant="filled">
        {status}
      </Badge>
    </Group>
  );
}
