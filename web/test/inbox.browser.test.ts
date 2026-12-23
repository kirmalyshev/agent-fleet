// The Inbox in a real browser, one test or more for each line of the acceptance list (#1253).
import assert from 'node:assert/strict';
import {after, before, test} from 'node:test';
import {chromium, type Browser, type BrowserContext, type Locator, type Page} from 'playwright';
import {fakeHub} from './fakeHub.ts';

let browser: Browser;
before(async () => {
  browser = await chromium.launch();
});
after(() => browser.close());

type Hub = Awaited<ReturnType<typeof fakeHub>>;
type Run = (page: Page, hub: Hub, context: BrowserContext) => Promise<void>;

/** A signed-in Inbox on its own hub; fails on a script error or a policy violation. */
async function open(run: Run, {hash = '', width = 1440, height = 900, holdMs = 10_000} = {}) {
  const hub = await fakeHub(holdMs);
  const context = await browser.newContext({viewport: {width, height}});
  const problems: string[] = [];
  context.on('weberror', error => problems.push(error.error().message));
  context.on('console', said => {
    if (/Content Security Policy/.test(said.text())) problems.push(said.text());
  });
  try {
    const page = await context.newPage();
    await page.goto(`${hub.url}#tab=inbox&token=good`);
    await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
    // The heading is there before the board is; the cards and the counts come with it.
    await page.locator('[data-card]').first().waitFor();
    if (hash) await page.goto(hub.url + hash);
    await run(page, hub, context);
    assert.deepEqual(problems, []);
  } finally {
    await context.close();
    hub.close();
  }
}

const card = (page: Page, id: string) => page.locator(`[data-card="${id}"]`);
const option = (page: Page, id: string, name: string) => card(page, id).getByRole('button', {name: new RegExp(name)});
const focused = (page: Page) => page.evaluate(() => (document.activeElement as HTMLElement).dataset.card);
const inView = async (page: Page, id: string) => {
  const box = (await card(page, id).boundingBox())!;
  assert.ok(box.y >= -1 && box.y < page.viewportSize()!.height / 2, `${id} is at ${box.y}`);
};
/** Waits out the half second in which no answer is taken after the focus moved. */
const settle = (page: Page) => page.waitForTimeout(600);
const poll = (page: Page) => page.waitForTimeout(3500);

test('line 1: only decisions, each once, with no finding and no warning', () =>
  open(async page => {
    for (const id of ['first', 'second', 'third']) assert.equal(await card(page, id).count(), 1);
    assert.equal(await page.locator('[data-card]').count(), 3);
    assert.equal(await page.getByRole('alert').count(), 0);
  }));

for (const width of [390, 1440, 2529]) {
  test(`lines 2 and 13: one column and nothing over an edge at ${width} px`, () =>
    open(
      async page => {
        await card(page, 'first').getByRole('img', {name: /pricing-pages/}).waitFor();
        const boxes = await page.locator('[data-card]').evaluateAll(cards => cards.map(c => c.getBoundingClientRect().toJSON()));
        assert.equal(new Set(boxes.map(b => Math.round(b.x))).size, 1);
        assert.ok(boxes.every(b => b.width <= 760 && b.right <= width));
        const over = () =>
          [...document.querySelectorAll<HTMLElement>('[data-card] *, body > * *')].flatMap(node => {
            const box = node.getBoundingClientRect();
            const inside = node.closest('[data-card]')?.getBoundingClientRect();
            if (!box.width || !box.height || node.closest('dialog, [popover]') || getComputedStyle(node).position === 'absolute') return [];
            return box.right > innerWidth + 1 || (inside && (box.right > inside.right + 1 || box.left < inside.left - 1)) ? [node.outerHTML.slice(0, 160)] : [];
          });
        assert.deepEqual(await page.evaluate(over), []);
        const clipped = () =>
          [...document.querySelectorAll<HTMLElement>('[data-card] button, [data-card] button *')].flatMap(node =>
            node.clientWidth > 1 && getComputedStyle(node).overflowX === 'hidden' && node.scrollWidth > node.clientWidth ? [node.textContent!] : [],
          );
        await option(page, 'first', 'Something else').click();
        await card(page, 'first').getByLabel('What should change?').fill('a long note, long enough to take the whole line and more of the folded card');
        await card(page, 'first').getByRole('button', {name: 'Send with this note'}).click();
        await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
        assert.deepEqual(await page.evaluate(over), []);
        assert.deepEqual(await page.evaluate(clipped), []);
      },
      {width},
    ));
}

