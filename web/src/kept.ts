// What the disk sweeps kept (#1716), as `GET /kept` answers it, sorted into three lists: only the
// operator can decide, the fleet removes it by itself later, and the fleet does not touch it.
import {plural, type Fleet} from './fleet.ts';

export type Kept = {
  at: string; first?: string | null; host: string; path: string; reason: string; bytes?: number | null;
  /** Who last had the tree, `was` the name it had it under, and the goal of its newest task.
   * A hub from before #2918 sends none, and neither does one that has no record. */
  agent?: string; was?: string; goal?: {id: string; text: string};
};

export type Where = 'yours' | 'later' | 'left';
export type Item = {
  key: string; host: string; path: string;
  /** How many things this one record is of, where it is of more than one. */
  count?: number;
  /** Absent where the sweep did not measure it. */
  bytes?: number;
  /** When the state first and last held a record of this path. */
  since: string; at: string;
  where: Where;
  /** Kept because the sweep means to: not something it tried and could not do. */
  isOnPurpose: boolean;
  why: string;
  /** What it waits for, or why nothing says it goes. */
  waits: string;
  agent?: string;
  was?: string;
  goal?: {id: string; text: string};
  /** What removing it would lose, as far as the host's counts say. Never "nothing". */
  lost: string;
  /** For `yours`: the command to look, and the tree it may be decided for. */
  look?: string;
  canDecide?: boolean;
};
export type Reason = {why: string; waits: string; items: Item[]; count: number; bytes: number; unknown: number};

/** A kept item is written again every day it is still kept; an older record is of one that went. */
const FRESH_MS = 48 * 3_600_000;
/** The hub holds this many paths a host (`SWEEP_KEPT_CAP`): at it, some have fallen off. */
export const HELD = 500;

export function atCap(kept: Kept[]): boolean {
  const held = new Map<string, number>();
  for (const {host} of kept) held.set(host, (held.get(host) ?? 0) + 1);
  return [...held.values()].some(n => n >= HELD);
}

const LOG = 'log --oneline --branches --not --remotes';
type Rule = [RegExp, Where, string, string, string?];
/**
 * The reason codes of `sweep::kept_code`, first match wins. `later` is only what the sweep removes
 * once the named thing ends or time passes; whatever hangs on a further proof is `left`.
 */
const RULES: Rule[] = [
  // GitHub could not be asked: not yet anyone's to decide, the next sweep asks again.
  [/pr_lookup_failed|prs_are_unreadable/, 'left', 'GitHub could not be asked about its commits', 'The next sweep asks again'],
  [/^skipped_timed_out/, 'left', 'The check took too long', 'The next sweep tries again'],
  [/^remove_failed/, 'left', 'Removing it failed', 'The next sweep tries again; nothing says it will work'],
  [/unreadable_(?!.*prs)/, 'left', 'Something in it cannot be read', 'It stays until someone can read it'],
  [/^git_/, 'left', 'A git command failed in it', 'It stays while git fails there'],
  [/leaked_pids/, 'left', 'A process left behind still holds it', 'The host log says why it was not stopped'],
  [/small_files_and_folders_left_loose$/, 'left', 'Small files and folders left loose in a temp folder', 'Nothing proves whose they are, so cleanup leaves them. To see them, look in that folder on the host'],
  [/nothing_marks_it/, 'left', 'Loose in a temp folder, with no git clone or worktree in it', 'Nothing proves whose it is, so cleanup leaves it'],
  [/^holds_files_beside/, 'left', 'Other files lie beside its git clones and worktrees', 'Cleanup can prove only the clones and worktrees, so it leaves the whole folder until the other files are moved out'],
  [/person_keeps/, 'left', 'A person keeps it: it holds a “keep”', 'Until the “keep” is removed'],
  [/^written_in_the_last/, 'left', 'Written in the last 4 days', 'After 4 quiet days it goes only if cleanup can prove that nothing is lost with it'],
  // An agent is up: its work is its own, not yet anyone's to decide.
  [/^agent_|is_up_in|live_agent_uses/, 'later', 'An agent is up in it', 'Goes after the agent ends, if nothing in it is unique'],
  [/agent_is_up_or_unproven/, 'later', 'Its agent is up, or not proven gone', 'Goes after the agent is proven gone, if nothing in it is unique'],
  [/files_git_cannot_judge/, 'later', 'Files git cannot judge, written in the last 24 h', 'Goes after 24 h without a write'],
  [/^down_only/, 'later', 'Its agent has not been down long enough', 'Goes once it stays down, if nothing in it is unique'],
  [/^idle_too_short/, 'later', 'Not idle long enough', 'Goes after the idle time, if nothing uses it first'],
  [/session_is_live/, 'later', 'A session is live in it', 'Goes after the session ends, if nothing in it is unique'],
  [/retire_still_owns/, 'later', 'A retire is working on it', 'Goes with the retire'],
  [/^in_use|cache_in_use|is_no_idle_shell/, 'later', 'A process is using it', 'Goes after the process ends, if nothing else holds it'],
  [/^dirty$|uncommitted_change|with_uncommitted/, 'yours', 'Files are not committed', '', 'status --short'],
  [/has_ignored_files/, 'yours', 'It holds ignored files that are not build output', '', 'status --short --ignored'],
  [/stash/, 'yours', 'It has a stash', '', 'stash list'],
  [/reflog/, 'yours', 'Commits that only its reflog holds', '', 'reflog'],
  [/unpushed|on_no_remote|on_no_branch/, 'yours', 'Commits are on no remote', '', LOG],
  [/rebase_or_bisect/, 'yours', 'A rebase or bisect stopped halfway', '', 'status'],
  [/patch_cannot_carry/, 'yours', 'Work a patch cannot carry', '', 'status --short'],
  [/^unproven/, 'left', 'The sweep could not prove it is safe to remove', 'It stays until the proof can be read'],
];

