import assert from 'node:assert/strict';
import {test} from 'node:test';
import {formatted} from '../src/command.ts';

const SSH = `ssh -t deploy@example.invalid 'cd /srv/shop && ./bin/migrate --apply'`;

test('a command that is certain is copied whole, and what introduced it stays (#1992)', () => {
  for (const [text, words, commands] of [
    [`Open the Terminal on the Mac and paste: ${SSH}`, 'Open the Terminal on the Mac and paste:', [SSH]],
    [`${SSH}.`, '', [SSH]],
    ['git -C /srv/shop push origin main', '', ['git -C /srv/shop push origin main']],
    ["May you run 'kill 101 102'?", "May you run '`kill 101 102`'?", ['kill 101 102']],
    ['- cd ~/shop && ./dev up', '', ['cd ~/shop && ./dev up']],
    ['On the server: `herdr --session shop`', 'On the server:', ['herdr --session shop']],
    ["Please run 'claude mcp remove -s user notes' yourself", "Please run '`claude mcp remove -s user notes`' yourself", ['claude mcp remove -s user notes']],
    ['Then run `npm test --silent` and tell me', 'Then run `npm test --silent` and tell me', ['npm test --silent']],
    ['Paste:\n```\nnpm run seed\n\ndocker compose up -d\n```\nThen reload.', 'Paste:\nThen reload.', ['npm run seed', 'docker compose up -d']],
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
    const got = formatted(text);
    assert.deepEqual([got.words, got.commands], [words, []], text);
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

const copied = (text: string) => formatted(text).commands.map(c => c.command);

test('Copy gives the whole command or nothing (#1992)', () => {
  for (const command of ['rsync -a site/. deploy@example.invalid:/srv/', 'cd /srv/shop; ./bin/migrate --apply', 'psql -c "select 1" ; echo ok', 'npm run build && npm test', 'sudo systemctl restart shop']) {
    assert.deepEqual(copied(`Paste: ${command}`), [command], command);
  }
  for (const text of [
    'Paste: curl -s https://example.invalid/list?',
    "Paste: ssh host 'echo it's done'",
    'Paste: cd /srv/shop; then tell me',
    'Paste: git push origin main; report back',
    'Paste: FOO=1 ./dev up --all',
    "run 'cd /srv/shop' && ./bin/migrate",
    'In a terminal: cd ~/shop && claude , choose Yes',
    'Paste: cd /srv/shop.',
  ]) {
    assert.deepEqual(copied(text), [], text);
  }
  assert.equal(formatted('Run: npm run build && npm test, then say').words, 'Run: `npm run build && npm test`, then say');
  assert.equal(formatted('Then sudo systemctl restart shop, please').words, 'Then `sudo systemctl restart` shop, please');
});

test('a forbidden command is never offered (#1992)', () => {
  for (const text of [
    'Do not run: rm -rf /srv/shop',
    'Never run git push --force origin main',
    "Don't run `git push --force`",
    "Please don't paste: 'rm -rf /srv/shop'",
    'Не выполните `rm -rf /srv/shop`',
    'Нельзя запускать: git push --force origin main',
    'Never run this:\ngit push --force origin main',
    'Never run this:\n```\nrm -rf /srv/shop\n```',
  ]) {
    assert.deepEqual(copied(text), [], text);
  }
  assert.deepEqual(copied('It did not start. Run: ./dev up --all'), ['./dev up --all']);
});

test('each command stands under the line that introduced it (#1992)', () => {
  const {parts} = formatted('On the server: git -C /srv/shop pull --ff-only\nOn the laptop: ./dev up --all\nIt asks once.\n$ laptop: ls');
  assert.deepEqual(parts.map(p => [p.words, p.commands.map(c => c.command)]), [
    ['On the server:', ['git -C /srv/shop pull --ff-only']],
    ['On the laptop:', ['./dev up --all']],
    ['It asks once.', ['ls']],
  ]);
});

test('a fence is blocks only when each line is a whole command (#1992)', () => {
  for (const lines of [
    ['docker run -d \\', '  --name shop \\', '  shop:latest'],
    ["python3 - <<'EOF'", 'print(1)', 'EOF'],
    ['cat <<EOF > notes', 'rm -rf /srv/shop', 'EOF'],
    ['for f in *.log; do', '  rm $f', 'done'],
    ['git log |', 'grep shop'],
  ]) {
    const got = formatted(['Paste:', '```', ...lines, '```'].join('\n'));
    assert.deepEqual(got.commands, [], lines[0]);
    for (const line of lines) assert.ok(got.words.includes(`\`${line.trim()}\``), got.words);
  }
  const got = formatted('```\n# stop it first\n$ docker compose down\ngit pull --ff-only\n```');
  assert.deepEqual([got.words, got.commands.map(c => c.command)], ['# stop it first', ['docker compose down', 'git pull --ff-only']]);
});
