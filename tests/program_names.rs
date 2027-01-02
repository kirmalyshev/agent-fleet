//! What is true of one agent program stands in `src/program/` (#1823). The product code that names
//! a program elsewhere, as it was on 24 Dec 2026, stands in `program_names.txt` with a count per
//! module, and no count may grow. The same for the code that depends on the platform, which stands
//! in `src/platform/`, with the counts in `platform_names.txt`.

mod source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use source::{products, sources};

/// The files of `src/program/` that are no one program's.
const SHARED: [&str; 5] = ["account", "file", "screen", "start", "template"];

/// The names of the programs: the files of `src/program/` and `programs/`, and Cursor's executable. They are listed
/// and not looked up one by one, since a Mac finds `account.rs` under `ACCOUNT.rs` too.
fn programs() -> BTreeSet<String> {
    let mut files = BTreeMap::new();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/program");
    sources(&dir, "", &mut files);
    let mut names: BTreeSet<String> = files.into_keys().collect();
    names.retain(|n| !SHARED.contains(&n.as_str()));
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("programs");
    for entry in std::fs::read_dir(shipped).unwrap() {
        let path = entry.unwrap().path();
        names.insert(path.file_stem().unwrap().to_string_lossy().into_owned());
    }
    names.insert("cursor-agent".into());
    names
}

/// How often each module names a program as a string of its own, `src/program/` left out.
fn named(files: &BTreeMap<String, String>) -> BTreeMap<String, usize> {
    let programs = programs();
    products(files, |s| programs.contains(s))
        .into_iter()
        .filter(|(path, _)| *path != "program" && !path.starts_with("program/"))
        .map(|(path, code)| (path.clone(), code.matches('"').count() / 2))
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// How often each module asks which platform it is on or reads `/proc`, `src/platform/` left out.
fn on_platform(files: &BTreeMap<String, String>) -> BTreeMap<String, usize> {
    products(files, |s| s.contains("/proc"))
        .into_iter()
        .filter(|(path, _)| *path != "platform" && !path.starts_with("platform/"))
        .map(|(path, code)| {
            let n = code.matches("target_os").count() + code.matches("/proc").count();
            (path.clone(), n)
        })
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// Fails when a count of `now` is over that of `tests/<list>`, or under it.
fn only_shrinks(now: &BTreeMap<String, usize>, list: &str, instead: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(list);
    let known: BTreeMap<String, usize> = std::fs::read_to_string(path)
        .unwrap()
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
        "over the counts of tests/{list}: {grown:?}. Instead: {instead}"
    );
    let want: String = now.iter().map(|(p, n)| format!("{p} {n}\n")).collect();
    assert!(
        *now == known,
        "under the counts of tests/{list}. Below its comment, write:\n{want}"
    );
}

fn crate_files() -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        "",
        &mut files,
    );
    files
}

#[test]
fn no_module_names_a_program_more_often() {
    only_shrinks(
        &named(&crate_files()),
        "program_names.txt",
        "put what is true of the program in a field of `Program` (src/program.rs), and ask it \
         with `Program::of(kind)`",
    );
}

#[test]
fn no_module_asks_for_the_platform_more_often() {
    only_shrinks(
        &on_platform(&crate_files()),
        "platform_names.txt",
        "ask src/platform.rs; a question it does not answer yet gets an answer in each file of \
         src/platform/",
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
        "const S: &str = \"ACCOUNT\";",
        "const S: &str = \"Claude\";",
        "const S: &str = \"\\\"claude\\\"\";",
        "#[cfg(test)]\nmod tests { const S: &str = \"claude\"; }",
    ] {
        assert_eq!(count(none), 0, "{none}");
    }
}

/// A test that runs the built program could start a real agent from the machine's own `PATH`, on
/// the account of whoever runs the tests. `tests/common` starts it with a closed one.
#[test]
fn the_built_program_is_started_on_a_closed_path_alone() {
    let mut files = BTreeMap::new();
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    sources(&tests, "", &mut files);
    let built = concat!("CARGO_BIN_EXE", "_agent-fleet");
    let open = [
        format!("Command::new(env!(\"{built}\"))"),
        "Command::new(BIN)".into(),
        concat!("var_os(\"", "PATH\")").into(),
        concat!("var(\"", "PATH\")").into(),
        concat!("\"PATH\", \"", "/usr/bin").into(),
    ];
    let runs = |text: &str| text.contains(built) || text.contains("common::agent_fleet");
    for (file, text) in &files {
        if !runs(text) || file.starts_with("common") || file == "program_names" {
            continue;
        }
        for way in &open {
            assert!(
                !text.contains(way.as_str()),
                "tests/{file}: `{way}`: start the program by `common::agent_fleet()`, and give a \
                 PATH by `common::path_without_agents` or `common::closed_path`"
            );
        }
        // With no PATH at all the system looks in folders of its own, `/usr/bin` among them.
        for after in text.split(".env_clear()").skip(1) {
            let next = after.trim_start();
            assert!(
                next.starts_with(".env(\"PATH\", ") || next.starts_with(".envs(self.env("),
                "tests/{file}: `env_clear()` takes the closed PATH away: start the program by \
                 `common::agent_fleet_clear()`, or give a PATH right after it. Here stands: {}",
                next.lines().next().unwrap_or_default()
            );
        }
    }
}
