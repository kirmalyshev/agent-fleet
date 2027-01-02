import {AgentLinks} from './agentLink.tsx';
import {useEffect, useState, type ComponentType, type ReactNode, useCallback, useMemo} from 'react';
import {load, MENU, save} from './storage.ts';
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
import {Heading, Text} from '@astryxdesign/core/Text';
import {useTheme} from '@astryxdesign/core/theme';
import {
  Activity,
  Bell,
  Bot,
  Boxes,
  ChartColumn,
  CircleAlert,
  Ellipsis,
  FolderGit2,
  Inbox,
  KanbanSquare,
  ListChecks,
  ListTree,
  LogOut,
  Moon,
  Scale,
  Server,
  Ship,
  SquareTerminal,
  Sun,
  Target,
  type LucideIcon,
} from 'lucide-react';
import type {Address, Tab} from './address.ts';
import {Loading} from './Late.tsx';
import {useLate, type Late, type State as LateState} from './loadLate.ts';
import {Alerts} from './Alerts.tsx';
import {BoardKeys} from './BoardKeys.tsx';
import {Hinted} from './KeyHint.tsx';
import {keyFor} from './keys.ts';
import {age, inboxCount, type Board} from './board.ts';
import {kanbanCards, type Fleet} from './kanban.ts';
import {hasGoals} from './goals.ts';
import {findingPlain} from './findings.ts';
import {useTaskTruth} from './GiveTask.tsx';
import {HasStart, StartButton, StartNew} from './StartNew.tsx';
import {folded} from './answers.ts';
import {isEmptyInbox} from './inbox.ts';
import {setFilter, useAnswers, useKept, useUnsentKept} from './inboxStore.ts';
import {GROUPS, More, TabBar, useCoordinator, type Coordinator} from './Phone.tsx';
import {QuestionScreen} from './PhoneInbox.tsx';
import {useTabScroll} from './scroll.ts';
import {ConnectPhone} from './ConnectPhone.tsx';
import {InboxTab} from './tabs/Inbox.tsx';
import type {TabProps} from './tabs/tab.ts';
import {tabAddress} from './taskView.ts';
import {OlderContext} from './older.tsx';
import {askBoard, useBoard, type Live} from './useBoard.ts';
import {VersionInMenu, VersionLine, VersionSaid, useNewVersion, useOnceCalm, type NewVersion} from './newVersion.tsx';

const VIEWS: Record<Tab, {label: string; icon: LucideIcon}> = {
  inbox: {label: 'Inbox', icon: Inbox},
  goals: {label: 'Goals', icon: Target},
  panes: {label: 'Panes', icon: SquareTerminal},
  kanban: {label: 'Kanban', icon: KanbanSquare},
  tree: {label: 'Tree', icon: ListTree},
  agents: {label: 'Agents', icon: Bot},
  rules: {label: 'Rules', icon: Scale},
  worktrees: {label: 'Worktrees', icon: FolderGit2},
  tasks: {label: 'Tasks', icon: ListChecks},
  resources: {label: 'Resources', icon: Boxes},
  findings: {label: 'Findings', icon: CircleAlert},
  stats: {label: 'Stats', icon: ChartColumn},
  flow: {label: 'Flow', icon: Activity},
  doorbells: {label: 'Doorbells', icon: Bell},
  hosts: {label: 'Hosts', icon: Server},
  // A phone's page of the tabs its bar has no room for; the side menu lists them all instead.
  more: {label: 'More', icon: Ellipsis},
};

/** Each tab but Inbox, Goals, Panes, Kanban and More, which take other props, with the width of its column. */
const TAB_VIEWS: Record<Exclude<Tab, 'inbox' | 'goals' | 'panes' | 'kanban' | 'more'>, {View: Exclude<keyof Late, 'PanesTab' | 'KanbanTab' | 'GoalsTab' | 'GoalsInbox' | 'NewGoals' | 'GivenGoalLine' | 'Suggested' | 'Lightbox' | 'CommandMenu'>; width?: number}> = {
  tree: {View: 'TreeTab'},
  agents: {View: 'Agents'},
  rules: {View: 'RulesTab', width: 1080},
  worktrees: {View: 'WorktreesTab'},
  tasks: {View: 'Tasks'},
  findings: {View: 'Findings', width: 1000},
  resources: {View: 'ResourcesTab'},
  stats: {View: 'StatsTab'},
  flow: {View: 'FlowTab'},
  doorbells: {View: 'DoorbellsTab'},
  hosts: {View: 'HostsTab'},
};

