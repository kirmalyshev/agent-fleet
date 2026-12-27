// The shell's parts only a phone has (#1504): the bar at the bottom, the More page behind its last
// tab, and the light or dark button at the top of each page.
import {Badge} from '@astryxdesign/core/Badge';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, LayoutFooter, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Tab as BarTab, TabList} from '@astryxdesign/core/TabList';
import {Heading, Text} from '@astryxdesign/core/Text';
import {Bot, ChevronRight, Ellipsis, Inbox, LogOut, MessagesSquare, SquareTerminal, Target, type LucideIcon} from 'lucide-react';
import {useEffect, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import type {Tab} from './address.ts';
import type {Board} from './board.ts';
import {usePanes} from './OpenPane.tsx';
import {load, save} from './storage.ts';
import {tabAddress} from './taskView.ts';

const BAR: {id: Tab; label: string; icon: LucideIcon}[] = [
  {id: 'inbox', label: 'Inbox', icon: Inbox},
  {id: 'panes', label: 'Panes', icon: SquareTerminal},
  {id: 'agents', label: 'Agents', icon: Bot},
  {id: 'more', label: 'More', icon: Ellipsis},
];

/** With goals (#2166): they and the coordinator have their places, and Agents is in More. */
const GOALS_BAR: {id: Tab | 'coordinator'; label: string; icon: LucideIcon}[] = [
  BAR[0],
  {id: 'goals', label: 'Goals', icon: Target},
  {id: 'coordinator', label: 'Coordinator', icon: MessagesSquare},
  BAR[1],
  BAR[3],
];

/** Whether the hub sent goals the last time: the bar is then drawn right before this load's answer. */
const KEPT = 'agent-fleet-goals';

export type GoalsBar = {/** The coordinator's pane, or the Panes tab while there is none to name. */ href: string; isThere: boolean} | null;

/** The bar of a hub with goals, or `null` for the other one. */
export function useGoalsBar(board: Board | null, token: string, card: string | null, tab: Tab): GoalsBar {
  const {isMobile} = useAppShellMobile();
  const has = board ? !!board.goals : load(KEPT) === '1';
  useEffect(() => {
    if (board) save(KEPT, board.goals ? '1' : null);
  }, [board]);
  const coordinator = board?.given?.coordinator;
  const pane = usePanes(token, isMobile && has && !!coordinator)(coordinator ?? '');
  if (!has) return null;
  return {href: pane ?? '#panes', isThere: tab === 'panes' && pane !== null && decodeURIComponent(pane) === `#panes/${card}`};
}

const GROUPS: {title: string; tabs: Tab[]}[] = [
  {title: 'Work', tabs: ['goals', 'agents', 'kanban', 'tasks', 'tree', 'worktrees']},
  {title: 'Health', tabs: ['findings', 'hosts', 'resources', 'stats', 'flow', 'doorbells']},
];

/** Below the content, never over it, so it covers no terminal's input line. */
export function TabBar({tab, waiting, goals}: {tab: Tab; waiting: number; goals: GoalsBar}) {
  const bar = goals ? GOALS_BAR : BAR;
  // A tab without a place of its own in the bar is one of More's.
  const selected = goals?.isThere ? 'coordinator' : bar.some(t => t.id === tab) ? tab : 'more';
  return (
    <LayoutFooter padding={0} hasDivider>
      {/* Every tab is a link, so the address changes and the choice follows it. */}
      <TabList aria-label="Views" value={selected} onChange={() => {}} layout="fill">
        {bar.map(({id, label, icon}) => (
          <BarTab
            key={id}
            value={id}
            href={id === 'coordinator' ? goals!.href : `#${tabAddress(id)}`}
            label={label}
            // The count is drawn on the icon; said, it follows the word.
            aria-label={id === 'inbox' && waiting > 0 ? `${label}: ${waiting} waiting` : undefined}
            icon={
              <span style={{position: 'relative', display: 'inline-flex'}}>
                <Icon icon={icon} size="md" />
                {id === 'inbox' && waiting > 0 && (
                  // Off the icon's corner, so the icon stays readable.
                  <span style={{position: 'absolute', top: -7, left: 15}}>
                    <Badge label={waiting} variant="error" style={{height: 14, minWidth: 14, paddingInline: 3, fontSize: 10, lineHeight: '14px'}} />
                  </span>
                )}
              </span>
            }
          />
        ))}
      </TabList>
    </LayoutFooter>
  );
}

export function More({
  views,
  counts,
  status,
  onSignOut,
  goals,
}: {
  views: Record<Tab, {label: string; icon: LucideIcon}>;
  counts: Partial<Record<Tab, number>>;
  status: ReactNode;
  onSignOut: () => void;
  goals: GoalsBar;
}) {
  return (
    <VStack gap={5}>
      <Heading level={1}>More</Heading>
      {GROUPS.map(group => (
        <VStack key={group.title} gap={2}>
          <Heading level={5} accessibilityLevel={2} color="secondary">
            {group.title}
          </Heading>
          <Card padding={0}>
            <List hasDividers density="spacious">
              {/* What the bar holds is not repeated here. */}
              {group.tabs.filter(id => (goals ? id !== 'goals' : id !== 'agents' && (id !== 'goals' || counts.goals !== undefined))).map(id => (
                <ListItem
                  key={id}
                  href={`#${tabAddress(id)}`}
                  label={views[id].label}
                  startContent={<Icon icon={views[id].icon} color="secondary" />}
                  endContent={
                    <HStack gap={1} vAlign="center">
                      {counts[id] !== undefined && (
                        <Text color="secondary" hasTabularNumbers>
                          {counts[id]}
                        </Text>
                      )}
                      <Icon icon={ChevronRight} color="secondary" />
                    </HStack>
                  }
                />
              ))}
            </List>
          </Card>
        </VStack>
      ))}
      <Card padding={0}>
        <List density="spacious">
          <ListItem label="Sign out" description="Forget the token in this browser" startContent={<Icon icon={LogOut} color="secondary" />} onClick={onSignOut} />
        </List>
      </Card>
      {status}
    </VStack>
  );
}
