//! Cursor's CLI.

use super::{Compaction, Program};

/// It runs on its own bundled node, so both process tables give it this name
/// (`kill::name_program`).
pub(crate) const CURSOR: &str = "cursor-agent";

pub(super) const PROGRAM: Program = Program {
    kind: "cursor",
    process: CURSOR,
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: Some("cursor"),
};
