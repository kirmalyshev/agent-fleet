// Invented data of a task with no web address, its questions, and a report that was answered (#3251).
import type {Board} from '../src/board.ts';
import type {Talk} from '../src/say.ts';
import {BOARD} from './fixture.ts';

const ago = (minutes: number) => new Date(Date.now() - minutes * 60_000).toISOString();
export const COORDINATOR = 'agent:studio/acme/coordinator';
export const WRITER = 'agent:studio/acme/recipes-import-implementer';
export const LEAD = 'agent:studio/acme/recipes-lead';
export const BARE = 'task:recipes/import-old-cards';
export const LINKED = 'task:acme/shop#7';
export const REPORT = '01REPORT0000000000000000AA';
export const CARD = '01CARD000000000000000000AA';

const QUESTION = 'Import the old recipe cards now, or after the new search is out?';
const ANSWER = 'After the search. Defer it, we will come back later';

export const board = (): Board => ({
  ...BOARD,
  state: {
    ...BOARD.state,
    agents: {
      [COORDINATOR]: {state: 'idle', host: 'studio', since: ago(20)},
      [LEAD]: {state: 'idle', host: 'studio', since: ago(50)},
      [WRITER]: {state: 'working', host: 'studio', since: ago(40)},
    },
    roles: {[COORDINATOR]: {level: 'root-coordinator'}, [LEAD]: {level: 'domain-lead'}, [WRITER]: {level: 'implementer', lead: LEAD}},
    tasks: {
      [BARE]: {phase: {kind: 'owned', owner: WRITER, sub: 'working'}, since: ago(26 * 60), title: 'Import the old recipe cards', url: null, lead: LEAD},
      [LINKED]: {phase: {kind: 'owned', owner: LEAD, sub: 'working'}, since: ago(300), title: 'Cart totals are off by a cent', url: 'https://github.com/acme/shop/issues/7'},
      'task:recipes/search': {phase: {kind: 'queued'}, since: ago(600), title: 'A search that forgives typing mistakes', url: null},
    } as Board['state']['tasks'],
    hosts: {studio: {}},
  },
  findings: [],
  inbox: [],
  given: {
    says: true,
    coordinator: COORDINATOR,
    sent: [
      {
        id: REPORT,
        press: 'p1',
        text: 'Look at what the recipe box still lacks before we can start on it',
        since: ago(190),
        state: 'read',
        outcome: 'answered',
        answer: 'The recipe box is ready but for two things: the old cards are not imported, and the search finds only exact words. The import takes a day and blocks nothing else. You can choose in the card what comes first.',
        card: {id: CARD, question: QUESTION, answer: ANSWER, at: ago(150)},
        agents: [],
      },
    ],
  },
  task_window: {total: 3, shipped: 3},
});

export const taskTalk = (): Talk => ({
  to: {agent: WRITER, as: 'owner'},
  questions: [
    {id: CARD, question: QUESTION, by: COORDINATOR, since: ago(180), answer: ANSWER, at: ago(150)},
    {id: '01CARD000000000000000000AB', question: 'Keep the handwritten notes as pictures, or type them in?', by: WRITER, since: ago(1500), answer: 'As pictures. Typing them in can come later.', at: ago(1440), answeredBy: LEAD},
  ],
  said: [{id: 'm1', text: 'The search is out now. Please go on with the import.', to: WRITER, since: ago(4), state: 'read'}],
});
export const reportTalk = (): Talk => ({to: {agent: COORDINATOR, as: 'coordinator'}, questions: [], said: []});
export const linkedTalk = (): Talk => ({to: {agent: LEAD, as: 'owner'}, questions: [], said: []});
