// What the Goals tab's pages draw alike (#2166).
import {useEffect, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {ListItem} from '@astryxdesign/core/List';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import {ChevronLeft} from 'lucide-react';
import type {Board} from '../board.ts';
import {ExtLink} from '../ExtLink.tsx';
import type {EndedBy, GoalMark, GoalRow, GoalTask, Pull} from '../goals.ts';
import {brief, goalAddress, short} from '../goalsView.ts';
import {TitleStart} from '../StartNew.tsx';
import {markOf, StateMark, type Mark} from '../StateMark.tsx';

type Agents = Record<string, {state?: string; since?: string}>;
export const agentsOf = (board: Board) => board.state.agents as Agents;
export type Paneof = (agent: string) => string | null;

export const SAYS: Record<Mark & (GoalMark | 'proposed'), string> = {proposed: 'new goal', asking: 'waits for you', working: 'in work', stuck: 'held', idle: 'stands still', none: 'no task yet'};
export const isProposed = (row: GoalRow) => row.waits?.ask === 'accept';
/** Puts the heading that says `name` at the top, once it is drawn. */
export function useAtHeading(name?: string) {
  useEffect(() => {
    if (!name) return;
    const drawn = requestAnimationFrame(() => [...document.querySelectorAll('h2, h3, h4, h5, [role=heading]')].find(h => h.textContent === name)?.scrollIntoView());
    return () => cancelAnimationFrame(drawn);
  }, [name]);
}
export const markedAs = (row: GoalRow) => (isProposed(row) ? ('proposed' as const) : row.mark);

/** Every mark as wide as the others: the working one is smaller, and the text beside it would jump. */
export const Shape = (p: {state: Mark; label: string}) => (
  <span style={{display: 'inline-flex', justifyContent: 'center', flexShrink: 0, width: 'var(--spacing-4)'}}>
    <StateMark {...p} />
  </span>
);
export const Dim = ({children}: {children: ReactNode}) => <Text type="supporting" color="secondary" display="block" wordBreak="break-word">{children}</Text>;
export const Yellow = ({children}: {children: string}) => <Text type="supporting" display="block"><span style={{color: 'var(--color-text-yellow)'}}>{children}</span></Text>;
export const Tagged = ({label}: {label: string}) => <HStack><Token size="sm" color="yellow" label={label} /></HStack>;
export const Title = ({children}: {children: string}) => <Heading level={3} accessibilityLevel={2} wordBreak="break-word">{children}</Heading>;
export const PullLink = ({pr}: {pr: Pull}) => <ExtLink href={pr.url} type="supporting">{`PR #${pr.number}`}</ExtLink>;
export const Words = ({children}: {children: ReactNode}) => <Text display="block" textWrap="wrap" wordBreak="break-word">{children}</Text>;
export const Section = ({title, end, children}: {title: string; end?: ReactNode; children: ReactNode}) => (
  <VStack gap={2}>
    <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
      <Title>{title}</Title>
      {end}
    </HStack>
    {children}
  </VStack>
);

/** A link a finger can hit. */
export const TALL = {display: 'inline-flex', alignItems: 'center', minHeight: 44, minWidth: 44} as const;

/** The line over a page inside the tab: back, where it is, and what can be done with it. */
export function Crumb({project, end, goal, root = {label: 'Goals', href: '#goals'}}: {project?: string; end?: ReactNode; /** The page is one below this goal. */ goal?: string; /** The list it is under. */ root?: {label: string; href: string}}) {
  const {isMobile} = useAppShellMobile();
  return (
    <HStack gap={2} vAlign="center" wrap="wrap">
      {isMobile ? (
        <IconButton label={goal ? 'Back to the goal' : `Back to ${root.label}`} variant="secondary" icon={<Icon icon={ChevronLeft} />} href={goal ? goalAddress(goal) : root.href} />
      ) : (
        <Link href={root.href} color="primary">{root.label}</Link>
      )}
      <StackItem size="fill" style={{minWidth: 0}}>
        {project && <Text color="secondary" wordBreak="break-word">{isMobile ? project : `/ ${project}`}</Text>}
        {goal && !isMobile && <Text color="secondary">{' / '}<Link href={goalAddress(goal)}>the goal</Link></Text>}
      </StackItem>
      {end}
      <TitleStart />
    </HStack>
  );
}

const SINCE = {blocked: 'blocked', working: 'in work', todo: 'added', done: 'done'};

/** A task's line. `agents`: the board, where its agents show. */
export function TaskRow({t, mark, says, agents: board, paneOf, now, act, isTimeOff}: {t: GoalTask; mark: Mark; says: string; agents?: Board; paneOf: Paneof; now: number; /** What can be done with it. */ act?: ReactNode; /** No time beside it on a computer. */ isTimeOff?: boolean}) {
  const {isMobile} = useAppShellMobile();
  const when = `${SINCE[t.kind]} ${brief(t.since, now)}${t.kind === 'todo' || t.kind === 'done' ? ' ago' : ''}`;
  return (
    <ListItem
      align="first-line"
      startContent={<Shape state={mark} label={says} />}
      label={<Words>{t.title}{t.notLooked && <>{' '}<Token size="sm" color="yellow" label="Not looked at" /></>}</Words>}
      description={
        <VStack gap={0.5}>
          {isMobile ? (
            <Dim>{[when, t.pr?.says].filter(Boolean).join(' · ')}</Dim>
          ) : (
            (t.url || t.pr) && (
              <Dim>
                {t.url && t.ref && <ExtLink href={t.url} type="supporting">{t.ref}</ExtLink>}
                {t.url && t.pr && ' · '}
                {t.pr && <><PullLink pr={t.pr} />{t.pr.says ? `: ${t.pr.says}` : ''}</>}
              </Dim>
            )
          )}
          {t.why && <Dim>{t.why}</Dim>}
          {isMobile && (t.url || t.pr || act) && (
            <HStack gap={5} vAlign="center">
              {t.url && t.ref && <ExtLink href={t.url} style={TALL}>{t.ref.slice(t.ref.indexOf('#'))}</ExtLink>}
              {t.pr && <ExtLink href={t.pr.url} style={TALL}>{`PR #${t.pr.number}`}</ExtLink>}
              {act && <StackItem size="fill"><HStack hAlign="end">{act}</HStack></StackItem>}
            </HStack>
          )}
          {board && t.agents?.map(a => {
            const {state, since} = agentsOf(board)[a.agent] ?? {};
            const pane = paneOf(a.agent);
            return (
              <HStack key={a.agent} gap={2} vAlign="center" wrap="wrap">
                <Shape state={markOf(state)} label={state ?? 'not up'} />
                <Text type="code" color="secondary" wordBreak="break-word">{short(a.agent)}</Text>
                <Text type="supporting" color="secondary">{[a.does, state && since ? `${state} for ${brief(since, now)}` : 'not up'].join(', ')}</Text>
                {pane && <Link href={pane} type="supporting" style={isMobile ? {display: 'inline-flex', alignItems: 'center', minHeight: 44} : undefined}>Open pane</Link>}
              </HStack>
            );
          })}
        </VStack>
      }
      endContent={isMobile ? undefined : (
        <HStack gap={3} vAlign="center">
          {!isTimeOff && <Text type="supporting" color="secondary" textWrap="nowrap">{when}</Text>}
          {act}
        </HStack>
      )}
    />
  );
}

/** Who ended the goal, and on which of the person's words (#3306). Only the coordinator ends one for them. */
export function EndedLine({ended}: {ended: EndedBy}) {
  const who = ended.by === 'you' ? 'you' : 'the coordinator';
  return (
    <Words>
      <span style={{whiteSpace: 'pre-line'}}>{ended.words ? `Closed by ${who} on your words: “${ended.words}”` : `Closed by ${who}`}</span>
    </Words>
  );
}
