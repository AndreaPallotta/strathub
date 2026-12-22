import { useEffect, useState } from 'react';
import { Alert, Badge, Card, Group, Progress, Stack, Text } from '@mantine/core';
import { API_BASE_URL } from '../../config';
import { useEngineStore } from '../../state/engineStore';

type ExitSample = {
  timestamp_ms: number;
  full_close_pnl_usd: number | null;
  mark_to_market_pnl_usd: number;
  closeable_contracts: number;
  unclosed_contracts: number;
  proceeds_usd: number;
  exit_fees_usd: number;
};

type ShadowExitResponse = {
  latest: ExitSample;
  five_minutes_ago: ExitSample | null;
};

function formatPnl(value: number): string {
  return `${value >= 0 ? '+' : ''}$${value.toFixed(2)}`;
}

function formatSampleTime(timestamp: number): string {
  return new Date(timestamp).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', second: '2-digit' });
}

function ExitEstimate({ title, sample }: { title: string; sample: ExitSample | null }) {
  if (!sample) return <Text size="xs" c="dimmed">{title}: no estimate yet.</Text>;
  return (
    <Stack gap={2}>
      <Text size="sm" fw={500}>{title} <Text span size="xs" c="dimmed">as of {formatSampleTime(sample.timestamp_ms)}</Text></Text>
      {sample.full_close_pnl_usd !== null ? (
        <Text size="sm">Estimated PnL if fully closed: {formatPnl(sample.full_close_pnl_usd)}</Text>
      ) : (
        <Text size="xs" c="dimmed">
          Full-close PnL unavailable: {sample.closeable_contracts.toLocaleString(undefined, { maximumFractionDigits: 4 })} contracts closeable, {sample.unclosed_contracts.toLocaleString(undefined, { maximumFractionDigits: 4 })} unclosed
          {sample.proceeds_usd > 0 ? ` · $${sample.proceeds_usd.toFixed(2)} proceeds` : ''}
          {sample.exit_fees_usd > 0 ? ` · $${sample.exit_fees_usd.toFixed(2)} estimated exit fees` : ''}
        </Text>
      )}
    </Stack>
  );
}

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
  const [exitEstimates, setExitEstimates] = useState<ShadowExitResponse | null>(null);
  const [exitEstimateUnavailable, setExitEstimateUnavailable] = useState(false);

  useEffect(() => {
    if (session?.status !== 'running') return;
    const timer = window.setInterval(() => setNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [session?.status]);

  useEffect(() => {
    if (!session) {
      setExitEstimates(null);
      setExitEstimateUnavailable(false);
      return;
    }

    let cancelled = false;
    let timer: number | undefined;
    const controller = new AbortController();
    setExitEstimates(null);
    setExitEstimateUnavailable(false);

    const poll = async () => {
      try {
        const response = await fetch(`${API_BASE_URL}/shadow-exits`, { signal: controller.signal });
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        const payload = await response.json() as ShadowExitResponse | null;
        if (!cancelled) {
          setExitEstimates(payload?.latest ? payload : null);
          setExitEstimateUnavailable(false);
        }
      } catch {
        if (!cancelled && !controller.signal.aborted) setExitEstimateUnavailable(true);
      }
      if (!cancelled && session.status === 'running') {
        timer = window.setTimeout(poll, 7_000);
      }
    };

    void poll();
    return () => {
      cancelled = true;
      controller.abort();
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [session?.status, session?.started_at_ms]);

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
        {session.status === 'running' && session.activity && (
          <Text size="sm">{session.activity}</Text>
        )}
        {session.status === 'running' && session.restart_warmup && (
          <Alert color="yellow">Paper routing is waiting for fresh order books from both venues after restart.</Alert>
        )}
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
        <Stack gap={4} mt="xs">
          <Text size="sm" fw={600}>Simulated close estimate</Text>
          <Text size="xs" c="dimmed">Read-only estimate using available market depth and estimated exit fees. Positions are unchanged.</Text>
          {exitEstimates ? (
            <>
              <ExitEstimate title={session.status === 'running' ? 'Close now' : 'Close at session end'} sample={exitEstimates.latest} />
              <ExitEstimate title="About 5 minutes earlier" sample={exitEstimates.five_minutes_ago} />
            </>
          ) : (
            <Text size="xs" c="dimmed">
              {exitEstimateUnavailable
                ? 'Close estimates are unavailable from this engine version or while its market data is incomplete.'
                : session.status === 'running'
                  ? 'Waiting for a close estimate…'
                  : 'No close estimate is available for this session.'}
            </Text>
          )}
        </Stack>
      </Stack>
    </Card>
  );
}
