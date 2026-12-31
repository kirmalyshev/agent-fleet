// What the hub answers `/board?since=` with (docs/PROTOCOL.md, "Only what changed"), for the fake
// hubs. The real one's answers are merged in `delta.hub.test.ts`.
import type {Change} from '../src/delta.ts';

type Json = Record<string, unknown>;
const isObject = (value: unknown): value is Json => typeof value === 'object' && value !== null && !Array.isArray(value);

export function changes(before: Json, after: Json, at: string[] = []): Change[] {
  const keys = Object.keys(after);
  const inner = keys.filter(key => at.length < 2 && Object.hasOwn(before, key) && isObject(before[key]) && isObject(after[key]));
  const set = keys.filter(key => !inner.includes(key) && (!Object.hasOwn(before, key) || JSON.stringify(before[key]) !== JSON.stringify(after[key])));
  const gone = Object.keys(before).filter(key => !Object.hasOwn(after, key));
  const isMoved = keys.join('\n') !== Object.keys(before).join('\n');
  const own: Change = {at, ...(set.length && {set: Object.fromEntries(set.map(key => [key, after[key]]))}), ...(gone.length && {gone}), ...(isMoved && {order: keys})};
  return [...(set.length || gone.length || isMoved ? [own] : []), ...inner.flatMap(key => changes(before[key] as Json, after[key] as Json, [...at, key]))];
}
