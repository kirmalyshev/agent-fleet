// Where the Goals tab's map puts its boxes and lines: columns project, goal, lead; on a phone
// the project stands over its goals. No DOM here.
import type {GoalProject, GoalRow, Lead} from './goals.ts';

export type Box = {x: number; y: number; w: number; h: number};
export type LeadNode = {agent: string; lead: Lead; goals: GoalRow[]; leads: GoalProject[]; y: number; h: number};
/** A line, and the boxes it joins: `p:<project>`, a goal's id, `l:<agent>`. `tree` joins a
 *  project to its goal, `dashed` a project to its lead. */
export type Edge = {d: string; of: string[]; dashed?: boolean; tree?: boolean};

const GAP = 8;

/** A goal's line under its text: what waits, or a tag. `asks`: it is a new goal that asks. */
export function says(r: GoalRow): {wait?: string; asks?: boolean; still?: number; nobody?: boolean} {
  const w = r.waits;
  const wait = !w ? undefined : w.ask === 'accept' ? 'Accept it?' : w.ask === 'close' ? 'Close it?' : w.ask === 'change' ? 'Change it?' : `${w.n} wait${w.n === 1 ? 's' : ''} for you`;
  return {wait, asks: w?.ask === 'accept', still: r.stillDays || undefined, nobody: !r.lead};
}

const goalHeight = (r: GoalRow, isPhone: boolean) => {
  const s = says(r);
  return (isPhone ? 72 : 52) + (s.wait || s.still || s.nobody ? 24 : 0) + (tagBelow(s, isPhone) ? 24 : 0);
};

/** On a phone a new goal's question and a tag have no room side by side. */
export const tagBelow = (s: ReturnType<typeof says>, isPhone: boolean) => isPhone && !!s.asks && !!(s.still || s.nobody);

/** `idle`: the leads with no goal. */
export function layout(projects: GoalProject[], rows: GoalRow[], idle: Lead[], width: number, isPhone: boolean) {
  const col = isPhone
    ? {pw: width - 156, gx: 20, gw: width - 176, lx: width - 128, lw: 128}
    : {pw: 160, gx: 200, gw: Math.min(440, width - 500), lx: width - 200, lw: 200};
  const leads = new Map<string, LeadNode>();
  const node = (lead: Lead) => {
    let n = leads.get(lead.agent);
    if (!n) leads.set(lead.agent, (n = {agent: lead.agent, lead, goals: [], leads: [], y: 0, h: isPhone ? 72 : 52}));
    if (lead.gone) n.h = isPhone ? 96 : 76;
    return n;
  };
  for (const p of projects) if (p.lead) node(p.lead).leads.push(p);
  for (const r of rows) if (r.lead) node(r.lead).goals.push(r);
  for (const l of idle) node(l);
  const inProject = new Map(projects.map(p => [p.name, rows.filter(r => r.project === p.name)]));
  const heads = new Map<string, Box>();
  const goals = new Map<string, Box>();
  let height = 0;
  // A lead stands beside the middle of its goals, and in a project the goals then go in the
  // order of their leads, so that fewer lines cross: a few passes settle both.
  for (let pass = 0; pass < 4; pass++) {
    let y = 0;
    for (const p of projects) {
      const h = p.lead ? 44 : 68;
      heads.set(p.name, {x: 0, y, w: col.pw, h});
      // The goals start under the project's box, so its lead's line is free.
      y += h + GAP;
      for (const r of inProject.get(p.name)!) {
        const gh = goalHeight(r, isPhone);
        goals.set(r.id, {x: col.gx, y, w: col.gw, h: gh});
        y += gh + GAP;
      }
      y += 16;
    }
    height = y;
    const middle = (n: LeadNode) => {
      const of = n.goals.length ? n.goals.map(r => goals.get(r.id)!) : n.leads.map(p => heads.get(p.name)!);
      return of.length ? of.reduce((s, b) => s + b.y + b.h / 2, 0) / of.length : Infinity;
    };
    let next = 0;
    for (const n of [...leads.values()].sort((a, b) => middle(a) - middle(b))) {
      const want = middle(n);
      n.y = Math.max(next, Number.isFinite(want) ? want - n.h / 2 : next);
      next = n.y + n.h + GAP;
    }
    height = Math.max(height, next);
    const at = (r: GoalRow) => (r.lead ? leads.get(r.lead.agent)!.y : Number.MAX_VALUE);
    if (pass < 3) for (const list of inProject.values()) list.sort((a, b) => at(a) - at(b));
  }
  const edges: Edge[] = [];
  const curve = (x1: number, y1: number, x2: number, y2: number) => {
    const bend = (x2 - x1) / 2;
    return `C ${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}`;
  };
  for (const p of projects) {
    const head = heads.get(p.name)!;
    for (const r of inProject.get(p.name)!) {
      const g = goals.get(r.id)!;
      const gy = g.y + g.h / 2;
      const of = [`p:${p.name}`, r.id, r.lead ? `l:${r.lead.agent}` : ''];
      edges.push({d: `M 8 ${head.y + head.h} V ${gy} H ${g.x}`, of, tree: true});
      if (r.lead) {
        const l = leads.get(r.lead.agent)!;
        edges.push({d: `M ${g.x + g.w} ${gy} ${curve(g.x + g.w, gy, col.lx, l.y + l.h / 2)}`, of});
      }
    }
    if (p.lead) {
      const l = leads.get(p.lead.agent)!;
      const py = head.y + head.h / 2;
      const turn = col.gx + col.gw;
      edges.push({d: `M ${head.w} ${py} H ${turn} ${curve(turn, py, col.lx, l.y + l.h / 2)}`, of: [`p:${p.name}`, `l:${p.lead.agent}`], dashed: true});
    }
  }
  return {col, heads, goals, leads: [...leads.values()].sort((a, b) => a.y - b.y), inProject, edges, height};
}
