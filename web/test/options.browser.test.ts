// A question's options (#1879): small buttons on Send's row when one line holds them, else above
// the field, whole. Desktop's Inbox card and a phone's question screen. Invented data.
import assert from 'node:assert/strict';
import {availableParallelism} from 'node:os';
import {after, before, suite, test} from 'node:test';
import {chromium, type Browser, type Locator, type Page} from 'playwright';
import {arrived, fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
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

const box = async (l: Locator) => (await l.boundingBox())!;
const options = (card: Locator, of: string[]) => of.map(o => card.getByRole('button', {name: o.split(' — ')[0]}));
const send = (card: Locator) => card.getByRole('button', {name: 'Send', exact: true});
const plus = (card: Locator) => card.getByRole('button', {name: 'Add files'});
const middle = async (l: Locator) => {
  const b = await box(l);
  return b.y + b.height / 2;
};

/** Nothing over the card's edge, no sideways scroll, no word cut, and a finger high on a phone. */
async function whole(page: Page, card: Locator, of: string[], width: number) {
  const edge = await box(card);
  for (const button of options(card, of)) {
    const b = await box(button);
    assert.ok(b.x >= edge.x && b.x + b.width <= edge.x + edge.width + 0.5, `from ${b.x}, ${b.width} wide, in a card of ${edge.width}`);
    const cut = await button.evaluate(n => [n, ...n.querySelectorAll('*')].filter(e => getComputedStyle(e).overflowX !== 'visible' && e.scrollWidth > e.clientWidth + 1).length);
    assert.equal(cut, 0, 'no text cut');
    if (isPhone(width)) assert.ok(b.height >= 44 && b.width >= 44, `${b.width} by ${b.height}`);
  }
  assert.equal(await page.evaluate(() => [...document.querySelectorAll('*')].filter(n => n.scrollWidth > n.clientWidth + 1 && ['auto', 'scroll'].includes(getComputedStyle(n).overflowX)).length), 0, 'no sideways scroll');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
}

/** No two of the buttons, Send and `+` among them, touch. */
async function apart(targets: Locator[]) {
  const boxes = await Promise.all(targets.map(box));
  for (const [i, a] of boxes.entries()) {
    for (const b of boxes.slice(i + 1)) {
      const gap = Math.max(b.x - (a.x + a.width), a.x - (b.x + b.width), b.y - (a.y + a.height), a.y - (b.y + b.height));
      assert.ok(gap >= 4, `${gap} px apart`);
    }
  }
}

suite('the options of a question', {concurrency: availableParallelism()}, () => {
  for (const width of WIDTHS) {
    test(`two short options stand between + and Send at ${width} px`, () =>
      open(width, SHORT, async (page, _, card) => {
        const [first, second] = options(card, SHORT);
        for (const button of [first, second]) {
          assert.ok(Math.abs((await middle(button)) - (await middle(send(card)))) <= 2, 'on Send’s row');
          const b = await box(button);
          assert.ok(b.x > (await box(plus(card))).x && b.x + b.width < (await box(send(card))).x);
          assert.ok(b.width < 140, `${b.width} wide`);
        }
        await whole(page, card, SHORT, width);
        await apart([plus(card), first, second, send(card)]);
      }));

    for (const [name, of] of [['three long', LONG], ['nine', NINE]] as const) {
      // Nine of them fit beside Send on no width here.
      test(`${name} options stand above the field, whole, at ${width} px`, () =>
        open(width, of, async (page, _, card) => {
          const field = await box(card.getByRole('textbox'));
          for (const button of options(card, of)) {
            const b = await box(button);
            assert.ok(b.y + b.height <= field.y, `ends at ${b.y + b.height}, the field starts at ${field.y}`);
          }
          for (const text of of.flatMap(o => o.split(' — '))) await card.getByText(text).waitFor();
          // Each as wide as its words: short ones are small, and several share a line where there is room.
          if (of === NINE) {
            const boxes = await Promise.all(options(card, of).map(box));
            for (const b of boxes) assert.ok(b.width < 230 && b.height <= (isPhone(width) ? 48 : 40), `${b.width} by ${b.height}`);
            if (width === 1440) assert.ok(new Set(boxes.map(b => Math.round(b.y))).size <= 4, 'several on a line');
          }
          await whole(page, card, of, width);
          await apart([...options(card, of), send(card)]);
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
          else await options(card, of)[of.length - 1].click();
          await arrived(hub.posts, 1);
          assert.deepEqual(hub.posts.map(p => p.answer), [`${of.at(-1)} — after the backup`]);
        });
      }
    });
  }

  for (const width of [1440, 390]) {
    test(`the recommended one is a star, and a word on a desktop, and still stands beside Send at ${width} px`, () =>
      open(
        width,
        ['Merge', 'Wait'],
        async (_, __, card) => {
          const merge = card.getByRole('button', {name: /^Merge, recommended$/});
          assert.ok(Math.abs((await middle(merge)) - (await middle(send(card)))) <= 2, 'on Send’s row');
          assert.equal(await merge.locator('svg[aria-hidden="true"]').count(), 1);
          assert.equal(/recommended/.test(await merge.innerText()), !isPhone(width));
          const wait = card.getByRole('button', {name: 'Wait'});
          assert.equal(await wait.locator('svg').count(), 0);
          const label = merge.getByText('Merge', {exact: true});
          assert.ok(Math.abs((await middle(merge.locator('svg'))) - (await middle(label))) <= 5, 'the star on the label’s line');
        },
        'Merge',
      ));
  }

  /** Where the drawn word starts and ends, in CSS px from its button's middle. */
  async function ink(page: Page, button: Locator, word: string) {
    const x = await button.getByText(word, {exact: true}).evaluate(n => {
      const range = document.createRange();
      range.selectNodeContents(n);
      const r = range.getBoundingClientRect();
      return [r.left - n.closest('button')!.getBoundingClientRect().left, r.width];
    });
    const shot = (await button.screenshot({animations: 'disabled'})).toString('base64');
    const reader = await page.context().browser()!.newPage();
    try {
      return await reader.evaluate(async ([shot, left, width, high]) => {
        const image = new Image();
        image.src = `data:image/png;base64,${shot}`;
        await image.decode();
        const canvas = Object.assign(document.createElement('canvas'), {width: image.width, height: image.height});
        const ctx = canvas.getContext('2d')!;
        ctx.drawImage(image, 0, 0);
        const scale = image.height / (high as number);
        const [from, wide] = [Math.round((left as number) * scale), Math.round((width as number) * scale)];
        // Inside the button's own border.
        const skip = Math.round(3 * scale);
        const {data} = ctx.getImageData(from, skip, wide, image.height - 2 * skip);
        const rows: number[] = [];
        for (let y = 0; y < image.height - 2 * skip; y++) {
          for (let i = y * wide * 4; i < (y + 1) * wide * 4; i += 4) {
            if (Math.abs(data[i] - data[0]) + Math.abs(data[i + 1] - data[1]) + Math.abs(data[i + 2] - data[2]) > 200) {
              rows.push(y + skip);
              break;
            }
          }
        }
        return [rows[0], rows.at(-1)! + 1].map(y => (y - image.height / 2) / scale);
      }, [shot, ...x, (await box(button)).height] as const);
    } finally {
      await reader.close();
    }
  }

  for (const width of [1440, 390]) {
    test(`a short button's word is in its middle, on Send's row, above the field and stretched, at ${width} px`, async () => {
      const few = ['Hold', 'Wait'];
      // Nine go above the field.
      const nine = [...few, 'Halt', 'Lift', 'Fell', 'Hunt', 'Tell', 'Mute', 'Drop it all at once'];
      // A detail beside it stretches the short one to two lines' height.
      const stretched = ['Hold', 'Wait — until Monday'];
      for (const set of [few, nine, stretched]) {
        await open(
          width,
          set,
          async (page, _, card) => {
            for (const word of set === stretched ? ['Hold'] : few) {
              const [top, bottom] = await ink(page, card.getByRole('button', {name: new RegExp(`^${word}`)}), word);
              const off = (top + bottom) / 2;
              assert.ok(Math.abs(off) <= 1, `${word}, one of ${set.length}, is ${off} px off the middle`);
            }
          },
          'Hold',
        );
      }
    });
  }

  for (const width of [1440, 390]) {
    test(`a letter that goes below the line is drawn whole at ${width} px`, () =>
      open(width, ['Hold', 'Pay'], async (page, _, card) => {
        const [, capitals] = await ink(page, card.getByRole('button', {name: /^Hold/}), 'Hold');
        const [, tail] = await ink(page, card.getByRole('button', {name: /^Pay/}), 'Pay');
        assert.ok(tail - capitals >= 2.5, `the y goes ${tail - capitals} px below the line`);
      }));
  }

  // The heights the buttons had before their words were centred.
  for (const [width, one, two] of [[1440, 32, 50], [390, 44, 58]] as const) {
    test(`a button is no higher than its lines need at ${width} px`, () =>
      open(width, ['Merge', width < 768 ? 'Keep every month of the old import files, their logs, the co' : 'Keep every month of the old import files, their logs, the copies of the copies and the reports that go with them, for good'], async (_, __, card) => {
        const short = (await box(card.getByRole('button', {name: /^Merge/}))).height;
        assert.ok(short <= one, `one line: ${short}`);
        if (!isPhone(width)) assert.ok(short <= (await box(send(card))).height, `${short}, higher than Send`);
        const long = card.getByRole('button', {name: /^Keep/});
        const high = (await box(long)).height;
        assert.ok(high > one && high <= two, `two lines: ${high}`);
      }));
  }

  test('the key cap of a one-line button is drawn whole', () =>
    open(1440, ['Hold', 'Pay'], async (_, __, card) => {
      const over = await card.locator('[data-choices] kbd').first().evaluate(kbd => {
        let cut: Element = kbd.parentElement!;
        while (getComputedStyle(cut).overflowY === 'visible') cut = cut.parentElement!;
        const [inner, outer] = [kbd, cut].map(n => n.getBoundingClientRect());
        return Math.max(outer.top - inner.top, inner.bottom - outer.bottom);
      });
      assert.ok(over <= 0.1, `${over} px of the cap are cut off`);
    }));

  test('the number stands on the first line of a long label', () =>
    open(1440, [LONG[0].replace(' — ', ', and '), 'No'], async (_, __, card) => {
      const button = card.getByRole('button', {name: /^Ship/});
      const first = await button.getByText('Ship the new checkout', {exact: false}).last().evaluate(n => {
        const range = document.createRange();
        range.selectNodeContents(n);
        const [line, ...rest] = range.getClientRects();
        return {middle: line.top + line.height / 2, lines: rest.length + 1};
      });
      assert.ok(first.lines > 1, 'the label wraps');
      assert.ok(Math.abs((await middle(button.locator('kbd'))) - first.middle) <= 3, `the number at ${await middle(button.locator('kbd'))}, the line at ${first.middle}`);
    }));

  test('a detail line puts even short options above the field, and the key is shown on a desktop', () =>
    open(1440, ['Yes — today', 'No'], async (_, __, card) => {
      const yes = card.getByRole('button', {name: /^Yes/});
      assert.ok((await box(yes)).y < (await box(card.getByRole('textbox'))).y);
      assert.equal(await yes.locator('kbd').innerText(), '1');
    }));

  test('the options move above as the window gets narrower, and back', () =>
    open(1440, ['Publish it today', 'Wait until Monday', 'Ask the team first'], async (page, _, card) => {
      const button = card.getByRole('button', {name: 'Ask the team first'});
      const isBeside = () => page.waitForFunction(() => {
        const of = document.querySelector('[data-card="third"]')!;
        return of.querySelector('[data-choices]')!.getBoundingClientRect().top > of.querySelector('textarea')!.getBoundingClientRect().top;
      });
      await isBeside();
      await page.setViewportSize({width: 800, height: 900});
      await page.waitForFunction(() => {
        const of = document.querySelector('[data-card="third"]')!;
        return of.querySelector('[data-choices]')!.getBoundingClientRect().bottom <= of.querySelector('textarea')!.getBoundingClientRect().top;
      });
      assert.ok((await box(button)).y < (await box(card.getByRole('textbox'))).y);
      await page.setViewportSize({width: 1440, height: 900});
      await isBeside();
    }));
});
