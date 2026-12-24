//! Oh My Pi.

use super::screen::{ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::{Compaction, Program};

pub(super) const OMP: Program = Program {
    kind: "omp",
    process: "omp",
    offered: true,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: None,
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        typed: None,
        box_closed: false,
        lines: &USUAL,
    },
};
