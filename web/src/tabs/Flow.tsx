import {useEffect, useRef} from 'react';
import {matches} from '../findings.ts';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {VStack} from '@astryxdesign/core/Layout';
import {Heading, Text} from '@astryxdesign/core/Text';
import {age} from '../board.ts';
import {ExtLink} from '../ExtLink.tsx';
import type {Did} from '../did.ts';
import {Page} from '../Page.tsx';
import {flowFacts, LISTS, type Flow, type ListKind} from '../rest.ts';
import {isSettled, useAsked} from '../useAsked.ts';
import {DidCard} from './DidCard.tsx';
import {Facts} from './Facts.tsx';
import type {TabProps} from './tab.ts';
import {WaitingList} from './WaitingList.tsx';
import {Dim, Plain, Sheet, type Column} from './Sheet.tsx';

type Row = Flow[string]['waiting'][number] & {key: string};

const columns = (project: string, isMobile: boolean): Column<Row>[] => [
  {
    key: 'pr', header: 'PR', width: 90, phoneWidth: 90,
    cell: w => (
      <ExtLink href={`https://github.com/${project}/pull/${w.pr}`} hasUnderline style={isMobile ? {display: 'inline-flex', alignItems: 'center', minHeight: 44, minWidth: 44} : undefined}>
        {`#${w.pr}`}
      </ExtLink>
    ),
  },
  {key: 'state', header: 'State', width: 120, cell: w => <Plain>{w.state}</Plain>},
  {key: 'waiting', header: 'Waiting', width: 90, phoneWidth: 90, isFirstOnPhone: true, end: true, cell: w => <Plain>{age(w.age_s * 1000)}</Plain>},
  {key: 'why', header: 'Why no reviewer', width: 260, phoneWidth: 180, isFirstOnPhone: true, cell: w => <Dim>{w.why ?? ''}</Dim>},
];

/** `#flow/<list>/<owner/repo>` is one number's PRs; anything else is the tab. */
export function FlowTab(props: TabProps) {
  const [kind, ...project] = (props.card ?? '').split('/');
  // Back from a list, the number it was opened by has the focus again, and so is in view.
  const last = useRef<string | null>(null);
  useEffect(() => {
    if (props.card === null && last.current) document.querySelector<HTMLElement>(`a[href="#flow/${last.current}"]`)?.focus();
    last.current = props.card;
  }, [props.card]);
  return Object.hasOwn(LISTS, kind) ? <WaitingList {...props} kind={kind as ListKind} project={project.join('/')} /> : <Overview {...props} />;
}

function Overview({title, filter, onFilter, token}: TabProps) {
  const {isMobile} = useAppShellMobile();
  const flow = useAsked<Flow>('/flow', token, 300_000);
  // A hub from before has no `/did`: then there is no card.
  const did = useAsked<Did>('/did', token, 300_000);
  // The list waits for the card above it, which would push it down under a reader.
  const isReading = !flow || !isSettled('/did', token);
  const projects = Object.entries(flow ?? {}).filter(([name]) => matches(filter, name));
  return (
    <Page title={title} summary="For each project: how long a ready change takes to merge, and what waits for a review." filter={filter} onFilter={onFilter}>
      <VStack gap={6}>
        {did && <DidCard did={did} />}
        {isReading ? (
          <Text color="secondary">Reading the log…</Text>
        ) : !projects.length ? (
          <EmptyState headingLevel={2} title={filter.trim() ? 'Nothing matches the filter' : 'No flow in the log yet'} description={filter.trim() ? 'Clear the filter to see everything.' : 'A project appears here once a change of it is ready.'} />
        ) : (
          projects.map(([name, f]) => (
            <VStack key={name} gap={3}>
              <Heading level={2}>{name}</Heading>
              <Facts facts={flowFacts(name, f)} />
              <Sheet rows={f.waiting.map(w => ({...w, key: `${w.pr}`}))} columns={columns(name, isMobile)} filter="" empty={['No PR waits for a review', 'A READY PR is listed here until its review posts, oldest first.']} />
            </VStack>
          ))
        )}
      </VStack>
    </Page>
  );
}
