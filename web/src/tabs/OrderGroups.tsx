// What a goal of "In order" has open, in groups (#3299), and what the fleet waits for outside
// itself. The words are made in orderWords.ts, the groups by the hub.
import {useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Icon} from '@astryxdesign/core/Icon';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {ChevronDown, ChevronRight} from 'lucide-react';
import {AgentLink} from '../agentLink.tsx';
import type {OrderedGoal, Wait, SameWaits} from '../goals.ts';
import {plural, short} from '../goalsView.ts';
import {cardOf, setCard, wordsPlace} from '../inboxStore.ts';
import {sinceDay} from '../needs.ts';
import {ending, endings, outsideSum, ownLines, thingHead, workLines, type Lines} from '../orderWords.ts';
import {SayTo} from '../SayTo.tsx';
import {taskAddress} from '../taskView.ts';
import {TALL} from './goalParts.tsx';

export const LINE = '1px solid var(--color-border)';
/** What a press puts in the field; the person may change it before Send. */
const WORDS = {happened: 'It has happened: go on.', without: 'Go on without it.', noDay: 'No day is set to look again. Please set one.'};

type Sent = {token: string; skew: number; now: number};
const Grey = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" wordBreak="break-word">{children}</Text>;

/** A whole line that opens what is under it. Our own button: the library's holds a short label, not a
 *  goal's name that wraps with its number. */
export function Folder({isOpen, onToggle, isEnd, children}: {isOpen: boolean; onToggle: () => void; /** The arrow is at the line's end. */ isEnd?: boolean; children: ReactNode}) {
  const {isMobile} = useAppShellMobile();
  const arrow = <span style={{flexShrink: 0, paddingBlockStart: 2}}><Icon icon={isOpen ? ChevronDown : ChevronRight} size="sm" color="secondary" /></span>;
  return (
    <button type="button" aria-expanded={isOpen} onClick={onToggle} style={{appearance: 'none', border: 0, background: 'none', color: 'inherit', font: 'inherit', textAlign: 'start', cursor: 'pointer', display: 'flex', alignItems: 'center', gap: 10, width: '100%', padding: isEnd ? '8px 0' : 0, minHeight: isMobile ? 44 : undefined}}>
      {!isEnd && arrow}
      <span style={{flex: 1, minWidth: 0}}>{children}</span>
      {isEnd && arrow}
    </button>
  );
}

export const Group = ({title, n, children}: {title: string; n: number; children: ReactNode}) => (
  <section aria-label={title}>
    <div style={{display: 'flex', gap: 8, alignItems: 'baseline', paddingBlockEnd: 6}}>
      <Text as="h3" weight="semibold">{title}</Text>
      <Grey>{n}</Grey>
    </div>
    {children}
  </section>
);

/** Two things on a line, under each other on a phone. */
function Ends({start, end, style}: {start: ReactNode; end?: ReactNode; style?: object}) {
  const {isMobile} = useAppShellMobile();
  return (
    <div style={{display: 'flex', flexDirection: isMobile ? 'column' : 'row', gap: isMobile ? 0 : 16, justifyContent: 'space-between', alignItems: isMobile ? 'stretch' : 'baseline', ...style}}>
      <div style={{minWidth: 0}}>{start}</div>
      {end && <div style={{minWidth: 0, maxWidth: isMobile ? undefined : '50%', textAlign: isMobile ? 'start' : 'end'}}><Grey>{end}</Grey></div>}
    </div>
  );
}

function TaskLink({id, title}: {id: string; title: string}) {
  const {isMobile} = useAppShellMobile();
  return <Link href={taskAddress(id)} color="primary" style={isMobile ? TALL : undefined}><Text wordBreak="break-word">{title}</Text></Link>;
}

const Rows = ({rows, isUnder}: {rows: Lines['rows']; isUnder?: boolean}) => rows.map(t => <Ends key={t.id} start={<TaskLink {...t} />} end={t.says} style={{borderBlockStart: LINE, paddingBlock: 8, paddingInlineStart: isUnder ? 20 : 0}} />);

function Counted({line}: {line: Lines}) {
  const [isOpen, setOpen] = useState(false);
  if (line.note)
    return (
      <>
        <div style={{paddingBlockEnd: 6}}>
          {line.note.agent && <AgentLink agent={line.note.agent} name={short(line.note.agent)} type="supporting" color="secondary" />}
          <Grey>{` ${line.note.says}`}</Grey>
        </div>
        <Rows rows={line.rows} />
      </>
    );
  if (line.rows.length === 1) return <Rows rows={line.rows} />;
  return (
    <>
      <div style={{borderBlockStart: LINE}}>
        <Folder isEnd isOpen={isOpen} onToggle={() => setOpen(!isOpen)}>
          <Text wordBreak="break-word"><b>{line.rows.length}</b>{` ${line.says}`}</Text>
        </Folder>
      </div>
      {isOpen && <Rows rows={line.rows} isUnder />}
    </>
  );
}

