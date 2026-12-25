// What the first screen does not need (#2090): a second file the page loads once the board is
// drawn, or at once for an address that needs it. It takes React, Astryx and the page's own stores
// from the page: nothing is in both (vite.config.ts).
export {Lightbox} from '@astryxdesign/core/Lightbox';
export {Agents} from './tabs/Agents.tsx';
export {DoorbellsTab} from './tabs/Doorbells.tsx';
export {Findings} from './tabs/Findings.tsx';
export {FlowTab} from './tabs/Flow.tsx';
export {GoalsTab} from './tabs/Goals.tsx';
export {HostsTab} from './tabs/Hosts.tsx';
export {KanbanTab} from './tabs/Kanban.tsx';
export {PanesTab} from './tabs/Panes.tsx';
export {ResourcesTab} from './tabs/Resources.tsx';
export {Tasks} from './tabs/Tasks.tsx';
export {TreeTab} from './tabs/Tree.tsx';
export {WorktreesTab} from './tabs/Worktrees.tsx';
