//! A PR's title is a stranger's words (#2573): only what answers the board's page reads it, so
//! that it reaches no ring, brief or prompt.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => sources(&path, into),
            false => into.push(path),
        }
    }
}

/// The files of `src/` that say `word`, without those that `may`.
fn readers(word: &str, may: &[&str]) -> Vec<PathBuf> {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let may: Vec<_> = may.iter().map(|f| src.join(f)).collect();
    files
        .into_iter()
        .filter(|f| f.extension().is_some_and(|x| x == "rs") && !may.contains(f))
        .filter(|f| std::fs::read_to_string(f).unwrap().contains(word))
        .collect()
}

#[test]
fn only_the_page_reads_a_forge_title() {
    let readers = readers("for_page", &["event.rs", "did.rs"]);
    assert!(readers.is_empty(), "a forge title is read in {readers:?}");
}

/// Which work fits a lead is read from an issue's title; the words themselves go nowhere (#2576).
#[test]
fn only_the_choice_of_work_ranks_by_a_forge_title() {
    let readers = readers("for_ranking", &["event.rs", "idle_work.rs"]);
    assert!(readers.is_empty(), "a forge title is read in {readers:?}");
}
