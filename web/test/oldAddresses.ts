// Every old address, on a load of its own (#1253). Many page loads, so two files share them and
// run on two machines in CI.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {suite, test} from 'node:test';
import {TABS} from '../src/address.ts';
import {at, heading, open, signIn} from './addresses.ts';

/** What stood before the `#` in the addresses the board has had. */
export const BASES = ['/', '/?old', '/?new', '/?next'];

export function oldAddresses(bases: string[]) {
  suite('old addresses', {concurrency: availableParallelism()}, () => {
    for (const base of bases) {
      test(`every old address under ${base} lands on its tab, with a token and without, keeps it, and loads once`, () =>
        open(async (page, root) => {
          let loads = 0;
          let opened = 0;
          page.on('request', request => void (request.isNavigationRequest() && loads++));
          await signIn(page, root);
          for (const tab of TABS) {
            for (const token of ['', '&token=good']) {
              const address = `${base}#tab=${tab}${token}`;
              // From an empty page, so that each address is a load of its own and not a hash change.
              await page.goto('about:blank');
              await page.goto(root + address);
              opened++;
              await heading(page, tab === 'panes' ? 'Panes' : tab[0].toUpperCase() + tab.slice(1));
              assert.equal(at(page), `${base.slice(1)}#${tab}`, address);
              assert.equal(await page.evaluate(() => localStorage.getItem('agent-fleet-token')), 'good', address);
            }
          }
          // The sign-in was one more.
          assert.equal(loads, opened + 1);
        }));
    }
  });
}
