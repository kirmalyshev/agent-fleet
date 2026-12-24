//! Claude Code.

use super::{Compaction, Program};

pub(super) const CLAUDE: Program = Program {
    kind: "claude",
    process: "claude",
    offered: true,
    queues_input: true,
    compaction: Compaction::Before,
    cache_dir: Some("claude"),
};
