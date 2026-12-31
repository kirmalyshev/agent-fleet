//! No product code runs `git worktree prune`, and none tells a person to (#2997): it also takes the
//! record of a tree another git is adding at that moment, and that add fails. The tests may.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

/// `text` with each run of blanks, a line's `\` before its end among them, as one space.
fn one_line(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c == '\\');
    let words: Vec<_> = words.filter(|w| !w.is_empty()).collect();
    words.join(" ")
}

/// How often `code` names the command: as the arguments of a git, or in the words of a string.
fn prunes(code: &str) -> usize {
    let code = one_line(code);
    code.matches("\"worktree\", \"prune\"").count() + code.matches("worktree prune").count()
}

/// The modules of `files` whose product code prunes.
fn modules(files: &BTreeMap<String, String>) -> Vec<String> {
    let keep = |s: &str| ["worktree", "prune"].contains(&s) || prunes(s) > 0;
    products(files, keep)
        .into_iter()
        .filter(|(_, code)| prunes(code) > 0)
        .map(|(path, _)| format!("src/{path}.rs"))
        .collect()
}

/// `script` without its comments that have a line of their own.
fn commands(script: &str) -> String {
    let lines = script.lines().filter(|l| !l.trim_start().starts_with('#'));
    lines.collect::<Vec<_>>().join("\n")
}

#[test]
fn no_product_code_prunes_worktrees() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    sources(&root.join("src"), "", &mut files);
    let mut found = modules(&files);
    for entry in std::fs::read_dir(root.join("scripts")).unwrap() {
        let path = entry.unwrap().path();
        // A picture or a folder is no script.
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if prunes(&commands(&text)) > 0 {
            found.push(format!("scripts/{}", path.file_name().unwrap().display()));
        }
    }
    assert!(
        found.is_empty(),
        "`git worktree prune` in {found:?}. Instead: `treelock::forget_gone` takes the record of a \
         tree that is gone, `git worktree remove <path>` does by hand, and `git worktree add -f \
         --detach` makes a deleted tree anew"
    );
}

#[test]
fn a_prune_is_found_in_product_code_alone() {
    let found = |code: &str| {
        let files = [("a".to_string(), code.to_string())];
        !modules(&files.into()).is_empty()
    };
    for a in [
        "fn f() { git(&[\"worktree\", \"prune\"]) }",
        "fn f() { git(&[\n\"worktree\",\n    \"prune\",\n\"-v\"]) }",
        "const S: &str = \"run git worktree prune\";",
        "const S: &str = \"run git worktree \\\n    prune\";",
    ] {
        assert!(found(a), "{a}");
    }
    for none in [
        "// git worktree prune",
        "fn f() { git(&[\"fetch\", \"--prune\"]) }",
        "fn f() { git(&[\"worktree\", \"remove\"]) }",
        "#[cfg(test)]\nmod tests { fn f() { git(&[\"worktree\", \"prune\"]) } }",
    ] {
        assert!(!found(none), "{none}");
    }
    assert_eq!(prunes(&commands("  # git worktree prune\ngit fetch")), 0);
    assert_eq!(prunes(&commands("git -C \"$d\" worktree prune")), 1);
}
