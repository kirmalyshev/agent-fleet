import type {Board, Finding} from './board.ts';
import {headingOf} from './inbox.ts';

// A finding in plain words (#1239): who handles it and what happens next, each sentence as the
// code that acts on the kind does it (doctor.rs, the host's watch, GUIDE.md). `you` only where a
// person must act now; the fleet's own findings are not red. A test in `src/hub.rs` fails while a
// kind `doctor` emits has no row here.
export const FINDING_PLAIN: Record<string, readonly [who: string, next: string, you?: boolean]> = {
  // Agents
  stale: ["the agent's lead", "Idle, done or blocked this long; the detail says what to do with it: give it work or retire it."],
  stalled: ["the agent's lead", "Its host read why it stopped and told its lead (see the detail); the lead answers or reassigns it."],
  sandbox: ["the coordinator", "A program on this machine asked for its sandbox and did not get it, so its agents ask at each command (the detail has why). The fleet changes no system setting; the next start that gets one clears this."],
  unguarded: ["the agent's lead", "It runs with no question and no guard in a person's own checkout, as its profile says. A worktree, or a lower level in the profile, ends that."],
  guard: ["the agent's lead, or a person where nobody is above it", "Its guard needs a look; the detail says what puts it right. Where no guard is found, the host told its lead once or asks by a card."],
  asking: ["the agent's lead", "It keeps asking for permissions; its host told its lead once, who looks in its pane. Nothing is changed or restarted."],
  held: ["the agent's lead", "It waits on something outside the fleet; its lead follows it up and asks you only if a person is needed."],
  heavy: ["the agent's lead", "Over the memory or CPU limit; reported, nothing is stopped."],
  context: ["the agent's lead", "Past the context limit; the detail has the handoff, or it rotates."],
  "context-limit": ["the coordinator or a lead", "The limit at which it is asked to hand over is higher than its session ever gets, so it is never asked. Set `rotate_at_tokens` below the number in the detail."],
  "slow-ci": ["the CI lead, else the repository's lead", "The repository's checks take half as long again as before; the detail names the job that grew most and since when."],
  behind: ["the agent's lead", "Its program runs an older version than the one installed; the detail has the restart command."],
  duplicate: ["the agents' leads", "Two agents in one worktree, or changing the same files; their leads decide who goes on. Nothing is stopped."],
  coordinator: ["the coordinator", "Resumed by hand or by its program, so it lacks its folder or the fleet's settings; it rotates to a fresh session (see the detail). Nothing is restarted by itself."],
  role: ["the coordinator", "A role that does not hold (its lead is down, or ranks below it, or two roots are up); the coordinator sets the roles again."],
  record: ["the agent's lead", "There is no good record of how it was started, so it cannot be put right or brought back. Nothing is done while it runs well; the lead is told if it runs without the fleet's settings or goes down."],
  unmanaged: ["the coordinator", "Started by hand, outside spawn: nothing retires or caps it. Reported only."],
  limit: ["the agent's lead", "The limits cover it and no command of its has been in its group yet. If it has run commands since they went on, its lead has it started again or told /clear."],
  "unknown-pane": ["the coordinator", "An agent the hub does not know; the detail has the `agent-fleet adopt` that brings it in."],
  name: ["the coordinator", "herdr names the pane differently from the fleet; the detail has the rename, or why it is refused."],
  "agent-name": ["the coordinator", "Its name is one herdr starts nothing under, so it cannot be restarted or brought back; the coordinator or its lead renames it, the command is in the detail."],
  seat: ["the agent's lead", "It holds a profile's seat while work waits for one; its lead frees the seat."],
  "review-capacity": ["the coordinator", "No reviewer can start now; the detail says why."],
  "session-records": ["the coordinator", "A program's session records on the machine named cannot be read (the detail names the first). Nobody edits or deletes that file: it is the program's own. Usually a newer Claude Code writes another form: the coordinator tells the fleet's maker. Until then look with `claude agents` before you replace an agent."],
  // Processes
  hung: ["the agent or its lead", "The host sent HUNG with an `agent-fleet kill` command; the agent or its lead runs it after a look. The host restarts nothing."],
  orphan: ["the host", "Its agent or worktree is gone. The host stops a proven orphan after a grace period; one in a live agent's tree is reported only."],
  hog: ["the host", "A process group over 50% CPU for 15 min that no agent owns. The host stops it only when every member is a proven orphan; otherwise it is reported only."],
  foreign: ["nobody in the fleet", "Another user's or the system's process; reported only."],
  kept: ["the agent that kept it", "Declared intentional with `agent-fleet keep`; nothing stops it while the keep holds."],
  refused: ["the agent named", "agent-fleet refused its kill or its typing into a pane; the detail says what and why. Reported only."],
  browser: ["the agent's host", "A browser tab or renderer outlived its agent; the detail has the command that closes it."],
  // Work and messages
  panes: ["the machine's owner", "This machine's panes cannot be read on the board as set up; the detail says which half is missing.", true],
  queued: ["the fleet", "Waiting in a resource's queue; it goes on when the holder lets go."],
  waiting: ["the fleet", "Waiting in the heavy queue; it starts when a seat frees."],
  breach: ["the resource's holders", "More holders than a capacity rule allows; reported, nothing is stopped."],
  undelivered: ["the recipient's host", "Tells wait while the recipient is busy; its host types them in when it is free."],
  unanswered: ["the one it waits on", "It waits for a reply to the message named; its host rang the recipient again. If none comes, its lead follows it up."],
  spawn: ["the requester", "A spawn no host picked up, or one that failed; its requester retries or picks another host."],
  "untaken-merge": ["the one who asked", "The machine that should run this merge has said nothing of it; the detail says whether it is off. The one who asked looks at that machine; it takes the merge up if it is back within 75 minutes of the asking."],
  quota: ["the fleet", "Out of quota, or close to it; new spawns take a profile with quota left until it resets."],
  "limits-changed": ["the coordinator", "A program reports other limit windows than before; the detail has both sets. `agent-fleet doctor` says which profiles can start. Reported only."],
  profile: ["the coordinator", "A spawn of this profile would be refused now; the detail says why and what would start instead. Reported only."],
  "profile-limits": ["nobody", "There is no report of these profiles' limits, so whether they can do work is not known. Reported only."],
  "orphan-pr": ["the repository's lead", "An open pull request no agent works on; its lead takes it over or closes it."],
  // Worktrees and disk
  forgotten: ["the repository's lead", "A worktree no agent holds. A clean one goes with `dev clean` or the host's sweep; one with unsaved work waits for its lead."],
  ownerless: ["the repository's lead", "A worktree nothing says who made, with its size and what holds it; reported only."],
  "free-lead": ["the coordinator", "A lead free for 30 min and a task in its repositories that nobody holds; it can be given to that lead."],
  "idle-work": ["the agents' leads", "Agents that could take more stand while work has nobody. Their lead is told once, then the coordinator; nobody is started by itself."],
  "work-path": ["the task's lead", "Work that did not reach its end: a task ended while its issue is open and nobody said what is left, or a pull request has been READY for 12 hours. Its lead is told once, a day later the coordinator."],
  "issues-unread": ["the coordinator", "The open issues of a repository could not be read, so work in it may be missing from what is offered. It is asked again every 5 minutes."],
  "old-tasks": ["the coordinator", "Tasks nobody holds that nobody moved for 14 days; they are offered to no lead until someone gives or closes them."],
  unpushed: ["the branch's agent or lead", "Commits on no remote; reported until they are pushed."],
  tmp: ["the host's sweep", "An agent's temp folder, with its size; the host's sweep removes it once its agent is down."],
  temp: ["the host's sweep", "A large folder in a temp root, with its owner if proven; reported only."],
  scratchpad: ["the host's sweep", "An agent's scratch folder, with its size and owner; reported only."],
  spool: ["the machine's owner", "Writes wait on this machine: the program that replays them has not moved for a minute. The detail names it; look at it. Nothing is ended.", true],
  bundles: ["nobody", "Commits that only a retired tree's reflog held, kept as files; nothing removes them. The detail has their size and how to bring one back."],
  cache: ["the host", "A down agent's cache; `doctor --apply` removes it once nothing has it open."],
  target: ["the worktree's agent", "A large build folder; the detail has the `cargo clean` that shrinks it."],
  // Hosts and the fleet itself
  host: ["the fleet", "The machine is over a limit (disk, memory or load), or no agent can start there (see the detail): new spawns go to other hosts until it passes. Under the disk floor the host deletes regenerable data itself."],
  battery: ["you", "A machine runs on its battery at 20% or less. Plug it in: at 0% every agent on it stops at once.", true],
  swap: ["the host", "Swap in use over its limit; the detail names the largest holders. Reported only."],
  skipped: ["nobody", "`doctor` ran out of its time budget; the detail names what it did not check. Run it again when the machine is less busy."],
  away: ["you", "The coordinator's chat in T3 Code needs you, so work or tells stand still; the detail says what: open T3 Code, renew the token, or answer or approve what the chat asks. Cards still reach this board.", true],
  "coordinator-unlisted": ["you", "The coordinator's chat is not listed, so it gets no tells and no cards. Look that T3 Code is open and the chat is not archived; `agent-fleet coordinator move --to herdr` brings it back.", true],
  "coordinator-unproved": ["you", "An earlier coordinator may still run in the background, so no new one is started. The detail names the command that ends it; then start the coordinator again.", true],
  "coordinator-unread": ["you", "What the coordinator's program recorded cannot be read, so whether an earlier coordinator runs is not known. A coordinator is still started; the detail says what could not be read."],
  "rotate-refused": ["the coordinator or a lead", "A lead is due to hand itself over and is not asked, as the fleet would refuse the command. The detail says why: often its profile in fleet.toml."],
  "coordinator-move": ["you", "A move of the coordinator between herdr and T3 Code stands still; `agent-fleet coordinator move --to herdr` takes it back.", true],
  "host-start": ["nobody", "The last start of this machine's host took a minute or more; the detail says in which part, and why. Reported only."],
  "coordinator-seat": ["you", "The file that says where the coordinator sits cannot be read, so the fleet starts and ends nothing for it; the detail says why.", true],
  comeback: ["the host", "After the multiplexer's server ended, the next agent is not started yet; the detail says what the host waits for.", false],
  scan: ["the coordinator", "A worktree scan has not been complete for half an hour, so a remote handoff onto that host cannot tell. `agent-fleet doctor` on the host names the worktree or repository, if one holds it."],
  build: ["the coordinator", "Hosts run different or old builds; a self-update brings them level, and `brew upgrade` where the detail says Homebrew."],
  update: ["the coordinator", "A self-update failed or got no answer; the coordinator looks and asks again."],
  watch: ["the host's owner", "One of the host's checks failed; the detail says which. Reported only."],
  lead: ["the lead's host", "A declared standing lead is not up; its host starts it, or tells the coordinator once why it cannot and tries again. One that is stopped is not started again until it comes up by hand or its [leads] entry changes."],
  path: ["the host's owner", "The `agent-fleet` on this host's PATH is not the one it runs; the detail says which."],
  "fleet-rules": ["the repository's lead, or you for this machine's file", "Something in fleet.toml does not hold as it is written; the detail says what and why. Nothing is stopped."],
  "merge-mode": ["the repository's lead, or you for this machine's file", "A repository does not say who merges, or says it with a word this program does not know; the detail names it. An unknown word is read as \"ask\"."],
  "checkout-held": ["whoever the detail names", "A repository's checkout on this machine is behind its default branch for more than a day and is not pulled, so scripts merged since do not run there. The detail says what holds it and who can clear it."],
  "fleet-toml": ["the repository's lead", "This checkout's fleet.toml lags the default branch, and the host reads the checkout: pull it."],
  hooks: ["the machine's owner", "A hook agent-fleet needs is missing; the detail names the file and the line to add."],
  rotate: ["the coordinator, then you", "The coordinator's swap to a fresh session failed; the host asks again after its next compaction. If its pane was left at the shell, it needs a start by hand: the BLOCKED tell has the command.", true],
  shipped: ['you', 'A brief or coordinator text on this machine is behind the shipped one; the detail has the command.'],
  "hub-file": ["you", "The file that tells the commands on this machine where the hub is has an old address, so they fail; the detail has the file and the address to write into it.", true],
  missing: ["you", "This machine lacks a program the fleet needs, or `gh` is not signed in or could not be checked; the detail has what fixes it.", true],
  program: ["nobody", "An agent program this machine adds by a file; the detail names the file."],
  "program-refused": ["you", "A file in this machine's programs folder was refused, so the fleet does not know its program; the detail says why.", true],
  "model-class": ["you", "In [classes] of fleet.toml a class names a profile that does not exist, or a class that a role needs has no profile. The detail names which; correct it there.", true],
  "program-unknown": ["you", "A profile names an agent program this machine does not know, so a spawn of it here is refused; the detail has the file to add.", true],
  forge: ["nobody", "A repository on OneDev answers. The detail says what the fleet will not do there."],
  "forge-broken": ["you", "The server of a repository's `[forge]` entry cannot be asked, or its token's file is open to others; the detail has what fixes it.", true],
  unproven: ["you", "Grok Build on this machine is of a major version the fleet's guard was not proven on; the detail has the proof script.", true],
  tick: ["you", "No scheduler completes `coordinator tick` on the coordinator's host, so red or conflicting PRs wake nobody; the detail has the scheduler line.", true],
  since: ["you", "The file that says since when this computer has a fleet cannot be understood, or its time lies ahead of the clock. The detail says which and what follows; nothing is stopped."],
  bug: ["you", "agent-fleet caught a bug in itself.", true],
};

