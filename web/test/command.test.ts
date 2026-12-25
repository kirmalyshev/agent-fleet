import assert from 'node:assert/strict';
import {test} from 'node:test';
import {formatted} from '../src/command.ts';

const SSH = `ssh -t deploy@example.invalid 'cd /srv/shop && ./bin/migrate --apply'`;

test('a command that is certain is copied whole, and what introduced it stays (#1992)', () => {
  for (const [text, words, commands] of [
    [`Open the Terminal on the Mac and paste: ${SSH}`, 'Open the Terminal on the Mac and paste:', [SSH]],
    [`${SSH}.`, '', [SSH]],
    ['git -C /srv/shop push origin main', '', ['git -C /srv/shop push origin main']],
    ['In a terminal: cd ~/shop && claude , choose Yes', 'In a terminal: `cd ~/shop && claude` , choose Yes', ['cd ~/shop && claude']],
    ["May you run 'kill 101 102'?", "May you run '`kill 101 102`'?", ['kill 101 102']],
    ['- cd ~/shop && ./dev up', '', ['cd ~/shop && ./dev up']],
    ['On the server: `herdr --session shop`', 'On the server:', ['herdr --session shop']],
    ["Please run 'claude mcp remove -s user notes' yourself", "Please run '`claude mcp remove -s user notes`' yourself", ['claude mcp remove -s user notes']],
    ['Then run `npm test --silent` and tell me', 'Then run `npm test --silent` and tell me', ['npm test --silent']],
    ['Paste:\n```\nmake seed\n\ndocker compose up -d\n```\nThen reload.', 'Paste:\nThen reload.', ['make seed', 'docker compose up -d']],
  ] as const) {
    const got = formatted(text);
    assert.deepEqual([got.words, got.commands.map(c => c.command)], [words, commands], text);
  }
});

test('what only looks like a command is code, and no Copy gives it (#1992)', () => {
  for (const [text, words] of [
    ['Deploy it with gh workflow run staging.yml --ref cart. I advise it.', 'Deploy it with `gh workflow run staging.yml --ref cart`. I advise it.'],
    ["'agent-fleet kill' refuses them", "'`agent-fleet kill`' refuses them"],
    ['Paste: agent-fleet retire --worktree <path>', 'Paste: `agent-fleet retire --worktree <path>`'],
    ["run: ssh build@example.invalid 'systemctl restart shop", "run: ssh build@example.invalid 'systemctl restart shop"],
    ['The check needs ./dev up --all; may I?', 'The check needs `./dev up --all`; may I?'],
    ['git push --force is what the rule blocks.', '`git push --force` is what the rule blocks.'],
    ['git log --oneline shows nothing', '`git log --oneline` shows nothing'],
    ['agent-fleet kill refuses fleet daemons', '`agent-fleet kill` refuses fleet daemons'],
    ['Затем: docker compose down на сервере', 'Затем: `docker compose down` на сервере'],
  ]) {
    assert.deepEqual(formatted(text), {words, commands: []}, text);
  }
});

test('a name in a sentence, a file, a URL or an option is no command (#1992)', () => {
  for (const text of [
    'git is clean, and the gh token is not touched',
    'docs/GUIDE.md and src/cmdline.rs change; ssh is not used',
    'See https://example.com/git/push --force is not there',
    'the --run flag of the ask command',
    '`agent-fleet restart --all` restarts every agent, so ask first',
    'clippy and fmt pass - nothing else changed',
    'may you stop my two processes, 101 and 102?',
  ]) {
    const got = formatted(text);
    assert.deepEqual(got.commands, [], text);
    if (!text.startsWith('See')) assert.equal(got.words, text);
  }
});
