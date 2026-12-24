//! OpenAI's Codex CLI.

use super::{Compaction, Program};

pub(super) const CODEX: Program = Program {
    kind: "codex",
    process: "codex",
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: Some("codex"),
};
