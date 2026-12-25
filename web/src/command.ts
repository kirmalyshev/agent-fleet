// Commands written into a card's text (#1992), found by rules so that no asker has to do anything
// right: those of the cards already open, too. A command gets the block with Copy only where its end
// is certain (backticks, quotes, or a line that runs out with no prose); else it is set as code.

/** The programs whose names open a command, each with the first words that are its subcommands. */
const PROGRAMS: Record<string, string> = {
  'agent-fleet': 'ask attach doctor host hub init kill repo restart retire setup share spawn ui update',
  apt: 'install remove update upgrade', brew: 'install services tap uninstall update upgrade',
  bun: 'add install run test x', cargo: 'build clippy fmt install run test', cd: '', chmod: '', chown: '', claude: 'mcp', codex: 'mcp', curl: '',
  docker: 'build compose down exec logs ps pull restart rm run stop up', gh: 'api auth issue pr release repo run workflow',
  git: 'add branch checkout clone commit diff fetch log merge pull push rebase remote reset revert stash status switch tag worktree',
  herdr: 'session', journalctl: '', kill: '', kubectl: 'apply delete describe get logs rollout', npm: 'ci install run test', npx: '', pip: 'install',
  pnpm: 'add install run test', psql: '', python: '', python3: '', rm: '', rsync: '', scp: '', sqlite3: '', ssh: '', sudo: '', systemctl: 'enable restart start status stop',
  terraform: 'apply init plan', tmux: 'attach kill-session ls new', wrangler: 'd1 deploy', yarn: 'add install run test',
};

/** Words of a sentence, which no command ends in. */
const PROSE = /^(a|an|and|are|be|can|for|from|i|if|in|is|it|me|my|no|not|of|on|or|please|so|that|the|then|this|to|was|we|will|with|yes|you|your|yourself)$/i;
/** What says that a command follows: nothing before it, a colon, or being told to run it. */
const INTRODUCED = /(^\s*(?:[-•]\s+|\d+[.)]\s+)?|:\s*|\b(?:run|runs|paste|type|execute)\s+|выполните\s+)$/i;

/** Told to run it, not only at the start of a line. */
const TOLD = /(:|\b(?:run|runs|paste|type|execute)|выполните)\s+$/i;

export type Found = {from: number; to: number; command: string; isCertain: boolean};

