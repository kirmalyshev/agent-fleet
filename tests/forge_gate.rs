//! A `gh` command is made only by `github::command` (`src/forge/github.rs`), which asks which
//! forge the repository it names is on (#2141). Asked directly, a GitHub repository of the same
//! name would answer for a repository that is elsewhere. And what a forge is asked moves behind
//! `src/forge.rs`: the uses of `forge::github` outside `src/forge/` are counted, and only shrink.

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
        .filter(|(path, _)| *path != "forge/github" && *path != "devin")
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
        "make the command with `crate::forge::github::command(bin, args)`: {outside:?}"
    );
}

/// The uses of `github` as a part of a path: `forge::github` and `github::`. A variable of
/// that name is none.
fn paths_to_github(code: &str) -> usize {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    code.match_indices("github")
        .filter(|(at, m)| {
            let (before, after) = (&code[..*at], &code[at + m.len()..]);
            !before.ends_with(word)
                && !after.starts_with(word)
                && (before.ends_with("forge::") || after.starts_with("::"))
        })
        .count()
}

#[test]
fn a_path_to_github_is_counted_and_a_variable_is_not() {
    assert_eq!(
        paths_to_github("use crate::forge::github; github::text(); crate::forge::github::bin()"),
        3
    );
    assert_eq!(
        paths_to_github("let github = 1; if github > 0 {} my_github::x(); x.github"),
        0
    );
}

/// How often each module names `github` itself, `src/forge/` left out: a question that goes
/// past `src/forge.rs`, which another forge could not answer.
#[test]
fn no_module_asks_github_itself_more_often() {
    let mut files = BTreeMap::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        "",
        &mut files,
    );
    let now: BTreeMap<String, usize> = products(&files, |_| false)
        .into_iter()
        .filter(|(path, _)| *path != "forge" && !path.starts_with("forge/"))
        .map(|(path, code)| (path.clone(), paths_to_github(&code)))
        .filter(|(_, n)| *n > 0)
        .collect();
    let list = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/forge_calls.txt"
    ))
    .unwrap();
    let known: BTreeMap<String, usize> = list
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (path, n) = l.rsplit_once(' ').expect("`module count`");
            (path.to_string(), n.parse().expect("a count"))
        })
        .collect();
    let want: String = now.iter().map(|(p, n)| format!("{p} {n}\n")).collect();
    assert!(
        now == known,
        "tests/forge_calls.txt differs. A count may only go down: ask src/forge.rs for what is \
         new, and it gets its answer in src/forge/github.rs. Now:\n{want}"
    );
}

/// A command dispatched before the forge sources are set would ask `gh` as if fleet.toml had no
/// `[forge]`: `setup`, `repo add` and `coordinator` did (#2141). So `main` sets them first, for
/// every command there is and every one still to come.
#[test]
fn no_command_is_dispatched_before_the_forge_entries_can_be_read() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
    let main = &src[src.find("fn main()").expect("main")..];
    let before = &main[..main
        .find("forge::read_from(")
        .expect("main sets the sources")];
    // `hand-in` picks which fleet's sources those are, and may ask each fleet's hub for that: it
    // dispatches nothing and asks no forge.
    let before = before
        .replacen("if let Cmd::HandIn { repo, .. } = &cli.cmd", "", 1)
        .replacen(
            "cli::chat::instance_for(repo, cli.hub.is_some()).await",
            "",
            1,
        );
    for dispatch in ["Cmd::", "return", ".await"] {
        assert!(
            !before.contains(dispatch),
            "`{dispatch}` before forge::read_from: a command would not read [forge]"
        );
    }
}
