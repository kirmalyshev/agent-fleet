import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';

// Without the parenthesis V8 skims a module and parses it again at its call: 180 ms of a phone's time on
// every visit (#2090). Nothing on screen shows its loss.
test('the built page and its late part hand each module to V8 in parentheses', () => {
  for (const file of ['board-next.html', 'board-late.js']) {
    const built = readFileSync(new URL(`../../src/${file}`, import.meta.url), 'utf8');
    const modules = [...built.matchAll(/__defined\["[^"]+"\]=(\(?)function\(require,module,exports\)/g)];
    assert.ok(modules.length, `${file} has no module`);
    assert.deepEqual(modules.filter(([, open]) => !open).length, 0, file);
  }
});
