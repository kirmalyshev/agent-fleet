import {useState, type FormEvent} from 'react';
import {AppShell} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Center} from '@astryxdesign/core/Center';
import {Code} from '@astryxdesign/core/CodeBlock';
import {VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';

export function SignIn({isRefused, onSignIn}: {isRefused: boolean; onSignIn: (token: string) => void}) {
  const [draft, setDraft] = useState('');
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (draft.trim()) onSignIn(draft.trim());
  };
  return (
    <AppShell variant="wash" mobileNav={false}>
      <Center axis="both" height="100%" padding={4}>
        <Card padding={6} maxWidth={480}>
          <VStack as="form" gap={4} onSubmit={submit}>
            <Heading level={1}>agent-fleet</Heading>
            <Text as="p">
              Run <Code>agent-fleet ui</Code> to open this board signed in, or paste the hub’s token. It stays in this browser.
            </Text>
            <Text as="p" color="secondary" wordBreak="break-word">
              The token is in <Code>~/Library/Application Support/agent-fleet/token</Code> on macOS and{' '}
              <Code>~/.local/share/agent-fleet/token</Code> on Linux.
            </Text>
            <TextInput
              label="Hub token"
              type="password"
              autoComplete="off"
              hasAutoFocus
              width="100%"
              value={draft}
              onChange={setDraft}
              status={isRefused ? {type: 'error', message: 'The hub refused this token.'} : undefined}
            />
            <Button type="submit" variant="primary" label="Open the board" />
          </VStack>
        </Card>
      </Center>
    </AppShell>
  );
}
