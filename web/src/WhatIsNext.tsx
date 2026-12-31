import {useState} from 'react';
import {Collapsible} from '@astryxdesign/core/Collapsible';
import {VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {VisuallyHidden} from '@astryxdesign/core/VisuallyHidden';
import {freeAgents, nextPieces, noNewAgent, type AtRest} from './atRest.ts';
import type {Board} from './board.ts';
import {opened} from './opened.ts';

const KEY = 'agents next';

/** Under the Agents page's line: who is free and what to give them (#2576). It opens also when
 * everybody works; with no work that has nobody there is nothing to open. */
export function WhatIsNext({rest, state}: {rest: AtRest; state: Board['state']}) {
  const [isOpen, setOpen] = useState(opened.get(KEY) ?? false);
  if (!rest.nobody.n) return null;
  const free = freeAgents(rest, state.agents as Record<string, {since?: string}>, state.roles);
  const next = nextPieces(rest);
  const more = rest.nobody.n - next.length;
  const quota = noNewAgent(rest, !!free.length);
  const change = (open: boolean) => {
    opened.set(KEY, open);
    setOpen(open);
  };
  return (
    <Collapsible chevronPosition="start" isOpen={isOpen} onOpenChange={change} trigger={<Text>{free.length ? 'Who is free, and what is next' : 'What is next'}</Text>} style={{marginBlockStart: 6, maxWidth: 900}}>
      <VStack gap={1} style={{paddingBlockStart: 4, paddingInlineStart: 26}}>
        {free.map(a => (
          <Text key={a.id} display="block">
            <Text weight="semibold">{a.name}</Text>
            {`${a.lead ? `, under ${a.lead},` : ''} has rested${a.rested ? ` for ${a.rested}` : ''}.`}
          </Text>
        ))}
        <Text display="block" wordBreak="break-word">
          {next.length ? 'Next, with nobody: ' : 'None of it is in a repository of a lead that is up.'}
          {next.map((p, i) => (
            <span key={p.name}>
              {i > 0 && ', '}
              {p.url ? <Link href={p.url} target="_blank" hasUnderline>{p.name}<VisuallyHidden> (opens in new tab)</VisuallyHidden></Link> : p.name}
              {` \u201c${p.title}\u201d`}
            </span>
          ))}
          {!!next.length && (more > 0 ? `, and ${more} more.` : '.')}
        </Text>
        {quota && <Text display="block" color="secondary">{quota}</Text>}
      </VStack>
    </Collapsible>
  );
}
