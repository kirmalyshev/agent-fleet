// What stands behind a host's Rings and Errors counts: the counts in words, then what failed.
import {useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ago, plural} from '../fleet.ts';
import {PlainWords} from '../PlainWords.tsx';
import {toDo, type hostRows} from '../rest.ts';

type Row = ReturnType<typeof hostRows>[number];

/** What each count means, for the counts that are not zero. */
function counted(h: Row, of: 'rings' | 'errors') {
  if (of === 'rings') {
    return [
      !!h.ringFailures && `${plural(h.ringFailures, 'doorbell')} of ${h.rings} did not go through: the typing failed, or the agent was not seen to start on it.`,
    ];
  }
  return [
    !!h.herdrErrors && `${plural(h.herdrErrors, 'call')} to herdr, which holds the agents’ panes, failed.`,
    !!h.spooled && `Spooled: ${plural(h.spooled, 'event')} could not reach the hub at once, so the host kept them to send later. That is not an error.`,
    !!h.writeFailures && `Unwritten: ${plural(h.writeFailures, 'event')} the hub refused, or the host could neither send nor keep.`,
  ];
}

/** `labels` are the tokens of one cell; a press on any opens the same list. */
export function Failures({host, of, labels}: {host: Row; of: 'rings' | 'errors'; labels: {label: string; isWrong?: boolean}[]}) {
  const [isOpen, setOpen] = useState(false);
  const kinds = of === 'rings' ? ['ring'] : ['herdr', 'write'];
  const list = host.recent.filter(e => kinds.includes(e.kind));
  const failed = of === 'rings' ? host.ringFailures : (host.herdrErrors ?? 0) + (host.writeFailures ?? 0);
  const title = `${of === 'rings' ? 'Rings' : 'Errors'} on ${host.key}`;
  const {isMobile} = useAppShellMobile();
  return (
    <>
      {labels.map(({label, isWrong}) => (
        // A tag that is a button: 44 px to tap on a phone.
        <Token key={label} size="sm" color={isWrong ? 'orange' : undefined} label={label} onClick={() => setOpen(true)} style={isMobile ? {height: 44} : undefined} />
      ))}
      {isOpen && (
        <Dialog isOpen onOpenChange={setOpen} width={560}>
          <Layout
            header={<DialogHeader title={title} subtitle={`Counted since the host started, ${host.up} ago.`} onOpenChange={setOpen} />}
            content={
              <LayoutContent>
                <VStack gap={3}>
                  {counted(host, of).map(line => line && <Text key={line} display="block">{line}</Text>)}
                  {list.map((e, i) => (
                    <VStack key={i} gap={0.5}>
                      <Text type="supporting" color="secondary">{`${ago(e.at)} ago · ${e.subject}`}</Text>
                      <Text display="block">{e.text}</Text>
                      <Text type="supporting" color="secondary" display="block">
                        {e.recovered_at ? `Tried again and ended well ${ago(e.recovered_at)} ago. ` : 'Not ended well since. '}
                        {toDo(e)}
                      </Text>
                    </VStack>
                  ))}
                  {!!failed && !list.length && (
                    <Text type="supporting" color="secondary" display="block">
                      <PlainWords text="This host reports only the counts, not what failed. Its log has each one: look for lines that start `agent-fleet host:`." />
                    </Text>
                  )}
                  {!!list.length && failed! > list.length && <Text type="supporting" color="secondary" display="block">An agent or command is listed once, at its latest failure; the list holds the last 10.</Text>}
                </VStack>
              </LayoutContent>
            }
          />
        </Dialog>
      )}
    </>
  );
}
