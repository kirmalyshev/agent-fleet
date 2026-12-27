import assert from 'node:assert/strict';
import {test} from 'node:test';
import {cutTables, fakeHub, overflow} from './harness.ts';
import {answers, board, card, counted, pricedBoard, pricedCard} from './tokensFixture.ts';

const hub = fakeHub(path => answers(counted, card)[path]);
const priced = fakeHub(path => answers(pricedBoard, pricedCard)[path]);
// An older hub, or a phone: no counts on the board and no `/tokens`.
const older = fakeHub(path => (path === '/tokens' ? false : answers(board)[path]));

for (const width of [390, 1440]) {
  const at = {viewport: {width, height: 900}};

  test(`Tokens: a task's number and a team's total, at ${width} px`, () =>
    hub.open('#tab=tasks&token=good', at, async tab => {
      await tab.getByText('1.2M out', {exact: false}).first().waitFor();
      await tab.getByText('420k out *', {exact: false}).first().waitFor();
      await tab.getByText('unknown out *', {exact: false}).first().waitFor();
      await tab.getByText(/^\* partial, the true number is higher: a program that tells no counts/).waitFor();
      assert.deepEqual(await overflow(tab), []);
      if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
    }));

  test(`Tokens: the total under a lead, at ${width} px`, () =>
    hub.open('#tab=agents&token=good', at, async tab => {
      await tab.getByText('team, 7 days: 3.2M out * · 910M in').waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));
}

for (const width of [390, 1440]) {
  const at = {viewport: {width, height: 900}};
  const NOTE = /^\$: list price of 26 Dec 2026\. Not a bill/;

  test(`Tokens: a task's price, at ${width} px`, () =>
    priced.open('#tab=tasks&token=good', at, async tab => {
      for (const price of ['$241', 'at least $98.00', 'price unknown']) await tab.getByText(price, {exact: false}).first().waitFor();
      await tab.getByText(NOTE).waitFor();
      // The part off the list is in the task's details, not in its cell.
      assert.equal(await tab.getByText('tokens not at list price', {exact: false}).isVisible(), false);
      assert.deepEqual(await overflow(tab), []);
      if (width > 390) assert.equal(await tab.evaluate(cutTables), 0);
      await tab.getByRole('row', {name: /Offline recipes/}).getByRole('button', {name: 'Details'}).click();
      await tab.getByText('2.1M tokens not at list price: fast mode', {exact: false}).waitFor();
    }));

  test(`Tokens: the price of a lead's team, at ${width} px`, () =>
    priced.open('#tab=agents&token=good', at, async tab => {
      await tab.getByText('7 days: 3.2M out * · at least $540').waitFor();
      await tab.getByText(NOTE).waitFor();
      assert.deepEqual(await overflow(tab), []);
    }));
}

test('Tokens: while nothing has a price the page says nothing of one', () =>
  hub.open('#tab=tasks&token=good', {}, async tab => {
    await tab.getByText('1.2M out', {exact: false}).first().waitFor();
    assert.equal(await tab.getByText(/\$|price/).count(), 0);
  }));

test('Tokens: a hub that counts none leaves the tasks as they were', () =>
  older.open('#tab=tasks&token=good', {}, async tab => {
    await tab.getByText('Offline recipes').first().waitFor();
    assert.equal(await tab.getByRole('columnheader', {name: 'Tokens'}).count(), 0);
    assert.equal(await tab.getByText(/\d[kMB] (out|in)\b/).count(), 0);
  }));
