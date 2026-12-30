// The Rules tab (#2823): who decides what in every project the board shows, on one table, and the
// models once under it. A project's name opens its own screen (`Rules.tsx`). Each project is asked
// by itself, so one that is slow or cannot be read holds up no other.
import {useState, type ReactNode} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Grid} from '@astryxdesign/core/Grid';
import {HStack, StackItem, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Selector} from '@astryxdesign/core/Selector';
import {proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {ExtLink} from '../ExtLink.tsx';
import {GOAL_PATHS, postModels, type Rules, type Waits} from '../goals.ts';
import {rulesAddress, short} from '../goalsView.ts';
import {usePanes} from '../OpenPane.tsx';
import {Page} from '../Page.tsx';
import {askError, askSoon, isSettled, useAskedEach} from '../useAsked.ts';
import {Note, NotSaved, Window} from './GoalActs.tsx';
import {Dim, TALL} from './goalParts.tsx';
import {RepoRules, Unread} from './Rules.tsx';
import type {TabProps} from './tab.ts';

/** Who says yes to a merge, in the words of a cell. */
const MERGE = {ask: 'You, each one', visible: 'You, for what a user sees', leads: 'Goal lead', never: 'People, not the fleet'} as const;

/** One cell of the table: what holds, and where a Save waits, what comes of it, in a few words. */
function Holds({now, next, waits}: {now: string; /** What the Save asked for. */ next?: string; waits?: Waits}) {
  const words = (w: string) => <Text weight={w.startsWith('You') ? 'semibold' : 'normal'}>{w}</Text>;
  if (!waits) return words(now);
  const pr = <ExtLink href={waits.url} hasUnderline>{`#${waits.number}`}</ExtLink>;
  const line = (before: ReactNode, after: string) => <Text display="block" wordBreak="break-word">{before}{pr}{after}</Text>;
  if (waits.is === 'open' && !waits.holds) return waits.mine ? line(`${next} once you merge `, '') : line(`${next} once `, ' merges');
  const said =
    waits.is === 'moved'
      ? line('', ' changed after your yes')
      : waits.is === 'closed'
        ? line('', ' was closed')
        : waits.is === 'merged'
          ? line('', ' is merged, in a minute')
          : line('', waits.mine ? ' waits for your merge' : ' waits to merge');
  return (
    <VStack gap={0.5}>
      {words(now)}
      {said}
    </VStack>
  );
}

type Project = {id: string; name: string; rules: Rules | null; /** Why it cannot be read. */ error?: string};

/** A rule of a project, by the key its Save writes. */
function Decides({rules, rule}: {rules: Rules; rule: string}) {
  const row = rules.rows.find(r => r.key === rule);
  if (!row) return null;
  return <Holds now={row.who} next={row.waits?.value === 'you' ? 'You' : 'Goal lead'} waits={row.waits} />;
}

const COLUMNS = [
  ['user_sees', 'What a user sees'],
  ['deploy', 'Deploy'],
  ['test_server', 'Test server'],
] as const;

function Merge({rules}: {rules: Rules}) {
  const next = rules.waits && MERGE[rules.waits.value as keyof typeof MERGE];
  return <Holds now={rules.mode ? MERGE[rules.mode.word] : 'Not set'} next={next} waits={rules.waits} />;
}

/** The name of who leads, which opens its pane; a gone one stays yellow. */
function LedBy({rules, paneOf, isTall}: {rules: Rules; paneOf: (agent: string) => string | null; isTall?: boolean}) {
  const lead = rules.projectLead;
  if (!lead) return <Text color="secondary">Nobody</Text>;
  const pane = lead.gone ? null : paneOf(lead.agent);
  const name = <span style={lead.gone ? {color: 'var(--color-text-yellow)'} : undefined}>{lead.gone ? `${short(lead.agent)}, gone` : short(lead.agent)}</span>;
  return pane ? <Link href={pane} color="primary" hasUnderline style={isTall ? TALL : undefined}>{name}</Link> : <Text wordBreak="break-word">{name}</Text>;
}

const Name = ({name, isTall}: {name: string; /** A finger presses it. */ isTall?: boolean}) => (
  <Link href={rulesAddress(name)} color="primary" hasUnderline style={isTall ? TALL : undefined}>
    <Text type="code" weight="semibold" wordBreak="break-word">{name}</Text>
  </Link>
);

const cannot = (p: Project) => (p.error ? `Cannot be read: ${p.error}` : 'Reading…');

function Projects({projects, paneOf}: {projects: Project[]; paneOf: (agent: string) => string | null}) {
  const {isMobile} = useAppShellMobile();
  if (isMobile) {
    const line = (label: string, value: ReactNode) => (
      <HStack key={label} gap={3} hAlign="between" vAlign="center">
        <Text color="secondary">{label}</Text>
        <div style={{textAlign: 'end', minWidth: 0}}>{value}</div>
      </HStack>
    );
    return (
      <VStack gap={2}>
        {projects.map(p => (
          <Card key={p.id} padding={3}>
            <VStack gap={1}>
              <HStack>
                <Name name={p.name} isTall />
              </HStack>
              {p.rules ? (
                <>
                  {line('Merge', <Merge rules={p.rules} />)}
                  {COLUMNS.map(([key, label]) => line(label, <Decides rules={p.rules!} rule={key} />))}
                  {line('Project lead', <LedBy rules={p.rules} paneOf={paneOf} isTall />)}
                </>
              ) : (
                <Dim>{cannot(p)}</Dim>
              )}
            </VStack>
          </Card>
        ))}
      </VStack>
    );
  }
  const columns: TableColumn<Project>[] = [
    {key: 'name', header: 'Project', width: proportional(1.2), renderCell: p => <Name name={p.name} />},
    {key: 'merge', header: 'Merge', width: proportional(1.6), renderCell: p => (p.rules ? <Merge rules={p.rules} /> : <Dim>{cannot(p)}</Dim>)},
    ...COLUMNS.map(([key, label]): TableColumn<Project> => ({key, header: label, width: proportional(1.1), renderCell: p => p.rules && <Decides rules={p.rules} rule={key} />})),
    {key: 'lead', header: 'Project lead', width: proportional(1.1), renderCell: p => p.rules && <LedBy rules={p.rules} paneOf={paneOf} />},
  ];
  return (
    <Card padding={0}>
      <Table idKey="id" data={projects} columns={columns} verticalAlign="top" />
    </Card>
  );
}

/** A role's model on this computer, and the project to write it through: one whose repository
 * does not set the role itself. */
type Shared = {role: string; model: string; key?: string; from: string[]};

/** Which class each role starts on, saved in the settings of the fleet's computer. */
function ModelsWindow({models, choices, token, onClose}: {models: Shared[]; choices: NonNullable<Rules['choices']>; token: string; onClose: () => void}) {
  const settable = models.flatMap(m => (m.key && m.from.length ? [{key: m.key, role: m.role, from: m.from, was: choices.find(c => c.model === m.model)?.class}] : []));
  const [chosen, setChosen] = useState<Record<string, string>>({});
  const [press, setPress] = useState<{isSending?: boolean; error?: string; saved?: string}>({});
  const save = async () => {
    const changed = settable.filter(r => chosen[r.key] !== undefined && chosen[r.key] !== r.was);
    if (!changed.length) return onClose();
    setPress({isSending: true});
    // One write through a project that takes them all; with none such, one for each it needs.
    const one = changed[0].from.find(p => changed.every(r => r.from.includes(p)));
    const through = (r: (typeof changed)[number]) => one ?? r.from[0];
    const saved: string[] = [];
    for (const from of new Set(changed.map(through))) {
      const mine = changed.filter(r => through(r) === from);
      const error = await postModels(token, from, Object.fromEntries(mine.map(r => [r.key, chosen[r.key]])));
      if (error !== null) {
        const rest = changed.map(r => r.role).filter(role => !saved.includes(role));
        return setPress({error, saved: saved.length ? `Saved: ${saved.join(', ')}. Not saved: ${rest.join(', ')}.` : undefined});
      }
      saved.push(...mine.map(r => r.role));
      askSoon(GOAL_PATHS.rules(from), token);
    }
    onClose();
  };
  return (
    <Window
      title="Models"
      onClose={onClose}
      foot={
        <>
          {press.error !== undefined && <NotSaved error={press.error} words={press.saved} />}
          <HStack gap={2} hAlign="end" wrap="wrap">
            <Button label="Cancel" variant="ghost" onClick={onClose} />
            <Button label="Save" variant="primary" isLoading={press.isSending} isDisabled={press.isSending} onClick={() => void save()} />
          </HStack>
          <Note>Set in: Your settings, for all projects on the fleet’s computer</Note>
        </>
      }>
      {settable.map(r => <Selector key={r.role} label={r.role} value={chosen[r.key] ?? r.was} onChange={v => setChosen({...chosen, [r.key]: v})} options={choices.map(c => ({value: c.class, label: c.model}))} />)}
      {models.some(m => m.role === 'Implementer') && <Note>Implementer: the lead picks by the task.</Note>}
    </Window>
  );
}

/** The same in every project, but where a repository sets a role itself: that one is named under. */
function Models({projects, token}: {projects: Project[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const all = projects.flatMap(p => (p.rules?.models ?? []).map(m => ({...m, project: p.name})));
  const models: Shared[] = [...new Set(all.map(m => m.role))].map(role => {
    const mine = all.find(m => m.role === role && !m.repo);
    return {role, model: mine?.model ?? 'Set by each repository', key: mine?.key, from: all.filter(m => m.role === role && !m.repo).map(m => m.project)};
  });
  if (!models.length) return null;
  const choices = projects.find(p => p.rules?.choices?.length)?.rules?.choices;
  const isWritten = projects.some(p => p.rules?.writes);
  return (
    <VStack gap={2}>
      <HStack gap={3} vAlign="center">
        <StackItem size="fill" style={{minWidth: 0}}>
          <Heading level={2}>Models, the same in every project</Heading>
        </StackItem>
        {isWritten && choices && (
          // The heading gives way, not the button.
          <div style={{flexShrink: 0}}>
            <Button size={isMobile ? 'lg' : 'sm'} variant="secondary" label="Change" onClick={() => setOpen(true)} />
          </div>
        )}
      </HStack>
      {isOpen && choices && <ModelsWindow models={models} choices={choices} token={token} onClose={() => setOpen(false)} />}
      <Card padding={3}>
        <Grid columns={isMobile ? 2 : 4} gap={3}>
          {models.map(m => (
            <VStack key={m.role} gap={0.5}>
              <Text type="supporting" color="secondary">{m.role}</Text>
              <Text weight="semibold">{m.model}</Text>
            </VStack>
          ))}
        </Grid>
      </Card>
      {all.flatMap(m => (m.repo ? [
        <Text key={`${m.project} ${m.role}`} display="block" wordBreak="break-word">
          {`${m.project} sets ${m.role} itself: ${m.model}, in `}
          {m.repo.link ? <ExtLink href={m.repo.link} hasUnderline>{m.repo.file}</ExtLink> : m.repo.file}
          {'.'}
        </Text>,
      ] : []))}
    </VStack>
  );
}

function All({names, token}: {names: string[]; token: string}) {
  const paths = names.map(GOAL_PATHS.rules);
  const read = useAskedEach<Rules>(paths, token, 10000, true);
  const paneOf = usePanes(token, true);
  const projects = names.map((name, i): Project => ({id: name, name, rules: read[i], error: !read[i] && isSettled(paths[i], token) ? (askError(paths[i], token) ?? 'the hub did not answer') : undefined}));
  const isUnread = projects.some(p => p.rules && !p.rules.writes);
  return (
    <Page title="Rules">
      <VStack gap={4}>
        {isUnread && <Unread />}
        {projects.length ? <Projects projects={projects} paneOf={paneOf} /> : <EmptyState headingLevel={2} isCompact title="No project yet" description="Every project with a goal or open work shows here." />}
        <Models projects={projects} token={token} />
        <Text display="block">
          <Text weight="semibold">Always yours:</Text>
          {' money, new keys and access; publishing in your name, customer data, production; weaker protection, loss of unique work; a new goal and its end.'}
        </Text>
      </VStack>
    </Page>
  );
}

export function RulesTab({board, token, card}: TabProps) {
  const {goals} = board;
  if (!goals) {
    return (
      <Page title="Rules">
        <EmptyState headingLevel={2} title="This hub is older than the Rules screen" description="Update it to see them." />
      </Page>
    );
  }
  if (card) return <RepoRules key={card} project={card} token={token} leads={goals.leads} />;
  return <All names={goals.projects.map(p => p.name)} token={token} />;
}
