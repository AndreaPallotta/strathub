import { useEffect, useState } from 'react';
import { Alert, Badge, Card, Group, Progress, Stack, Text } from '@mantine/core';
import { useEngineStore } from '../../state/engineStore';

function formatDuration(milliseconds: number): string {
  const totalSeconds = Math.max(0, Math.floor(milliseconds / 1_000));
  const hours = Math.floor(totalSeconds / 3_600);
  const minutes = Math.floor((totalSeconds % 3_600) / 60);
  const seconds = totalSeconds % 60;
  return hours > 0
    ? `${hours}h ${minutes}m ${seconds}s`
    : `${minutes}m ${seconds}s`;
}

export function ShadowSessionPanel() {
  const session = useEngineStore((s) => s.shadowSession);
  const eventsProcessed = useEngineStore((s) => s.eventsProcessed);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    if (session?.status !== 'running') return;
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [session?.status]);

  if (!session) return null;

  const elapsed = session.status === 'running'
    ? Math.max(0, now - session.started_at_ms)
    : Math.max(0, (session.completed_at_ms ?? session.started_at_ms) - session.started_at_ms);
  const remaining = Math.max(0, session.duration_ms - elapsed);
  const progress = session.duration_ms > 0
    ? Math.min(100, (elapsed / session.duration_ms) * 100)
    : 0;
  const statusLabel = session.status.replaceAll('_', ' ');
  const statusColor = session.status === 'running'
    ? 'blue'
    : session.status === 'completed'
      ? 'green'
      : session.status === 'interrupted'
        ? 'yellow'
        : 'red';

  return (
    <Card withBorder radius="md" p="md">
      <Stack gap="xs">
        <Group justify="space-between">
          <Text fw={600}>Live shadow session</Text>
          <Badge color={statusColor} variant="light">{statusLabel}</Badge>
        </Group>
        <Text size="xs" c="dimmed">
          Assumptions: {session.execution_delay_ms}ms execution delay · {session.max_quote_age_ms}ms max quote age · {session.slippage_bps.toFixed(1)} bps adverse slippage
        </Text>
        <Text size="xs" c="dimmed">
          Stale opportunities skipped: {session.stale_opportunities.toLocaleString()} · Estimated spread/slippage cost: ${session.estimated_slippage_cost_usd.toFixed(2)}
        </Text>
        <Text size="sm" c="dimmed">
          Public market data is feeding the local paper simulator. No venue orders are placed.
        </Text>
        <Group justify="space-between">
          <Text size="sm">Elapsed: {formatDuration(elapsed)}</Text>
          {session.status === 'running' && <Text size="sm">Remaining: {formatDuration(remaining)}</Text>}
          <Text size="sm">Feed events: {Math.max(session.feed_events, eventsProcessed).toLocaleString()}</Text>
        </Group>
        {session.status === 'running' && <Progress value={progress} size="sm" aria-label="Shadow session progress" />}
        {session.status !== 'running' && session.final_total_pnl_usd != null && (
          <Alert color={session.final_total_pnl_usd >= 0 ? 'green' : 'red'} variant="light">
            <Text fw={600}>
              Final mark-to-market PnL: {session.final_total_pnl_usd >= 0 ? '+' : ''}${session.final_total_pnl_usd.toFixed(2)}
            </Text>
            {session.final_realized_pnl_usd !== null
            && session.final_unrealized_pnl_usd !== null
            && session.total_fees_usd !== null ? (
              <Text size="xs">
                Realized ${session.final_realized_pnl_usd.toFixed(2)} ·
                Unrealized ${session.final_unrealized_pnl_usd.toFixed(2)} ·
                Fees ${session.total_fees_usd.toFixed(2)}
              </Text>
            ) : (
              <Text size="xs">The engine did not provide the final realized/unrealized breakdown.</Text>
            )}
            <Text size="xs" mt={4}>
              This is a paper estimate at the final market marks. Open positions may change value or settle later.
            </Text>
          </Alert>
        )}
      </Stack>
    </Card>
  );
}
