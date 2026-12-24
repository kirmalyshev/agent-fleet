//! Google's Antigravity CLI.

use super::{Compaction, Program};

pub(super) const AGY: Program = Program {
    kind: "agy",
    process: "agy",
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
};
