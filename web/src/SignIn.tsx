import {useEffect, useState, type FormEvent} from 'react';
import {AppShell} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Center} from '@astryxdesign/core/Center';
import {Code, CodeBlock} from '@astryxdesign/core/CodeBlock';
import {VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {TextInput} from '@astryxdesign/core/TextInput';
import {ExtLink} from './ExtLink.tsx';

/** Why a one-time link did not sign in: used or old, the page's address refused, made for another user, or no answer from the hub. */
export type LinkFailure = 'dead' | 'refused' | 'other-user' | 'unanswered';

const NEW_TOKEN = 'https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#a-new-token-for-the-hub';

const LOOPBACK = /^(localhost|127(\.\d+){3}|\[::1\])$/;

/** The fleet's name, asked for only at a loopback address. The hub checks the connection too. */
function useFleetName() {
  const [name, setName] = useState<string | null>(null);
  useEffect(() => {
    if (!LOOPBACK.test(location.hostname)) return;
    fetch('/ui/fleet')
      .then(reply => (reply.ok ? reply.json() : null))
      .then(answer => setName(answer?.name ?? null))
      .catch(() => {});
  }, []);
  return name;
}

export function SignIn({isRefused, linkFailure, onSignIn}: {isRefused: boolean; linkFailure: LinkFailure | null; onSignIn: (token: string) => void}) {
  const [draft, setDraft] = useState('');
  const name = useFleetName();
  const command = name && name !== 'default' ? `agent-fleet --instance ${name} ui` : 'agent-fleet ui';
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (draft.trim()) onSignIn(draft.trim());
  };
  return (
    <AppShell variant="wash" mobileNav={false}>
      <Center axis="both" height="100%" padding={4}>
        <Card padding={6} maxWidth={480}>
          <VStack gap={4}>
            <Heading level={1}>agent-fleet</Heading>
            {linkFailure === 'dead' && (
              <Banner
                status="warning"
                title="This link was used already or is older than 10 minutes."
                description={
                  <>
                    If you did not open it yourself, somebody else on this computer may be signed in. Then change the hub’s token:{' '}
                    <ExtLink href={NEW_TOKEN}>A new token for the hub</ExtLink>
                  </>
                }
              />
            )}
            {linkFailure === 'unanswered' && (
              <Banner status="warning" title="The hub did not answer." description="Is the fleet running? Then ask for a new link: this one may be used up." />
            )}
            {linkFailure === 'other-user' && (
              <Banner status="error" title="This link was made for another user of this computer." description="If it should be yours, agent-fleet ui --link prints a link without this limit. Or paste the hub token below." />
            )}
            {linkFailure === 'refused' && (
              <Banner
                status="error"
                title="The address the browser uses is not the one the hub sees."
                description="A proxy in between changes it. Open the link at the hub’s own address, or have the proxy pass the Host header on unchanged."
              />
            )}
            <Text as="p">Run this on the computer where the fleet runs:</Text>
            <CodeBlock code={command} width="100%" isWrapped />
            {!name && (
              <Text as="p" color="secondary">
                A fleet with a name of its own: <Code>agent-fleet --instance &lt;name&gt; ui</Code>
              </Text>
            )}
            <Text as="p">Or ask your agent: “open the fleet board for me”.</Text>
            <VStack as="form" gap={2} onSubmit={submit}>
              <TextInput
                label="Hub token"
                type="password"
                autoComplete="off"
                size="sm"
                width="100%"
                value={draft}
                onChange={setDraft}
                status={isRefused ? {type: 'error', message: 'The hub refused this token.'} : undefined}
              />
              <Button type="submit" variant="secondary" size="sm" label="Open the board" />
              <Text as="p" type="supporting" color="secondary" wordBreak="break-word">
                The token is in <Code>~/Library/Application Support/agent-fleet/token</Code> on macOS and{' '}
                <Code>~/.local/share/agent-fleet/token</Code> on Linux.
              </Text>
            </VStack>
          </VStack>
        </Card>
      </Center>
    </AppShell>
  );
}
