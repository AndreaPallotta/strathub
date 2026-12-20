import { Alert, Button, Card, Stack, Text, TextInput } from '@mantine/core';
import { notifications } from '@mantine/notifications';
import { IconBrandDiscord, IconBrandSlack, IconSend } from '@tabler/icons-react';
import { useState } from 'react';
import { sendTestWebhook } from '../../api/engine';

export function WebhookSettingsPanel() {
  const [slackUrl, setSlackUrl] = useState('');
  const [discordUrl, setDiscordUrl] = useState('');
  const [testing, setTesting] = useState<'slack' | 'discord' | null>(null);

  const handleTestWebhook = async (platform: 'slack' | 'discord', url: string) => {
    const label = platform === 'slack' ? 'Slack' : 'Discord';
    setTesting(platform);
    try {
      await sendTestWebhook(url.trim(), platform);
      notifications.show({
        title: `${label} test sent`,
        message: 'The engine accepted the test notification.',
        color: 'green',
      });
    } catch (err) {
      notifications.show({
        title: `${label} test failed`,
        message: String(err),
        color: 'red',
      });
    } finally {
      setTesting(null);
    }
  };

  return (
    <Card withBorder radius="md" p="md">
      <Stack gap="md">
        <div>
          <Text fw={600} size="md">Webhook test</Text>
          <Text size="sm" c="dimmed">
            Send a one-time test message to check a Slack or Discord webhook.
          </Text>
        </div>

        <Alert color="blue" variant="light">
          These URLs are used only for the test request and are not saved. Event alerts are not configured from this dashboard.
        </Alert>

        <TextInput
          label="Slack incoming webhook URL"
          placeholder="https://hooks.slack.com/services/..."
          value={slackUrl}
          onChange={(event) => setSlackUrl(event.currentTarget.value)}
          rightSection={
            <Button
              size="xs"
              variant="light"
              color="pink"
              aria-label="Send Slack test"
              onClick={() => void handleTestWebhook('slack', slackUrl)}
              disabled={!slackUrl.trim() || testing !== null}
              loading={testing === 'slack'}
            >
              <IconSend size={14} />
            </Button>
          }
          leftSection={<IconBrandSlack size={16} color="#e01e5a" />}
        />

        <TextInput
          label="Discord webhook URL"
          placeholder="https://discord.com/api/webhooks/..."
          value={discordUrl}
          onChange={(event) => setDiscordUrl(event.currentTarget.value)}
          rightSection={
            <Button
              size="xs"
              variant="light"
              color="indigo"
              aria-label="Send Discord test"
              onClick={() => void handleTestWebhook('discord', discordUrl)}
              disabled={!discordUrl.trim() || testing !== null}
              loading={testing === 'discord'}
            >
              <IconSend size={14} />
            </Button>
          }
          leftSection={<IconBrandDiscord size={16} color="#5865f2" />}
        />
      </Stack>
    </Card>
  );
}
