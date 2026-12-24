//! xAI's Grok Build. Not offered by `init`: no live run has proven its guard yet (`spawn/grok.rs`).

use super::{Compaction, Program};

/// Its binary takes the name of the link it was started by (`grok`, `agent-host`, Cursor's
/// `cursor-agent` and `agent`), so `kill::name_program` renames the last ones.
pub(crate) const GROK: &str = "grok";

pub(super) const PROGRAM: Program = Program {
    kind: GROK,
    process: GROK,
    offered: false,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: Some("grok"),
};
