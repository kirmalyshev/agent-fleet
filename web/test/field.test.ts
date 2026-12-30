import assert from 'node:assert/strict';
import {test} from 'node:test';
import {colorsOf, groupsOf, itemsOf, marksOf, shapeOf, show, partSaid, tilesOf, total} from '../src/field.ts';
import {DAYS, diskOf, fieldOf} from './fieldFixture.ts';

test('a change is named by its own title, else its task’s, else its number', () => {
  const titles = itemsOf(fieldOf(), null).work.slice(0, 3).map(i => i.title);
  assert.deepEqual(titles, ['recipes-app #100: Scale the servings of recipe 100', 'recipes-web #101, for: Offline recipes', 'recipes-server #102']);
});

test('a question whose text is gone says who asked and when, and opens nothing', () => {
  const [old] = itemsOf(fieldOf(), null).questions;
  assert.equal(old.title, 'Asked by worker at 08:00 UTC. Its text is no longer kept.');
  assert.equal(old.url, undefined);
});

test('the largest names are apart, what has none stays unnamed, and every square is counted', () => {
  const all = itemsOf(fieldOf(), diskOf());
  const groups = groupsOf(all.work, 'team', colorsOf(all, 'team'));
  assert.deepEqual(groups.map(g => g.name).slice(-1), ['team not recorded']);
  assert.equal(groups.reduce((n, g) => n + g.total, 0), total(all.work));
  assert.equal(marksOf('work', DAYS[0], groups).length, all.work.filter(i => i.day === DAYS[0]).length);
  // One colour a team, whatever the view.
  const tokens = groupsOf(all.tokens, 'team', colorsOf(all, 'team'));
  for (const g of tokens) assert.equal(g.color, groups.find(o => o.name === g.name)!.color);
  assert.match(shapeOf('work', DAYS[0], groups), /^app-lead \d+, /);
});

test('a token square is 100,000, a disk square 1 GB', () => {
  const all = itemsOf(fieldOf(), diskOf());
  const disk = groupsOf(all.disk, 'project', colorsOf(all, 'project'));
  assert.equal(marksOf('disk', DAYS[0], disk).length, 15);
  assert.equal(show('disk', 15e9), '15 GB');
  assert.equal(show('disk', 0), '0 GB');
  assert.equal(show('disk', 3e6), '<0.1 GB');
  assert.equal(show('tokens', 15_100_000), '15M');
});

test('a tile is there only with examples to open', () => {
  const field = fieldOf();
  assert.deepEqual(tilesOf(field).map(t => t.title), ['Sent back', 'Time', 'Tokens']);
  assert.deepEqual(tilesOf({...field, changes: [], firsts: [], tokens: {...field.tokens, rates: undefined}}), []);
  const time = tilesOf(field)[1];
  assert.equal(time.examples[0].name, 'Offline recipes, part 24');
});

test('no two names drawn in one view share a colour, with more names than colours', () => {
  // A made-up shuffle, the same every run: each view names five of twenty teams.
  let seed = 1;
  const next = () => (seed = (seed * 48_271) % 2_147_483_647);
  for (let run = 0; run < 2000; run++) {
    const items = () => Array.from({length: 5}, () => ({day: DAYS[0], team: `lead-${next() % (run % 2 ? 20 : 12)}`, n: 1 + (next() % 9), title: ''}));
    const all = {work: items(), questions: items(), tokens: items(), disk: items()};
    const colors = colorsOf(all, 'team');
    for (const view of Object.values(all)) {
      const named = groupsOf(view, 'team', colors).filter(g => g.key !== undefined);
      assert.equal(new Set(named.map(g => g.color)).size, named.length, `run ${run}`);
    }
  }
});

test('an example of a tile is a link only to a web address', () => {
  const field = fieldOf();
  field.firsts = [{task: 'a', title: 'a', url: 'javascript:alert(1)', minutes: 9}, {task: 'b', title: 'b', url: 'https://a.example/1', minutes: 5}];
  assert.deepEqual(tilesOf(field).find(t => t.title === 'Time')!.examples.map(e => e.url), [undefined, 'https://a.example/1']);
});

test('a share of tokens never says all of them while the dearest model wrote some', () => {
  const said = (dear: number) => {
    const field = fieldOf();
    field.tokens = {...field.tokens, rates: {dear: 75, cheap: 4}, teams: [{name: 'app-lead', output: 1000, models: [{model: 'dear', output: dear}, {model: 'cheap', output: 1000 - dear}]}]};
    const tile = tilesOf(field).find(t => t.title === 'Tokens')!;
    return `${tile.big} ${tile.said.split(' were ')[0]}`;
  };
  assert.deepEqual([400, 100, 30, 6, 5, 1].map(said), ['6 in 10 tokens', '9 in 10 tokens', '97% of the tokens', '99% of the tokens', 'over 99% of the tokens', 'over 99% of the tokens']);
});

test('the line on the days drawn names as many boxes as there are', () => {
  assert.deepEqual([0, 1, 2, 3].map(tiles => partSaid(tiles, 30)), [
    'The squares show the last 30 days.', 'The squares and the box under them show the last 30 days.',
    'The squares and the two boxes under them show the last 30 days.', 'The squares and the three boxes under them show the last 30 days.',
  ]);
});
