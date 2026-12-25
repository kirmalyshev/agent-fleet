//! A program described by a file: `programs/<kind>.toml`, shipped in the binary or put in this
//! machine's config folder. The file says what it knows; every other question gets the answer of
//! `CAREFUL`, the one a kind nobody has heard of gets. A file is taken whole or refused whole.
//!
//! A file cannot set what the reducer reads (`queues_input`, `compaction`), so every machine folds
//! the same state, whatever files it holds.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use super::account::{Account, Gate, Quota, Sessions};
use super::screen::{ProgramScreen, StateReader, USUAL, prompt_glyph_shows};
use super::start::{BeforeBrief, Coordinator, Setup, Start};
use super::{Commands, Compaction, Offer, OneShot, Program};

/// The programs shipped as files: `(kind, text)`.
const SHIPPED: [(&str, &str); 1] = [("omp", include_str!("../../programs/omp.toml"))];

/// No file may name one of these as its process: the kill guard takes every process of a
/// program's name for an agent, which no agent may then stop.
const RESERVED: [&str; 34] = [
    "agent",
    "agent-fleet",
    "agent-host",
    "awk",
    "bash",
    "bun",
    "cargo",
    "claude",
    "dash",
    "deno",
    "env",
    "fish",
    "git",
    "herdr",
    "init",
    "java",
    "ksh",
    "launchd",
    "make",
    "node",
    "npm",
    "npx",
    "perl",
    "python",
    "python3",
    "ruby",
    "rustc",
    "sh",
    "ssh",
    "sshd",
    "sudo",
    "systemd",
    "tmux",
    "zsh",
];

/// Linux keeps this many bytes of a process's name.
const COMM: usize = 15;

const CAREFUL: Program = Program {
    kind: "",
    process: "",
    offered: Offer::No,
    queues_input: false,
    compaction: Compaction::Before,
    cache_dir: None,
    ends_turn_with: None,
    screen: ProgramScreen {
        blocking: None,
        state: StateReader::Unread,
        input_box: prompt_glyph_shows,
        typed: None,
        box_closed: false,
        lines: &USUAL,
    },
    start: Start {
        setup: Setup::Untouched,
        home: None,
        before_brief: BeforeBrief::Nothing,
        args: None,
        log_flag: None,
        resume: None,
        resume_word: "--resume",
        coordinator: Coordinator::No,
        t3code: None,
    },
    account: Account {
        quota: Quota::Unread,
        gate: Gate::Spent,
        shared_rate_limit: false,
        account_per_home: false,
        endpoint: None,
        sessions: Sessions::Unknown,
    },
    version_of: None,
    commands: Commands {
        admin: &[],
        one_shot: OneShot::No,
        package: None,
    },
    sign_in: None,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// Left out: the kind.
    process: Option<String>,
    /// Shipped files only: `init` writes a profile from `docs/fleet.example.toml`, which holds
    /// none for a program of this machine alone.
    offered: Option<Offered>,
    coordinator: Option<Coordinate>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Offered {
    Alone,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Coordinate {
    args: Vec<String>,
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.into())
}

fn name(what: &str, s: &str) -> Result<()> {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
    ensure!(
        s.starts_with(|c: char| c.is_ascii_lowercase()) && s.chars().all(ok),
        "{what} `{s}`: a name is lower-case letters, digits, - and _, and starts with a letter"
    );
    Ok(())
}

/// The program that the file of `kind` with `text` describes. Its strings live as long as the
/// process: each file is read once.
fn parse(kind: &str, text: &str, shipped: bool) -> Result<Program> {
    name("the file's name", kind)?;
    let file: File = toml::from_str(text)?;
    let process = file.process.as_deref().unwrap_or(kind);
    name("process", process)?;
    ensure!(
        process.len() <= COMM,
        "process `{process}`: at most {COMM} characters"
    );
    ensure!(
        !RESERVED.contains(&process) && !RESERVED.contains(&kind),
        "`{kind}` with process `{process}`: that name is not an agent program's to take"
    );
    ensure!(
        shipped || file.offered.is_none(),
        "`offered` is for a file shipped with agent-fleet"
    );
    let coordinator = match file.coordinator {
        None => Coordinator::No,
        Some(c) => {
            for word in ["{prompt}", "{opening}"] {
                ensure!(
                    c.args.iter().any(|a| a.contains(word)),
                    "coordinator.args: no {word} in it"
                );
            }
            let args: Vec<&'static str> = c.args.iter().map(|a| leak(a)).collect();
            Coordinator::Args(Box::leak(args.into()))
        }
    };
    Ok(Program {
        kind: leak(kind),
        process: leak(process),
        offered: match file.offered {
            Some(Offered::Alone) => Offer::Alone,
            None => Offer::No,
        },
        start: Start {
            coordinator,
            ..CAREFUL.start
        },
        ..CAREFUL
    })
}

/// The programs this process knows, and the files of the machine's folder.
pub(super) struct Registry {
    pub all: Vec<&'static Program>,
    pub processes: Vec<&'static str>,
    /// The programs from the machine's folder, with their files.
    pub local: Vec<(&'static str, PathBuf)>,
    /// The files there that are no program, and why.
    pub refused: Vec<(PathBuf, String)>,
}

/// Read once: a host takes a changed folder when it restarts.
pub(super) fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        // A test never reads this machine's programs.
        let dir = (!cfg!(test))
            .then(crate::tmpdir::config_dir)
            .flatten()
            .map(|d| d.join("programs"));
        build(dir.as_deref())
    })
}

