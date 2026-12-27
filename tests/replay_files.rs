//! `scripts/replay-files.txt` names what the merge gate replays the event log for (#2714): every
//! module the fold's code names is on it, or in `tests/replay_exempt.txt` with its reason.

use std::collections::BTreeSet;
use std::path::Path;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn lines(file: &str) -> Vec<String> {
    let text = std::fs::read_to_string(root().join(file)).unwrap();
    let kept = text
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    kept.map(String::from).collect()
}

/// The code of the file, without its comments and its test module.
fn code(file: &Path) -> String {
    let text = std::fs::read_to_string(file).unwrap();
    let kept = text.lines().filter(|l| !l.trim_start().starts_with("//"));
    let text = kept.collect::<Vec<_>>().join("\n");
    // Up to the first test module, however it is declared.
    let tests = text.match_indices("\n#[cfg(test)]\n").find(|(at, mark)| {
        let next = text[at + mark.len()..].lines().next().unwrap_or_default();
        next.split_whitespace().any(|w| w == "mod")
    });
    match tests {
        Some((at, _)) => text[..at].to_string(),
        None => text,
    }
}

fn fold_files(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name == "tests" || name == "tests.rs" {
            continue;
        }
        if path.is_dir() {
            fold_files(&path, found);
        } else if name.ends_with(".rs") {
            found.push(path);
        }
    }
}

/// The modules `crate::x` and `crate::{x, y::z}` name.
fn named(code: &str) -> BTreeSet<String> {
    let word = |s: &str| -> String {
        s.chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect()
    };
    let mut names = BTreeSet::new();
    for after in code.split("crate::").skip(1) {
        let Some(group) = after.strip_prefix('{') else {
            names.insert(word(after));
            continue;
        };
        let (mut depth, mut start) = (0, true);
        for (i, c) in group.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 => break,
                '}' => depth -= 1,
                ',' if depth == 0 => start = true,
                c if start && depth == 0 && !c.is_whitespace() => {
                    names.insert(word(&group[i..]));
                    start = false;
                }
                _ => {}
            }
        }
    }
    names.remove("");
    names
}

#[test]
fn every_module_the_fold_names_is_replayed_for_or_excused() {
    let mut files = vec![root().join("src/state.rs")];
    fold_files(&root().join("src/state"), &mut files);
    let used: BTreeSet<String> = files.iter().flat_map(|f| named(&code(f))).collect();
    let listed = lines("scripts/replay-files.txt");
    let excused: Vec<String> = lines("tests/replay_exempt.txt")
        .iter()
        .map(|l| {
            let (module, why) = l.split_once(": ").expect("a module, then why");
            assert!(!why.trim().is_empty(), "{module} needs its reason");
            module.to_string()
        })
        .collect();
    for module in &used {
        let file = format!("src/{module}.rs");
        // A name of the crate root that is no module is none of this list's business.
        if !root().join(&file).exists() {
            continue;
        }
        assert!(
            listed.contains(&file) != excused.contains(module),
            "the fold names {module}: put {file} in scripts/replay-files.txt, or in \
             tests/replay_exempt.txt with why a change of it cannot change the fold (one of them)"
        );
        // Its folder goes where it goes.
        let folder = format!("src/{module}/");
        if listed.contains(&file) && root().join(&folder).is_dir() && module != "state" {
            assert!(listed.contains(&folder), "{folder} beside {file}");
        }
    }
    for module in &excused {
        assert!(used.contains(module), "{module} is excused and not named");
    }
    for path in &listed {
        assert!(root().join(path).exists(), "{path} is listed and not there");
    }
}