for (const width of [390, 1440]) {
  test(`a long link wraps inside its card, its mark beside its end, at ${width} px (#1363)`, () =>
    open(
      async (page, hub) => {
        const url = `http://example.com/${'a'.repeat(71)}`;
        hub.change(items => {
          items[0].ask.context = `Read ${url}`;
        });
        const link = card(page, 'first').locator(`a[href="${url}"]`);
        await link.waitFor();
        const at = await link.evaluate(a => {
          const range = document.createRange();
          range.selectNodeContents(a.querySelector('span[style]')!.firstChild!);
          const last = range.getBoundingClientRect();
          const mark = a.querySelector('svg')!.getBoundingClientRect();
          range.selectNodeContents(a);
          return {
            past: Math.max(...[...range.getClientRects()].map(r => r.right)) - a.closest('[data-card]')!.getBoundingClientRect().right,
            gap: mark.left - last.right,
            drop: (mark.top + mark.bottom - last.top - last.bottom) / 2,
          };
        });
        assert.ok(at.past <= 0 && Math.abs(at.gap) < 6 && Math.abs(at.drop) < 6, JSON.stringify(at));
      },
      {width},
    ));
}

test('line 4: an option that asks for a note is never sent empty; Esc and the button go back', () =>
  open(async (page, hub) => {
    await option(page, 'first', 'Something else').click();
    const note = card(page, 'first').getByLabel('What should change?');
    await note.waitFor();
    assert.ok(await note.evaluate(field => field === document.activeElement));
    const send = card(page, 'first').getByRole('button', {name: 'Send with this note'});
    assert.ok(await send.isDisabled());
    await note.fill('   ');
    assert.ok(await send.isDisabled());
    await page.keyboard.press('Escape');
    await option(page, 'first', 'Something else').click();
    await card(page, 'first').getByRole('button', {name: 'Back to the options'}).click();
    assert.equal(hub.posts.length, 0);
    await option(page, 'first', 'Something else').click();
    await note.fill('show both');
    await send.click();
    await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts[0].answer, 'Something else — say what to change — show both');
  }));

test('line 5: the focus goes to the next open card, and stays after the deadline and a refresh', () =>
  open(
    async (page, hub) => {
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.equal(await focused(page), 'second');
      await inView(page, 'second');
      await page.waitForTimeout(15_000);
      assert.equal(hub.delivered.length, 1);
      // The answered card has moved to "Answered": the page did not follow it.
      await inView(page, 'second');
      assert.equal(await focused(page), 'second');
      hub.change(items => {
        items.push({id: 'fourth', blocks: true, ask: {by: 'agent:mini/acme/x', question: 'A newer one?', since: new Date().toISOString()}});
      });
      await card(page, 'fourth').waitFor();
      assert.equal(await focused(page), 'second');
      await inView(page, 'second');
    },
    {holdMs: 10_000, height: 500},
  ));

/** The Undo button is on screen and nothing, the phone's header included, lies over it. */
const reachable = async (page: Page, id: string) => {
  const undo = card(page, id).getByRole('button', {name: 'Undo'});
  await undo.waitFor();
  await page.waitForTimeout(200);
  assert.ok(
    await undo.evaluate(button => {
      const box = button.getBoundingClientRect();
      return button.contains(document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2));
    }),
    `Undo of ${id} is out of reach`,
  );
};

