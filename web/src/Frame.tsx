import {useEffect, useLayoutEffect, useRef, useState, type ComponentType, type ReactNode} from 'react';
import {AppShell, useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Badge} from '@astryxdesign/core/Badge';
import {Banner} from '@astryxdesign/core/Banner';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Icon} from '@astryxdesign/core/Icon';
import {IconButton} from '@astryxdesign/core/IconButton';
import {HStack, Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {SideNav, SideNavHeading, SideNavItem, SideNavSection} from '@astryxdesign/core/SideNav';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {StatusDot} from '@astryxdesign/core/StatusDot';
import {Token} from '@astryxdesign/core/Token';
import {Heading, Text} from '@astryxdesign/core/Text';
import {useTheme} from '@astryxdesign/core/theme';
import {
  Activity,
  Bell,
  Bot,
  Boxes,
  CircleAlert,
  Ellipsis,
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
import {More, TabBar} from './Phone.tsx';
import {QuestionScreen} from './PhoneInbox.tsx';
import {useTabScroll} from './scroll.ts';
import {Agents} from './tabs/Agents.tsx';
import {Findings} from './tabs/Findings.tsx';
import {InboxTab, markMoved} from './tabs/Inbox.tsx';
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
  // A phone's page of the tabs its bar has no room for; the side menu lists them all instead.
  more: {label: 'More', icon: Ellipsis},
};

/** Each tab but Inbox, Kanban and More, which take other props, with the width of its column. */
const TAB_VIEWS: Record<Exclude<Tab, 'inbox' | 'kanban' | 'more'>, {View: ComponentType<TabProps>; width?: number}> = {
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

function LiveStatus({live: {loadedAt, error, isKept}}: {live: Live}) {
  const since = age(useSince(loadedAt));
  const isLive = loadedAt > 0 && !error && !isKept;
  return (
    <HStack gap={2} vAlign="center" padding={2}>
      <StatusDot variant={isLive ? 'success' : 'warning'} label={isLive ? 'Live' : 'Not live'} />
      <Text type="supporting" color="secondary" hasTabularNumbers>
        {loadedAt ? `${isLive ? 'Live' : 'Last update'} · ${since} ago` : 'Connecting'}
      </Text>
    </HStack>
  );
}

/**
 * Says the board on screen is an earlier visit's, until the hub's arrives. It floats, so that
 * nothing moves when it goes, and takes no click.
 */
function KeptNote({loadedAt, isInLine}: {loadedAt: number; isInLine?: boolean}) {
  const note = <Token size="sm" color="orange" label={`Saved ${age(useSince(loadedAt))} ago · updating`} />;
  // A question alone on a phone has its asker's name up there: the note stands in the line below.
  if (isInLine) return <span role="status">{note}</span>;
  return (
    <div role="status" style={{position: 'fixed', top: 2, insetInline: 0, zIndex: 10, display: 'flex', justifyContent: 'center', pointerEvents: 'none'}}>
      {note}
    </div>
  );
}

function StaleBanner({loadedAt, error}: {loadedAt: number; error: string}) {
  return (
    <Banner status="warning" title={`Showing data from ${age(useSince(loadedAt))} ago`} description={`${error} Retrying every 3 seconds.`} />
  );
}

function AppearanceToggle({onChoose, size = 'sm'}: {onChoose: (mode: 'light' | 'dark') => void; size?: 'sm' | 'md'}) {
  const next = useTheme().mode === 'dark' ? 'light' : 'dark';
  const label = `Switch to ${next} mode`;
  return (
    <IconButton label={label} tooltip={label} variant="ghost" size={size} icon={<Icon icon={next === 'dark' ? Moon : Sun} />} onClick={() => onChoose(next)} />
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
  tab: Exclude<Tab, 'more'>;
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

/** The column each tab's content is held to. */
const widthOf = (tab: Tab) => (tab === 'inbox' || tab === 'more' ? 760 : tab === 'kanban' ? undefined : TAB_VIEWS[tab].width);

/** The tab under the shell. A phone has its bar below and the light or dark button on the title's line. */
function Body({
  tab,
  card,
  isReady,
  question,
  waiting,
  alerts,
  note,
  onAppearance,
  children,
}: {
  tab: Tab;
  /** The card the address names. */
  card: string | null;
  isReady: boolean;
  /** That question, which a phone shows alone, with no bar under it. */
  question: ReactNode;
  waiting: number;
  alerts: ReactNode;
  /** What floats over the tab. A question alone says it in its own header. */
  note: ReactNode;
  onAppearance: (mode: 'light' | 'dark') => void;
  children: ReactNode;
}) {
  const {isMobile} = useAppShellMobile();
  const isAlone = isMobile && !!question;
  // Not while a question is up: the tab's place is kept for the way back.
  const scroller = useTabScroll(tab, isReady && !isAlone, card !== null);
  if (isAlone) return question;
  return (
    <>
      {note}
      <Layout
        height="fill"
        contentWidth={widthOf(tab)}
        content={
          <LayoutContent ref={scroller} padding={4}>
            <VStack gap={6}>
              {alerts}
              {/* One element at every width, so a turned phone keeps what a tab holds. */}
              <div style={{position: 'relative'}}>
                {children}
                {isMobile && (
                  // Centred on the title's line, over the corner no title reaches.
                  <div style={{position: 'absolute', top: -4, insetInlineEnd: 0}}>
                    <AppearanceToggle onChoose={onAppearance} size="md" />
                  </div>
                )}
              </div>
            </VStack>
          </LayoutContent>
        }
        footer={isMobile ? <TabBar tab={tab} waiting={waiting} /> : undefined}
      />
    </>
  );
}

/**
 * The library's side-nav shell; on a phone the menu gives way to a bar at the bottom. Every tab is
 * a link, so Back, Forward, reload and Cmd-click work.
 */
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
  // The hub's board has just replaced the kept one: a press meant for what stood there is not taken.
  const wasKept = useRef(live.isKept);
  useLayoutEffect(() => {
    if (wasKept.current && !live.isKept) markMoved();
    wasKept.current = live.isKept;
  }, [live.isKept]);
  const all = {isAsked: isAllAsked, isShown: live.path === '/board?all=1', toggle: () => setAllAsked(was => !was)};
  const mine = useAnswers();
  const counts = live.data ? tabCounts(live.data) : {};
  // A question with an answer on its way no longer waits for the person.
  const open = (live.data?.inbox ?? []).filter(i => !i.answer);
  if (counts.inbox !== undefined) counts.inbox -= open.filter(i => folded(i, mine[i.id])).length;
  const item = tab === 'inbox' && address.card ? live.data?.inbox?.find(i => i.id === address.card) : undefined;
  const {filter} = useKept();
  const {label} = VIEWS[tab];
  useEffect(() => {
    document.title = `${label} · agent-fleet board`;
  }, [label]);

  return (
    <AppShell
      contentPadding={0}
      // No drawer and no menu button: a phone has the bar at the bottom.
      mobileNav={false}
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
            {TABS.filter(id => id !== 'more').map(id => {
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
      <Body
        tab={tab}
        card={address.card}
        isReady={live.data !== null}
        question={
          item &&
          live.data && (
            <QuestionScreen
              key={item.id}
              item={item}
              board={live.data}
              token={token}
              skew={live.skew}
              askedAt={live.askedAt}
              banner={live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              note={live.isKept && !live.error && <KeptNote loadedAt={live.loadedAt} isInLine />}
            />
          )
        }
        waiting={counts.inbox ?? 0}
        // A hub that does not answer has its own banner, with the board's age.
        note={live.isKept && !live.error && <KeptNote loadedAt={live.loadedAt} />}
        onAppearance={onAppearance}
        alerts={
          live.data && (
            <>
              {live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              <Alerts board={live.data} tab={tab} />
            </>
          )
        }>
        {tab === 'more' ? (
          <More views={VIEWS} counts={counts} status={<LiveStatus live={live} />} onSignOut={onSignOut} />
        ) : (
          <VStack gap={6}>
            {/* A tab draws its own header, once there is a board to draw. */}
            {!live.data && <Heading level={1}>{label}</Heading>}
            <View tab={tab} token={token} address={address} filter={filter} all={all} live={live} />
          </VStack>
        )}
      </Body>
    </AppShell>
  );
}
