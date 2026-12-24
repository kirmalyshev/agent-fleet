//! What is true of one agent program stands in `src/program/` (#1823). The product code that names
//! a program elsewhere, as it was on 24 Dec 2026, stands in `program_names.txt` with a count per
//! module, and no count may grow.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

const NAMES: [&str; 8] = [
    "agy",
    "claude",
    "codex",
    "cursor",
    "cursor-agent",
    "devin",
    "grok",
    "omp",
];

/// The files of `src/program/` that are no one program's.
const SHARED: [&str; 3] = ["screen", "start", "template"];

/// How often each module names a program as a string of its own, `src/program/` left out.
fn named(files: &BTreeMap<String, String>) -> BTreeMap<String, usize> {
    products(files, |s| NAMES.contains(&s))
        .into_iter()
        .filter(|(path, _)| *path != "program" && !path.starts_with("program/"))
        .map(|(path, code)| (path.clone(), code.matches('"').count() / 2))
        .filter(|(_, n)| *n > 0)
        .collect()
}

#[test]
fn no_module_names_a_program_more_often() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    sources(&root.join("src"), "", &mut files);
    // Each program has a file there; a new one is counted from its first day.
    let own = files.keys().filter_map(|p| p.strip_prefix("program/"));
    for program in own {
        assert!(
            NAMES.contains(&program) || SHARED.contains(&program),
            "add {program:?} to NAMES, or to SHARED if it is no program"
        );
    }
    let now = named(&files);
    let list = std::fs::read_to_string(root.join("tests/program_names.txt")).unwrap();
    let known: BTreeMap<String, usize> = list
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (path, n) = l.rsplit_once(' ').expect("`module count`");
            (path.to_string(), n.parse().expect("a count"))
        })
        .collect();
    let grown: Vec<_> = now
        .iter()
        .filter(|(p, n)| **n > known.get(*p).copied().unwrap_or(0))
        .collect();
    assert!(
        grown.is_empty(),
        "these modules name an agent program more often than tests/program_names.txt says: \
         {grown:?}. Instead: put what is true of the program in a field of `Program` \
         (src/program.rs), and ask it with `Program::of(kind)`"
    );
    let want: String = now.iter().map(|(p, n)| format!("{p} {n}\n")).collect();
    assert!(
        now == known,
        "fewer names than tests/program_names.txt says. Below its comment, write:\n{want}"
    );
}

#[test]
fn a_name_is_counted_in_product_code_alone() {
    let count = |code: &str| {
        let files = [("a".to_string(), code.to_string())];
        named(&files.into()).get("a").copied().unwrap_or(0)
    };
    assert_eq!(
        count("fn f(k: &str) -> bool { k == \"claude\" || k == \"omp\" }"),
        2
    );
    for none in [
        "// \"claude\"",
        "const S: &str = \"claude is up\";",
        "const S: &str = \"\\\"claude\\\"\";",
        "#[cfg(test)]\nmod tests { const S: &str = \"claude\"; }",
    ] {
        assert_eq!(count(none), 0, "{none}");
    }
}