/** The menu's rows in sight; the rest stand folded under the groups the phone's More page has. */
const SIDE: Tab[] = ['inbox', 'goals', 'panes', 'agents', 'rules'];
const FOLDED = GROUPS.map(g => ({...g, tabs: g.tabs.filter(t => !SIDE.includes(t))}));
const GROUP_ICON: Record<string, LucideIcon> = {Work: ListChecks, Health: CircleAlert};

/** Said in place of a number: there is something to look at. */
const Look = () => <StatusDot variant="error" label="something needs a look" />;

/** Which tabs have something that needs a look. */
function looksOf(board: Board): Partial<Record<Tab, boolean>> {
  const {goals, findings, state} = board;
  const blocked = kanbanCards(state as unknown as Fleet, Date.now()).filter(card => card.col === 'blocked');
  return {
    goals: !!goals && goals.counts.still + goals.counts.nobody > 0,
    agents: blocked.some(card => card.agent !== undefined),
    kanban: blocked.length > 0,
    findings: findings.some(f => findingPlain(f.kind).you),
  };
}

/** Puts an orange dot on the tab's icon, and gives back what takes it off. */
function marked() {
  const icon = document.querySelector<HTMLLinkElement>('link[rel="icon"]')!;
  const plain = icon.getAttribute('href')!;
  icon.setAttribute('href', plain.replace('%3C/svg%3E', "%3Ccircle cx='12' cy='4' r='4' fill='%23ff8a00'/%3E%3C/svg%3E"));
  return () => icon.setAttribute('href', plain);
}

/** Milliseconds since `then`, counted on every second. */
function useSince(then: number) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return Math.max(0, now - then);
}

function LiveStatus({live: {loadedAt, isHeld, error}, isDotOnly}: {live: Live; isDotOnly?: boolean}) {
  const since = age(useSince(loadedAt));
  const isLive = loadedAt > 0 && !error;
  return (
    <HStack gap={2} vAlign="center" padding={2}>
      <StatusDot variant={isLive ? 'success' : 'warning'} label={isLive ? 'Live' : 'Not live'} />
      {/* The folded menu is one icon wide: the text would stand one letter to a line. */}
      {!isDotOnly && (
        <Text type="supporting" color="secondary" hasTabularNumbers>
          {/* A kept request has no news to be old: "Live" is all there is to say. */}
          {!loadedAt ? 'Connecting' : isLive && isHeld ? 'Live' : `${isLive ? 'Live' : 'Last update'} · ${since} ago`}
        </Text>
      )}
    </HStack>
  );
}

function StaleBanner({loadedAt, error}: {loadedAt: number; error: string}) {
  return (
    <Banner status="warning" title={`Showing data from ${age(useSince(loadedAt))} ago`} description={`${error} Retrying every 3 seconds.`} />
  );
}

/** Says beside the corner how wide it is, with the gap before it: with the start button or not. */
function keepRoom(corner: HTMLDivElement | null) {
  if (!corner) return;
  const seen = new ResizeObserver(() => corner.parentElement?.style.setProperty('--corner-room', `${corner.offsetWidth + 8}px`));
  seen.observe(corner);
  return () => seen.disconnect();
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
  part: {late, error: lateError},
}: {
  tab: Exclude<Tab, 'more'>;
  token: string;
  address: {card: string | null};
  filter: string;
  all: TabProps['all'];
  live: Live;
  part: LateState;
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
  // Not in the page itself (#2166).
  if (tab === 'goals') {
    if (!late) return <Loading what="Goals" error={lateError} />;
    return <late.GoalsTab title="Goals" token={token} board={data} filter={filter} onFilter={setFilter} all={all} card={address.card} skew={skew} askedAt={askedAt} />;
  }
  if (!late) return <Loading what={VIEWS[tab].label} error={lateError} />;
  if (tab === 'panes') return <late.PanesTab board={data} token={token} skew={skew} askedAt={askedAt} asked={address.card} />;
  if (tab === 'kanban') return <late.KanbanTab board={data} token={token} skew={skew} askedAt={askedAt} />;
  const TabView: ComponentType<TabProps> = late[TAB_VIEWS[tab].View];
  return <TabView title={VIEWS[tab].label} token={token} board={data} filter={filter} onFilter={setFilter} all={all} card={address.card} skew={skew} askedAt={askedAt} />;
}

