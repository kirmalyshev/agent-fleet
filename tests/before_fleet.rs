//! What was on the machine before the fleet the fleet by itself neither removes nor stops
//! (#2968). Every place in the product code that removes a worktree or signals a process stands
//! in `before_fleet.txt` with a count and why it is safe, so that a new one is looked at.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

/// What each of `files` holds of the calls that remove a worktree and those that signal.
fn places(files: &BTreeMap<String, String>) -> BTreeMap<String, usize> {
    products(files, |s| {
        matches!(s, "worktree" | "remove" | "worktree.remove")
    })
    .into_iter()
    .map(|(path, code)| {
        let calls = [
            "remove_tree",
            "run_hook",
            "run_caller_script",
            "libc::kill",
            "libc::killpg",
        ];
        let count = |s: String| code.matches(&s).count();
        let calls = calls
            .iter()
            .map(|c| count(format!("{c}(")) - count(format!("fn {c}(")));
        let n: usize = calls.sum();
        let close: String = code.split_whitespace().collect();
        let said = close.matches("\"worktree\",\"remove\"").count()
            + close.matches("\"worktree.remove\"").count();
        (path.clone(), n + said)
    })
    .filter(|(_, n)| *n > 0)
    .collect()
}

#[test]
fn every_place_that_removes_a_tree_or_signals_is_known() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    sources(&root.join("src"), "", &mut files);
    let now = places(&files);
    let list = std::fs::read_to_string(root.join("tests/before_fleet.txt")).unwrap();
    let mut known = BTreeMap::new();
    for line in list
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let mut words = line.splitn(3, ' ');
        let (path, n) = (
            words.next().unwrap(),
            words.next().expect("`module count why`"),
        );
        assert!(
            words.next().is_some_and(|why| !why.is_empty()),
            "no reason: {line}"
        );
        known.insert(path.to_string(), n.parse::<usize>().expect("a count"));
    }
    let differ: Vec<String> = now
        .keys()
        .chain(known.keys())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|p| now.get(*p) != known.get(*p))
        .map(|p| format!("{p}: {:?} now, {:?} listed", now.get(p), known.get(p)))
        .collect();
    assert!(
        differ.is_empty(),
        "tests/before_fleet.txt differs: {differ:?}. What was here before the fleet stays until \
         the person says yes. Does the new place act by itself? Then right before it removes a \
         worktree ask `sweep::before_fleet`, and stop a process through `scan::stop`, which asks \
         `scan::before_fleet`. Then write its count and the reason in the list"
    );
}

#[test]
fn a_place_is_counted_in_product_code_alone() {
    let count = |code: &str| {
        let files = [("a".to_string(), code.to_string())];
        places(&files.into()).get("a").copied().unwrap_or(0)
    };
    assert_eq!(
        count("fn f() { git(&[\"worktree\", \"remove\"]); remove_tree(t); }"),
        2
    );
    assert_eq!(
        count("fn f() { unsafe { libc::kill(1, 15) }; unsafe { libc::killpg(1, 9) }; }"),
        2
    );
    assert_eq!(count("fn remove_tree(t: &Path) {} // remove_tree(t)"), 0);
    assert_eq!(
        count("#[cfg(test)]\nmod tests { fn f() { remove_tree(t); } }"),
        0
    );
}
