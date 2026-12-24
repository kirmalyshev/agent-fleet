//! Devin's CLI.

use super::{Compaction, Program};

pub(super) const DEVIN: Program = Program {
    kind: "devin",
    process: "devin",
    offered: true,
    queues_input: false,
    compaction: Compaction::After,
    cache_dir: Some("devin"),
};