/** The column each tab's content is held to. */
const widthOf = (tab: Tab) => (tab === 'inbox' || tab === 'more' ? 760 : tab === 'goals' ? 1080 : tab === 'kanban' || tab === 'panes' ? undefined : TAB_VIEWS[tab].width);

/**
 * The tab under the shell, with Start new above it. A phone has its bar below, and Start new and the
 * light or dark button on the title's line.
 */
function Body({
  tab,
  card,
  isReady,
  question,
  waiting,
  alerts,
  onAppearance,
  startNew,
  version,
  coordinator,
  children,
}: {
  tab: Tab;
  coordinator: Coordinator;
  /** The card the address names. */
  card: string | null;
  isReady: boolean;
  /** That question, which a phone shows alone, with no bar under it. */
  question: ReactNode;
  waiting: number;
  alerts: ReactNode;
  onAppearance: (mode: 'light' | 'dark') => void;
  /** For the phone's corner; a computer has it on the tab's title line. */
  startNew: ReactNode;
  /** For a phone, which has no side menu; `null` while a field has the focus. */
  version: NewVersion | null;
  children: ReactNode;
}) {
  const {isMobile} = useAppShellMobile();
  const isAlone = isMobile && !!question;
  // Not while a question is up: the tab's place is kept for the way back.
  const scroller = useTabScroll(tab, isReady && !isAlone, card !== null);
  if (isAlone) return question;
  // At the foot, above the bar where there is one.
  const line = isMobile && version && <VersionLine version={version} isTouch />;
  // Centred on the title's line. A tab's title keeps this width free and wraps before it.
  const corner = isMobile && (
    <div ref={keepRoom} style={{position: 'absolute', top: -4, insetInlineEnd: 0}}>
      <HStack gap={1} vAlign="center">
        {startNew}
        <AppearanceToggle onChoose={onAppearance} size="md" />
      </HStack>
    </div>
  );
  // A goal's own page has Change in that place, as drawn (#2166); its lists keep the corner.
  const hasCorner = !(tab === 'goals' && card?.startsWith('goal:'));
  // Panes fills the window; a phone's agent screen has no bar under it, as a question has none.
  if (tab === 'panes') {
    return (
      <Layout
        height="fill"
        content={
          <LayoutContent ref={scroller} padding={0}>
            <div style={{display: 'flex', flexDirection: 'column', height: '100%'}}>
              {alerts}
              {/* The list has the phone's corner buttons; an agent's screen, like a question's, has not. */}
              <div style={{flex: 1, minHeight: 0, position: 'relative'}}>
                {children}
                {card === null && corner && <div style={{position: 'absolute', top: 'var(--spacing-4)', insetInline: 'var(--spacing-4)'}}>{corner}</div>}
              </div>
            </div>
          </LayoutContent>
        }
        footer={
          isMobile ? (
            <>
              {line}
              {(card === null || coordinator.isThere) && <TabBar tab={tab} waiting={waiting} coordinator={coordinator} />}
            </>
          ) : undefined
        }
      />
    );
  }
  return (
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
              {hasCorner && corner}
            </div>
          </VStack>
        </LayoutContent>
      }
      footer={
        isMobile ? (
          <>
            {line}
            <TabBar tab={tab} waiting={waiting} coordinator={coordinator} />
          </>
        ) : undefined
      }
    />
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
  // Finished tasks older than a day are sent once something that shows them is opened (#2405).
  const [isWeekAsked, setWeekAsked] = useState(false);
  const path = isAllAsked ? '/board?all=1' : isWeekAsked ? '/board' : '/board?ended=1d';
  const live = useUnsentKept(useBoard(token, path, onRefused));
  // The other tabs' file: asked for once the board is drawn, so that a tab pressed later is there;
  // at once on such a tab's own address.
  const isLateTab = tab !== 'inbox' && tab !== 'more';
  const part = useLate(isLateTab || !!live.data);
  const isComing = isLateTab && !part.late;
  const version = useNewVersion(live.page);
  const calm = useOnceCalm(version.state !== null) ? version : null;
  const all = {isAsked: isAllAsked, isShown: live.path === '/board?all=1', toggle: () => setAllAsked(was => !was)};
  // A hub from before names no `ended_days`: it sends the 7 days.
  const isOlderHere = !live.data?.task_window?.ended_days;
  const wantOlder = useCallback(() => setWeekAsked(true), []);
  const older = useMemo(() => ({isHere: isOlderHere, error: live.error, want: wantOlder, retry: askBoard}), [isOlderHere, live.error, wantOlder]);
  const mine = useAnswers();
  useTaskTruth(live.data, live.askedAt);
  let count = live.data ? inboxCount(live.data) : undefined;
  // A question with an answer on its way no longer waits for the person.
  const open = (live.data?.inbox ?? []).filter(i => !i.answer && !i.isKept);
  if (count !== undefined) count -= open.filter(i => folded(i, mine[i.id])).length;
  const item = tab === 'inbox' && address.card ? live.data?.inbox?.find(i => i.id === address.card) : undefined;
  const {filter, cards} = useKept();
  // What stands in the Inbox for goals fills it too: then there is no prompt, and Start new stays.
  const goalsAsk = (live.data?.goals?.waiting.length ?? 0) + (live.data?.goals?.fresh.length ?? 0) + (live.data?.goals?.noted.length ?? 0) + (live.data?.goals?.counts.proposed ?? 0) + Number(!!live.data?.goals?.decisionsFailed);
  const isPromptPage =
    tab === 'inbox' && !!live.data && !goalsAsk && isEmptyInbox(live.data.inbox ?? [], Date.now() + live.skew, id => mine[id] !== undefined || cards[id]?.isChanging === true);
  // As the empty Inbox: the empty Goals list has Start new in the middle, so none in the corner.
  const goals = live.data?.goals;
  const isNoGoalPage = tab === 'goals' && (address.card === null || address.card === 'leads') && !!goals && !hasGoals(goals);
  const hasOwnStart = isPromptPage || isNoGoalPage;
  const {label} = VIEWS[tab];
  // The menu stays as the person left it: one choice for every tab, kept over a reload.
  const [isFolded, setFolded] = useState(() => load(MENU) === 'folded');
  const fold = (next: boolean) => {
    setFolded(next);
    save(MENU, next ? 'folded' : null);
  };
  const looks = live.data ? looksOf(live.data) : {};
  // Which folded groups the person opened; the one with the tab shown is always open.
  const [opened, setOpened] = useState<Record<string, boolean>>({});
  const sideItem = (id: Tab) => (
    <Hinted key={id} label={VIEWS[id].label} of={keyFor('go', id)}>
      <SideNavItem
        label={VIEWS[id].label}
        icon={VIEWS[id].icon}
        href={`#${tabAddress(id)}`}
        isSelected={id === tab}
        // Only the Inbox has a number.
        endContent={id === 'inbox' ? (count === undefined ? undefined : <Badge label={count} variant={count > 0 ? 'error' : 'neutral'} />) : looks[id] ? <Look /> : undefined}
      />
    </Hinted>
  );
  // How many wait, in the tab's title and on its icon: seen with another tab in front.
  const waiting = count ?? 0;
  const coordinator = useCoordinator(live.data, token, address.card, tab);
  useEffect(() => {
    document.title = `${waiting ? `(${waiting}) ` : ''}${label} · agent-fleet board`;
  }, [label, waiting]);
  useEffect(() => (waiting ? marked() : undefined), [waiting > 0]);

  return (
    <OlderContext.Provider value={older}>
    <AppShell
      contentPadding={0}
      // No drawer and no menu button: a phone has the bar at the bottom.
      mobileNav={false}
      sideNav={
        <SideNav
          collapsible={{isCollapsed: isFolded, onCollapsedChange: fold}}
          resizable={{defaultWidth: 240, minWidth: 200, maxWidth: 360}}
          header={<SideNavHeading heading="agent-fleet" headingHref="#inbox" icon={<Icon icon={Ship} size="lg" />} />}
          footerIcons={
            <>
              <IconButton label="Sign out" tooltip="Sign out: forget the token in this browser" variant="ghost" size="sm" icon={<Icon icon={LogOut} />} onClick={onSignOut} />
              <AppearanceToggle onChoose={onAppearance} />
            </>
          }
          footer={
            <>
              <VersionInMenu version={version} isFolded={isFolded} />
              <LiveStatus live={live} isDotOnly={isFolded} />
            </>
          }>
          <SideNavSection title="Views" isHeaderHidden>
            {SIDE.map(sideItem)}
          </SideNavSection>
          <SideNavSection title="Folded" isHeaderHidden>
            {FOLDED.map(group => {
              const isOpen = opened[group.title] || group.tabs.includes(tab);
              return [
                // The folded menu draws a group as one icon: the tab one stands on has its own.
                ...(isFolded && group.tabs.includes(tab) ? [sideItem(tab)] : []),
                <SideNavItem
                  key={group.title}
                  label={group.title}
                  // The folded menu draws a row by its icon alone.
                  icon={isFolded ? GROUP_ICON[group.title] : undefined}
                  collapsible={{isCollapsed: !isOpen, onCollapsedChange: next => setOpened(was => ({...was, [group.title]: !next}))}}
                  endContent={!isOpen && group.tabs.some(id => looks[id]) ? <Look /> : undefined}>
                  {group.tabs.map(sideItem)}
                </SideNavItem>,
              ];
            })}
          </SideNavSection>
          {/* Not on a paired phone, which the app signs in as `phone`: the hub refuses it there. */}
          {token !== 'phone' && (
            <SideNavSection title="Phones" isHeaderHidden>
              <ConnectPhone token={token} />
            </SideNavSection>
          )}
        </SideNav>
      }>
      <VersionSaid version={version} />
      <BoardKeys board={live.data} views={VIEWS} onAppearance={onAppearance} onSignOut={onSignOut} />
      {/* Keyed, so a change of tab closes its window. */}
      {live.data?.given && <StartNew key={tab} given={live.data.given} isPromptPage={isPromptPage} />}
      <AgentLinks board={live.data} token={token}>
      <HasStart.Provider value={!!live.data?.given && !hasOwnStart}>
        <Body
          tab={tab}
          // A Tasks address holds filters and an order, not a card to scroll to.
          card={tab === 'tasks' ? null : address.card}
          // Not before the tab's code is there: the place kept for it is in what it draws.
          isReady={live.data !== null && !isComing}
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
                // No version line here: it would push the question down under its reader. It
                // stands on the list they go back to.
                banner={live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              />
          )
        }
        waiting={waiting}
        coordinator={coordinator}
        onAppearance={onAppearance}
        version={calm}
        startNew={live.data?.given && !hasOwnStart && <StartButton />}
        alerts={
          live.data && (
            <>
              {live.error && <StaleBanner loadedAt={live.loadedAt} error={live.error} />}
              <Alerts board={live.data} tab={tab} token={token} />
            </>
          )
        }>
        {tab === 'more' ? (
          <More views={VIEWS} looks={looks} status={<LiveStatus live={live} />} onSignOut={onSignOut} />
        ) : (
          <VStack gap={6} height={tab === 'panes' ? '100%' : undefined}>
            {/* A tab draws its own header, once there is a board to draw. */}
            {(!live.data || isComing) && <Heading level={1}>{label}</Heading>}
            <View tab={tab} token={token} address={address} filter={filter} all={all} live={live} part={part} />
          </VStack>
        )}
      </Body>
      </HasStart.Provider>
      </AgentLinks>
    </AppShell>
    </OlderContext.Provider>
  );
}