/** One task's wait: how it ends, and the field that says something about it. */
function Ending({kind, task, hasButtons, ...sent}: Sent & {kind: SameWaits['kind']; task: Wait; hasButtons: boolean}) {
  const {isMobile} = useAppShellMobile();
  const [isSaying, setSaying] = useState(false);
  const {says, isLost} = ending(kind, task, sent.now);
  const say = (words: string) => {
    const place = wordsPlace('say', 'task', task.id);
    const was = cardOf(place)?.draft?.trim();
    // Words the person typed before are kept.
    if (!was || Object.values(WORDS).includes(was)) setCard(place, {draft: words, at: Date.now()});
    setSaying(true);
  };
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  return (
    <>
      <div>
        {isLost && (
          <Link href="#goals/order" type="supporting" color="secondary" hasUnderline style={isMobile ? TALL : undefined} onClick={event => (event.preventDefault(), say(WORDS.noDay))}>No day is set to look again.</Link>
        )}
        {says && <Grey>{`${isLost ? ' ' : ''}${says}`}</Grey>}
      </div>
      {hasButtons && <Text display="block">Has it come, or is it not needed? Say so:</Text>}
      {hasButtons && !isSaying && (
        <div style={{display: 'flex', gap: 8, flexWrap: 'wrap', paddingBlockStart: 4}}>
          <Button size={size} variant="secondary" label="It has happened…" onClick={() => say(WORDS.happened)} />
          <Button size={size} variant="secondary" label="Go on without it…" onClick={() => say(WORDS.without)} />
        </div>
      )}
      {isSaying && <div style={{paddingBlockStart: 6}}><SayTo about={{task: task.id}} token={sent.token} skew={sent.skew} label="Your words" isOpenedHere /></div>}
    </>
  );
}

const Thing = ({of, end, children}: {of: SameWaits; end: string; children: ReactNode}) => (
  <div style={{borderBlockStart: LINE, paddingBlock: 10, display: 'flex', flexDirection: 'column', gap: 3}}>
    <Ends start={<Text weight="semibold" wordBreak="break-word">{thingHead(of)}</Text>} end={end} />
    {children}
  </div>
);
const sinceOf = (w: SameWaits, now: number) => (w.tasks[0]?.since ? sinceDay(w.tasks[0].since, now) : '');

/** Everything the fleet waits for outside itself, over all goals: folded until asked for. */
export function Outside({outside, ...sent}: Sent & {outside: SameWaits[]}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  if (!outside.length) return null;
  return (
    <div>
      <Folder isOpen={isOpen} onToggle={() => setOpen(!isOpen)}>
        <Text wordBreak="break-word"><b>Waits outside the fleet:</b>{` ${outsideSum(outside)}`}</Text>
      </Folder>
      {isOpen && (
        <div style={{paddingInlineStart: isMobile ? 0 : 26, paddingBlockStart: 8}}>
          {outside.map(w => {
            const {says, isLost} = endings(w, sent.now);
            return (
              <Thing key={`${w.kind} ${w.who}`} of={w} end={[`holds ${plural(w.tasks.length, 'task')}`, sinceOf(w, sent.now)].filter(Boolean).join(', ')}>
                {w.tasks.length === 1 ? <Ending kind={w.kind} task={w.tasks[0]!} hasButtons={false} {...sent} /> : <Grey>{isLost ? 'No day is set to look again.' : says}</Grey>}
              </Thing>
            );
          })}
        </div>
      )}
    </div>
  );
}

/** The groups above "Not started". An empty one is absent. */
export function OpenWork({goal, asked, outside, ...sent}: Sent & {goal: OrderedGoal; /** Its tasks with an open card on top. */ asked: ReadonlySet<string>; /** Of this goal alone. */ outside: SameWaits[]}) {
  const {work = [], own = []} = goal;
  const ownTasks = own.reduce((n, w) => n + w.tasks.length, 0);
  // An older hub sends these in one list, and no group.
  const isOld = goal.name === undefined;
  return (
    <>
      {outside.length > 0 && (
        <Group title="Waits outside the fleet" n={outside.length}>
          {outside.map(w => (
            <Thing key={`${w.kind} ${w.who}`} of={w} end={sinceOf(w, sent.now)}>
              {w.tasks.map(t => (
                <div key={t.id} style={{display: 'flex', flexDirection: 'column', gap: 3}}>
                  <div><Text color="secondary">holds </Text><TaskLink {...t} /></div>
                  <Ending kind={w.kind} task={t} hasButtons={w.kind === 'outside'} {...sent} />
                </div>
              ))}
            </Thing>
          ))}
        </Group>
      )}
      {work.length > 0 && <Group title="In work" n={work.length}>{workLines(work, asked).map(line => <Counted key={line.key} line={line} />)}</Group>}
      {ownTasks > 0 && <Group title="Waits for our own work" n={ownTasks}>{ownLines(own, sent.now).map(line => <Counted key={line.key} line={line} />)}</Group>}
      {isOld && goal.begun.length > 0 && (
        <Group title="Under way or blocked" n={goal.begun.length}>
          <Rows rows={goal.begun.map(t => ({id: t.id, title: t.title, says: [t.agents?.map(a => short(a.agent)).join(', '), t.why].filter(Boolean).join(', ')}))} />
        </Group>
      )}
    </>
  );
}
