// The shell's parts only a phone has (#1504): the bar at the bottom, the More page behind its last
// tab, and the light or dark button at the top of each page.
import {Badge} from '@astryxdesign/core/Badge';
import {Card} from '@astryxdesign/core/Card';
import {Icon} from '@astryxdesign/core/Icon';
import {HStack, LayoutFooter, VStack} from '@astryxdesign/core/Layout';
import {List, ListItem} from '@astryxdesign/core/List';
import {Tab as BarTab, TabList} from '@astryxdesign/core/TabList';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading} from '@astryxdesign/core/Text';
import {ChevronRight, Ellipsis, Inbox, LogOut, MessagesSquare, SquareTerminal, Target, type LucideIcon} from 'lucide-react';
import type {ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import type {Tab} from './address.ts';
import type {Board} from './board.ts';
import {usePanes} from './OpenPane.tsx';
import {tabAddress} from './taskView.ts';

/** Agents is in More: Goals and the coordinator have the places (#2166). */
const BAR: {id: Tab | 'coordinator'; label: string; icon: LucideIcon}[] = [
  {id: 'inbox', label: 'Inbox', icon: Inbox},
  {id: 'goals', label: 'Goals', icon: Target},
  {id: 'coordinator', label: 'Coordinator', icon: MessagesSquare},
  {id: 'panes', label: 'Panes', icon: SquareTerminal},
  {id: 'more', label: 'More', icon: Ellipsis},
];

export type Coordinator = {/** Its pane, or the Panes tab while there is none to name. */ href: string; isThere: boolean};

/** Where the bar's Coordinator leads, and whether that is the page shown. */
export function useCoordinator(board: Board | null, token: string, card: string | null, tab: Tab): Coordinator {
  const {isMobile} = useAppShellMobile();
  const coordinator = board?.given?.coordinator;
  const pane = usePanes(token, isMobile && !!coordinator)(coordinator ?? '');
  return {href: pane ?? '#panes', isThere: tab === 'panes' && pane !== null && decodeURIComponent(pane) === `#panes/${card}`};
}

export const GROUPS: {title: string; tabs: Tab[]}[] = [
  {title: 'Work', tabs: ['agents', 'kanban', 'tasks', 'tree', 'worktrees']},
  {title: 'Health', tabs: ['findings', 'hosts', 'resources', 'stats', 'flow', 'doorbells']},
];

/** Below the content, never over it, so it covers no terminal's input line. */
export function TabBar({tab, waiting, coordinator}: {tab: Tab; waiting: number; coordinator: Coordinator}) {
  // A tab without a place of its own in the bar is one of More's; a project's rules hang on Goals.
  const selected = coordinator.isThere ? 'coordinator' : tab === 'rules' ? 'goals' : BAR.some(t => t.id === tab) ? tab : 'more';
  return (
    <LayoutFooter padding={0} hasDivider>
      {/* Every tab is a link, so the address changes and the choice follows it. */}
      <TabList aria-label="Views" value={selected} onChange={() => {}} layout="fill">
        {BAR.map(({id, label, icon}) => (
          <BarTab
            key={id}
            value={id}
            href={id === 'coordinator' ? coordinator.href : `#${tabAddress(id)}`}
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
  looks,
  status,
  onSignOut,
}: {
  views: Record<Tab, {label: string; icon: LucideIcon}>;
  /** Which of them have something that needs a look. */
  looks: Partial<Record<Tab, boolean>>;
  status: ReactNode;
  onSignOut: () => void;
}) {
  return (
    <VStack gap={5}>
      <Heading level={1}>More</Heading>
      <Card padding={0}>
        <List density="spacious">
          <ListItem href="#rules" label={views.rules.label} startContent={<Icon icon={views.rules.icon} color="secondary" />} endContent={<Icon icon={ChevronRight} color="secondary" />} />
        </List>
      </Card>
      {GROUPS.map(group => (
        <VStack key={group.title} gap={2}>
          <Heading level={5} accessibilityLevel={2} color="secondary">
            {group.title}
          </Heading>
          <Card padding={0}>
            <List hasDividers density="spacious">
              {/* What the bar holds is not repeated here. */}
              {group.tabs.map(id => (
                <ListItem
                  key={id}
                  href={`#${tabAddress(id)}`}
                  label={views[id].label}
                  startContent={<Icon icon={views[id].icon} color="secondary" />}
                  endContent={
                    <HStack gap={1} vAlign="center">
                      {looks[id] && <StatusDot variant="error" label="something needs a look" />}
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