const isProgram = (word: string) => Object.hasOwn(PROGRAMS, word) || /^\.\/[\w.-]/.test(word);
const isSubcommand = (program: string, word: string) => (PROGRAMS[program] ?? '').split(' ').includes(word);
const isFlag = (word: string) => /^--?[A-Za-z0-9]/.test(word);
/** Whether `word`, `at` words after `program`, is one only a shell would read. */
const isSign = (program: string, word: string, at: number) =>
  isFlag(word) || (program === 'kill' && /^\d+$/.test(word)) || /^(&&|\|\|?|["'])/.test(word) || word.includes('/') || (at === 0 && isSubcommand(program, word));

/** The words of `text` from `from`, a quoted one whole, up to where a sentence would go on. */
function words(text: string, from: number) {
  const found: {word: string; from: number; to: number}[] = [];
  let isOpen = false;
  let isMarked = false;
  const next = /\s*((?:"(?:[^"\\]|\\.)*"|'[^']*'|[^\s"'`]|(?<=[^\s=])')+|["'`])/y;
  next.lastIndex = from;
  for (let match = next.exec(text); match; match = next.exec(text)) {
    let [, word] = match;
    const start = next.lastIndex - word.length;
    if (word === '"' || word === "'") isOpen = true;
    if (word === '`' || isOpen) break;
    // A bracket the word did not open ends the sentence's aside, and the command.
    const closed = word.indexOf(')');
    const isAside = closed >= 0 && !word.slice(0, closed).includes('(') && !/["']/.test(word);
    if (isAside) word = word.slice(0, closed);
    const bare = word.replace(/"[^"]*"|'[^']*'/g, '');
    if (/^[,;—–]$/.test(word)) {
      isMarked = true;
      break;
    }
    if (PROSE.test(word) || /[^\x00-\x7f]/.test(bare)) break;
    // A sentence's mark ends the word, and the command with it.
    const ends = /(?<=[\w"'/)~])[.,;:?!]+$/.exec(word);
    if (ends) word = word.slice(0, ends.index);
    found.push({word, from: start, to: start + word.length});
    isMarked = !!ends;
    if (ends || isAside) break;
  }
  return {found, isOpen, isMarked};
}

/** The bare commands of a stretch of a line that holds no backtick. */
function bare(line: string, from: number, to: number): Found[] {
  const commands: Found[] = [];
  const program = /(?<=^|[\s("'])(\.\/[\w./-]+|[a-z][a-z0-9-]*)(?=\s)/g;
  program.lastIndex = from;
  for (let match = program.exec(line); match && match.index < to; match = program.exec(line)) {
    const name = match[0];
    if (!isProgram(name)) continue;
    const at = match.index;
    const quote = line[at - 1] === '"' || line[at - 1] === "'" ? line[at - 1] : null;
    const closes = quote ? line.indexOf(quote, at) : -1;
    const stretch = line.slice(0, closes < 0 ? to : closes);
    const {found, isOpen, isMarked} = words(stretch, at + name.length);
    // Nothing inside an open quote is a command of its own.
    if (isOpen) program.lastIndex = to;
    // `compose down`: a subcommand after subcommands is one too.
    let opening = 0;
    while (opening < found.length && isSubcommand(name, found[opening].word)) opening++;
    const signs = found.flatMap((w, i) => (i < opening || isSign(name, w.word, i) || /^(&&|\|\|?)$/.test(found[i - 1]?.word ?? '') ? [i] : []));
    if (!signs.length) continue;
    const last = signs.at(-1)!;
    const reached = found.at(-1)!.to;
    // A subcommand alone names a command; anything more is one to type.
    const isTyped = signs.some(i => !isSubcommand(name, found[i].word));
    // What is left of the line, but for its closing mark.
    const isWhole = !isOpen && /^[.?!;:]?\s*$/.test(stretch.slice(reached));
    const tail = found.slice(last + 1).map(w => w.word).filter(w => !isSubcommand(name, w));
    const reads = tail.length > 2 || tail.some(w => /^[a-z]+(s|ed|ing)$/.test(w));
    // A quoted command ends at its quote. A bare one is certain when introduced, and either its
    // line runs out with no prose or a mark sets the closing words apart.
    const before = line.slice(0, quote ? at - 1 : at);
    const isCertain =
      !isOpen &&
      !/<[\w-]+>|[\\|&]$/.test(line.slice(at, reached)) &&
      (quote
        ? closes >= 0 && isWhole && (isTyped || TOLD.test(before))
        : INTRODUCED.test(before) && ((isWhole && !reads) || (isMarked && isTyped && /:\s*$/.test(before))));
    // A flag that closes the sentence's part takes its value with it.
    const hasValue = isFlag(found[last].word) && last === found.length - 2;
    const end = isCertain ? reached : found[hasValue ? last + 1 : last].to;
    commands.push({from: at, to: end, command: line.slice(at, end), isCertain});
    // Nothing inside an open quote is a command of its own.
    program.lastIndex = isOpen ? to : end;
  }
  return commands;
}

/** The commands of one line, in order. */
export function commandsIn(line: string): Found[] {
  const commands: Found[] = [];
  let last = 0;
  for (const span of line.matchAll(/`([^`]+)`/g)) {
    commands.push(...bare(line, last, span.index));
    last = span.index + span[0].length;
    const [name, ...rest] = span[1].trim().split(/\s+/);
    const isAlone = /^\s*[.?!]?\s*$/.test(line.slice(last));
    const before = line.slice(0, span.index);
    if (isProgram(name) && rest.length && !/<[\w-]+>/.test(span[1]) && INTRODUCED.test(before) && (isAlone || /\b(run|paste|type|execute)\s+$|выполните\s+$/i.test(before))) {
      commands.push({from: span.index, to: last, command: span[1].trim(), isCertain: true});
    }
  }
  commands.push(...bare(line, last, line.length));
  return commands;
}

/**
 * A text's words and, apart from them, the commands to copy. A command that ends its line leaves
 * the words, which keep what introduced it; one in the middle of a sentence stays there as code.
 * `isKept`: every word stays, as a question's do.
 */
export function formatted(text: string, isKept = false): {words: string; commands: {machine?: string; command: string}[]} {
  const out: string[] = [];
  const commands: {machine?: string; command: string}[] = [];
  let isFenced = false;
  for (const line of text.split('\n')) {
    const trimmed = line.replace(/[ \r]+$/, '');
    if (/^\s*```/.test(trimmed)) {
      isFenced = !isFenced;
      continue;
    }
    // The line `agent-fleet ask --run` writes, `$ <machine>: <command>` (`src/state/asks.rs`), or one by hand.
    const marked = /^\$ (?:([^\s]+): )?(.*)$/s.exec(trimmed);
    const own = marked?.[2].replace(/^ +/, '') || (isFenced ? trimmed.trim() : '');
    if (own) {
      commands.push({machine: marked?.[1], command: own});
      if (isKept) out.push(`\`${own}\``);
      continue;
    }
    let words = '';
    let done = 0;
    for (const {from, to, command, isCertain} of commandsIn(line)) {
      const isLast = /^[.?!]?\s*$/.test(line.slice(to));
      if (isCertain) commands.push({command});
      words += line.slice(done, from);
      if (isCertain && isLast && !isKept) {
        words = words.replace(/^\s*(?:[-•]\s*|\d+[.)]\s*)$/, '').trimEnd();
        done = line.length;
        break;
      }
      words += line[from] === '`' ? line.slice(from, to) : `\`${command}\``;
      done = to;
    }
    words += line.slice(done);
    if (words || (!line && !isFenced)) out.push(words);
  }
  return {words: out.join('\n'), commands};
}
