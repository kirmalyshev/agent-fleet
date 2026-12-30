// The rules of a project's repository (#2823): who says yes to its merges, and who decides what.
import {useEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {CheckboxInput} from '@astryxdesign/core/CheckboxInput';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {RadioList, RadioListItem} from '@astryxdesign/core/RadioList';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {pixel, proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {GOAL_PATHS, postRule, postWho, type Rules, type Waits} from '../goals.ts';
import {askError, askSoon, isSettled, useAsked} from '../useAsked.ts';
import {ExtLink} from '../ExtLink.tsx';
import {short} from '../goalsView.ts';
import {decisionsAddress} from './Decisions.tsx';
import {Failed, Foot, Note, NotSaved, usePress, Window} from './GoalActs.tsx';
import {Crumb, Dim} from './goalParts.tsx';

const CHOICES: readonly (readonly [string, string, string?])[] = [
  ['ask', 'Ask me every time', 'Your yes for each one'],
  ['visible', 'Ask me about what a user sees', 'You: screens and texts. Leads: the rest'],
  ['leads', 'Leads decide', 'Tests and another agent’s review still have to pass'],
  ['never', 'The fleet does not merge', 'People merge'],
];

type Line = Rules['rows'][number] & {id: string};

const hasWhen = ({writes, mode}: Rules) => writes || !!mode;

/** `writes` is the switch: off, the screen says what holds and offers no press. */
function When({rules, token, value, onChange}: {rules: Rules; token: string; value: string; onChange: (word: string) => void}) {
  const {writes, mode} = rules;
  if (!hasWhen(rules)) return null;
  return (
    <VStack gap={2}>
      <Heading level={2}>Who says yes to a merge</Heading>
      <Card padding={4}>
        <VStack gap={2}>
          <RadioList label="Who says yes to a merge" isLabelHidden value={value} onChange={onChange} isDisabled={!writes}>
            {CHOICES.map(([word, label, description]) => <RadioListItem key={word} value={word} label={label} description={description} />)}
          </RadioList>
          {!writes && mode && <Text type="supporting" color="secondary">{`Set in: ${mode.from === 'repository' ? 'Repository' : 'Your settings'}`}</Text>}
          {writes && <Save rules={rules} token={token} mode={value} />}
        </VStack>
      </Card>
    </VStack>
  );
}

/** `seen`: the pull request that stood under the Save when it was pressed. */
type Press = {at: 'idle'} | {at: 'sending'; mode: string} | {at: 'done'; mode: string; seen: string} | {at: 'failed'; mode: string; error: string};

const signOf = (waits?: Waits) => (waits ? `${waits.number} ${waits.is}` : '');
/** A pull request of a Save that is not merged or closed. */
const isWaiting = (waits?: Waits): waits is Waits => waits?.is === 'open' || waits?.is === 'moved';
const wordOf = (value: string) => (value === 'you' ? 'You' : value === 'lead' ? 'Goal lead' : (CHOICES.find(([word]) => word === value)?.[1] ?? value));

/** That a Save's pull request waits, for what, and how it is taken back. */
function Waiting({waits}: {waits: Waits}) {
  const link = <ExtLink href={waits.url} hasUnderline>{`${waits.holds ? 'pull request' : 'Pull request'} #${waits.number}`}</ExtLink>;
  return (
    <Text display="block">
      {waits.holds ? (
        <>
          {`“${wordOf(waits.value)}” holds here already. Closing `}
          {link}
          {' keeps it out of the repository’s file.'}
        </>
      ) : (
        <>
          {link}
          {` waits for “${wordOf(waits.value)}”. Closing it there takes it back.`}
        </>
      )}
    </Text>
  );
}

/** What became of a Save, where it was pressed. `mode`: the merge mode's, not a row's. */
function Saved({waits, mode}: {waits?: Waits; mode?: true}) {
  if (!waits) return null;
  const {is, value, mine, holds} = waits;
  const link = (word: string) => <ExtLink href={waits.url} hasUnderline>{`${word} #${waits.number}`}</ExtLink>;
  const [pr, Pr] = [link('pull request'), link('Pull request')];
  const then = mode ? 'The new rule holds' : value === 'you' ? 'You decide again' : 'The goal lead decides';
  const again = mode ? 'choose it and press Save again' : 'press Change to save again';
  // Orange where the person has something to do before it goes on.
  const isTheirs = is === 'moved' || (is === 'open' && mine && !holds);
  const dot = isTheirs ? 'var(--color-text-orange)' : is === 'open' || is === 'merged' ? 'var(--color-success)' : undefined;
  return (
    <Text display="block">
      {dot && <span aria-hidden="true" style={{color: dot}}>● </span>}
      {is === 'moved' && (
        <>
          {Pr}
          {mine ? ' changed after your yes. Look at it before you merge it.' : ` changed after your yes. It waits for your yes again: ${holds ? 'press Save again' : again}.`}
        </>
      )}
      {is === 'closed' && (
        <>
          {Pr}
          {holds ? ' was closed. The rule still holds here; the repository’s file does not say it.' : ` was closed. Nothing changed; ${again}.`}
        </>
      )}
      {is === 'merged' && (
        <>
          {Pr}
          {' is merged. It holds in a minute.'}
        </>
      )}
      {is === 'open' && holds && (
        <>
          {'Saved. It holds now; '}
          {pr}
          {mine ? ' puts it in the repository once you merge it.' : ' puts it in the repository. Nothing for you to do.'}
        </>
      )}
      {is === 'open' && !holds && mine && (
        <>
          {'Saved. Merge '}
          {pr}
          {`, then ${then[0]!.toLowerCase()}${then.slice(1)}.`}
        </>
      )}
      {is === 'open' && !holds && !mine && (
        <>
          {`Saved. ${then} once `}
          {pr}
          {' merges. Nothing for you to do.'}
        </>
      )}
    </Text>
  );
}

/** One press that writes a merge rule: `sending` until the hub answers. */
function useRulePress(token: string, project: string, save?: true) {
  const [press, setPress] = useState<Press>({at: 'idle'});
  const send = async (mode: string, seen = '') => {
    setPress({at: 'sending', mode});
    const error = await postRule(token, project, mode, save);
    if (error !== null) return setPress({at: 'failed', mode, error});
    askSoon(GOAL_PATHS.rules(project), token);
    setPress({at: 'done', mode, seen});
  };
  return {press, send};
}

/** The chosen mode as a pull request. */
function Save({rules, token, mode}: {rules: Rules; token: string; mode: string}) {
  const {isMobile} = useAppShellMobile();
  const {press, send} = useRulePress(token, rules.project, true);
  // A pull request that moved since the yes is saved again, also where its mode holds already.
  const isAgain = rules.waits?.is === 'moved' && !rules.waits.mine && rules.waits.value === mode;
  const waits = rules.waits;
  // The choice that holds, while a pull request waits for another: the hub says how to undo it.
  const isBack = isWaiting(waits) && waits.value !== mode && mode === rules.mode?.word;
  // A pull request that was closed or moved since the press can be saved again at once.
  const isGone = (waits?.is === 'closed' || waits?.is === 'moved') && press.at === 'done' && press.seen !== signOf(waits);
  const isTaken = press.at === 'done' && press.mode === mode && !isGone;
  // Off while it runs; else for the choice that holds, and for the mode it has already taken.
  const isOff = !mode || press.at === 'sending' || (!isAgain && !isBack && (mode === rules.mode?.word || isTaken));
  const save = () => void send(mode, signOf(waits));
  return (
    <VStack gap={1}>
      <HStack><Button variant="primary" size={isMobile ? 'lg' : 'md'} label="Save" isDisabled={isOff} onClick={save} /></HStack>
      <Text type="supporting" color="secondary">{`Opens a pull request in ${rules.project}. Saving is your yes to it.`}</Text>
      {press.at === 'failed' && <NotSaved error={press.error} onRetry={isOff ? undefined : save} />}
      <Saved waits={rules.waits} mode />
      {isWaiting(waits) && <Waiting waits={waits} />}
    </VStack>
  );
}

/** The repository's own file asks for a looser rule than yours. */
function Asked({rules, token}: {rules: Rules; token: string}) {
  const {isMobile} = useAppShellMobile();
  // Once taken, the box goes with the next reading.
  const {press, send} = useRulePress(token, rules.project);
  // Which of the two was pressed: “Try again” sends what it says now.
  const [isKept, setKept] = useState(false);
  const take = (kept: boolean) => {
    setKept(kept);
    void send(kept ? rules.mode!.word : rules.asked!);
  };
  const isOff = press.at === 'sending' || press.at === 'done';
  const wanted = CHOICES.find(([word]) => word === rules.asked)?.[1];
  if (!wanted) return null;
  const size = isMobile ? ('lg' as const) : ('sm' as const);
  return (
    <Card variant="yellow" padding={4}>
      <VStack gap={2}>
        <Text display="block">
          <Text weight="semibold">{`The repository asks for “${wanted}”.`}</Text>
          {` That is softer than your setting, so ${rules.writes ? 'it is off until you say yes' : 'yours holds'}.`}
        </Text>
        {rules.writes && (
          <HStack gap={2} wrap="wrap">
            <Button size={size} variant="primary" label="Allow it" isDisabled={isOff} onClick={() => take(false)} />
            <Button size={size} variant="secondary" label="Keep mine" isDisabled={isOff} onClick={() => take(true)} />
          </HStack>
        )}
        {press.at === 'failed' && <NotSaved error={press.error} onRetry={() => take(isKept)} />}
      </VStack>
    </Card>
  );
}

/** Where a row is set, said only where it is not the default. */
const FROM: Partial<Record<Line['source'], string>> = {'Your settings': 'from your settings', Repository: 'from the repository', 'Repository, waits for your yes': 'from the repository, waits for your yes'};

/** A row's Save, kept by the row: a late answer is its row's, whatever window is open. */
type Sent = {isSending?: boolean; error?: string};

/** Who decides one row, as a pull request of the repository. */
function RowWindow({row, project, press, onSave, onClose}: {row: Line; project: string; press: Sent; onSave: (who: 'you' | 'lead', takes: boolean) => void; onClose: () => void}) {
  const was = row.who === 'You' ? 'you' : 'lead';
  const [who, setWho] = useState<'you' | 'lead'>(was);
  // Never ticked for the person.
  const [isUnkept, setUnkept] = useState(false);
  const takes = !!row.elsewhere && who === 'lead';
  const waits = isWaiting(row.waits) ? row.waits : undefined;
  // What holds, saved while a pull request waits for the other: the hub says how to undo it.
  const isBack = !!waits && waits.value !== who && who === was;
  const save = () => (who === was && !isBack ? onClose() : onSave(who, takes));
  return (
    <Window
      title={row.decision}
      onClose={onClose}
      foot={
        <>
          {press.error !== undefined && <NotSaved error={press.error} />}
          <HStack gap={2} hAlign="end" wrap="wrap">
            <Button label="Cancel" variant="ghost" onClick={onClose} />
            <Button label="Save" variant="primary" isLoading={press.isSending} isDisabled={press.isSending || (takes && !isUnkept)} onClick={save} />
          </HStack>
          {!isBack && <Note>{row.noPull && who === 'lead' ? `No pull request: ${project} says so already. Saving is your yes to it.` : `Opens a pull request in ${project}. Saving is your yes to it.`}</Note>}
        </>
      }>
      {waits && <Waiting waits={waits} />}
      <RadioList label="Who decides" value={who} onChange={v => setWho(v as 'you' | 'lead')}>
        <RadioListItem value="you" label="You" description="It comes to you as a question" />
        <RadioListItem value="lead" label="Goal lead" description="The lead decides, and writes down why" />
      </RadioList>
      {row.elsewhere && (
        <VStack gap={1}>
          <Text display="block">Your settings on the fleet’s computer keep this one yours.</Text>
          {takes && (
            <CheckboxInput
              label="Stop keeping it yours, for all projects on the fleet’s computer"
              description={row.elsewhere === 'Goal lead' ? 'In every other project that does not say otherwise, the lead decides from this Save on.' : 'Other projects still ask you, unless you gave it away there too.'}
              value={isUnkept}
              onChange={setUnkept}
            />
          )}
        </VStack>
      )}
    </Window>
  );
}

function Who({rules, token}: {rules: Rules; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [open, setOpen] = useState<string>();
  const [sent, setSent] = useState<Record<string, Sent>>({});
  const put = (id: string, next: Sent) => setSent(all => ({...all, [id]: next}));
  const shut = (id: string) => setOpen(now => (now === id ? undefined : now));
  const save = async (row: Line, who: 'you' | 'lead', takes: boolean) => {
    put(row.id, {isSending: true});
    const error = await postWho(token, rules.project, row.key!, who, takes);
    if (error !== null) return put(row.id, {error});
    put(row.id, {});
    askSoon(GOAL_PATHS.rules(rules.project), token);
    shut(row.id);
  };
  // Closed by the person: a refusal they saw is gone, one still to come is said on the row.
  const cancel = (id: string) => {
    if (!sent[id]?.isSending) put(id, {});
    shut(id);
  };
  const late = (r: Line) => r.id !== open && sent[r.id]?.error !== undefined && <NotSaved error={sent[r.id]!.error!} />;
  const lines: Line[] = rules.rows.map(r => ({...r, id: r.decision}));
  const chosen = lines.find(r => r.id === open);
  const act = (r: Line) => {
    if (r.source === 'Built in') return <Text type="supporting" color="secondary">cannot be changed</Text>;
    return rules.writes && !!r.key && <Button size={isMobile ? 'lg' : 'sm'} variant="secondary" label="Change" onClick={() => setOpen(r.id)} />;
  };
  const from = (r: Line) => FROM[r.source] && <Dim>{FROM[r.source]!}</Dim>;
  // Only a lead writes its decisions down.
  const who = (r: Line) => (
    <VStack gap={0.5} hAlign="start">
      <Text weight="semibold">{r.who}</Text>
      {r.who === 'Goal lead' && <Link href={`${decisionsAddress(rules.project)}/leads`} type="supporting" hasUnderline>Decided so far</Link>}
    </VStack>
  );
  const columns: TableColumn<Line>[] = [
    {key: 'decision', header: 'Decision', width: proportional(3), renderCell: r => (
      <VStack gap={0.5}>
        <Text wordBreak="break-word">{r.decision}</Text>
        {from(r)}
        <Saved waits={r.waits} />
        {late(r)}
      </VStack>
    )},
    {key: 'who', header: 'Who decides', width: proportional(1), renderCell: who},
    {key: 'act', header: '', width: pixel(160), renderCell: act},
  ];
  return (
    <VStack gap={2}>
      <Heading level={2}>Who decides what</Heading>
      {chosen && <RowWindow key={chosen.id} row={chosen} project={rules.project} press={sent[chosen.id] ?? {}} onSave={(who, takes) => void save(chosen, who, takes)} onClose={() => cancel(chosen.id)} />}
      {isMobile ? (
        <VStack gap={2}>
          {lines.map(r => (
            <Card key={r.id} padding={3}>
              <VStack gap={1}>
                <Text display="block">{r.decision}</Text>
                {from(r)}
                <HStack gap={3} vAlign="center" wrap="wrap">
                  {who(r)}
                  {act(r)}
                </HStack>
                <Saved waits={r.waits} />
                {late(r)}
              </VStack>
            </Card>
          ))}
        </VStack>
      ) : (
        <Card padding={0}>
          <Table idKey="id" data={lines} columns={columns} verticalAlign="top" />
        </Card>
      )}
    </VStack>
  );
}

/** "Who leads": the lead it has, the leads that are up, or nobody. */
function WhoLeads({rules, leads, token, onClose}: {rules: Rules; leads: string[]; token: string; onClose: () => void}) {
  const now = rules.projectLead?.agent ?? '';
  const [lead, setLead] = useState(now);
  const press = usePress(token);
  const save = () =>
    void press.send({do: 'lead', project: rules.project, lead: lead || undefined}, () => {
      askSoon(GOAL_PATHS.rules(rules.project), token);
      onClose();
    });
  const title = `Who leads ${rules.project}`;
  return (
    <Window title={title} onClose={onClose} foot={<><Failed press={press} again={false} /><Foot onClose={onClose} press={press} label="Save" onPress={save} /></>}>
      {/* Room for the focus ring of the first and the last. */}
      <div style={{padding: 'var(--spacing-1)'}}>
        <RadioList label={title} isLabelHidden value={lead} onChange={setLead}>
          {[...(now ? [now] : []), ...leads.filter(a => a !== now)].map(a => <RadioListItem key={a} value={a} label={short(a)} />)}
          <RadioListItem value="" label="Nobody" description="Questions go to the coordinator" />
        </RadioList>
      </div>
    </Window>
  );
}

function ProjectLead({rules, leads, token}: {rules: Rules; leads: string[]; token: string}) {
  const {isMobile} = useAppShellMobile();
  const [isOpen, setOpen] = useState(false);
  const lead = rules.projectLead;
  return (
    <VStack gap={2}>
      <Heading level={2}>Project lead</Heading>
      <Card padding={4}>
        <HStack gap={3} vAlign="center" hAlign="between" wrap="wrap">
          <VStack gap={0.5}>
            <HStack gap={2} vAlign="center" wrap="wrap">
              <Text type="code" weight="semibold" color={lead ? undefined : 'secondary'}>{lead ? short(lead.agent) : 'Nobody'}</Text>
            </HStack>
            <Dim>{lead ? 'Answers its leads’ questions and checks new goals before your yes.' : 'Questions go to the coordinator.'}</Dim>
          </VStack>
          <Button size={isMobile ? 'lg' : 'sm'} variant="secondary" label={lead ? 'Change' : 'Name a lead'} onClick={() => setOpen(true)} />
        </HStack>
      </Card>
      {isOpen && <WhoLeads rules={rules} leads={leads} token={token} onClose={() => setOpen(false)} />}
    </VStack>
  );
}

/** Said while the switch is off, where every row shows what holds by default: no file is read. */
export const Unread = () => <Text type="supporting" color="secondary" display="block">Who decides: these are the defaults. What a repository says itself is not read yet.</Text>;

export function RepoRules({project, token, leads}: {project: string; token: string; /** The leads that are up. */ leads: string[]}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.rules(project);
  const rules = useAsked<Rules>(path, token, 10000, true, false, true);
  const [chosen, setChosen] = useState<string>();
  const value = chosen ?? rules?.mode?.word ?? '';
  const top = useRef<HTMLDivElement>(null);
  const isDrawn = rules !== null;
  useEffect(() => {
    if (isDrawn) top.current?.focus();
  }, [isDrawn]);
  return (
    <VStack gap={4}>
      <VStack gap={3}>
        <Crumb project={project} root={{label: 'Rules', href: '#rules'}} />
        <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
          <Heading level={isMobile ? 2 : 1} accessibilityLevel={1} wordBreak="break-word">{project}</Heading>
        </div>
      </VStack>
      {!rules ? (
        isSettled(path, token) ? <EmptyState headingLevel={2} title="No rules to show" description={`${askError(path, token) ?? 'The hub did not give them'}. Asking again.`} /> : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
      ) : (
        <>
          <Asked rules={rules} token={token} />
          <When rules={rules} token={token} value={value} onChange={setChosen} />
          {!rules.writes && <Unread />}
          <Who rules={rules} token={token} />
          {rules.writes && <ProjectLead rules={rules} leads={leads} token={token} />}
        </>
      )}
    </VStack>
  );
}