export type Plain = {who: string | null; next: string; you: boolean};

export function findingPlain(kind: string): Plain {
  const words = Object.hasOwn(FINDING_PLAIN, kind) ? FINDING_PLAIN[kind] : undefined;
  if (!words) return {who: null, next: 'No rule for this kind yet; see the detail.', you: false};
  return {who: words[0], next: words[1], you: !!words[2]};
}

/** A kind's words in two: `line`, the first sentence and who does what, and `rest`, every
 * sentence after it. */
export function findingParts(kind: string): {line: string; rest: string} {
  const {who, next} = findingPlain(kind);
  const first = /^.*?\.(?=\s|$)/.exec(next)?.[0] ?? next;
  return {line: who ? `${first} Handled by ${who}.` : first, rest: next.slice(first.length).trim()};
}

/** The plain words cut at their backticks: every odd part is code. */
export const codeParts = (text: string) => text.split(/`([^`]+)`/);

/** A home directory reads as `~/`. */
export const home = (path: string | null | undefined) => (path ?? '').replace(/(^|[\s:+])\/(home|Users)\/[^/]+\//g, '$1~/');

/** `filter` is what was typed; it matches the kind, the subject and the detail. */
export function matches(filter: string, ...parts: unknown[]): boolean {
  const wanted = filter.trim().toLowerCase();
  return !wanted || parts.join(' ').toLowerCase().includes(wanted);
}

/** What a person must act on, one by one, and the rest by kind, in the order `doctor` gave them. */
export function groupFindings(findings: Finding[]): {you: Finding[]; kinds: [kind: string, rows: Finding[]][]} {
  const you: Finding[] = [];
  const kinds = new Map<string, Finding[]>();
  for (const finding of findings) {
    if (findingPlain(finding.kind).you) you.push(finding);
    else if (kinds.has(finding.kind)) kinds.get(finding.kind)!.push(finding);
    else kinds.set(finding.kind, [finding]);
  }
  return {you, kinds: [...kinds]};
}

/** The line under the title, over every finding, filtered or not. It speaks of findings only: a bar above may wait for the reader. */
export function findingsSummary(findings: Finding[]): string {
  const all = findings.length;
  const you = findings.filter(finding => findingPlain(finding.kind).you).length;
  if (!all) return 'No findings.';
  const rest = all - you;
  if (!you) return `No finding needs you. The fleet handles ${all === 1 ? 'the one' : `all ${all}`} itself.`;
  const need = you === 1 ? 'One finding needs you.' : `${you} findings need you.`;
  return rest ? `${need} The fleet handles the other ${rest} itself.` : need;
}

export const shortId = (id: string | null | undefined) => (id ?? '').split('/').pop()!;

/**
 * Whom a waiting ask is for. The Inbox holds only asks from a host or an implementation lead or
 * higher (State::inbox); an implementer's ask waits for whom `slow::ask_target` told: its lead
 * when up, else the root.
 */
export function waitsFor({agents, roles = {}}: Board['state'], by?: string): string {
  const role = by ? roles[by] : undefined;
  if (!by || by.startsWith('host:') || (role && role.level !== 'implementer')) return 'you';
  const up = (id?: string | null) => !!id && !!agents[id];
  const root = Object.keys(roles).find(id => roles[id].level === 'root-coordinator' && up(id));
  return shortId(up(role?.lead) ? role!.lead! : root || 'the coordinator');
}

/** Who is waited for: a bar above a tab (#1239). */
export type Wait = {who: string; by?: string; since?: string; text: string};

/**
 * The bars above a tab: what waits for the person (#2881). An agent stopped on a prompt in its
 * terminal, and an ask with no Inbox card that is not between agents; one that is has its card
 * once the agent it waits on is silent. The Inbox holds only what the operator decides: none there.
 */
export function boardWaits({state: s, inbox}: Board, tab: string): Wait[] {
  if (tab === 'inbox') return [];
  const carded = new Set((inbox ?? []).map(item => item.id));
  return [
    ...Object.entries(s.episodes ?? {})
      .filter(([id, stop]) => stop.program?.cause === 'question' && s.agents[id])
      .map(([id, stop]) => ({who: id, since: stop.program!.since, text: stop.program!.detail ?? ''})),
    ...Object.entries(s.asks ?? {})
      .filter(([id, ask]) => !carded.has(id) && !ask.addressee && waitsFor(s, ask.by) === 'you')
      .map(([id, ask]) => ({who: ask.by || id, by: ask.by, since: ask.since, text: codeParts(headingOf(id, ask, s.tasks)).join('')})),
  ].reverse();
}

/** A finding's own address on the Findings tab. */
export const findingKey = ({kind, subject}: {kind: string; subject: string}) => `${kind} ${subject}`;

/**
 * The one line on the findings only the person can handle (#2881), in the Inbox and above the
 * other tabs: what was found, what that asks of them, and where "Open" goes. The Findings tab
 * shows each itself.
 */
export function fleetAlarm(findings: Finding[], tab: string): {found: string; then: string; to: string} | null {
  if (tab === 'findings') return null;
  const you = findings.filter(finding => findingPlain(finding.kind).you);
  if (!you.length) return null;
  if (you.length > 1) return {found: `${you.length} things only you can fix`, then: '', to: '#findings'};
  const to = `#findings/${encodeURIComponent(findingKey(you[0]!))}`;
  if (you[0]!.kind === 'bug') return {found: 'agent-fleet found a bug in itself.', then: 'Only you can report it.', to};
  const {who, next} = findingPlain(you[0]!.kind);
  const first = next.split(/(?<=\.) |; /)[0]!.replaceAll('`', '').replace(/\.?$/, '.');
  return {found: 'One finding needs you:', then: who ? first : `${you[0]!.kind}.`, to};
}

/**
 * The page where the person reports a bug the fleet caught. Opening it sends its address to
 * GitHub before they have read a word, and the finding's detail can hold a process's command
 * line: so only our own fixed words go, and the detail is read to pick between them.
 */
export function reportAddress(detail: string): string {
  const which = detail.startsWith('fleet bug: marked to live agent')
    ? 'a process marked to a live agent was proved an orphan'
    : 'a bug agent-fleet caught in itself';
  const body = `agent-fleet reports: ${which}.\n\nAdd what you may share: the finding stands on your board under Findings.`;
  return `https://github.com/kirmalyshev/agent-fleet/issues/new?${new URLSearchParams({title: which[0]!.toUpperCase() + which.slice(1), body})}`;
}
