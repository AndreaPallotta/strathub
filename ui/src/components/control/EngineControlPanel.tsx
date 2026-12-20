import { Card, Text, Button, Group } from '@mantine/core';
import { useState } from 'react';
import { notifications } from '@mantine/notifications';
import { fetchEngineSnapshot, sendEngineCommand, setKillSwitch } from '../../api/engine';
import { useEngineStore } from '../../state/engineStore';

export function EngineControlPanel() {
  const [busy, setBusy] = useState(false);
  const running = useEngineStore((s) => s.running);
  const killSwitchHalted = useEngineStore((s) => s.killSwitchHalted);
  const setEngineRuntimeState = useEngineStore((s) => s.setEngineRuntimeState);
  const hydrateFromSnapshot = useEngineStore((s) => s.hydrateFromSnapshot);

  const runCommand = async (cmd: 'pause_all' | 'resume_all') => {
    setBusy(true);
    try {
      await sendEngineCommand(cmd);
      const { addLog } = useEngineStore.getState();
      addLog(`[ui] Sent engine command: ${cmd}`);
      notifications.show({
        title: 'Engine command sent',
        message: cmd,
        color: 'green',
      });
    } catch (err) {
      console.error('Failed to send engine command', err);
      const { addLog } = useEngineStore.getState();
      addLog(`[ui] Failed to send engine command: ${cmd}`);
      notifications.show({
        title: 'Engine command failed',
        message: String(err ?? 'Unknown error'),
        color: 'red',
      });
    } finally {
      setBusy(false);
    }
  };

  const handleRefreshState = async () => {
    setBusy(true);
    try {
      hydrateFromSnapshot(await fetchEngineSnapshot());
      notifications.show({
        title: 'Engine state refreshed',
        message: 'Current strategies, positions, fills, and runtime status loaded.',
        color: 'blue',
      });
    } catch (err) {
      notifications.show({
        title: 'Could not refresh engine state',
        message: String(err),
        color: 'red',
      });
    } finally {
      setBusy(false);
    }
  };

  const handleToggleKillSwitch = async () => {
    const nextHalted = !killSwitchHalted;
    setBusy(true);
    try {
      const res = await setKillSwitch(
        nextHalted,
        nextHalted ? 'Manual emergency kill switch engaged from dashboard' : undefined
      );
      setEngineRuntimeState({
        killSwitchHalted: res.kill_switch_halted,
        killSwitchReason: res.reason,
      });
      const { addLog } = useEngineStore.getState();
      addLog(
        res.kill_switch_halted
          ? `[risk] Kill switch ENGAGED: ${res.reason ?? 'manual halt'}`
          : '[risk] Kill switch RESET'
      );
      notifications.show({
        title: res.kill_switch_halted ? 'Kill Switch Engaged' : 'Kill Switch Reset',
        message: res.kill_switch_halted
          ? res.reason ?? 'All order execution halted'
          : 'Engine may resume paper execution',
        color: res.kill_switch_halted ? 'red' : 'green',
      });
    } catch (err) {
      notifications.show({
        title: 'Kill switch request failed',
        message: String(err ?? 'Unknown error'),
        color: 'red',
      });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card withBorder radius="md" h="100%">
      <Text fw={500} mb="xs">
        Engine control
      </Text>
      <Group gap="xs" mb="xs">
        <Button
          size="xs"
          variant="light"
          color="yellow"
          onClick={() => runCommand('pause_all')}
          disabled={busy || !running}
        >
          Pause all
        </Button>
        <Button
          size="xs"
          variant="light"
          color="green"
          onClick={() => runCommand('resume_all')}
          disabled={busy || running}
        >
          Resume all
        </Button>
        <Button
          size="xs"
          variant="light"
          color="blue"
          onClick={handleRefreshState}
          disabled={busy}
        >
          Refresh state
        </Button>
      </Group>

      <Group gap="xs">
        <Button
          size="xs"
          variant="filled"
          color={killSwitchHalted ? 'teal' : 'red'}
          onClick={handleToggleKillSwitch}
          disabled={busy}
        >
          {killSwitchHalted ? 'Reset Kill Switch' : 'Engage Kill Switch'}
        </Button>
      </Group>
    </Card>
  );
}
