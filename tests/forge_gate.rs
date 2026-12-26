//! A `gh` command is made only by `gh::command` (`src/gh.rs`), which asks which forge the
//! repository it names is on (#2141). Asked directly, a GitHub repository of the same name
//! would answer for a repository that is elsewhere.

mod source;

use std::collections::BTreeMap;
use std::path::Path;

use source::{products, sources};

/// What the product code calls the `gh` binary where it starts it.
const GH: [&str; 7] = ["gh", "&gh", "bin", "gh_bin", "a.gh", "s.gh", "&bins.gh"];

#[test]
fn no_gh_command_is_made_outside_the_gate() {
    let mut files = BTreeMap::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        "",
        &mut files,
    );
    let outside: Vec<String> = products(&files, |_| false)
        .into_iter()
        // `devin` is another program's `bin`.
        .filter(|(path, _)| *path != "gh" && *path != "devin")
        .flat_map(|(path, code)| {
            let code: String = code.split_whitespace().collect();
            GH.iter()
                .filter(|name| code.contains(&format!("Command::new({name})")))
                .map(|name| format!("{path}: Command::new({name})"))
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        outside.is_empty(),
        "make the command with `crate::gh::command(bin, args)`: {outside:?}"
    );
}

/// A command dispatched before the forge sources are set would ask `gh` as if fleet.toml had no
/// `[forge]`: `setup`, `repo add` and `coordinator` did (#2141). So `main` sets them first, for
/// every command there is and every one still to come.
#[test]
fn no_command_is_dispatched_before_the_forge_entries_can_be_read() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
    let main = &src[src.find("async fn main()").expect("main")..];
    let before = &main[..main
        .find("forge::read_from(")
        .expect("main sets the sources")];
    for dispatch in ["Cmd::", "return", ".await"] {
        assert!(
            !before.contains(dispatch),
            "`{dispatch}` before forge::read_from: a command would not read [forge]"
        );
    }
}
