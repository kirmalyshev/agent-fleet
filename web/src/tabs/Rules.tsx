// The rules of a project's repository (#2823): who says yes to its merges, and who decides what.
import {Fragment, useEffect, useRef, useState} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {Card} from '@astryxdesign/core/Card';
import {Divider} from '@astryxdesign/core/Divider';
import {EmptyState} from '@astryxdesign/core/EmptyState';
import {Grid} from '@astryxdesign/core/Grid';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {RadioList, RadioListItem} from '@astryxdesign/core/RadioList';
import {Section} from '@astryxdesign/core/Section';
import {Skeleton} from '@astryxdesign/core/Skeleton';
import {pixel, proportional, Table, type TableColumn} from '@astryxdesign/core/Table';
import {Heading, Text} from '@astryxdesign/core/Text';
import {GOAL_PATHS, postRule, type Rules} from '../goals.ts';
import {askError, askSoon, isSettled, useAsked} from '../useAsked.ts';
import {NotSaved} from './GoalActs.tsx';
import {Crumb} from './goalParts.tsx';

const CHOICES = [
  ['ask', 'Ask me every time', 'Your yes for each one'],
  ['visible', 'Ask me about what a user sees', 'You: screens and texts. Leads: the rest'],
  ['leads', 'Leads decide', 'Tests and another agent’s review still have to pass'],
  ['never', 'The fleet does not merge', 'People merge'],
] as const;

function Models({rules}: {rules: Rules}) {
  if (!rules.models) return null;
  return (
    <VStack gap={2}>
      {/* "Change" is drawn here and on the rows below; its window is not, so neither is offered. */}
      <Heading level={2}>Models</Heading>
      <Card padding={0}>
        {rules.models.map((m, i) => (
          <Fragment key={m.role}>
            {i > 0 && <Divider />}
            <Section variant="transparent" padding={3}>
              <HStack gap={2} hAlign="between" wrap="wrap">
                <Text>{m.role}</Text>
                <Text weight="semibold">{m.model}</Text>
              </HStack>
            </Section>
          </Fragment>
        ))}
      </Card>
    </VStack>
  );
}

type Line = Rules['rows'][number] & {id: string};

const hasWhen = ({writes, mode}: Rules) => writes || !!mode;

/** `writes` is the switch: off, the screen says what holds and offers no press. */
function When({rules, value, onChange}: {rules: Rules; value: string; onChange: (word: string) => void}) {
  const {writes, mode} = rules;
  if (!hasWhen(rules)) return null;
  return (
    <VStack gap={2}>
      <Heading level={2}>When a pull request is ready</Heading>
      <Card padding={4}>
        <VStack gap={2}>
          <RadioList label="When a pull request is ready" isLabelHidden value={value} onChange={onChange} isDisabled={!writes}>
            {CHOICES.map(([word, label, description]) => <RadioListItem key={word} value={word} label={label} description={description} />)}
          </RadioList>
          {!writes && mode && <Text type="supporting" color="secondary">{`Set in: ${mode.from === 'repository' ? 'Repository' : 'Your settings'}`}</Text>}
        </VStack>
      </Card>
    </VStack>
  );
}

type Press = {at: 'idle'} | {at: 'sending' | 'done'; mode: string} | {at: 'failed'; mode: string; error: string};

/** One press that writes a merge rule: `sending` until the hub answers. */
function useRulePress(token: string, project: string, save?: true) {
  const [press, setPress] = useState<Press>({at: 'idle'});
  const send = async (mode: string) => {
    setPress({at: 'sending', mode});
    const error = await postRule(token, project, mode, save);
    if (error !== null) return setPress({at: 'failed', mode, error});
    askSoon(GOAL_PATHS.rules(project), token);
    setPress({at: 'done', mode});
  };
  return {press, send};
}

/** The chosen mode as a pull request. */
function Save({rules, token, mode}: {rules: Rules; token: string; mode: string}) {
  const {isMobile} = useAppShellMobile();
  const {press, send} = useRulePress(token, rules.project, true);
  // Off while it runs, and for the mode it has already taken.
  const isOff = !mode || press.at === 'sending' || (press.at === 'done' && press.mode === mode);
  return (
    <VStack gap={1}>
      <HStack><Button variant="primary" size={isMobile ? 'lg' : 'md'} label="Save" isDisabled={isOff} onClick={() => void send(mode)} /></HStack>
      <Text type="supporting" color="secondary">{`Opens a pull request in ${rules.project}. Saving is your yes to it.`}</Text>
      {press.at === 'failed' && <NotSaved error={press.error} onRetry={() => void send(press.mode)} />}
    </VStack>
  );
}

