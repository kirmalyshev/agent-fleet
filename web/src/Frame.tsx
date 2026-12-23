import {useEffect, useState, type ComponentType} from 'react';
import {AppShell, useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Badge} from '@astryxdesign/core/Badge';
import {Banner} from '@astryxdesign/core/Banner';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {Link} from '@astryxdesign/core/Link';
import {HStack, Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {SideNav, SideNavHeading, SideNavItem, SideNavSection} from '@astryxdesign/core/SideNav';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Heading, Text} from '@astryxdesign/core/Text';
import {useTheme} from '@astryxdesign/core/theme';
import {
  Activity,
  Bell,
  Bot,
  Boxes,
  CircleAlert,
  FolderGit2,
  Inbox,
  KanbanSquare,
  ListChecks,
  ListTree,
  LogOut,
  Moon,
  Server,
  Ship,
  SquareTerminal,
  Sun,
  type LucideIcon,
} from 'lucide-react';
import {TABS, type Address, type Tab} from './address.ts';
import {Alerts} from './Alerts.tsx';
import {age, tabCounts} from './board.ts';
import {DoorbellsTab} from './tabs/Doorbells.tsx';
import {FlowTab} from './tabs/Flow.tsx';
import {HostsTab} from './tabs/Hosts.tsx';
import {ResourcesTab} from './tabs/Resources.tsx';
import {TreeTab} from './tabs/Tree.tsx';
import {WorktreesTab} from './tabs/Worktrees.tsx';
import {folded} from './answers.ts';
import {setFilter, useAnswers, useKept} from './inboxStore.ts';
import {useTabScroll} from './scroll.ts';
import {Agents} from './tabs/Agents.tsx';
import {Findings} from './tabs/Findings.tsx';
import {InboxTab} from './tabs/Inbox.tsx';
import {KanbanTab} from './tabs/Kanban.tsx';
import {PanesTab} from './tabs/Panes.tsx';
import type {TabProps} from './tabs/tab.ts';
import {Tasks} from './tabs/Tasks.tsx';
import {useBoard, type Live} from './useBoard.ts';

const VIEWS: Record<Tab, {label: string; icon: LucideIcon}> = {
  inbox: {label: 'Inbox', icon: Inbox},
  panes: {label: 'Panes', icon: SquareTerminal},
  kanban: {label: 'Kanban', icon: KanbanSquare},
  tree: {label: 'Tree', icon: ListTree},
  agents: {label: 'Agents', icon: Bot},
  worktrees: {label: 'Worktrees', icon: FolderGit2},
  tasks: {label: 'Tasks', icon: ListChecks},
  resources: {label: 'Resources', icon: Boxes},
  findings: {label: 'Findings', icon: CircleAlert},
  flow: {label: 'Flow', icon: Activity},
  doorbells: {label: 'Doorbells', icon: Bell},
  hosts: {label: 'Hosts', icon: Server},
};

/** Each tab but Inbox and Kanban, which take other props, with the width of its column. */
const TAB_VIEWS: Record<Exclude<Tab, 'inbox' | 'kanban'>, {View: ComponentType<TabProps>; width?: number}> = {
  panes: {View: PanesTab},
  tree: {View: TreeTab},
  agents: {View: Agents},
  worktrees: {View: WorktreesTab},
  tasks: {View: Tasks},
  findings: {View: Findings, width: 1000},
  resources: {View: ResourcesTab},
  flow: {View: FlowTab},
  doorbells: {View: DoorbellsTab},
  hosts: {View: HostsTab},
};

/** Milliseconds since `then`, counted on every second. */
function useSince(then: number) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return Math.max(0, now - then);
}

function LiveStatus({live: {loadedAt, error}}: {live: Live}) {
  const since = age(useSince(loadedAt));
  const isLive = loadedAt > 0 && !error;
  return (
    <HStack gap={2} vAlign="center" padding={2}>
      <StatusDot variant={isLive ? 'success' : 'warning'} label={isLive ? 'Live' : 'Not live'} />
      <Text type="supporting" color="secondary" hasTabularNumbers>
        {loadedAt ? `${isLive ? 'Live' : 'Last update'} · ${since} ago` : 'Connecting'}
      </Text>
    </HStack>
  );
}

function StaleBanner({loadedAt, error}: {loadedAt: number; error: string}) {
  return (
    <Banner status="warning" title={`Showing data from ${age(useSince(loadedAt))} ago`} description={`${error} Retrying every 3 seconds.`} />
  );
}

function AppearanceToggle({onChoose}: {onChoose: (mode: 'light' | 'dark') => void}) {
  const next = useTheme().mode === 'dark' ? 'light' : 'dark';
  const label = `Switch to ${next} mode`;
  return (
    <IconButton label={label} tooltip={label} variant="ghost" size="sm" icon={<Icon icon={next === 'dark' ? Moon : Sun} />} onClick={() => onChoose(next)} />
  );
}

