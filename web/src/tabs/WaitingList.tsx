// The PRs behind one of Flow's numbers (#2126): the same array the number counts.
import {useLayoutEffect, useRef} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {List, ListItem} from '@astryxdesign/core/List';
import {Heading, Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {age} from '../board.ts';
import {matches} from '../findings.ts';
import {Page} from '../Page.tsx';
import {shortName} from '../panes.ts';
import {LISTS, type Flow, type ListKind, type Waiting} from '../rest.ts';
import {isSettled, useAsked} from '../useAsked.ts';
import type {TabProps} from './tab.ts';

const name = (agent: string) => <Text type="supporting" color="secondary" wordBreak="break-word">{agent}</Text>;

export function WaitingList({kind, project, filter, onFilter, token}: TabProps & {kind: ListKind; project: string}) {
  const {isMobile} = useAppShellMobile();
  const flow = useAsked<Flow>('/flow', token, 300_000);
  // The tab may be scrolled down to the number that was pressed.
  const top = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    // To the very top, over whatever scrolls: a bar above the page stays in sight.
    for (let el = top.current?.parentElement; el; el = el.parentElement) el.scrollTop = 0;
  }, [kind, project]);
  const {field, label, summary, none, who} = LISTS[kind];
  const found = flow?.[project];
  const rows = found?.[field];
  const shown = (rows ?? []).filter(w => matches(filter, project, `#${w.pr}`, w.title, w.author, w.reviewer, w.why));
  const why = !flow
    ? isSettled('/flow', token) ? 'The hub did not answer. It is asked again.' : 'Reading the log…'
    : !found ? `The log has no flow for ${project}.`
    : !rows ? 'This hub does not list these PRs yet. It does once it is updated.'
    : !rows.length ? none
    : !shown.length ? 'Nothing matches the filter.'
    : null;
  return (
    <div ref={top}>
      <Page title={label} summary={summary} filter={filter} onFilter={onFilter}>
        <VStack gap={3}>
          <Link href="#flow" hasUnderline style={{alignSelf: 'flex-start', ...(isMobile && {display: 'inline-flex', alignItems: 'center', minHeight: 44})}}>
            All projects
          </Link>
          <Heading level={2}>{project}</Heading>
          {why ? (
            <Text color="secondary">{why}</Text>
          ) : (
            <Card padding={2}>
              <List hasDividers>
                {shown.map(w => (
                  <Row key={w.pr} project={project} who={who} w={w} />
                ))}
              </List>
            </Card>
          )}
        </VStack>
      </Page>
    </div>
  );
}

/** One PR; the whole row opens it on GitHub. */
function Row({project, who, w}: {project: string; who: string; w: Waiting}) {
  const reviewer = w.reviewer ? `${who} ${shortName(w.reviewer)}` : w.why ? `no reviewer: ${w.why}` : null;
  const what = w.title ?? (w.author ? `by ${shortName(w.author)}` : null);
  return (
    <ListItem
      href={`https://github.com/${project}/pull/${w.pr}`}
      target="_blank"
      label={
        <Text type="code" wordBreak="break-word">
          {`${project}#${w.pr}`}
          <VisuallyHidden> (opens in new tab)</VisuallyHidden>
        </Text>
      }
      description={
        <VStack gap={0}>
          {what && <Text wordBreak="break-word">{what}</Text>}
          {name([`waiting ${age(w.age_s * 1000)}`, reviewer].filter(Boolean).join(' · '))}
        </VStack>
      }
      endContent={<Icon icon="externalLink" size="sm" color="secondary" />}
    />
  );
}
