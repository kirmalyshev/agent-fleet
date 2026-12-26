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
