// What is not in the page itself (#2166): the Goals tab, a second file the page asks for when the
// tab is wanted. It takes React, Astryx and the page's own stores from the page: nothing is in
// both (vite.config.ts). More can move here (#2090).
export {GoalsTab} from './tabs/Goals.tsx';
export {GivenGoalLine, GoalsInbox} from './tabs/InboxGoals.tsx';
