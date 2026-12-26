// The Hosts tab's repositories (#1902): one line a repository a host serves, with the offer to
// have its cleanup scripts written. Asked once, then one task to the coordinator. What became of
// it is read from the hub's board, not from this browser.
import {useEffect, useRef, type KeyboardEvent, type MouseEvent} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Banner} from '@astryxdesign/core/Banner';
import {Button} from '@astryxdesign/core/Button';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Heading, Text} from '@astryxdesign/core/Text';
import {pressId} from './answers.ts';
import type {Board, Served} from './board.ts';
import {cleanupTask} from './cleanup.ts';
import {matches} from './findings.ts';
import {SETUP, answers, setFilter, setOpen, useAnswers, useKept} from './inboxStore.ts';

/** One press id a question, kept for Try again, so the hub takes it once. */
const presses = new Map<string, {press: string; openedAt: number}>();

/** A finger's target on a phone. */
const TOUCH = {minHeight: 44};

// Not a list item of the library: a row grows into a question with buttons of its own.
function Repository({served, isUp}: {served: Served; isUp: boolean}) {
  const {repo, hosts, agent, waits, has} = served;
  const ask = `${SETUP}${repo}`;
  const mine = useAnswers()[ask];
  const isOpen = useKept().open[ask] ?? false;
  const {isMobile} = useAppShellMobile();
  const line = useRef<HTMLDivElement>(null);
  const isAsking = !agent && !has && !waits && (isOpen || mine?.phase === 'saving' || mine?.phase === 'failed');
  /** Cancelled here: the focus goes back to the offer, not to the page's body. */
  const isBack = useRef(false);
  // To Cancel, never to Start it: a second Enter must not send.
  useEffect(() => {
    // Not one a reload brought back (#1963): it takes no focus from the page.
    if (isOpen && presses.has(ask)) line.current?.querySelector<HTMLButtonElement>('button[data-cancel]')?.focus();
  }, [isOpen]);
  useEffect(() => {
    if (isAsking || !isBack.current) return;
    isBack.current = false;
    line.current?.querySelector('button')?.focus();
  }, [isAsking]);
  const size = isMobile ? TOUCH : undefined;

  const open = () => {
    presses.set(ask, {press: pressId(), openedAt: Date.now()});
    setOpen(ask, true);
  };
  const cancel = () => {
    isBack.current = true;
    presses.delete(ask);
    answers.discard(ask);
    setOpen(ask, false);
  };
  const start = (event: MouseEvent) => {
    // A question a reload brought back has no press yet (#1963): it is made at this click.
    const asked = presses.get(ask) ?? {press: pressId(), openedAt: 0};
    // The second click of a double one lands where the first button was.
    if (event.detail > 1 || Date.now() - asked.openedAt < 400) return;
    setOpen(ask, false);
    answers.press({ask, press: asked.press, answer: cleanupTask(repo, hosts[0]), approve: false});
  };
  const onKeyDown = (event: KeyboardEvent) => {
    // A held Enter presses once.
    if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
    if (event.key !== 'Escape' || !isAsking) return;
    // The question's Escape, not the board's, which would drop the focus.
    event.stopPropagation();
    if (mine?.phase !== 'saving') cancel();
  };

  const state = () => {
    if (agent) {
      const name = agent.split('/').pop()!;
      return (
        <Text type="supporting" color="secondary" wordBreak="break-word">
          Cleanup scripts: <Link href="#tree" type="supporting" onClick={() => setFilter(name)}>{name}</Link>
        </Text>
      );
    }
    // Before what was sent: a task whose work is in the repository already is over (#1902).
    if (has) return <Text type="supporting" color="secondary">Cleanup scripts: in the repository</Text>;
    if (waits || mine?.phase === 'sent') return <Text type="supporting" color="secondary">Cleanup scripts: with the coordinator</Text>;
    if (isAsking) return null;
    return (
      // On a phone its words start where the repository's do, the button's padding left of them.
      <HStack gap={2} vAlign="center" wrap="wrap" style={isMobile ? {marginInlineStart: 'calc(-1 * var(--spacing-3))'} : undefined}>
        <Button label="Set up cleanup…" variant="ghost" size="sm" style={size} isDisabled={!isUp} onClick={open} />
        {!isUp && <Text type="supporting" color="secondary">No coordinator is up</Text>}
      </HStack>
    );
  };
  const isSending = mine?.phase === 'saving';
  const isFailed = mine?.phase === 'failed';
  return (
    <div ref={line} data-repository={repo} onKeyDown={onKeyDown}>
      <VStack gap={2}>
        {/* A phone gives the offer a line of its own, a finger's height. */}
        <HStack gap={isMobile ? 0 : 3} vAlign={isMobile ? 'start' : 'center'} wrap="wrap" style={isMobile ? {flexDirection: 'column'} : undefined}>
          <Text weight="semibold" wordBreak="break-word">{repo}</Text>
          <Text type="supporting" color="secondary">{hosts.join(', ')}</Text>
          {state()}
        </HStack>
        {isAsking && (
          <VStack gap={2} aria-live="polite">
            <Text display="block" wordBreak="break-word">
              The coordinator starts one of your agents. It reads this repository, reports what it has and lacks, and proposes changes to its own tools. It builds only what you accept, in a draft pull request. Nothing is merged.
            </Text>
            {isFailed && <Banner status="error" title={`Not sent: ${mine.error}`} />}
            {!isUp && <Text type="supporting" color="secondary">No coordinator is up</Text>}
            <HStack gap={2} wrap="wrap">
              <Button
                label={isSending ? 'Sending…' : isFailed ? 'Try again' : 'Start it'}
                variant="primary"
                size="sm"
                style={size}
                isDisabled={isSending || !isUp}
                onClick={isFailed ? () => answers.press(mine) : start}
              />
              <Button data-cancel="" label="Cancel" variant="secondary" size="sm" style={size} isDisabled={isSending} onClick={cancel} />
            </HStack>
          </VStack>
        )}
      </VStack>
    </div>
  );
}

/** Nothing with no repository, or with a hub that gives none. The filter keeps an open question. */
export function Repositories({given, filter}: {given: Board['given']; filter: string}) {
  const open = useKept().open;
  const presses = useAnswers();
  const all = given?.repos ?? [];
  if (!all.length) return null;
  // A question, and a press on its way or refused, stay whatever the filter says.
  const isHeld = (ask: string) => open[ask] || presses[ask]?.phase === 'saving' || presses[ask]?.phase === 'failed';
  const shown = all.filter(r => isHeld(`${SETUP}${r.repo}`) || matches(filter, r.repo, ...r.hosts));
  if (!shown.length) return null;
  return (
    <VStack gap={2} data-repositories="">
      <Heading level={4} accessibilityLevel={2}>Repositories</Heading>
      {shown.map(served => <Repository key={served.repo} served={served} isUp={given!.coordinator !== null} />)}
    </VStack>
  );
}