/** The repository's own file asks for a looser rule than yours. */
function Asked({rules, token}: {rules: Rules; token: string}) {
  const {isMobile} = useAppShellMobile();
  // Once taken, the box goes with the next reading.
  const {press, send} = useRulePress(token, rules.project);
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
            <Button size={size} variant="primary" label="Allow it" isDisabled={isOff} onClick={() => void send(rules.asked!)} />
            <Button size={size} variant="secondary" label="Keep mine" isDisabled={isOff} onClick={() => void send(rules.mode!.word)} />
          </HStack>
        )}
        {press.at === 'failed' && <NotSaved error={press.error} onRetry={() => void send(press.mode)} />}
      </VStack>
    </Card>
  );
}

function Who({rules}: {rules: Rules}) {
  const {isMobile} = useAppShellMobile();
  const lines: Line[] = rules.rows.map(r => ({...r, id: r.decision}));
  const act = (r: Line) => r.source === 'Built in' && <Text type="supporting" color="secondary">cannot be changed</Text>;
  const columns: TableColumn<Line>[] = [
    {key: 'decision', header: 'Decision', width: proportional(3), renderCell: r => <Text wordBreak="break-word">{r.decision}</Text>},
    {key: 'who', header: 'Who decides', width: proportional(1), renderCell: r => <Text weight="semibold">{r.who}</Text>},
    {key: 'source', header: 'Set in', width: proportional(1), renderCell: r => <Text color="secondary">{r.source}</Text>},
    {key: 'act', header: '', width: pixel(160), renderCell: act},
  ];
  return (
    <VStack gap={2}>
      <Heading level={2}>Who decides what</Heading>
      {isMobile ? (
        <VStack gap={2}>
          {lines.map(r => (
            <Card key={r.id} padding={3}>
              <VStack gap={1}>
                <Text display="block">{r.decision}</Text>
                <HStack gap={2} vAlign="center" wrap="wrap">
                  <Text weight="semibold">{r.who}</Text>
                  <Text color="secondary">{r.source}</Text>
                  {act(r)}
                </HStack>
              </VStack>
            </Card>
          ))}
        </VStack>
      ) : (
        <Card padding={0}>
          <Table idKey="id" data={lines} columns={columns} verticalAlign="top" />
        </Card>
      )}
      <Text type="supporting" color="secondary" display="block">Default: this holds unless the repository’s own rules say otherwise. This page does not read those rules.</Text>
    </VStack>
  );
}

export function RepoRules({project, token}: {project: string; token: string}) {
  const {isMobile} = useAppShellMobile();
  const path = GOAL_PATHS.rules(project);
  const rules = useAsked<Rules>(path, token, 10000);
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
        <Crumb project={`${project} / Rules`} />
        <VStack gap={1}>
          <div ref={top} tabIndex={-1} style={{outline: 'none'}}>
            <Heading level={isMobile ? 2 : 1} accessibilityLevel={1}>{`Rules of ${project}`}</Heading>
          </div>
          <Text color="secondary" display="block">{rules?.writes ? 'Who decides, and how work gets in. Agents can propose a change here, only you make it.' : 'Who decides, and how work gets in.'}</Text>
        </VStack>
      </VStack>
      {!rules ? (
        isSettled(path, token) ? <EmptyState headingLevel={2} title="No rules to show" description={`${askError(path, token) ?? 'The hub did not give them'}. Asking again.`} /> : [0, 1, 2].map(i => <Skeleton key={i} height={20} width="100%" index={i} />)
      ) : (
        <>
          <Asked rules={rules} token={token} />
          {/* Drawn beside the merge choice on a wide screen, and last on a phone. */}
          {!isMobile && rules.models && hasWhen(rules) ? (
            <Grid columns={2} gap={4} align="start">
              <When rules={rules} value={value} onChange={setChosen} />
              <Models rules={rules} />
            </Grid>
          ) : (
            <>
              <When rules={rules} value={value} onChange={setChosen} />
              {!isMobile && <Models rules={rules} />}
            </>
          )}
          <Who rules={rules} />
          {isMobile && <Models rules={rules} />}
          {rules.writes && <Save rules={rules} token={token} mode={value} />}
        </>
      )}
    </VStack>
  );
}
