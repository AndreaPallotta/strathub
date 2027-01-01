import { Badge, Paper, SimpleGrid, Stack, Text, Title } from '@mantine/core';
import { leagueLabel } from '../filters/leagues';
import type { PaperReport } from './paperReports';

type Report = Extract<PaperReport, { kind: 'ncaa-cohort' }>;
const label = (value: string) => value.replaceAll('_', ' ');
const money = new Intl.NumberFormat(undefined, { style: 'currency', currency: 'USD' });
const localDate = (value: number) => new Date(value).toLocaleString(undefined, {
  dateStyle: 'medium', timeStyle: 'short',
});

export function NcaaCohortReport({ report }: { report: Report }) {
  return (
    <Stack gap="md">
      <Paper withBorder p="md" radius="md">
        <Stack gap="xs">
          <Title order={3}>NCAA settlement evidence</Title>
          <Text size="sm" c="dimmed">
            Verified {report.verifiedRuns} {report.verifiedRuns === 1 ? 'replay' : 'replays'} · {report.leagues.length - report.missing.length} of {report.leagues.length} NCAA leagues have a qualifying settlement.
          </Text>
          <Text size="xs" c="dimmed">A game qualifies when one uninterrupted run records both the fill and settlement of an open paper position, with market data available and no processing errors.</Text>
        </Stack>
      </Paper>
      {!report.leagues.length ? <Text c="dimmed">No NCAA league observations were included.</Text> : report.leagues.map((league) => (
        <Paper key={league.league} withBorder p="md" radius="md">
          <Stack gap="sm">
            <div>
              <Badge color={league.qualified ? 'teal' : 'yellow'} variant="light">
                {league.qualified ? 'Qualified' : league.runs.length ? 'Incomplete evidence' : 'No observations'}
              </Badge>
              <Title order={4} mt="xs">{leagueLabel(league.league)}</Title>
            </div>
            {!league.runs.length ? <Text size="sm" c="dimmed">No runs observed for this league.</Text> : (
              <SimpleGrid cols={{ base: 1, sm: 2, xl: 3 }}>
                {league.runs.map((run) => (
                  <Paper key={`${run.runId}/${run.startedAt}`} p="sm" withBorder>
                    <Stack gap={4}>
                      <Text size="sm" fw={600}>{localDate(run.startedAt)}</Text>
                      <Text size="xs" c="dimmed" style={{ overflowWrap: 'anywhere' }}>Run {run.runId}</Text>
                      <Text size="sm">{label(run.result)}</Text>
                      <Text size="xs" c="dimmed">Session {label(run.sessionStatus)} · recording {label(run.recordingCoverage)} · market data {label(run.marketDataCoverage)}</Text>
                      {run.processingError && <Text size="xs" c="red">Processing error recorded</Text>}
                      {run.later && (run.later.traded > 0 || run.later.excluded > 0) && (
                        <Paper p="xs" mt="xs" bg="var(--mantine-color-gray-light)">
                          <Text size="xs" fw={600}>Later public results · checked {new Date(run.later.checkedAt).toLocaleString()}</Text>
                          <Text size="xs">{run.later.traded} traded games · {run.later.open} open at stop · {run.later.unresolved} unresolved · {run.later.excluded} ambiguous excluded</Text>
                          <Text size="xs">Estimated if held · {run.later.net === null ? 'unavailable' : money.format(run.later.net)}</Text>
                          <Text size="xs" c="dimmed">Only settlements recorded during the run count toward qualification.</Text>
                        </Paper>
                      )}
                    </Stack>
                  </Paper>
                ))}
              </SimpleGrid>
            )}
          </Stack>
        </Paper>
      ))}
    </Stack>
  );
}
