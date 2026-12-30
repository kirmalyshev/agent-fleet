import {useEffect, useRef} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {useState} from 'react';
import {Badge} from '@astryxdesign/core/Badge';
import {Banner} from '@astryxdesign/core/Banner';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import type {Board, Finding} from '../board.ts';
import {FindingWords} from '../FindingWords.tsx';
import {findingParts, findingsSummary, groupFindings, matches, findingKey, reportAddress} from '../findings.ts';
import {Page} from '../Page.tsx';
import {PlainWords} from '../PlainWords.tsx';
import {Subject} from './Subject.tsx';
import type {TabProps} from './tab.ts';

/** Behind one finding: what its kind's words say after the first sentence, then the program's own
 * text. Built once it is opened. */
function Details({rest, text}: {rest: string; text: string}) {
  const [isOpen, setOpen] = useState(false);
  return (
    <Collapsible isOpen={isOpen} onOpenChange={setOpen} trigger={<Text type="supporting" color="secondary">Details</Text>}>
      {isOpen && (
        <VStack gap={1}>
          {rest && (
            <Text display="block">
              <PlainWords text={rest} />
            </Text>
          )}
          <Text display="block" textWrap="wrap" wordBreak="break-word" color="secondary">
            {text}
          </Text>
        </VStack>
      )}
    </Collapsible>
  );
}

/** Kinds a person closed: they stay closed across refreshes and tab changes. */
const closed = new Set<string>();

function Kind({kind, rows, state}: {kind: string; rows: Finding[]; state: Board['state']}) {
  const [isOpen, setOpen] = useState(!closed.has(kind));
  const {line, rest} = findingParts(kind);
  const onOpenChange = (open: boolean) => {
    if (open) closed.delete(kind);
    else closed.add(kind);
    setOpen(open);
  };
  return (
    <Collapsible
      chevronPosition="start"
      isOpen={isOpen}
      onOpenChange={onOpenChange}
      trigger={
        <HStack gap={2} vAlign="center">
          <Heading level={2}>{kind}</Heading>
          <Badge label={rows.length} variant="neutral" />
        </HStack>
      }>
      <VStack gap={2} paddingBlockStart={1}>
        <Text>
          <PlainWords text={line} />
        </Text>
        <List density="compact" edge="flush" hasDividers>
          {rows.map((row, index) => (
            <ListItem
              key={`${row.subject} ${index}`}
              align="first-line"
              startContent={<StatusDot variant="neutral" label={kind} />}
              label={<Subject subject={row.subject} state={state} />}
              description={<Details rest={rest} text={row.detail} />}
            />
          ))}
        </List>
      </VStack>
    </Collapsible>
  );
}

export function Findings({title, board, filter, onFilter, card}: TabProps) {
  // #findings/<kind subject>: that finding, marked and in view, once per visit of its address.
  const asked = card;
  const marked = useRef<HTMLDivElement>(null);
  useEffect(() => marked.current?.scrollIntoView({block: 'nearest'}), [asked]);
  const shown = board.findings.filter(f => matches(filter, f.kind, f.subject, f.detail));
  const {you, kinds} = groupFindings(shown);
  return (
    <Page title={title} summary={findingsSummary(board.findings)} filter={filter} onFilter={onFilter}>
      {!board.findings.length ? (
        <EmptyState
          headingLevel={2}
          title="Nothing needs a look"
          description="Stale, hung or heavy agents, duplicate work, forgotten worktrees, unpushed commits and orphans show up here."
        />
      ) : !shown.length ? (
        <EmptyState headingLevel={2} title="Nothing matches the filter" description="Clear the filter to see everything." />
      ) : (
        <VStack gap={6}>
          {you.map((finding, index) => (
            <div key={`${finding.kind} ${finding.subject} ${index}`} data-row="" {...(findingKey(finding) === asked && {ref: marked, 'data-marked': '', style: {outline: '2px solid var(--color-text-primary)', borderRadius: 'var(--radius-container)'}})}>
              <Banner
                status="error"
                title={finding.detail}
                description={<FindingWords finding={finding} state={board.state} />}
                endContent={finding.kind === 'bug' ? <Button label="Report it" variant="secondary" size="sm" href={reportAddress(finding.detail)} target="_blank" rel="noreferrer" /> : undefined}
              />
            </div>
          ))}
          <VStack gap={5}>
            {kinds.map(([kind, rows]) => (
              <Kind key={kind} kind={kind} rows={rows} state={board.state} />
            ))}
          </VStack>
        </VStack>
      )}
    </Page>
  );
}