/** `496_small_files_…` is one record of 496. The counts in other reasons are of commits. */
const countIn = (code: string) => Number(/^(\d+)_small_files_and_folders_left_loose$/.exec(code)?.[1]) || undefined;

/** Reasons the sweep keeps a path for on purpose, beside all of `later`. A reason no rule knows
 * is not one. */
const ON_PURPOSE = /nothing_marks_it|small_files_and_folders_left_loose$|person_keeps|^written_in_the_last/;

/** What a count does not cover, by the reason's words. */
const UNCOUNTED: Record<string, string> = {
  'It holds ignored files that are not build output': 'ignored files are not counted',
  'It has a stash': 'the stash is not counted',
  'Commits that only its reflog holds': 'commits only the reflog holds are not counted',
  'A rebase or bisect stopped halfway': 'the stopped rebase or bisect is not counted',
};

/** The count a reason stands on, by its words, and what to say where the report has none. */
const COUNTED: Record<string, ['unpushed' | 'dirty', string]> = {
  'Commits are on no remote': ['unpushed', 'the host’s last report counts no commit'],
  'Files are not committed': ['dirty', 'the host’s last report counts no file'],
};

function wouldLose(tree: {unpushed?: number; dirty?: number} | undefined, why: string): string {
  const counts = [
    tree?.unpushed ? `${plural(tree.unpushed, 'commit')} nowhere else` : '',
    tree?.dirty ? `${plural(tree.dirty, 'file')} not committed` : '',
  ].filter(Boolean).join(', ');
  const own = COUNTED[why];
  const missing = !counts ? 'the host’s last report counts nothing' : own && !tree?.[own[0]] ? own[1] : '';
  const unknown = !tree ? 'the host does not report this folder' : (UNCOUNTED[why] ?? missing);
  if (!unknown) return `Would be lost: ${counts}`;
  return counts ? `Would be lost: ${counts}. The rest is not known: ${unknown}.` : `What would be lost is not known: ${unknown}`;
}

const quoted = (path: string) => `'${path.replaceAll("'", `'\\''`)}'`;

function ruled(code: string): {where: Where; why: string; waits: string; look?: string} {
  const found = RULES.find(([pattern]) => pattern.test(code));
  if (!found) return {where: 'left', why: code.replaceAll('_', ' '), waits: 'Nothing says it goes by itself'};
  const [, where, why, waits, look] = found;
  return {where, why, waits, look};
}

/** One item a host and path, by its newest record, while that is fresh. Largest first. */
export function keptItems(kept: Kept[], fleet: Fleet, now = Date.now()): Item[] {
  const up = new Set(Object.entries(fleet.worktree_of ?? {}).filter(([agent]) => agent in fleet.state.agents).map(([, tree]) => tree));
  const latest = new Map<string, {last: Kept; since: string}>();
  for (const record of kept) {
    const key = `${record.host}:${record.path}`;
    const seen = latest.get(key);
    const from = record.first ?? record.at;
    latest.set(key, {
      last: !seen || Date.parse(record.at) >= Date.parse(seen.last.at) ? record : seen.last,
      since: !seen || Date.parse(from) < Date.parse(seen.since) ? from : seen.since,
    });
  }
  return [...latest]
    .filter(([, {last}]) => now - Date.parse(last.at) < FRESH_MS)
    .map(([key, {last, since}]) => {
      let {where, why, waits, look} = ruled(last.reason);
      if (where === 'yours' && up.has(key)) ({where, why, waits, look} = {...ruled('is_up_in')});
      return {
        key, host: last.host, path: last.path, count: countIn(last.reason), bytes: last.bytes || undefined, since, at: last.at, where, why, waits,
        isOnPurpose: where === 'later' || ON_PURPOSE.test(last.reason),
        agent: last.agent, was: last.was, goal: last.goal,
        lost: wouldLose(fleet.state.worktrees[key]?.state, why),
        look: look && `git -C ${quoted(last.path)} ${look}`,
        // `retire --decide` answers for uncommitted files in a tree; for commits there is none.
        canDecide: where === 'yours' && look === 'status --short' && key in fleet.state.worktrees,
      };
    })
    .sort((a, b) => (b.bytes ?? 0) - (a.bytes ?? 0) || a.key.localeCompare(b.key));
}

/** What `items` come to: the known sizes, and how many have none. */
export const total = (items: Item[]) => ({
  bytes: items.reduce((n, i) => n + (i.bytes ?? 0), 0),
  unknown: items.filter(i => i.bytes === undefined).length,
});

/** One line a reason, the largest first. */
export function byReason(items: Item[]): Reason[] {
  const all = new Map<string, Reason>();
  for (const item of items) {
    const reason = all.get(item.why) ?? {why: item.why, waits: item.waits, items: [], count: 0, bytes: 0, unknown: 0};
    reason.items.push(item);
    reason.count += item.count ?? 1;
    reason.bytes += item.bytes ?? 0;
    reason.unknown += item.bytes === undefined ? 1 : 0;
    all.set(item.why, reason);
  }
  return [...all.values()].sort((a, b) => b.bytes - a.bytes || b.count - a.count);
}
