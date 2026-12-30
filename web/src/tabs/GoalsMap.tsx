// The Goals tab's "Map" (#2823): every goal with its project, its lead and the project's lead,
// as a graph. It draws only what `board.goals` carries; `goalsMapLayout.ts` places it.
import {useLayoutEffect, useRef, useState, type CSSProperties} from 'react';
import {useAppShellMobile} from '@astryxdesign/core/AppShell';
import {Button} from '@astryxdesign/core/Button';
import {HStack, VStack} from '@astryxdesign/core/Layout';
import {Link} from '@astryxdesign/core/Link';
import {Text} from '@astryxdesign/core/Text';
import {Token} from '@astryxdesign/core/Token';
import type {GoalsBoard} from '../goals.ts';
import {layout, says, tagBelow, type Box} from '../goalsMapLayout.ts';
import {goalAddress, matches, plural, rulesAddress, short} from '../goalsView.ts';
import {markedAs, SAYS, Shape, TALL} from './goalParts.tsx';

// A node of a graph is a box placed by hand, whole of it pressed: none of the library's controls
// is one, so its links and its button are our own.
const BOX: CSSProperties = {position: 'absolute', boxSizing: 'border-box', display: 'flex', flexDirection: 'column', justifyContent: 'center', padding: '2px 10px', border: '1px solid var(--color-border-emphasized)', borderRadius: 'var(--radius-inner)', background: 'var(--color-background-card)', color: 'var(--color-text-primary)', textDecoration: 'none', overflow: 'hidden'};
const clamp = (lines: number, size = 14): CSSProperties => ({display: '-webkit-box', WebkitBoxOrient: 'vertical', WebkitLineClamp: lines, overflow: 'hidden', fontSize: size, lineHeight: `${size + 6}px`});
const SMALL: CSSProperties = {fontSize: 12, lineHeight: '18px', color: 'var(--color-text-secondary)'};
const NAME: CSSProperties = {fontFamily: 'var(--font-family-code)', fontSize: 13, lineHeight: '18px', overflowWrap: 'anywhere', fontWeight: 600};
const Tag = ({label}: {label: string}) => <Token size="sm" color="yellow" label={label} />;
/** Said to a screen reader where the eye sees a line. */
const Unseen = ({children}: {children: string}) => <span style={{position: 'absolute', width: 1, height: 1, overflow: 'hidden', clipPath: 'inset(50%)'}}>{children}</span>;
const Key = ({label, dashed}: {label: string; dashed?: boolean}) => (
  <HStack gap={2} vAlign="center">
    <svg width="32" height="8" aria-hidden="true"><line x1="0" y1="4" x2="32" y2="4" stroke="var(--color-text-secondary)" strokeWidth="2" strokeDasharray={dashed ? '5 4' : undefined} /></svg>
    <Text type="supporting" color="secondary">{label}</Text>
  </HStack>
);

