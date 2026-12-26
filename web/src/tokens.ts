// The token counts of the hub (#1721). The hub works out every sum and why it is partial; here
// they are only put into words.

/** Tokens not at list price, and the words their writer gave for it. */
export type OffList = {tokens: number; why: string[]};
/**
 * A sum. A count the hub does not know is null, never 0. `price` is the hub's words for the list
 * price, absent while nothing shown beside it has one.
 */
export type Sum = {output: number | null; input: number | null; partial?: string[]; price?: string; off?: OffList};
/** What the prices are read from; absent while nothing shown has one. */
export type Priced = {on: string; own: boolean};
/** What `/board` carries; absent from an older hub, and while nothing is counted. */
export type OnBoard = {tasks: Record<string, Sum>; teams: Record<string, Sum>; team_days: number; priced?: Priced};

export type Row = Sum & {id: string; name: string};
/** `GET /tokens?days=<n>`. `days[].output` is in the order of `models`. */
export type Card = {
  from: string;
  to: string;
  total: Sum;
  models: {model: string; output: number; price?: string}[];
  priced?: Priced;
  days: {day: string; output: number[]}[];
  leads: Row[];
  tasks: Row[];
};

export function count(n: number | null): string {
  if (n === null) return 'unknown';
  if (n < 1000) return `${n}`;
  const [by, unit] = n < 999_500 ? [1e3, 'k'] : n < 999_500_000 ? [1e6, 'M'] : [1e9, 'B'];
  const of = n / by;
  return `${of < 9.95 ? of.toFixed(1).replace(/\.0$/, '') : Math.round(of)}${unit}`;
}

/** A count with the star of a partial sum. */
export const starred = (n: number | null, sum: Sum): string => (sum.partial?.length ? `${count(n)} *` : count(n));

/** What the star stands for, for the sums shown; empty when all are whole. */
export function partialWords(sums: (Sum | undefined)[]): string {
  const why = [...new Set(sums.flatMap(sum => sum?.partial ?? []))].sort();
  return why.length ? `* partial, the true number is higher: ${why.join('; ')}.` : '';
}

/** What a `$` stands for, said once under whatever shows one. */
export function priceNote({on, own}: Priced): string {
  const read = new Date(on).toLocaleDateString('en-GB', {day: 'numeric', month: 'short', year: 'numeric', timeZone: 'UTC'});
  return `$: list price of ${read}. Not a bill: a subscription does not pay by token. Some answers have no price: fast, batch or region, a model the table does not know, or counted before prices were.${own ? ' Some rates are this machine’s own.' : ''}`;
}

const OFF_WORDS: Record<string, string> = {fast: 'fast mode', region: 'US only', batch: 'batch'};
export const offWords = ({tokens, why}: OffList): string => `${count(tokens)} tokens not at list price: ${why.map(w => OFF_WORDS[w] ?? w).join(', ')}`;
