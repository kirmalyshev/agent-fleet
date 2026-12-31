// "Connect a phone" (#3175): the QR code `agent-fleet pair` prints, on the board. A code is made by
// a press alone, never by opening the page, and is on the screen only while it is good.
import {useEffect, useReducer, useRef, useState} from 'react';
import {Button} from '@astryxdesign/core/Button';
import {CodeBlock} from '@astryxdesign/core/CodeBlock';
import {Dialog, DialogHeader} from '@astryxdesign/core/Dialog';
import {Icon} from '@astryxdesign/core/Icon';
import {Layout, LayoutContent, VStack} from '@astryxdesign/core/Layout';
import {SideNavItem} from '@astryxdesign/core/SideNav';
import {Spinner} from '@astryxdesign/core/Spinner';
import {Text} from '@astryxdesign/core/Text';
import {Smartphone} from 'lucide-react';
import {CommandBlock} from './CommandBlock.tsx';
import {CLOSED, minutesLeft, next, pairing, type Device, type Why} from './connect.ts';

/** The white margin a reader of the code needs, in its own squares. */
const QUIET = 4;
/** How often the page asks whether a phone took the code. */
const ASKED_EVERY = 2000;
const TITLE = 'Connect a phone';
const LISTEN = '[phones]\nlisten = "192.168.1.20:7443"';

type Said = {error?: string; link?: string; minutes?: number; qr?: string[]; devices?: Device[]};

async function call(token: string, path: string, method = 'GET'): Promise<{status: number; said: Said}> {
  const reply = await fetch(path, {method, headers: {Authorization: `Bearer ${token}`}, cache: 'no-store', signal: AbortSignal.timeout(30_000)}).catch(() => {
    throw new Error('the hub is unreachable');
  });
  return {status: reply.status, said: (await reply.json().catch(() => ({}))) as Said};
}

const refused = ({status, said}: {status: number; said: Said}): Why => (status === 404 ? {why: 'older'} : {why: 'refused', said: said.error || `the hub answered ${status}`});

/** Dark on white in both themes, as a camera reads it: the two colours that do not turn. */
function Qr({rows}: {rows: string[]}) {
  const side = rows.length + 2 * QUIET;
  const squares = rows.flatMap((row, y) => [...row].map((on, x) => (on === '1' ? `M${x + QUIET} ${y + QUIET}h1v1h-1z` : ''))).join('');
  return (
    <svg role="img" aria-label="QR code that pairs one phone" viewBox={`0 0 ${side} ${side}`} shapeRendering="crispEdges" style={{width: '100%', maxWidth: 400, aspectRatio: '1'}}>
      <rect width={side} height={side} fill="var(--color-on-dark)" />
      <path d={squares} fill="var(--color-on-light)" />
    </svg>
  );
}

export function ConnectPhone({token}: {token: string}) {
  const [state, move] = useReducer(next, CLOSED);
  const presses = useRef(0);
  const [now, setNow] = useState(Date.now);

  const ask = () => {
    const attempt = ++presses.current;
    move({do: 'ask', attempt});
    void (async () => {
      // The phones first: a hub that listens for none says so here, and no code is made.
      const before = await call(token, '/phones/devices');
      if (before.status === 409) return move({do: 'fail', attempt, why: 'off'});
      if (before.status !== 200) return move({do: 'fail', attempt, ...refused(before)});
      // The dialog was closed meanwhile: no code is made for nobody.
      if (attempt !== presses.current) return;
      const sentAt = Date.now();
      const made = await call(token, '/phones/pair', 'POST');
      const {link, qr, minutes} = made.said;
      if (made.status !== 200) return move({do: 'fail', attempt, ...refused(made)});
      if (!link || !qr || !minutes) return move({do: 'fail', attempt, why: 'older'});
      setNow(sentAt);
      move({do: 'show', attempt, link, qr, until: sentAt + minutes * 60_000, known: (before.said.devices ?? []).map(pairing)});
    })().catch((error: Error) => move({do: 'fail', attempt, why: 'refused', said: error.message}));
  };
  const close = () => {
    presses.current += 1;
    move({do: 'close', attempt: presses.current});
  };

  const shown = state.at === 'shown' ? state : null;
  useEffect(() => {
    if (!shown) return;
    const {attempt, until, known} = shown;
    // A read that fails says nothing: the next one asks again.
    const look = () =>
      void call(token, '/phones/devices')
        .then(({said}) => {
          const phone = said.devices?.find(d => !known.includes(pairing(d)));
          if (phone) move({do: 'pair', attempt, name: phone.name});
        })
        .catch(() => {});
    const clock = setInterval(() => {
      setNow(Date.now());
      if (Date.now() < until) return;
      clearInterval(clock);
      // The code goes on time; a phone that took it since the last read is still named.
      move({do: 'expire', attempt});
      look();
    }, 1000);
    const poll = setInterval(look, ASKED_EVERY);
    return () => (clearInterval(clock), clearInterval(poll));
  }, [shown, token]);

  const isOpen = state.at !== 'closed';
  const left = shown ? minutesLeft(shown.until, now) : 0;
  return (
    <>
      <SideNavItem label={TITLE} icon={<Icon icon={Smartphone} />} onClick={ask} />
      <Dialog isOpen={isOpen} aria-label={TITLE} onOpenChange={close} width={480} maxHeight="92dvh">
        {isOpen && (
          <Layout
            padding={6}
            header={<DialogHeader title={TITLE} onOpenChange={close} />}
            content={
              <LayoutContent>
                <VStack gap={3} hAlign="center" style={{paddingBlockStart: 'var(--spacing-3)'}}>
                  {state.at === 'asking' && <Spinner />}
                  {state.at === 'shown' && (
                    <>
                      <Qr rows={state.qr} />
                      <Text type="supporting" color="secondary" hasTabularNumbers>{`${left} ${left === 1 ? 'minute' : 'minutes'} left, for one phone`}</Text>
                      <div style={{alignSelf: 'stretch'}}>
                        <CommandBlock label="Link to open on the phone" of={{command: state.link}} />
                      </div>
                      <Text display="block">Whoever scans this code can type into the terminals on the hub’s machine.</Text>
                    </>
                  )}
                  {state.at === 'over' && <Text display="block">The code’s time is over.</Text>}
                  {state.at === 'paired' && <Text display="block" role="status">{`“${state.name}” is paired.`}</Text>}
                  {state.at === 'failed' && state.why === 'off' && (
                    <>
                      <Text display="block">This hub does not listen for phones: add these lines to the fleet.toml on its machine, with that machine’s own address, and restart the hub.</Text>
                      <div style={{alignSelf: 'stretch'}}>
                        <CodeBlock code={LISTEN} hasCopyButton />
                      </div>
                    </>
                  )}
                  {state.at === 'failed' && state.why === 'older' && <Text display="block">This hub is too old to show a code here: update it, or run agent-fleet pair on its machine.</Text>}
                  {state.at === 'failed' && state.why === 'refused' && <Text display="block" wordBreak="break-word">{`No code: ${state.said.replace(/\.$/, '')}.`}</Text>}
                  {(state.at === 'over' || (state.at === 'failed' && state.why === 'refused')) && <Button label="New one" variant="primary" onClick={ask} />}
                </VStack>
              </LayoutContent>
            }
          />
        )}
      </Dialog>
    </>
  );
}
