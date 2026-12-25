// The task behind "Set up cleanup" (#1902). The hub reads its first words to know which
// repository still waits (`asks_for_scripts`, src/repo_scripts.rs): change both or neither.
export const cleanupTask = (repo: string, host: string) =>
  `Set up cleanup for ${repo} on ${host}: run \`agent-fleet repo sample ${repo} --yes\`. It starts one agent that analyses the repository read-only and proposes changes to its own tools; it builds only what the owner accepts, and nothing is merged. ` +
  'If it refuses, tell the operator why. Do not start another agent for this.';
