// A question's options (#1991): a list above the field, one row each, in the asker's order.
// Desktop's Inbox card and a phone's question screen. Invented data.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {type Browser, type Locator, type Page} from 'playwright';
import {arrived, fakeHub} from './fakeHub.ts';
import {engine} from './engine.ts';
import {still} from './still.ts';

let browser: Browser;
before(async () => {
  browser = await engine.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;

const SHORT = ['Publish', 'Wait'];
const LONG = [
  'Ship the new checkout to every visitor today — the old one stays one switch away, and support knows where the switch is',
  'Ship it to one visitor in ten first — a week of numbers before the rest, at the price of running both pages that long',
  'Hold it until the address form is rewritten — the form is what most of the complaints of last month were about',
];
const NINE = Array.from({length: 9}, (_, i) => `Import plan number ${i + 1}`);

const WIDTHS = [1440, 390, 320];
const isPhone = (width: number) => width < 768;

/** The third question of the fake hub with `options`: a card on a desktop, its own screen on a phone. */
async function open(width: number, options: string[], run: (page: Page, hub: Hub, card: Locator) => Promise<void>, recommendation?: string) {
  const hub = await fakeHub();
  hub.change(items => {
    items[2].ask.options = options;
    items[2].ask.recommendation = recommendation;
  });
  const context = await browser.newContext({viewport: {width, height: 900}, ...(isPhone(width) && {hasTouch: true, isMobile: true})});
  try {
    const page = await context.newPage();
    await page.clock.install();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.locator('[data-card], a[href^="#inbox/"]').first().waitFor();
    if (isPhone(width)) await page.locator('a[href="#inbox/third"]').click();
    const card = page.locator('[data-card="third"]');
    await card.getByRole('textbox').waitFor();
    // The half second in which no answer is taken after the focus moved.
    await page.clock.runFor(600);
    await run(page, hub, card);
  } finally {
    await context.close();
    hub.close();
  }
}

const box = async (l: Locator) => (await still(l.page()), (await l.boundingBox())!);
const options = (card: Locator, of: string[]) => of.map(o => card.getByRole('listitem').filter({has: card.page().getByText(o.split(' — ')[0], {exact: true})}));
const send = (card: Locator) => card.getByRole('button', {name: 'Send my words'});

suite('the options of a question', {concurrency: availableParallelism()}, () => {
  for (const width of WIDTHS) {
    for (const [name, of] of [['two short', SHORT], ['three long', LONG], ['nine', NINE]] as const) {
      test(`${name} options are a list above the field, whole, at ${width} px`, () =>
        open(width, of, async (page, _, card) => {
          const field = await box(card.getByRole('textbox'));
          const edge = await box(card);
          let end = 0;
          for (const [i, row] of options(card, of).entries()) {
            const b = await box(row);
            assert.ok(b.y >= end - 0.5, `row ${i + 1} starts at ${b.y}, the one before ends at ${end}`);
            end = b.y + b.height;
            assert.ok(b.x >= edge.x && b.x + b.width <= edge.x + edge.width + 0.5, `from ${b.x}, ${b.width} wide, in a card of ${edge.width}`);
            if (isPhone(width)) assert.ok(b.height >= 44, `${b.height} high`);
            assert.equal(await row.locator('kbd').count(), isPhone(width) ? 0 : 1);
            const cut = await row.evaluate(n => [...n.querySelectorAll('*')].filter(e => !e.matches('button') && getComputedStyle(e).overflowX !== 'visible' && e.scrollWidth > e.clientWidth + 1).length);
            assert.equal(cut, 0, 'no text cut');
          }
          assert.ok(end <= field.y, `ends at ${end}, the field starts at ${field.y}`);
          for (const text of of.flatMap(o => o.split(' — '))) await card.getByText(text, {exact: true}).waitFor();
          assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), 'no sideways scroll');
          // Nothing but `+` stands in the field's box: "Send my words" is under it.
          assert.equal(await card.locator('.astryx-chat-composer').getByRole('button').count(), 1);
          await send(card).waitFor();
        }));
    }

    test(`a digit and a click choose their own option, a note typed, at ${width} px`, async () => {
      for (const [of, press] of [[SHORT, 'digit'], [SHORT, 'click'], [NINE, 'digit'], [NINE, 'click']] as const) {
        await open(width, of, async (page, hub, card) => {
          await card.getByRole('textbox').fill('after the backup');
          await card.getByRole('textbox').blur();
          await card.focus();
          await page.clock.runFor(600);
          if (press === 'digit') await page.keyboard.press(String(of.length));
          else await options(card, of)[of.length - 1].getByRole('button').click();
          await arrived(hub.posts, 1);
          assert.deepEqual(hub.posts.map(p => p.answer), [`${of.at(-1)} — after the backup`]);
        });
      }
    });
  }

  for (const width of [1440, 390]) {
    test(`the recommended one keeps its place and says so, at ${width} px`, () =>
      open(
        width,
        ['Wait', 'Merge — today'],
        async (_, hub, card) => {
          const [wait, merge] = options(card, ['Wait', 'Merge — today']);
          assert.ok((await box(wait)).y < (await box(merge)).y, 'the asker’s order');
          assert.equal(await merge.getByText('Recommended', {exact: true}).count(), 1);
          assert.equal(await wait.getByText('Recommended', {exact: true}).count(), 0);
          await merge.getByRole('button', {name: /^Merge\s*, recommended/}).waitFor();
          // The whole row takes the press, its corner too.
          const {width: wide, height: high} = await box(merge);
          await merge.click({position: {x: wide - 3, y: high - 3}});
          await arrived(hub.posts, 1);
          assert.equal(hub.posts[0].answer, 'Merge — today');
        },
        'Merge',
      ));
  }
});
