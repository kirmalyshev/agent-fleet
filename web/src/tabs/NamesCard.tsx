// "What was done, by name" on the Stats tab (#2725): the newest three of each kind, the rest at a
// press. The words are in `names.ts`. Nothing of it is stored in the browser.
import {Card} from '@astryxdesign/core/Card';
import {useMediaQuery} from '@astryxdesign/core/hooks';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {useState, type CSSProperties, type ReactNode} from 'react';
import {ExtLink} from '../ExtLink.tsx';
import {lineOf, NEWEST, type Kind, type Line, type Names, type SentBack} from '../names.ts';
import {askError, isSettled, useAsked} from '../useAsked.ts';
import {BARE} from './chart.tsx';

const ONE_LINE: CSSProperties = {display: '-webkit-box', WebkitBoxOrient: 'vertical', WebkitLineClamp: 1, overflow: 'hidden', overflowWrap: 'anywhere', minWidth: 0};
const WHOLE: CSSProperties = {overflowWrap: 'anywhere', minWidth: 0};
const finger = (narrow: boolean): CSSProperties => (narrow ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : {});

/** Where a box or a small number above leads. */
export const idOf = (kind: string) => `did-${kind}`;
export function goTo(kind: string) {
  const node = document.getElementById(idOf(kind));
  node?.scrollIntoView({block: 'start'});
  node?.focus({preventScroll: true});
}

/** A press that opens something on this page, drawn as the links beside it. */
function Press({label, isOpen, onPress, narrow}: {label: string; isOpen: boolean; onPress: () => void; narrow: boolean}) {
  return (
    <Link type="supporting" color="secondary" hasUnderline href="#stats" aria-expanded={isOpen} style={finger(narrow)} onClick={event => (event.preventDefault(), onPress())}>{label}</Link>
  );
}

/** Each message that sent the change back, whole. */
function Why({path, token}: {path: string; token: string}) {
  const why = useAsked<SentBack>(path, token, 300_000);
  if (!why) return <Text type="supporting" color="secondary">{isSettled(path, token) ? `The hub says: ${askError(path, token) ?? 'no answer'}.` : 'Asking the hub …'}</Text>;
  if (!why.length) return <Text type="supporting" color="secondary">The log no longer says why.</Text>;
  return (
    <VStack gap={2}>
      {why.map((message, i) => (
        <div key={i} style={{borderInlineStart: '2px solid var(--color-border-emphasized)', paddingInlineStart: 12}}>
          <Text type="supporting" color="secondary">{`${message.by}, ${message.at.slice(0, 10)} ${message.at.slice(11, 16)}`}</Text>
          <div style={{...WHOLE, whiteSpace: 'pre-wrap'}}><Text>{message.text}</Text></div>
        </div>
      ))}
    </VStack>
  );
}

function Row({line, token, narrow}: {line: Line; token: string; narrow: boolean}) {
  const [isOpen, setOpen] = useState(false);
  const cut = isOpen ? WHOLE : ONE_LINE;
  const toggle = () => setOpen(!isOpen);
  // A cut text of its own unfolds where it stands; a name with an address is a link. Our own
  // button: the library's holds a short label, not a text that is cut at one line and then wraps.
  const unfold = (child: ReactNode) => (
    <button type="button" aria-expanded={isOpen} onClick={toggle} style={{...BARE, display: 'block', maxWidth: '100%', textAlign: 'start', cursor: 'pointer'}}><span style={{...cut, ...(isOpen && {display: 'block'})}}>{child}</span></button>
  );
  const name = line.href
    ? <div style={narrow ? WHOLE : cut}>{line.href.startsWith('#') ? <Link href={line.href} hasUnderline>{line.name}</Link> : <ExtLink href={line.href} rel="noreferrer">{line.name}</ExtLink>}</div>
    : line.said ? unfold(<Text>{line.name}</Text>) : <div style={WHOLE}><Text>{line.name}</Text></div>;
  return (
    <li>
      <VStack gap={0.5}>
        <div style={{display: 'flex', flexDirection: narrow ? 'column' : 'row', justifyContent: 'space-between', columnGap: 24, minWidth: 0}}>
          {name}
          <div style={narrow ? WHOLE : {flexShrink: 0}}>
            <Text type="supporting" color="secondary" hasTabularNumbers>{line.mark ? `${line.mark} · ${line.about}` : line.about}</Text>
          </div>
        </div>
        {line.said && unfold(<Text color="secondary">{line.said}</Text>)}
        {line.why && <HStack><Press label={isOpen ? 'Hide why' : 'Why it was sent back'} isOpen={isOpen} onPress={toggle} narrow={narrow} /></HStack>}
        {line.why && isOpen && <Why path={line.why} token={token} />}
      </VStack>
    </li>
  );
}

