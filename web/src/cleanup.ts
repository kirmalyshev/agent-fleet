// The task behind "Set up cleanup" (#1902). The hub reads its first words to know which
// repository still waits (`asks_for_scripts`, src/repo_scripts.rs): change both or neither.
export const cleanupTask = (repo: string, host: string) =>
  `Set up cleanup for ${repo} on ${host}: start one agent with the fleet's repository sample, to write its scripts as a draft pull request. Nothing is merged.`;
