import { Button, Group, MultiSelect, Paper, Text } from '@mantine/core';
import { useMemo } from 'react';
import { useEngineStore } from '../../state/engineStore';
import { usePresentationFilters } from '../../state/presentationFilters';

const LEAGUES = [
  { group: 'Football', items: [{ value: 'nfl', label: 'NFL' }, { value: 'ncaa_football', label: 'NCAA football' }] },
  { group: 'Basketball', items: [{ value: 'nba', label: 'NBA' }, { value: 'ncaa_basketball', label: 'NCAA men’s basketball' }, { value: 'ncaa_womens_basketball', label: 'NCAA women’s basketball' }] },
  { group: 'Baseball', items: [{ value: 'ncaa_baseball', label: 'NCAA baseball' }] },
  { group: 'Hockey', items: [{ value: 'nhl', label: 'NHL' }, { value: 'ncaa_hockey', label: 'NCAA men’s hockey' }] },
  { group: 'Soccer', items: [{ value: 'mls', label: 'MLS' }, { value: 'ncaa_soccer', label: 'NCAA men’s soccer' }] },
  { value: 'unclassified', label: 'Unclassified' },
];

export function PresentationFilters() {
  const strategies = useEngineStore((state) => state.strategies);
  const strategyIds = usePresentationFilters((state) => state.strategyIds);
  const leagues = usePresentationFilters((state) => state.leagues);
  const setStrategyIds = usePresentationFilters((state) => state.setStrategyIds);
  const setLeagues = usePresentationFilters((state) => state.setLeagues);
  const clear = usePresentationFilters((state) => state.clear);
  const strategyOptions = useMemo(
    () => strategies.map((strategy) => ({ value: strategy.id, label: strategy.name })),
    [strategies],
  );

  return (
    <Paper withBorder radius="md" p="sm">
      <Group align="end" wrap="wrap" gap="sm">
        <Text size="sm" fw={600} mr="xs">View filters</Text>
        <MultiSelect
          size="xs"
          label="Strategies"
          placeholder="All strategies"
          data={strategyOptions}
          value={strategyIds}
          onChange={setStrategyIds}
          searchable
          clearable
          hidePickedOptions
          style={{ flex: '1 1 240px' }}
        />
        <MultiSelect
          size="xs"
          label="Leagues"
          placeholder="All leagues"
          data={LEAGUES}
          value={leagues}
          onChange={setLeagues}
          clearable
          hidePickedOptions
          style={{ flex: '1 1 200px' }}
        />
        {(strategyIds.length > 0 || leagues.length > 0) && (
          <Button size="xs" variant="subtle" color="gray" onClick={clear}>Clear filters</Button>
        )}
        <Text size="xs" c="dimmed" w="100%">Filters are saved in this browser and affect strategy, game, contract, candidate, and PnL views.</Text>
      </Group>
    </Paper>
  );
}
