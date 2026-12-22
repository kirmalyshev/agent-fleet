import {useEffect, useState, type ComponentType} from 'react';
import {AppShell} from '@astryxdesign/core/AppShell';
import {Badge} from '@astryxdesign/core/Badge';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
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
  Sun,
  type LucideIcon,
} from 'lucide-react';
import {TABS, type Tab} from './address.ts';
import {Alerts} from './Alerts.tsx';
import {age, tabCounts} from './board.ts';
import {Findings} from './tabs/Findings.tsx';
import type {TabProps} from './tabs/tab.ts';
import {useBoard, type Live} from './useBoard.ts';
import {useTabScroll} from './useTabScroll.ts';

const VIEWS: Record<Tab, {label: string; icon: LucideIcon}> = {
  inbox: {label: 'Inbox', icon: Inbox},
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

/** The tabs that have moved to the new design, each with the width of its column. */
const MOVED: Partial<Record<Tab, {View: ComponentType<TabProps>; width?: number}>> = {
  findings: {View: Findings, width: 1000},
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

function NotMoved({tab}: {tab: Tab}) {
  const {label, icon} = VIEWS[tab];
  return (
    <EmptyState
      icon={<Icon icon={icon} size="lg" />}
      headingLevel={2}
      title={`${label} is not in the new design yet`}
      description="It moves here in one of the next updates. Until then it is on the current board."
      actions={<Button label={`Open ${label} on the current board`} href={`/#${tab}`} />}
    />
  );
}

function Waiting({error}: {error: string | null}) {
  if (error) return <EmptyState headingLevel={2} title="No board yet" description={`${error} Retrying every 3 seconds.`} />;
  return (
    <VStack gap={3}>
      {[0, 1, 2, 3].map(index => (
        <Skeleton key={index} height={20} width="100%" index={index} />
      ))}
    </VStack>
  );
}

/** The library's side-nav shell. Every tab is a link, so Back, Forward, reload and Cmd-click work. */
export function Frame({
  tab,
  token,
  onRefused,
  onSignOut,
  onAppearance,
}: {
  tab: Tab;
  token: string;
  onRefused: () => void;
  onSignOut: () => void;
  onAppearance: (mode: 'light' | 'dark') => void;
}) {
  const live = useBoard(token, onRefused);
  const counts = live.data ? tabCounts(live.data) : {};
  const {label} = VIEWS[tab];
  const moved = MOVED[tab];
  const [filter, setFilter] = useState('');
  const scroller = useTabScroll(tab, !!live.data);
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
        contentWidth={moved?.width}
        content={
          <LayoutContent ref={scroller} padding={4}>
            <VStack gap={6}>
              {live.data && live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              {live.data && <Alerts board={live.data} tab={tab} />}
              {moved && live.data ? (
                <moved.View title={label} board={live.data} filter={filter} onFilter={setFilter} />
              ) : (
                <>
                  <Heading level={1}>{label}</Heading>
                  {live.data ? <NotMoved tab={tab} /> : <Waiting error={live.error} />}
                </>
              )}
            </VStack>
          </LayoutContent>
        }
      />
    </AppShell>
  );
}