test('lines 5 and 7: on a phone the Undo stays in view above the next card, and when the focus goes up', () =>
  open(
    async page => {
      await option(page, 'first', 'Yearly first').click();
      await reachable(page, 'first');
      assert.equal(await focused(page), 'second');
      const above = (await card(page, 'first').boundingBox())!;
      const next = (await card(page, 'second').boundingBox())!;
      assert.ok(above.y >= 0 && next.y > above.y && next.y < 422, `${above.y}, ${next.y}`);
      await card(page, 'first').getByRole('button', {name: 'Undo'}).click();
      await option(page, 'first', 'Yearly first').waitFor();
      await settle(page);
      await option(page, 'third', 'Publish').click();
      assert.equal(await focused(page), 'first');
      await reachable(page, 'third');
    },
    {width: 390, height: 844},
  ));

test('line 7: a failed Undo does not leave the card on its way for good', () =>
  open(
    async (page, hub) => {
      await option(page, 'first', 'Yearly first').click();
      const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
      await undo.waitFor();
      hub.unreachable = true;
      await undo.click();
      await card(page, 'first').getByText(/Undo did not reach the hub/).waitFor();
      await card(page, 'first').getByText(/^Answered: Yearly first/).waitFor({timeout: 15_000});
    },
    {holdMs: 6000},
  ));

test('line 5: past the last card the focus goes up, and with none left one line says so', () =>
  open(async page => {
    await option(page, 'third', 'Publish').click();
    assert.equal(await focused(page), 'first');
    await settle(page);
    await page.keyboard.press('1');
    await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(await focused(page), 'second');
    await settle(page);
    await page.keyboard.press('2');
    await page.getByText('Nothing else is waiting for you.').waitFor();
  }));

test('line 5: keys on the focused card choose; Enter opens the field; typing chooses nothing', () =>
  open(async (page, hub) => {
    await card(page, 'second').focus();
    await page.keyboard.press('Enter');
    assert.equal(await page.evaluate(() => document.activeElement?.tagName), 'TEXTAREA');
    await page.keyboard.type('12');
    assert.equal(hub.posts.length, 0);
    await card(page, 'second').focus();
    await page.keyboard.press('2');
    await card(page, 'second').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts[0].answer, 'Keep them — ask again in January — 12');
  }));

test('⌘/Ctrl+Enter sends what is typed, from the field or the card; Enter alone does not', () =>
  open(async (page, hub) => {
    await card(page, 'second').focus();
    await page.keyboard.press('Control+Enter');
    assert.equal(hub.posts.length, 0, 'nothing is typed');
    await page.keyboard.press('Enter');
    await page.keyboard.type('keep');
    await page.keyboard.press('Enter');
    await page.keyboard.type('them');
    assert.equal(hub.posts.length, 0);
    await page.keyboard.press('Meta+Enter');
    await card(page, 'second').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts[0].answer, 'keep\nthem');
    await settle(page);
    await card(page, 'third').locator('textarea').fill('later');
    await card(page, 'third').focus();
    await page.keyboard.press('Control+Enter');
    await card(page, 'third').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts[1].answer, 'later');
  }));