export function GoalsMap({goals, filter, onFilter}: {goals: GoalsBoard; filter: string; onFilter: (f: string) => void}) {
  const {isMobile} = useAppShellMobile();
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [active, setActive] = useState<string>();
  const [wanted, pick] = useState<string>();
  useLayoutEffect(() => {
    const seen = new ResizeObserver(() => setWidth(box.current!.clientWidth));
    seen.observe(box.current!);
    return () => seen.disconnect();
  }, []);
  // A phone shows one project at a time.
  const picked = goals.projects.find(p => p.name === wanted)?.name ?? goals.projects[0]?.name;
  const shown = goals.rows.filter(r => matches(filter, r.text, r.project, r.lead && short(r.lead.agent)) && (!isMobile || r.project === picked));
  // A project also stays by the name of its lead: a lead pressed filters by it.
  const projects = goals.projects.filter(p => (isMobile ? p.name === picked : !filter.trim() || shown.some(r => r.project === p.name) || matches(filter, p.name, p.lead && short(p.lead.agent))));
  const idle = isMobile ? [] : goals.byLead.flatMap(g => (g.lead && !g.goals.length && matches(filter, short(g.lead.agent)) ? [g.lead] : []));
  const m = width ? layout(projects, shown, idle, width, isMobile) : undefined;
  const on = (id: string) => ({onMouseEnter: () => setActive(id), onMouseLeave: () => setActive(undefined), onFocus: () => setActive(id), onBlur: () => setActive(undefined)});
  // The whole `border`: React, taking a longhand away, would leave the box none.
  const place = (b: Box, id: string): CSSProperties => ({...BOX, left: b.x, top: b.y, width: b.w, height: b.h,
    ...(active === id && {border: '2px solid var(--color-text-primary)'})});
  const waitsIn = (name: string) => goals.rows.reduce((n, r) => n + (r.project === name && r.waits?.ask !== 'accept' ? (r.waits?.n ?? 0) : 0), 0);
  const chip = (name: string, isLed: boolean) => {
    const n = waitsIn(name);
    return `${name}${n ? ` · ${n} wait${n === 1 ? 's' : ''}` : ''}${isLed ? '' : ' · nobody leads'}`;
  };
  return (
    <VStack gap={3}>
      {isMobile && goals.projects.length > 1 && (
        <HStack gap={2} wrap="wrap">
          {goals.projects.map(p => <Button key={p.name} size="lg" variant={p.name === picked ? 'primary' : 'secondary'} aria-pressed={p.name === picked} label={chip(p.name, !!p.lead)} onClick={() => pick(p.name)} />)}
        </HStack>
      )}
      <HStack gap={4} vAlign="center" wrap="wrap">
        <Key label="Goal lead" />
        <Key label="Project lead" dashed />
      </HStack>
      <div ref={box} style={{position: 'relative', height: m?.height}} data-map="">
        {m && (
          <>
            <svg width={width} height={m.height} aria-hidden="true" style={{position: 'absolute', left: 0, top: 0, overflow: 'visible'}}>
              {/* The lines of the box in hand last, so they are on top. */}
              {[...m.edges].sort((a, b) => Number(a.of.includes(active!)) - Number(b.of.includes(active!))).map(e => {
                const isOn = !!active && e.of.includes(active);
                return <path key={e.d + e.of.join()} d={e.d} fill="none" stroke={isOn ? 'var(--color-text-primary)' : e.tree ? 'var(--color-border-emphasized)' : 'var(--color-text-secondary)'} strokeWidth={isOn ? 2.5 : 1.25} strokeOpacity={isOn ? 1 : active ? 0.15 : 0.65} strokeDasharray={e.dashed ? '5 4' : undefined} />;
              })}
            </svg>
            {projects.map(p => (
              <div key={p.name}>
                <div style={place(m.heads.get(p.name)!, `p:${p.name}`)} {...on(`p:${p.name}`)}>
                  <span style={{display: 'flex', gap: 8, alignItems: 'center', justifyContent: 'space-between'}}>
                    {/* Pressed, it leaves this project on the map. */}
                    <button type="button" style={{...NAME, fontSize: 14, flex: 1, minHeight: isMobile ? 44 : 24, padding: 0, border: 0, background: 'none', color: 'inherit', textAlign: 'start', cursor: 'pointer'}} onClick={() => onFilter(p.name)}>
                      {p.name}
                      {p.lead && <Unseen>{`, led by ${short(p.lead.agent)}`}</Unseen>}
                    </button>
                    {p.rules && <Link href={rulesAddress(p.name)} type="supporting" hasUnderline style={isMobile ? TALL : undefined}>Rules</Link>}
                  </span>
                  {!p.lead && <Text type="supporting" color="secondary">Nobody leads it</Text>}
                </div>
                {m.inProject.get(p.name)!.map(r => {
                  const s = says(r);
                  return (
                    <a key={r.id} href={goalAddress(r.id)} style={{...place(m.goals.get(r.id)!, r.id), flexDirection: 'row', alignItems: 'center', justifyContent: 'flex-start', gap: 8, ...(!r.lead && {borderStyle: 'dashed'})}} {...on(r.id)}>
                      <Shape state={markedAs(r)} label={SAYS[markedAs(r)]} />
                      <span style={{display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0}}>
                        <span style={clamp(isMobile ? 3 : 2)}>{r.text}</span>
                        {(s.wait || s.still || s.nobody) && (
                          <span style={{display: 'flex', gap: 6, ...(tagBelow(s, isMobile) ? {flexDirection: 'column', alignItems: 'flex-start'} : {alignItems: 'center'})}}>
                            {s.wait && <span style={{...SMALL, fontWeight: 600, color: s.asks ? 'var(--color-text-primary)' : 'var(--color-text-orange)', whiteSpace: 'nowrap'}}>{s.wait}</span>}
                            {s.still && <Tag label={isMobile ? `Still ${s.still} days` : `Has not moved for ${s.still} days`} />}
                            {s.nobody && <Tag label="Nobody yet" />}
                          </span>
                        )}
                      </span>
                      {r.lead && <Unseen>{`, led by ${short(r.lead.agent)}`}</Unseen>}
                    </a>
                  );
                })}
              </div>
            ))}
            {m.leads.map(n => {
              const elsewhere = goals.rows.filter(r => r.lead?.agent === n.agent).length - n.goals.length;
              const lines = [n.goals.length ? plural(n.goals.length, 'goal') : n.leads.length ? '' : 'No goal', n.leads.length && !isMobile ? `leads ${n.leads.map(p => p.name).join(', ')}` : '', isMobile && elsewhere > 0 ? `${elsewhere} more elsewhere` : ''].filter(Boolean).join(' · ');
              return (
                // Pressed, it leaves on the map what this lead has to do with.
                <button key={n.agent} type="button" style={{...place({x: m.col.lx, y: n.y, w: m.col.lw, h: n.h}, `l:${n.agent}`), alignItems: 'flex-start', textAlign: 'start', font: 'inherit', cursor: 'pointer'}} onClick={() => onFilter(short(n.agent))} {...on(`l:${n.agent}`)}>
                  <span style={{...NAME, color: n.lead.gone ? 'var(--color-text-secondary)' : undefined}}>{short(n.agent)}</span>
                  <span style={{...clamp(isMobile ? 2 : 1, 12), color: 'var(--color-text-secondary)'}}>{lines}</span>
                  {n.lead.gone && <span><Tag label="Gone" /></span>}
                </button>
              );
            })}
          </>
        )}
      </div>
    </VStack>
  );
}