export function KindRows({kind, today, days, token, narrow}: {kind: Kind; today: string; days?: number; token: string; narrow: boolean}) {
  const [shown, setShown] = useState<'newest' | 'all' | 'marked'>('newest');
  const {ask} = kind;
  const path = `/did/names?${days ? `days=${days}&` : ''}list=${ask}`;
  const rest = useAsked<Names>(path, token, 300_000, !!ask && shown !== 'newest');
  const got = ask && rest?.lists[ask]?.rows.map(row => lineOf(ask, row, today, kind.marksFrom));
  const every = ask ? got : kind.lines;
  const lines = (shown === 'newest' ? null : shown === 'marked' ? every?.filter(line => line.mark) : every) ?? kind.lines.slice(0, NEWEST);
  // The hub gives the newest of a very long list alone.
  const cut = shown !== 'newest' && every && every.length < kind.n ? every.length : 0;
  const isWaiting = shown !== 'newest' && !every;
  const first = kind.first ?? 'newest';
  const fewer = `Show the ${first} only`;
  const toggle = (to: 'all' | 'marked') => setShown(shown === to ? 'newest' : to);
  return (
    <section id={idOf(kind.id)} tabIndex={-1} aria-label={kind.title}
      style={{display: 'grid', gridTemplateColumns: narrow ? 'minmax(0, 1fr)' : '230px minmax(0, 1fr)', gap: narrow ? 8 : '4px 32px', paddingBlock: 14, scrollMarginTop: 72, outline: 'none', ...(kind.isPart ? {paddingTop: 0} : {borderTop: '1px solid var(--color-border)'})}}>
      <div style={{textWrap: 'balance'}}><Text weight={kind.isPart ? 'normal' : 'bold'} color={kind.isPart ? 'secondary' : 'primary'}>{kind.title}</Text></div>
      <VStack gap={2}>
        <ul aria-label={kind.title} style={{display: 'grid', gridTemplateColumns: 'minmax(0, 1fr)', gap: narrow ? 12 : 6, margin: 0, padding: 0, listStyle: 'none'}}>
          {lines.map(line => <Row key={line.key} line={line} token={token} narrow={narrow} />)}
        </ul>
        {kind.n > NEWEST && (
          <HStack gap={5} wrap="wrap">
            <Press label={shown === 'all' ? fewer : kind.all} isOpen={shown === 'all'} onPress={() => toggle('all')} narrow={narrow} />
            {kind.marked && <Press label={shown === 'marked' ? fewer : kind.marked} isOpen={shown === 'marked'} onPress={() => toggle('marked')} narrow={narrow} />}
          </HStack>
        )}
        {cut > 0 && <Text type="supporting" color="secondary">{`Too many to list them all: these are of the ${first} ${cut.toLocaleString('en')}.`}</Text>}
        {isWaiting && <Text type="supporting" color="secondary">{isSettled(path, token) ? `The hub says: ${askError(path, token) ?? 'no answer'}. Asking again.` : 'Asking the hub …'}</Text>}
      </VStack>
    </section>
  );
}

/** `days`: absent for the whole log. */
export function NamesCard({kinds, today, days, token}: {kinds: Kind[]; today: string; days?: number; token: string}) {
  const narrow = useMediaQuery('(max-width: 640px)');
  if (!kinds.length) return null;
  return (
    <Card padding={narrow ? 4 : 6}>
      <VStack gap={3}>
        <Heading level={3} accessibilityLevel={2}>What was done, by name</Heading>
        <div>{kinds.map(kind => <KindRows key={`${kind.id} ${days}`} kind={kind} today={today} days={days} token={token} narrow={narrow} />)}</div>
        <Text type="supporting" color="secondary">Days and times are UTC.</Text>
      </VStack>
    </Card>
  );
}
