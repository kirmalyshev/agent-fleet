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

#[test]
fn only_the_page_reads_a_forge_title() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&src, &mut files);
    let may = ["event.rs", "did.rs"].map(|f| src.join(f));
    let readers: Vec<_> = files
        .iter()
        .filter(|f| f.extension().is_some_and(|x| x == "rs") && !may.contains(f))
        .filter(|f| std::fs::read_to_string(f).unwrap().contains("for_page"))
        .collect();
    assert!(readers.is_empty(), "a forge title is read in {readers:?}");
}
