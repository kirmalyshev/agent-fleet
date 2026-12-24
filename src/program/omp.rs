//! Oh My Pi.

use super::{Compaction, Program};

pub(super) const OMP: Program = Program {
    kind: "omp",
    process: "omp",
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
};