/// In the order `init` lists them: the programs in code and the shipped files, then those of `dir`
/// by file name.
fn build(dir: Option<&Path>) -> Registry {
    let shipped = |kind: &str| -> &'static Program {
        let (_, text) = SHIPPED.iter().find(|(k, _)| *k == kind).expect("shipped");
        // A test loads every shipped file.
        Box::leak(Box::new(
            parse(kind, text, true).expect("a shipped program file"),
        ))
    };
    let mut all = super::IN_CODE.to_vec();
    // After agy: `init` takes the first of the programs that stand alone.
    all.insert(4, shipped("omp"));
    let mut r = Registry {
        all,
        processes: Vec::new(),
        local: Vec::new(),
        refused: Vec::new(),
    };
    if let Some(dir) = dir {
        read(&mut r, dir);
    }
    r.processes = r.all.iter().map(|p| p.process).collect();
    r
}

fn read(r: &mut Registry, dir: &Path) {
    let entries = std::fs::read_dir(dir).and_then(|d| {
        d.map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    let mut files = match entries {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => return r.refused.push((dir.into(), e.to_string())),
    };
    files.sort();
    for path in files {
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        match load(&r.all, &path) {
            Ok(p) => {
                let p: &'static Program = Box::leak(Box::new(p));
                r.all.push(p);
                r.local.push((p.kind, path));
            }
            Err(e) => r.refused.push((path, format!("{e:#}"))),
        }
    }
}

fn load(known: &[&Program], path: &Path) -> Result<Program> {
    let kind = path
        .file_stem()
        .and_then(|s| s.to_str())
        .context("its name is not text")?;
    let text = std::fs::read_to_string(path)?;
    let p = parse(kind, &text, false)?;
    if let Some(other) = known.iter().find(|o| {
        [o.kind, o.process]
            .iter()
            .any(|n| *n == p.kind || *n == p.process)
    }) {
        bail!(
            "the fleet knows `{}` (process `{}`) already, and a file cannot replace it",
            other.kind,
            other.process
        );
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `src/program/omp.rs` answered before it was a file, question by question. A question
    /// added to `Program` does not compile here until it is answered.
    #[test]
    fn the_omp_file_answers_as_its_code_did() {
        let (kind, text) = SHIPPED[0];
        let Program {
            kind: k,
            process,
            offered,
            queues_input,
            compaction,
            cache_dir,
            ends_turn_with,
            screen,
            start,
            account,
            version_of,
            commands,
            sign_in,
        } = parse(kind, text, true).unwrap();
        assert_eq!((k, process), ("omp", "omp"));
        assert!(offered == Offer::Alone && !queues_input);
        assert!(compaction == Compaction::Before);
        assert!(cache_dir.is_none() && ends_turn_with.is_none() && sign_in.is_none());
        assert!(version_of.is_none());

        let ProgramScreen {
            blocking,
            state,
            input_box,
            typed,
            box_closed,
            lines,
        } = screen;
        assert!(blocking.is_none() && typed.is_none() && !box_closed);
        assert!(matches!(state, StateReader::Unread));
        for shown in ["› ", "❯ go", "$ ", ""] {
            assert_eq!(input_box(shown), prompt_glyph_shows(shown), "{shown:?}");
        }
        assert!(!lines.alert_icons);
        for said in [
            "Rate limit: retry in 5 minutes",
            "Usage limit reached",
            "0% context left",
            "API Error: 500",
        ] {
            assert_eq!((lines.rate_limit)(said), (USUAL.rate_limit)(said), "{said}");
            assert_eq!((lines.out_of_quota)(said), (USUAL.out_of_quota)(said));
            assert_eq!((lines.context_full)(said), (USUAL.context_full)(said));
            assert_eq!((lines.error)(said), (USUAL.error)(said));
        }

        let Start {
            setup,
            home,
            before_brief,
            args,
            log_flag,
            resume,
            resume_word,
            coordinator,
            t3code,
        } = start;
        assert!(setup == Setup::Untouched && before_brief == BeforeBrief::Nothing);
        assert!(home.is_none() && args.is_none() && log_flag.is_none());
        assert!(resume.is_none() && t3code.is_none());
        assert_eq!(resume_word, "--resume");
        let Coordinator::Args(args) = coordinator else {
            panic!("omp coordinates");
        };
        assert_eq!(
            crate::program::start::coordinator_args(args, "rules {opening}", "go"),
            ["--append-system-prompt", "rules {opening}", "go"]
        );

        let Account {
            quota,
            gate,
            shared_rate_limit,
            account_per_home,
            endpoint,
            sessions,
        } = account;
        assert!(matches!(quota, Quota::Unread) && matches!(gate, Gate::Spent));
        assert!(!shared_rate_limit && !account_per_home && endpoint.is_none());
        assert!(sessions == Sessions::Unknown);

        let Commands {
            admin,
            one_shot,
            package,
        } = commands;
        assert!(admin.is_empty() && matches!(one_shot, OneShot::No) && package.is_none());
    }

    #[test]
    fn every_shipped_file_loads_in_its_place() {
        let kinds: Vec<&str> = build(None).all.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            ["claude", "codex", "devin", "agy", "omp", "cursor", "grok"]
        );
    }

    #[test]
    fn a_file_is_taken_whole_or_refused_with_the_reason() {
        let d = tempfile::tempdir().unwrap();
        let put = |name: &str, text: &str| std::fs::write(d.path().join(name), text).unwrap();
        put("pi.toml", "");
        put("other.toml", "process = \"other-cli\"\n");
        for (file, text) in [
            ("typo.toml", "proces = \"x\"\n"),
            ("claude.toml", ""),
            ("twin.toml", "process = \"claude\"\n"),
            ("second.toml", "process = \"other-cli\"\n"),
            ("shell.toml", "process = \"bash\"\n"),
            ("node.toml", ""),
            ("long.toml", "process = \"a-very-long-name\"\n"),
            ("Upper.toml", ""),
            ("offer.toml", "offered = \"alone\"\n"),
            ("mute.toml", "[coordinator]\nargs = [\"{prompt}\"]\n"),
        ] {
            put(file, text);
        }
        put("notes.md", "not a program");
        let r = build(Some(d.path()));
        let local: Vec<&str> = r.local.iter().map(|(k, _)| *k).collect();
        assert_eq!(local, ["other", "pi"]);
        assert!(r.processes.contains(&"other-cli") && !r.processes.contains(&"bash"));
        assert!(!r.all.iter().any(|p| p.kind == "typo"));
        let why = |file: &str| {
            let found = r.refused.iter().find(|(p, _)| p.ends_with(file));
            found
                .unwrap_or_else(|| panic!("{file} was taken"))
                .1
                .clone()
        };
        assert_eq!(r.refused.len(), 10, "{:?}", r.refused);
        assert!(why("typo.toml").contains("proces"));
        assert!(why("claude.toml").contains("not an agent program's to take"));
        assert!(why("second.toml").contains("already"));
        assert!(why("shell.toml").contains("not an agent program's to take"));
        assert!(why("node.toml").contains("not an agent program's to take"));
        assert!(why("long.toml").contains("at most 15"));
        assert!(why("Upper.toml").contains("lower-case"));
        assert!(why("offer.toml").contains("shipped"));
        assert!(why("mute.toml").contains("{opening}"));
    }

    #[test]
    fn a_machine_with_no_folder_has_the_shipped_programs_alone() {
        let d = tempfile::tempdir().unwrap();
        let r = build(Some(&d.path().join("programs")));
        assert_eq!(r.all.len(), 7);
        assert!(r.local.is_empty() && r.refused.is_empty());
    }
}
