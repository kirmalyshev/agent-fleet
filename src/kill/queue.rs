//! `hook bash`: the refusal of a heavy command typed outside the machine's queue (#2037).
//!
//! A pattern is words. A command matches it when it starts with them: the first word is the
//! program (its name, or the end of its path), and `*` in a word stands for any characters. A
//! package runner (`bun run`, `npm run`, `pnpm`, `yarn`, `npx`, `bunx`), `xcrun` or a shell in
//! front of a script is also read without itself, so `test:pg` matches `bun run test:pg`.

use std::path::{Path, PathBuf};

use super::hook::{SHELLS, Within, base, scan_cmds_full};

/// What is heavy in every repository, besides `cargo` and `xcodebuild` (`built_in`).
const BUILT_IN: &[&str] = &[
    "bun run check",
    "test:pg",
    "maestro test",
    "detox test",
    "expo run:*",
    "react-native run-*",
];

const REFUSAL: &str = "agent-fleet: this is a heavy command, and this machine queues them. Run it \
through the queue (keep your own redirects and pipes):";

/// The refusal for the tool call on stdin: a shell command that runs a heavy command outside the
/// queue, on a machine whose fleet.toml has `[heavy]`. `root` is the queue's data root; a hook
/// that runs inside an admitted job passes. Anything it cannot read passes.
pub fn heavy_guard(stdin: &str, root: Option<&Path>) -> Option<String> {
    let machine = crate::fleet_config::machine_dir(crate::client::DEFAULT_INSTANCE)?;
    let token = std::env::var(crate::heavy::ENV).ok();
    guard(stdin, &machine, root, token.as_deref())
}

fn guard(stdin: &str, machine: &Path, root: Option<&Path>, token: Option<&str>) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(stdin).ok()?;
    if !matches!(v["tool_name"].as_str(), Some("Bash" | "exec")) {
        return None;
    }
    let line = v["tool_input"]["command"].as_str()?;
    crate::fleet_config::heavy_config(machine).ok().flatten()?;
    let cwd: PathBuf = v["cwd"]
        .as_str()
        .map(Into::into)
        .or_else(|| std::env::current_dir().ok())?;
    // The machine's and the repository's, both.
    let mut patterns = crate::fleet_config::heavy_commands(machine);
    patterns.extend(crate::fleet_config::repo_heavy_commands(&cwd));
    let run = unwrapped(line, &patterns)?;
    if let (Some(root), Some(token)) = (root, token)
        && crate::heavy::inside(root, token).unwrap_or(false)
    {
        return None;
    }
    Some(format!("{REFUSAL}\n{run}"))
}

/// The first heavy command of `line` that does not go through the queue, rewritten to do so.
fn unwrapped(line: &str, patterns: &[String]) -> Option<String> {
    scan_cmds_full(line, 0, Within::default(), &|assigns, w, under| {
        // Another machine's load is not this queue's. `agent-fleet run` without `--heavy` runs its
        // command at once.
        if under.remote || under.queued || !is_heavy(w, patterns) {
            return None;
        }
        let mut out = String::new();
        for a in assigns {
            if let Some((k, v)) = a.split_once('=') {
                out.push_str(&format!("{k}={} ", quoted(v, line)));
            }
        }
        out.push_str("agent-fleet run --heavy --");
        for a in w {
            out.push(' ');
            out.push_str(&quoted(a, line));
        }
        Some(out)
    })
}

fn is_heavy(w: &[String], patterns: &[String]) -> bool {
    let first = base(&w[0]);
    let skip = match first {
        "bun" | "npm" | "pnpm" | "yarn" if w.get(1).is_some_and(|a| a == "run") => 2,
        "bun" | "npm" | "pnpm" | "yarn" | "npx" | "bunx" | "xcrun" => 1,
        _ if SHELLS.contains(&first) && w.get(1).is_some_and(|a| !a.starts_with('-')) => 1,
        _ => 0,
    };
    let script = w.get(skip..).filter(|s| skip > 0 && !s.is_empty());
    if built_in(w) || script.is_some_and(built_in) {
        return true;
    }
    BUILT_IN
        .iter()
        .copied()
        .chain(patterns.iter().map(String::as_str))
        .any(|p| matches(p, w) || script.is_some_and(|s| matches(p, s)))
}

fn built_in(w: &[String]) -> bool {
    match base(&w[0]) {
        "xcodebuild" => !w[1..].iter().any(|a| {
            matches!(
                a.as_str(),
                "-version" | "-list" | "-showsdks" | "-showBuildSettings" | "-help" | "-usage"
            )
        }),
        "cargo" => {
            let mut args = w[1..].iter();
            while let Some(a) = args.next() {
                if matches!(a.as_str(), "--color" | "--config" | "-Z" | "-C") {
                    args.next();
                } else if !a.starts_with(['-', '+']) {
                    return matches!(a.as_str(), "build" | "b" | "test" | "t" | "clippy");
                }
            }
            false
        }
        _ => false,
    }
}

