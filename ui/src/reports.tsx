import { createRoot } from 'react-dom/client';
import { Badge, Container, Group, MantineProvider, Text } from '@mantine/core';
import '@mantine/core/styles.css';
import { RunAnalyticsPanel } from './components/analytics/RunAnalyticsPanel';

createRoot(document.getElementById('root')!).render(
  <MantineProvider forceColorScheme="dark" theme={{ defaultRadius: 'md' }}
    cssVariablesResolver={(theme) => ({
      variables: {}, light: {}, dark: { '--mantine-color-dimmed': theme.colors.dark[1] },
    })}>
    <Container size="xl" py="xl" component="main">
      <Group gap="sm" mb="lg">
        <Text fw={700} size="lg">StratHub</Text>
        <Badge variant="light" color="teal">Offline</Badge>
      </Group>
      <RunAnalyticsPanel />
    </Container>
  </MantineProvider>
);
