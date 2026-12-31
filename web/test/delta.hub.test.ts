// What the page makes of the real hub's changes is the hub's board (#3117). Skipped without
// `AGENT_FLEET_BIN`, a built `agent-fleet`.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer, type AddressInfo} from 'node:net';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {test} from 'node:test';
import {isDelta, next, type Delta} from '../src/delta.ts';

const bin = process.env.AGENT_FLEET_BIN;

const freePort = () =>
  new Promise<number>(done => {
    const server = createServer().listen(0, '127.0.0.1', () => {
      const {port} = server.address() as AddressInfo;
      server.close(() => done(port));
    });
  });

const withoutNow = (board: object) => JSON.stringify({...board, now: undefined});

test('many steps of a changing board, merged by the page, are the hub’s board each time', {skip: !bin && 'AGENT_FLEET_BIN is not set'}, async () => {
  const dir = mkdtempSync(join(tmpdir(), 'delta-hub-'));
  const base = `http://127.0.0.1:${await freePort()}`;
  writeFileSync(join(dir, 'token'), 'good\n', {mode: 0o600});
  const hub = spawn(bin!, ['--instance', `delta${process.pid}`, '--token-file', join(dir, 'token'), 'hub', '--listen', base.slice('http://'.length)], {
    env: {PATH: process.env.PATH, HOME: dir, AGENT_FLEET_HOME: join(dir, 'fleet'), AGENT_FLEET_CONFIG_DIR: dir},
    stdio: 'ignore',
  });
  const get = (query: string) => fetch(`${base}/board?${query}`, {headers: {authorization: 'Bearer good'}});
  try {
    for (const end = Date.now() + 15_000; !(await get('').then(r => r.ok, () => false)); await new Promise(done => setTimeout(done, 50))) assert.ok(Date.now() < end, 'the hub never answered');

    let count = 0;
    const post = async (type: string, data: object, on: object = {}, [kind, id] = ['host', 'host:h']) => {
      const event = {id: `01ARZ3NDEKTSV4RRFF${String(++count).padStart(8, '0')}`, v: 1, ts: new Date().toISOString(), actor: {kind, id}, project: 'p', type, data, ...on};
      const reply = await fetch(`${base}/events`, {method: 'POST', headers: {authorization: 'Bearer good', 'content-type': 'application/json'}, body: JSON.stringify(event)});
      assert.ok(reply.ok, `${type}: ${reply.status} ${await reply.text()}`);
      return event.id;
    };
    const lead = 'agent:h/s/lead';
    const byLead: [string, string] = ['agent', lead];
    const create = (n: number | string) => post('task.created', {title: `A made-up task, number ${n}`}, {task: `task:p/${n}`});
    await post('agent.up', {agent: lead, host: 'h', kind: 'claude', state: 'idle'});
    // Enough that one step is under half of the board.
    for (let n = 0; n < 40; n++) await create(n);

    let held: object | null = null;
    let etag = '';
    let deltas = 0;
    let steps = 0;
    const step = async () => {
      steps++;
      const reply = await get(`since=${encodeURIComponent(etag)}${etag && '&whole=1'}`);
      const answer = (await reply.json()) as object;
      const before = etag;
      etag = reply.headers.get('etag')!;
      if (!isDelta(answer)) return void (held = answer);
      deltas++;
      const {board, wrong} = next<object>(held, before, answer);
      assert.deepEqual(wrong, [], `step ${steps}`);
      // The order of the keys too.
      assert.equal(withoutNow(board!), withoutNow((answer as Delta).whole!), `step ${steps}`);
      held = board;
    };
    await step();
    const asks: string[] = [];
    for (let n = 0; n < 60; n++) {
      await create([`${1000 + n}`, `a${n}`, `Z-${n}`][n % 3]!);
      if (n % 4 === 0) await post('blocker.raised', {what: `Waits for ${n}`}, {task: `task:p/${n % 40}`}, byLead);
      if (n % 5 === 0 && n < 40) await post('task.state', {state: 'completed'}, {task: `task:p/${n % 40}`}, byLead);
      if (n % 6 === 0) asks.push(await post('ask.raised', {question: `Question ${n}?`}, {task: `task:p/${n % 40}`}, byLead));
      if (n % 9 === 8) await post('ask.withdrawn', {reason: 'no longer needed'}, {re: asks.shift()}, byLead);
      if (n % 7 === 0) await post('agent.up', {agent: `agent:h/s/w${n}`, host: 'h', kind: 'claude', state: 'working'});
      if (n % 7 === 5) await post('agent.down', {agent: `agent:h/s/w${n - 5}`});
      // Some steps go by unseen, as while the page is hidden.
      if (n % 8 !== 3) await step();
    }
    await step();
    assert.ok(deltas > steps * 0.8, `${deltas} of ${steps} answers were changes`);
  } finally {
    // It may write there until it is gone.
    if (hub.exitCode === null && hub.signalCode === null) {
      const gone = once(hub, 'exit');
      hub.kill();
      await gone;
    }
    rmSync(dir, {recursive: true, force: true});
  }
});