/// Whether `w` starts with the words of `pattern`. A pattern of no words matches nothing.
fn matches(pattern: &str, w: &[String]) -> bool {
    let words: Vec<&str> = pattern.split_whitespace().collect();
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    let program = program.strip_prefix("./").unwrap_or(program);
    let ran = w[0].strip_prefix("./").unwrap_or(&w[0]);
    let named = glob(program, ran)
        || ran
            .match_indices('/')
            .any(|(i, _)| glob(program, &ran[i + 1..]));
    named && args.len() < w.len() && args.iter().zip(&w[1..]).all(|(p, a)| glob(p, a))
}

fn glob(pattern: &str, word: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = word.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// `w` as one word of a shell line, `~` and globs left to expand where `line` typed them bare.
fn quoted(w: &str, line: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=,@%+-".contains(c);
    if !w.is_empty() && w.chars().all(plain) {
        return w.to_string();
    }
    // The parser drops the quotes: a word that was quoted is no bare word of `line`.
    let bare = |c: char| plain(c) || "~*?[]{}".contains(c);
    let mut typed = line.split(|c: char| c.is_whitespace() || ";|&()<>".contains(c));
    if w.chars().all(bare) && typed.any(|t| t == w) {
        return w.to_string();
    }
    // `~/"My App"`, and `~/x` as an assignment's value.
    if let Some(rest) = w.strip_prefix("~/")
        && !line.contains("'~/")
        && !line.contains("\"~/")
    {
        return format!("~/{}", quoted(rest, line));
    }
    if w.contains('$') {
        // Double quotes, so the variable still expands.
        format!("\"{}\"", w.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{}'", w.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heavy_command_is_refused_with_the_queued_form() {
        for (line, run) in [
            ("cargo test", "cargo test"),
            (
                "cargo +nightly --color never build --release",
                "cargo +nightly --color never build --release",
            ),
            (
                "cd x && cargo clippy --all-targets -- -D warnings 2>&1 | tail",
                "cargo clippy --all-targets -- -D warnings",
            ),
            ("timeout 600 cargo t", "cargo t"),
            ("sh -c 'cargo build'", "cargo build"),
            ("env -S 'cargo build' --release", "cargo build --release"),
            (
                "xcodebuild -scheme 'My App' build",
                "xcodebuild -scheme 'My App' build",
            ),
            (
                "xcrun xcodebuild -scheme A build",
                "xcrun xcodebuild -scheme A build",
            ),
            (
                "cargo test --manifest-path ~/x/Cargo.toml",
                "cargo test --manifest-path ~/x/Cargo.toml",
            ),
            ("cargo test --test it_*;ls", "cargo test --test it_*"),
            ("cargo test 'a*' \"~/b\"", "cargo test 'a*' '~/b'"),
            (
                "xcodebuild -derivedDataPath ~/\"My Builds\" build",
                "xcodebuild -derivedDataPath ~/'My Builds' build",
            ),
            ("bun run check", "bun run check"),
            ("bun run test:pg", "bun run test:pg"),
            ("pnpm test:pg", "pnpm test:pg"),
            ("npx maestro test flow.yaml", "npx maestro test flow.yaml"),
            ("npx expo run:ios", "npx expo run:ios"),
            ("agent-fleet run --detach -- cargo test", "cargo test"),
            ("agent-fleet --as x run --detach cargo test", "cargo test"),
            (
                "agent-fleet run --as x --detach -- nohup cargo test",
                "cargo test",
            ),
            (
                "agent-fleet run --detach -- sh -c 'cargo test'",
                "cargo test",
            ),
        ] {
            let want = format!("agent-fleet run --heavy -- {run}");
            assert_eq!(unwrapped(line, &[]), Some(want), "{line}");
        }
        assert_eq!(
            unwrapped("CARGO_HOME=~/c cargo build", &[]).unwrap(),
            "CARGO_HOME=~/c agent-fleet run --heavy -- cargo build"
        );
        assert_eq!(
            unwrapped("RUSTFLAGS='-D warnings' cargo build", &[]).unwrap(),
            "RUSTFLAGS='-D warnings' agent-fleet run --heavy -- cargo build"
        );
    }

    #[test]
    fn a_light_or_queued_command_passes() {
        for line in [
            "cargo fmt",
            "cargo metadata",
            "xcodebuild -version",
            "bun run check:types",
            "grep -rn 'cargo test' src",
            "echo cargo test",
            "command -v xcodebuild",
            "ssh host cargo test",
            "agent-fleet run --heavy -- cargo test",
            "agent-fleet run --heavy --detach -- bun run check",
            "agent-fleet run --heavy -- sh -c 'cargo build && cargo test'",
            "agent-fleet --instance x run --as=y --heavy cargo test",
            "agent-fleet run --detach -- agent-fleet run --heavy -- cargo test",
            "agent-fleet run --heavy -- agent-fleet run --detach -- cargo test",
        ] {
            assert_eq!(unwrapped(line, &[]), None, "{line}");
        }
    }

    #[test]
    fn a_repositorys_patterns_match_the_start_of_a_command() {
        let patterns = ["scripts/sim-*.sh", "node fit.mjs", "e2e", " "].map(String::from);
        for line in [
            "./scripts/sim-run.sh --all",
            "bash scripts/sim-run.sh",
            "/w/repo/scripts/sim-run.sh",
            "node fit.mjs --tabs 40",
            "bun run e2e",
        ] {
            assert!(unwrapped(line, &patterns).is_some(), "{line}");
        }
        for line in [
            "scripts/other.sh",
            "node other.mjs",
            "node",
            "cat scripts/sim-run.sh",
        ] {
            assert_eq!(unwrapped(line, &patterns), None, "{line}");
        }
    }

    #[test]
    fn the_machines_patterns_and_the_repositorys_are_both_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let (machine, repo) = (tmp.path().join("machine"), tmp.path().join("repo"));
        std::fs::create_dir_all(&machine).unwrap();
        std::fs::create_dir_all(repo.join(".agent-fleet")).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            "[heavy]\ncommands = [\"cargo test*\", \"make all\"]\n",
        )
        .unwrap();
        std::fs::write(
            repo.join(".agent-fleet/fleet.toml"),
            "[heavy]\ncommands = [\"node fit.mjs\"]\n",
        )
        .unwrap();
        let ask = |line: &str| {
            let call = serde_json::json!({
                "tool_name": "Bash",
                "cwd": repo,
                "tool_input": { "command": line },
            });
            guard(&call.to_string(), &machine, None, None)
        };
        for line in ["cargo test", "make all", "node fit.mjs"] {
            let refused = ask(line).unwrap_or_else(|| panic!("{line}"));
            let run = format!("\nagent-fleet run --heavy -- {line}");
            assert!(refused.ends_with(&run), "{refused}");
            assert_eq!(ask(&format!("agent-fleet run --heavy -- {line}")), None);
        }
        assert_eq!(ask("make clean"), None);
    }

    #[test]
    fn only_a_machine_with_heavy_refuses_and_an_admitted_job_passes() {
        let tmp = tempfile::tempdir().unwrap();
        let (machine, repo, root) = (
            tmp.path().join("machine"),
            tmp.path().join("repo"),
            tmp.path().join("root"),
        );
        for d in [
            &machine,
            &repo.join(".agent-fleet"),
            &repo.join("sub"),
            &root,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            repo.join(".agent-fleet/fleet.toml"),
            "[heavy]\ncommands = [\"make all\"]\n",
        )
        .unwrap();
        let call = serde_json::json!({
            "tool_name": "Bash",
            "cwd": repo.join("sub"),
            "tool_input": { "command": "make all" },
        })
        .to_string();
        let ask = |token| guard(&call, &machine, Some(&root), token);
        std::fs::write(machine.join("fleet.toml"), "").unwrap();
        assert_eq!(ask(None), None, "no [heavy] on this machine");
        std::fs::write(machine.join("fleet.toml"), "[heavy]\n").unwrap();
        let refused = ask(None).unwrap();
        assert!(
            refused.ends_with("\nagent-fleet run --heavy -- make all"),
            "{refused}"
        );
        assert!(ask(Some("job-token")).is_some(), "no live job has it");
        let rule = crate::heavy::Rule {
            update_last: false,
            max_load_per_core: 0.0,
            min_memory_free: 0,
            min_battery: 30,
        };
        let me = crate::heavy::Waiter {
            pid: std::process::id(),
            scope: "gate",
            cwd: "/w",
            who: "",
            token: "job-token",
            passed: Default::default(),
            overdue: false,
        };
        let idle = || crate::heavy::Measure {
            cores: 16,
            load_per_core: 0.0,
            memory_free: None,
            memory_total: 0,
            swap_used: 0,
            swap_total: 0,
            swap_counts: true,
            pressed: false,
            on_battery: None,
        };
        let mut register = || Ok(std::process::id());
        crate::heavy::take(&root, &rule, &me, &idle, &mut register, &chrono::Utc::now).unwrap();
        assert_eq!(ask(Some("job-token")), None);
    }
}
