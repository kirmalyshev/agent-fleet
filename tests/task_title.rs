//! A task made of an issue has its title, a stranger's words (#2573). A message of the fleet asks
//! `Task::said` or `Task::own_title` for it. The reads of `.title` there are, of a task or of
//! anything else, stand in `task_title_reads.txt` with a count per module, and no count may grow.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

fn reads(code: &str) -> usize {
    code.match_indices(".title")
        .filter(|(at, m)| {
            let next = code[at + m.len()..].chars().next();
            // Not `.titles`, `.title_of` or ratatui's `.title(…)`.
            !next.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '(')
        })
        .count()
}

#[test]
fn no_module_reads_a_title_more_often() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    sources(&root.join("src"), "", &mut files);
    let now: BTreeMap<String, usize> = products(&files, |_| false)
        .into_iter()
        .map(|(path, code)| (path.clone(), reads(&code)))
        .filter(|(_, n)| *n > 0)
        .collect();
    let list = std::fs::read_to_string(root.join("tests/task_title_reads.txt")).unwrap();
    let want: String = now.iter().map(|(p, n)| format!("{p} {n}\n")).collect();
    let known: String = list
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(
        known == want,
        "the reads of `.title` changed. A task's title in a message of the fleet (a tell, a ring, \
         a card, a finding) comes from `Task::said` or `Task::own_title`. If the new read is none \
         of that, write below the comment of tests/task_title_reads.txt:\n{want}"
    );
}

#[test]
fn a_read_is_a_field_and_nothing_longer() {
    assert_eq!(reads("a.title; b.title.clone(); f(c.title)"), 3);
    assert_eq!(reads("a.titles(); a.title_of(); block.title(x); title"), 0);
}
