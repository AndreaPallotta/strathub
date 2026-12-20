import { Group, Text, Tooltip } from '@mantine/core';
import { useEngineStore } from '../../state/engineStore';

const timestampFormatter = new Intl.DateTimeFormat(undefined, {
  dateStyle: 'medium',
  timeStyle: 'medium',
});

export function EngineMetricsWidget() {
  const pnlSeries = useEngineStore((s) => s.pnlSeries);
  const eventsProcessed = useEngineStore((s) => s.eventsProcessed);
  const latestTimestamp = pnlSeries.at(-1)?.t;

  return (
    <Group gap="md">
      <Tooltip label="Timestamp carried by the latest engine PnL update; replay timestamps follow the dataset clock.">
        <Text size="xs" c="dimmed">
          Event time:{' '}
          {latestTimestamp === undefined
            ? 'waiting for data'
            : timestampFormatter.format(latestTimestamp)}
        </Text>
      </Tooltip>
      <Text size="xs" c="dimmed">
        Feed events: {eventsProcessed.toLocaleString()}
      </Text>
    </Group>
  );
}
