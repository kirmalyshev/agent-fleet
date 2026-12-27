//! The coordinator's chat asks a person before it acts, and T3 Code takes the answer from any
//! holder of a token that may (#2227). The fleet holds such a token for a moment at each move, so
//! no code of it may name a way to answer a request or to change a chat's mode.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

const NEVER: [&str; 6] = [
    "runtime-request.respond",
    "thread.runtime-mode.set",
    "orchestration.dispatchCommand",
    "t3_pending_request",
    "t3_thread_configure",
    "acceptAlways",
];

#[test]
fn no_call_changes_a_chats_mode_or_answers_its_request() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = BTreeMap::new();
    sources(&src, "", &mut files);
    for (file, code) in products(&files, |_| true) {
        for call in NEVER {
            assert!(!code.contains(call), "{file:?} names {call}");
        }
    }
}