function View({
  tab,
  token,
  address,
  filter,
  all,
  live: {data, skew, askedAt, error},
}: {
  tab: Tab;
  token: string;
  address: {card: string | null};
  filter: string;
  all: TabProps['all'];
  live: Live;
}) {
  if (!data && error) return <EmptyState headingLevel={2} title="No board yet" description={`${error} Retrying every 3 seconds.`} />;
  if (!data) {
    return (
      <VStack gap={3}>
        {[0, 1, 2, 3].map(index => (
          <Skeleton key={index} height={20} width="100%" index={index} />
        ))}
      </VStack>
    );
  }
  if (tab === 'inbox') return <InboxTab board={data} token={token} skew={skew} askedAt={askedAt} address={address} />;
  if (tab === 'kanban') return <KanbanTab board={data} skew={skew} askedAt={askedAt} />;
  const {View: TabView} = TAB_VIEWS[tab];
  return <TabView title={VIEWS[tab].label} token={token} board={data} filter={filter} onFilter={setFilter} all={all} />;
}

/** A phone hides the menu, so what waits is counted in its one top row. */
function Waiting({count}: {count: number}) {
  const {isMobile} = useAppShellMobile();
  if (!isMobile || !count) return null;
  return (
    <Link href="#inbox" label={`Inbox: ${count} waiting`}>
      <Badge label={count} variant="warning" />
    </Link>
  );
}

/** The library's side-nav shell. Every tab is a link, so Back, Forward, reload and Cmd-click work. */
export function Frame({
  address,
  token,
  onRefused,
  onSignOut,
  onAppearance,
}: {
  address: Address;
  token: string;
  onRefused: () => void;
  onSignOut: () => void;
  onAppearance: (mode: 'light' | 'dark') => void;
}) {
  const {tab} = address;
  // "Show all" tasks, kept while the page lives: it changes what every tab is sent.
  const [isAllAsked, setAllAsked] = useState(false);
  const path = isAllAsked ? '/board?all=1' : '/board';
  const live = useBoard(token, path, onRefused);
  const all = {isAsked: isAllAsked, isShown: live.path === '/board?all=1', toggle: () => setAllAsked(was => !was)};
  const mine = useAnswers();
  const counts = live.data ? tabCounts(live.data) : {};
  // A question with an answer on its way no longer waits for the person.
  const open = (live.data?.inbox ?? []).filter(i => !i.answer);
  if (counts.inbox !== undefined) counts.inbox -= open.filter(i => folded(i, mine[i.id])).length;
  const scroller = useTabScroll(tab, live.data !== null, address.card !== null);
  const {filter} = useKept();
  const {label} = VIEWS[tab];
  useEffect(() => {
    document.title = `${label} · agent-fleet board`;
  }, [label]);

  return (
    <AppShell
      contentPadding={0}
      sideNav={
        <SideNav
          collapsible
          resizable={{defaultWidth: 240, minWidth: 200, maxWidth: 360}}
          header={<SideNavHeading heading="agent-fleet" headingHref="#inbox" icon={<Icon icon={Ship} size="lg" />} />}
          footerIcons={
            <>
              <Waiting count={counts.inbox ?? 0} />
              <IconButton label="Sign out" tooltip="Sign out: forget the token in this browser" variant="ghost" size="sm" icon={<Icon icon={LogOut} />} onClick={onSignOut} />
              <AppearanceToggle onChoose={onAppearance} />
            </>
          }
          footer={<LiveStatus live={live} />}>
          <SideNavSection title="Views" isHeaderHidden>
            {TABS.map(id => {
              const count = counts[id];
              return (
                <SideNavItem
                  key={id}
                  label={VIEWS[id].label}
                  icon={VIEWS[id].icon}
                  href={`#${id}`}
                  isSelected={id === tab}
                  endContent={count === undefined ? undefined : <Badge label={count} variant={id === 'inbox' && count > 0 ? 'warning' : 'neutral'} />}
                />
              );
            })}
          </SideNavSection>
        </SideNav>
      }>
      <Layout
        height="fill"
        contentWidth={tab === 'inbox' ? 760 : tab === 'kanban' ? undefined : TAB_VIEWS[tab].width}
        content={
          <LayoutContent ref={scroller} padding={4}>
            <VStack gap={6}>
              {live.data && live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              {live.data && <Alerts board={live.data} tab={tab} />}
              {/* A tab draws its own header, once there is a board to draw. */}
              {!live.data && <Heading level={1}>{label}</Heading>}
              <View tab={tab} token={token} address={address} filter={filter} all={all} live={live} />
            </VStack>
          </LayoutContent>
        }
      />
    </AppShell>
  );
}
