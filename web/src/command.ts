// Commands written into a card's text (#1992), found by rules so that no asker has to do anything
// right: those of the cards already open, too. A command gets the block with Copy only where its end
// is certain (backticks, quotes, or a line that runs out with no prose); else it is set as code.

/** The programs whose names open a command, each with the first words that are its subcommands. */
const PROGRAMS: Record<string, string> = {
  'agent-fleet': 'ask attach doctor host hub init kill repo restart retire setup share spawn ui update',
  apt: 'install remove update upgrade', brew: 'install services tap uninstall update upgrade',
  bun: 'add install run test x', cargo: 'build clippy fmt install run test', cd: '', chmod: '', chown: '', claude: 'mcp', codex: 'mcp', curl: '', echo: '',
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

/** What forbids: a command after it is shown, never offered. */
const FORBIDDEN = /(?<!\p{L})(not|never|avoid|dont|cannot|forbidden|не|нельзя|никогда)(?!\p{L})|n['’]t(?!\p{L})/iu;
/** Whether the sentence `text` ends in forbids what follows. */
const isForbidding = (text: string) => FORBIDDEN.test(text.split(/[.!?]\s+/).at(-1)!);

/** Whether every quote of a command is closed, as a shell reads them. */
function isClosed(command: string) {
  let quote = '';
  for (let i = 0; i < command.length; i++) {
    const c = command[i];
    if (c === '\\' && quote !== "'") i++;
    else if (quote) quote = c === quote ? '' : quote;
    else if (c === '"' || c === "'") quote = c;
  }
  return !quote;
}

/** Whether a line of a fence is a command by itself: none that goes on, opens a loop or a heredoc. */
const isWholeLine = (line: string) => isProgram(line.split(/\s/)[0]) && isClosed(line) && !/(\\|\||&&)$|<</.test(line);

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
    if (/^[,—–]$/.test(word)) break;
    if (PROSE.test(word) || /[^\x00-\x7f]/.test(bare)) break;
    // A sentence's mark ends the word, and the command with it.
    const ends = /(?<=[\w"')~])[.,:?!]+$/.exec(word);
    if (ends) word = word.slice(0, ends.index);
    found.push({word, from: start, to: start + word.length});
    if (ends || isAside) break;
  }
  return {found, isOpen};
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
    const {found, isOpen} = words(stretch, at + name.length);
    // Nothing inside an open quote is a command of its own.
    if (isOpen) program.lastIndex = to;
    // After `&&`, `|`, `;` or `sudo` a program of its own speaks, its subcommands with it.
    let current = name;
    let since = 0;
    const signs = found.flatMap(({word}, i) => {
      const before = i ? found[i - 1].word : name;
      const isNext = /^(&&|\|\|?)$|;$/.test(before) || before === 'sudo';
      if (isNext && isProgram(word)) {
        current = word;
        since = i + 1;
        return [i];
      }
      // `compose down`: a subcommand after subcommands is one too.
      const isChained = found.slice(since, i + 1).every(w => isSubcommand(current, w.word));
      return /^(&&|\|\|?)$/.test(before) || isChained || isSign(current, word, i - since) ? [i] : [];
    });
    if (!signs.length) continue;
    const last = signs.at(-1)!;
    const reached = found.at(-1)!.to;
    // A subcommand alone names a command; anything more is one to type.
    const isTyped = signs.some(i => !isSubcommand(name, found[i].word));
    const rest = stretch.slice(reached);
    const tail = found.slice(last + 1).map(w => w.word).filter(w => !isSubcommand(current, w));
    const reads = tail.length > 2 || tail.some(w => /^[a-z]+(s|ed|ing)$/.test(w));
    // After a `;` stands another command, or the sentence goes on.
    const isSplit = found.some((w, i) => /;$/.test(w.word) && !isProgram(found[i + 1]?.word ?? ''));
    const before = line.slice(0, quote ? at - 1 : at);
    // Copy gives the whole or nothing. A quoted command ends at its quote, with no shell text
    // after it; a bare one is the rest of its line, but for a sentence's dot after a plain word.
    const isWhole = quote
      ? closes >= 0 && !rest.trim() && !/^\s*([;&|<>])/.test(line.slice(closes + 1))
      : /^\s*$/.test(rest) || (rest.trim() === '.' && (/["']$/.test(found.at(-1)!.word) || !/[/=*]/.test(found.at(-1)!.word)));
    const isCertain =
      !isOpen &&
      isWhole &&
      !isSplit &&
      !isForbidding(before) &&
      isClosed(line.slice(at, reached)) &&
      !/<[\w-]+>|[\\|&;]$/.test(line.slice(at, reached)) &&
      (quote ? isTyped || TOLD.test(before) : INTRODUCED.test(before) && !reads);
    // A flag that closes the sentence's part takes its value with it.
    const hasValue = isFlag(found[last].word) && !found[last].word.endsWith(';') && last === found.length - 2;
    const upTo = found[hasValue ? last + 1 : last];
    const end = isCertain ? reached : upTo.to - (upTo.word.endsWith(';') ? 1 : 0);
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
    if (isProgram(name) && rest.length && !/<[\w-]+>/.test(span[1]) && isClosed(span[1]) && !isForbidding(before) && INTRODUCED.test(before) && (isAlone || /\b(run|paste|type|execute)\s+$|выполните\s+$/i.test(before))) {
      commands.push({from: span.index, to: last, command: span[1].trim(), isCertain: true});
    }
  }
  commands.push(...bare(line, last, line.length));
  return commands;
}

export type Command = {machine?: string; command: string};
/** Words, and the commands to copy that stand right under their last line. */
export type Part = {words: string; commands: Command[]};

/**
 * A text's words and, apart from them, the commands to copy. A command that ends its line leaves
 * the words, which keep what introduced it; one in the middle of a sentence stays there as code.
 * `parts` keeps the order of the text; the `$ ` lines close it. `isKept`: every word stays, as a
 * question's do.
 */
export function formatted(text: string, isKept = false): {words: string; commands: Command[]; parts: Part[]} {
  const out: string[] = [];
  const parts: Part[] = [];
  const marks: Command[] = [];
  const found: Command[] = [];
  let from = 0;
  const under = (commands: Command[]) => {
    found.push(...commands);
    parts.push({words: out.slice(from).join('\n'), commands});
    from = out.length;
  };
  // The lines of the fence that is open, without a `$ ` and its machine.
  let fence: {line: string; command: Command}[] | null = null;
  // The line before forbade what it introduced.
  let isBanned = false;
  // Blocks of their own only when every line is a command by itself; else code, and no Copy.
  const closeFence = () => {
    const isComment = (line: string) => line.startsWith('#');
    const isOffered = !isBanned && fence!.every(l => isComment(l.line) || isWholeLine(l.command.command));
    for (const {line, command} of fence!) {
      if (isComment(line)) out.push(line);
      else if (isOffered) under([command]);
      else out.push(line.includes('`') ? line : `\`${line}\``);
    }
    fence = null;
    isBanned = false;
  };
  for (const line of text.split('\n')) {
    const trimmed = line.replace(/[ \r]+$/, '');
    if (/^\s*```/.test(trimmed)) {
      if (fence) closeFence();
      else fence = [];
      continue;
    }
    // The line `agent-fleet ask --run` writes, `$ <machine>: <command>` (`src/state/asks.rs`), or one by hand.
    const marked = /^\$ (?:([^\s]+): )?(.*)$/s.exec(trimmed);
    const own = marked?.[2].replace(/^ +/, '');
    if (fence) {
      if (trimmed) fence.push({line: trimmed.trim(), command: {machine: marked?.[1], command: own || trimmed.trim()}});
      continue;
    }
    if (own) {
      marks.push({machine: marked![1], command: own});
      if (isKept) out.push(`\`${own}\``);
      continue;
    }
    let words = '';
    let done = 0;
    const commands: Command[] = [];
    for (const {from: at, to, command, isCertain: isSure} of commandsIn(line)) {
      const isCertain = isSure && !isBanned;
      const isLast = /^[.?!]?\s*$/.test(line.slice(to));
      if (isCertain) commands.push({command});
      words += line.slice(done, at);
      if (isCertain && isLast && !isKept) {
        words = words.replace(/^\s*(?:[-•]\s*|\d+[.)]\s*)$/, '').trimEnd();
        done = line.length;
        break;
      }
      words += line[at] === '`' ? line.slice(at, to) : `\`${command}\``;
      done = to;
    }
    words += line.slice(done);
    if (words || !line) out.push(words);
    if (commands.length) under(commands);
    if (trimmed) isBanned = /:\s*$/.test(trimmed) && isForbidding(trimmed);
  }
  if (fence) closeFence();
  under(marks);
  if (out.length === 0) out.push('');
  return {words: out.join('\n'), commands: found, parts};
}