test('line 6: each card names the lead with its work, or says none is named', () =>
  open(async page => {
    const first = card(page, 'first');
    await first.getByText('pricing-page-and-plan-compari', {exact: true}).waitFor();
    await first.getByText('son-lead', {exact: true}).waitFor();
    await first.getByText('Pricing page: monthly and yearly plans').waitFor();
    assert.equal(await first.getByRole('link', {name: /#88/}).getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/issues/88');
    assert.equal(await card(page, 'third').getByText('lead not named').count(), 0);
  }));

test('line 7: a press is saved at once: reload or close in the same second and it is there, with Undo', () =>
  open(async (page, hub, context) => {
    await option(page, 'first', 'Yearly first').click();
    await page.reload();
    await card(page, 'first').getByText(/You chose .*Yearly first.* Undo for \d+ s\./).waitFor();
    await card(page, 'first').getByRole('button', {name: 'Undo'}).click();
    await option(page, 'first', 'Monthly first').waitFor();
    assert.equal(hub.item('first').pending, null);
    await settle(page);
    await option(page, 'first', 'Monthly first').click();
    await page.close();
    const next = await context.newPage();
    await next.goto(`${hub.url}#inbox`);
    await card(next, 'first').getByText(/Monthly first/).waitFor();
    assert.equal(hub.item('first').pending?.answer, 'Monthly first — keep it as it is today');
  }));

test('line 7: no text asks to wait, and Approve asks again with the exact question', () =>
  open(async (page, hub) => {
    await card(page, 'second').getByRole('button', {name: 'Approve as written…'}).click();
    await card(page, 'second').getByText('Approve exactly: “Delete the 2024 import files?”').waitFor();
    assert.equal(hub.posts.length, 0);
    await card(page, 'second').getByRole('button', {name: 'Confirm approval'}).click();
    await card(page, 'second').getByText(/You approved/).waitFor();
    assert.equal(hub.posts[0].approve, true);
    assert.equal(await page.getByText(/wait \d|please wait|Sending in/i).count(), 0);
  }));

test('line 7: an Undo after the hub sent it is refused and says so', () =>
  open(async (page, hub) => {
    await option(page, 'first', 'Yearly first').click();
    const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
    await undo.waitFor();
    // The hub's deadline passes before the page hears of it.
    const item = hub.item('first');
    item.answer = {answer: item.pending!.answer, acked: null};
    item.pending = null;
    await undo.click();
    await card(page, 'first').getByText(/Undo came too late/).waitFor();
  }));

test('line 7: two devices: the first wins and the second sees its answer', () =>
  open(async (page, hub) => {
    const item = hub.item('first');
    // The other device's press, which this page has not polled yet.
    item.pending = {answer: 'Monthly first — keep it as it is today', approve: false, held: 'other', until: new Date(Date.now() + 10_000).toISOString()};
    await option(page, 'first', 'Yearly first').click();
    await card(page, 'first').getByText(/Monthly first/).waitFor();
    assert.equal(hub.item('first').pending?.held, 'other');
  }));

test('line 7: a press that cannot reach the hub says so, keeps the choice over a reload, and retries as itself', () =>
  open(async (page, hub) => {
    hub.unreachable = true;
    await option(page, 'first', 'Yearly first').click();
    const failed = card(page, 'first').getByText('Not saved: The hub is unreachable.');
    await failed.waitFor();
    assert.ok((await failed.boundingBox())!.y < (await option(page, 'first', 'Yearly first').boundingBox())!.y);
    await page.reload();
    await card(page, 'first').getByText(/Your choice is kept: .*Yearly first/).waitFor();
    hub.unreachable = false;
    await card(page, 'first').getByRole('button', {name: 'Try again'}).click();
    await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts.length, 1);
    assert.match(String(hub.posts[0].press), /^[0-9a-f]{32}$/);
    assert.equal(hub.posts[0].hold, true);
  }));

test('line 7: a changed answer names the one it replaces; Keep it changes nothing', () =>
  open(async (page, hub) => {
    hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
    await card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click();
    await card(page, 'first').getByRole('button', {name: 'Keep it', exact: true}).click();
    await card(page, 'first').getByRole('button', {name: 'Change', exact: true}).click();
    await option(page, 'first', 'Yearly first').click();
    await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(hub.posts[0].replaces, 'Monthly first — keep it as it is today');
  }));

test('line 7: a changed answer stays folded once the hub sends it; Undo of a change brings the old one back', () =>
  open(
    async (page, hub) => {
      hub.change(items => void (items[0].answer = {answer: 'Monthly first — keep it as it is today', acked: null}));
      const change = card(page, 'first').getByRole('button', {name: 'Change', exact: true});
      await change.click();
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).click();
      await card(page, 'first').getByText(/^Answered: Monthly first/).waitFor();
      await change.click();
      await settle(page);
      await option(page, 'first', 'Yearly first').click();
      await card(page, 'first').getByText(/^Answered: Yearly first/).waitFor({timeout: 15_000});
      await poll(page);
      assert.equal(await card(page, 'first').getAttribute('data-open'), null);
      assert.equal(hub.delivered.length, 1);
    },
    {holdMs: 6000},
  ));

test('line 7: an Undo the hub took, with its reply lost, leaves the question open', () =>
  open(async (page, hub) => {
    await option(page, 'first', 'Yearly first').click();
    const undo = card(page, 'first').getByRole('button', {name: 'Undo'});
    await undo.waitFor();
    await poll(page);
    await page.route('**/board/undo', async route => {
      await route.fetch();
      await route.abort();
    });
    await undo.click();
    await option(page, 'first', 'Yearly first').waitFor();
    assert.equal(hub.item('first').pending, null);
  }));

test('line 8: a half-typed note keeps its text and caret across a refresh, and its text across a reload', () =>
  open(async (page, hub) => {
    await option(page, 'first', 'Something else').click();
    const note = card(page, 'first').getByLabel('What should change?');
    await note.fill('show both side by side');
    await note.evaluate((field: HTMLTextAreaElement) => field.setSelectionRange(4, 4));
    hub.change(items => void (items[1].ask.context = 'Changed meanwhile.'));
    await card(page, 'second').getByText('Changed meanwhile.').waitFor();
    assert.deepEqual(await note.evaluate((field: HTMLTextAreaElement) => [field.value, field.selectionStart, field === document.activeElement]), ['show both side by side', 4, true]);
    await page.reload();
    await note.waitFor();
    assert.equal(await note.inputValue(), 'show both side by side');
    assert.equal(hub.posts.length, 0);
  }));

test('line 9: context keeps its paragraphs; a picture is as wide as the card and opens full size', () =>
  open(async page => {
    const first = card(page, 'first');
    const above = (await first.getByText(/^Both versions are built/).boundingBox())!;
    const below = (await first.getByText(/^Nothing is public/).boundingBox())!;
    assert.ok(below.y > above.y + above.height + 4);
    const picture = first.getByRole('img', {name: /pricing-pages/});
    await picture.waitFor();
    assert.ok((await picture.boundingBox())!.width > 600);
    await picture.click();
    await page.getByRole('dialog').getByRole('img').waitFor();
  }));

test('what an asker writes stays text, its links open safely, and one option is marked', () =>
  open(async (page, hub) => {
    hub.change(() => {
      hub.item('first')!.ask.context = 'A <img src=x onerror=alert(1)> tag, javascript:alert(1), http://[::1] and https://example.com/a';
    });
    const first = card(page, 'first');
    await first.getByText(/<img src=x onerror=alert\(1\)>/).waitFor();
    assert.equal(await first.locator('img[src=x], a[href^="javascript:"]').count(), 0);
    const link = first.locator('a[href="https://example.com/a"]');
    assert.equal(await link.getAttribute('target'), '_blank');
    assert.match((await link.getAttribute('rel'))!, /noopener/);
    assert.equal(await first.getByText('Recommended', {exact: true}).count(), 1);
    await first.getByText('the saving is shown next to the price').waitFor();
  }));

test('line 10: a card has its address: it is scrolled to, focused, and a reload lands on it', () =>
  open(
    async page => {
      assert.equal(await focused(page), 'third');
      await inView(page, 'third');
      await page.reload();
      await card(page, 'third').waitFor();
      await poll(page);
      assert.equal(await focused(page), 'third');
      await inView(page, 'third');
      await page.goto(page.url().replace('third', 'gone'));
      await page.getByRole('heading', {level: 1, name: 'Inbox'}).waitFor();
      assert.equal(await page.getByRole('alert').count(), 0);
    },
    {hash: '#inbox/third', height: 600},
  ));

test("line 10: each tab's scroll comes back, on Back and on reload", () =>
  open(
    async page => {
      const at = () => card(page, 'second').evaluate(c => Math.round(c.getBoundingClientRect().top));
      await card(page, 'second').evaluate(c => c.scrollIntoView());
      await page.waitForTimeout(100);
      const was = await at();
      await page.getByRole('link', {name: /^Kanban/}).click();
      await page.getByRole('heading', {level: 1, name: 'Kanban'}).waitFor();
      await page.goBack();
      await card(page, 'second').waitFor();
      assert.equal(await at(), was);
      await page.reload();
      await card(page, 'second').waitFor();
      assert.equal(await at(), was);
    },
    {height: 500},
  ));

test('line 12: one highlighted number, and it counts what waits; a phone counts it in its bar', async () => {
  await open(async page => {
    const inbox = page.getByRole('link', {name: /^Inbox/});
    await inbox.filter({hasText: '3'}).waitFor();
    await option(page, 'first', 'Yearly first').click();
    await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
    await inbox.filter({hasText: '2'}).waitFor();
  });
  await open(
    async page => {
      const title = (await page.getByRole('heading', {level: 1}).boundingBox())!;
      assert.ok(title.y < 32, `the title starts at ${title.y}`);
      const count = page.getByRole('navigation', {name: 'Views'}).getByRole('link', {name: 'Inbox: 3 waiting'});
      await count.filter({hasText: '3'}).waitFor();
      assert.equal(await count.getAttribute('href'), '#inbox');
      // A tag is read, not tapped: small, not as high as a control.
      const tag = (await card(page, 'first').getByText('Blocks work').locator('xpath=ancestor-or-self::*[contains(@class, "astryx-token")][1]').boundingBox())!;
      assert.equal(tag.height, 20);
      // The task field and its button are a finger high, under the light or dark button, and
      // the first question is still on the first screen.
      const box = async (l: Locator) => (await l.boundingBox())!;
      const toggle = await box(page.getByRole('button', {name: /^Switch to/}));
      for (const part of [await box(page.locator('[data-give-task] .astryx-text-area-control')), await box(sendTask(page))]) {
        assert.ok(part.height >= 44, `${part.height} px to tap`);
        assert.ok(part.y >= toggle.y + toggle.height, `${part.y} is under the button`);
      }
      assert.ok((await box(card(page, 'first').getByRole('heading').first())).y < 844 / 2);
      const rows = await card(page, 'first').evaluate(c => {
        const boxes = ['Lead', 'son-lead'].map(t => [...c.querySelectorAll('span')].find(s => s.textContent === t)!.getBoundingClientRect());
        const age = [...c.querySelectorAll('span')].find(s => /^· .* ago$/.test(s.textContent!))!.getBoundingClientRect();
        return [...boxes, age].map(b => Math.round(b.top + b.height / 2));
      });
      assert.ok(Math.max(...rows) - Math.min(...rows) <= 4, `lead, name and age are on rows ${rows}`);
    },
    {width: 390},
  );
});

const LONG = `${'The import job keeps every old file, and the disk fills up. '.repeat(12)}Two ways: (1) keep them (2) drop them. Options: A) keep B) drop. Implement B?`;

test('a long question is body text under its task title, and the folded card says only the title (#1415)', () =>
  open(async (page, hub) => {
    hub.change(items => {
      items[2].ask = {...items[2].ask, question: LONG, task: 'task:acme/shop#9'};
    });
    const third = card(page, 'third');
    await third.getByRole('heading', {level: 2, name: 'acme/shop#9'}).waitFor();
    await third.getByText('keep them', {exact: false}).first().waitFor();
    const asks = third.getByText('Implement B?', {exact: true});
    assert.equal(await asks.evaluate(node => getComputedStyle(node).fontWeight), '700');
    await option(page, 'third', 'Publish').click();
    await third.getByRole('button', {name: 'Undo'}).waitFor();
    assert.equal(await third.getByText('The import job').count(), 0);
  }));

test("a gone asker's question goes under its own last heading unless it blocks work (#1415)", () =>
  open(async (page, hub) => {
    hub.change(items => {
      items[0].gone = {to: 'agent:studio/acme/coordinator'};
      items[1].gone = {to: null, finished: true};
    });
    await page.getByRole('heading', {name: 'The agent that asked is gone'}).waitFor();
    const order = await page.locator('[data-card]').evaluateAll(cards => cards.map(c => (c as HTMLElement).dataset.card));
    assert.deepEqual(order, ['first', 'third', 'second']);
    await card(page, 'first').getByText('gets your answer').waitFor();
    await card(page, 'second').getByText('your answer waits for a coordinator. The task is finished.', {exact: false}).waitFor();
    await page.getByText('3 questions wait').waitFor();
  }));

const field = (page: Page) => page.getByRole('textbox', {name: 'What should the fleet do?'});
const sendTask = (page: Page) => page.locator('[data-give-task]').getByRole('button', {name: 'Send'});
const height = async (page: Page) => (await field(page).boundingBox())!.height;

for (const width of [390, 1280]) {
  test(`#1496: a task is written, sent with Ctrl+Enter and followed to read at ${width} px`, () =>
    open(
      async (page, hub) => {
        const small = await height(page);
        const top = (await field(page).boundingBox())!.y;
        assert.ok(top < (await card(page, 'first').boundingBox())!.y, 'above the questions');
        assert.ok(await sendTask(page).isDisabled(), 'nothing to send');
        await field(page).click();
        assert.ok((await height(page)) > small, 'grows with focus');
        await field(page).press('1');
        await field(page).press('Enter');
        await field(page).pressSequentially('and the second line');
        assert.equal(hub.tasks.length, 0, 'Enter makes a new line');
        assert.equal(hub.posts.length, 0, 'a digit answers no question');
        await field(page).press('Control+Enter');
        const sent = page.locator('[data-given]');
        await sent.getByText('Sent. Not delivered yet.').waitFor();
        assert.deepEqual(hub.tasks.map(t => t.text), ['1\nand the second line']);
        assert.equal(await field(page).inputValue(), '');
        await page.getByRole('heading', {level: 1, name: 'Inbox'}).click();
        await page.waitForFunction(() => document.querySelector<HTMLTextAreaElement>('[data-give-task] textarea')!.rows === 1);
        assert.equal(await height(page), small, 'small again');
        for (const [state, line] of [['late', 'longer than a doorbell takes'], ['delivered', 'Delivered to the coordinator.'], ['read', 'Read by the coordinator.']] as const) {
          hub.given(g => void (g.sent[0].state = state));
          await sent.getByText(new RegExp(line)).waitFor();
        }
        assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      },
      {width},
    ));

  test(`#1496: with no coordinator the field says so and keeps the text at ${width} px`, () =>
    open(
      async (page, hub) => {
        hub.given(g => void (g.coordinator = null));
        await page.getByText('No coordinator is up.').waitFor();
        await field(page).fill('tidy the release notes');
        assert.ok(await sendTask(page).isDisabled());
        await field(page).press('Meta+Enter');
        await page.reload();
        await field(page).waitFor();
        assert.equal(await field(page).inputValue(), 'tidy the release notes');
        assert.equal(hub.tasks.length, 0);
        hub.given(g => void (g.coordinator = 'agent:studio/acme/coordinator'));
        await page.getByText('No coordinator is up.').waitFor({state: 'detached'});
        await sendTask(page).click();
        await page.locator('[data-given]').waitFor();
      },
      {width},
    ));
}

test('#1496: a failed send keeps the text over a reload, and the retry is the same press', () =>
  open(async (page, hub) => {
    hub.unreachable = true;
    await field(page).fill('fix the flaky test');
    await sendTask(page).click();
    await page.getByText('Not sent: The hub is unreachable.').waitFor();
    await page.reload();
    await page.getByText('Not sent: The hub is unreachable.').waitFor();
    assert.equal(await field(page).inputValue(), 'fix the flaky test');
    hub.unreachable = false;
    await sendTask(page).click();
    await page.locator('[data-given]').waitFor();
    assert.equal(await field(page).inputValue(), '');
    assert.equal(await page.getByText(/Not sent/).count(), 0);
  }));

test('#1496: a task the hub took but whose reply was lost clears itself once the board lists it', () =>
  open(async (page, hub) => {
    hub.replyLost = true;
    await field(page).fill('update the changelog');
    await sendTask(page).click();
    await page.locator('[data-given]').waitFor();
    await page.getByText(/Not sent/).waitFor({state: 'detached'});
    assert.equal(await field(page).inputValue(), '');
    assert.equal(new Set(hub.tasks.map(t => t.press)).size, 1);
  }));

test('#1496: a click on an answer while the empty field has the focus answers what was clicked', () =>
  open(
    async (page, hub) => {
      const target = option(page, 'first', 'Monthly first');
      await field(page).click();
      await target.click();
      await card(page, 'first').getByRole('button', {name: 'Undo'}).waitFor();
      assert.deepEqual(hub.posts.map(p => p.answer), ['Monthly first — keep it as it is today']);
      await page.waitForFunction(() => document.querySelector<HTMLTextAreaElement>('[data-give-task] textarea')!.rows === 1);
    },
    // Tall, so nothing scrolls: scroll anchoring would hide a moving card.
    {width: 390, height: 2400},
  ));

// Like the card that asked for it (#1498): a list, a written reference and long addresses.
const WALL = {
  question: 'Ask for reviews of these pull requests?',
  context: [
    '- acme/storefront-and-checkout#101 developer tool: also deletes old test databases',
    '- https://github.com/acme/storefront-and-checkout/pull/102 two-way sync: users edit fields, the other side gets the change',
    '- Build log: https://example.com/builds/storefront-and-checkout/2026/12/23/run-000000000001',
    'All are green and need one approval. This only asks for reviews; nothing merges.',
  ].join('\n'),
  options: ['Ask — both https://github.com/acme/storefront-and-checkout/pull/101', 'Wait'],
};

for (const width of [390, 1280]) {
  test(`a card's links read short, its list stands under its marks, nothing over the edge at ${width} px (#1498)`, () =>
    open(
      async (page, hub) => {
        hub.change(() => void Object.assign(hub.item('first')!.ask, WALL));
        const first = card(page, 'first');
        const link = (name: string) => first.getByRole('link', {name: new RegExp(`^${name} ?\\(opens`)});
        // One repository on the card: its number is enough.
        await link('#102').waitFor();
        assert.equal(await link('#102').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/pull/102');
        assert.equal(await link('acme/storefront-and-checkout#101').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/issues/101');
        assert.equal(await link('Open build log').count(), 1);
        assert.equal(await link('#101').getAttribute('href'), 'https://github.com/acme/storefront-and-checkout/pull/101');
        assert.doesNotMatch(await first.innerText(), /https:/);
        await link('#102').hover();
        await page.getByRole('tooltip').getByText('https://github.com/acme/storefront-and-checkout/pull/102').waitFor();
        const marks = await first.getByText('-', {exact: true}).evaluateAll(all => all.map(mark => mark.getBoundingClientRect().x));
        assert.equal(marks.length, 3);
        assert.equal(new Set(marks).size, 1);
        assert.ok(await first.evaluate(c => c.scrollWidth <= c.clientWidth && c.getBoundingClientRect().right <= innerWidth));
        // A second repository: each number says which.
        hub.change(() => void (hub.item('first')!.ask.context += '\nThe other side is acme/data#7.'));
        await link('acme/storefront-and-checkout#102').waitFor();
      },
      {width},
    ));
}
