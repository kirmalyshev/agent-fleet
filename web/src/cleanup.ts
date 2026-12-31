// The task behind "Set up cleanup" (#1902). The hub reads its first words to know which
// repository still waits (`asks_for_scripts`, src/repo_scripts.rs): change both or neither.
export const cleanupTask = (repo: string, host: string) =>
  `Set up ${repo} for the fleet on ${host}: run \`agent-fleet repo sample ${repo} --yes\`. It starts one agent that has the fleet use the project's own commands, in one pull request the owner merges. ` +
  'If it refuses, tell the operator why. Do not start another agent for this.';

/** What the person reads before the yes, as `repo sample` says it (`setup_says`, src/repo_scripts.rs). */
export const setupSays = (repo: string) => [
  `An agent can now set up ${repo} for the fleet: it finds how you prepare, test and clean the project, and has the fleet use your own commands. It uses your AI plan.`,
  'You get one pull request to look at. Nothing in the project changes before it is merged.',
];
