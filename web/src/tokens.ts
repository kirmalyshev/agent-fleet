// The token counts of the hub (#1721). The hub works out every sum and why it is partial; here
// they are only put into words.

/** A sum. A count the hub does not know is null, never 0. */
export type Sum = {output: number | null; input: number | null; partial?: string[]};
/** What `/board` carries; absent from an older hub, and while nothing is counted. */
export type OnBoard = {tasks: Record<string, Sum>; teams: Record<string, Sum>; team_days: number};

export type Row = Sum & {id: string; name: string};
/** `GET /tokens?days=<n>`. `days[].output` is in the order of `models`. */
export type Card = {
  from: string;
  to: string;
  total: Sum;
  models: {model: string; output: number}[];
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
