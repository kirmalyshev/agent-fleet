//! The entry that has a claude of the fleet ask `hook bash` before each Bash: it names this
//! program by its full path and refuses the call when the guard cannot answer. Whether the
//! guard can be found is decided here alone: for a start, the host and `doctor`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::cmdline::{homebrew_opt, sh_quote, this_exe};

/// How often a missing program is looked for again, a second apart: an install takes the file
/// away for a moment.
const LOOKS: u32 = 5;
/// The seconds the guard has for its answer: claude passes a call whose hook runs out of time.
const OWN_SECS: u32 = 20;
const MATCHER: &str = "Bash|exec";
const PATH_IS: &str = "af_p=";
const THEN: &str = "; af_n=0; ";

/// The program the entry names. While an install exchanges the file it is named as it will be.
pub(crate) fn program() -> Result<PathBuf> {
    // A test takes it away by a file of this name.
    if cfg!(test)
        && let Some(base) = crate::tmpdir::base()
        && base.join("no-guard").exists()
    {
        return Ok(base.join("no-guard/agent-fleet"));
    }
    crate::tree_hook::guard_program().or_else(|_| this_exe())
}

/// The `PreToolUse` entry for the guard at `program`.
pub(crate) fn entry(program: &Path) -> Value {
    json!({ "matcher": MATCHER, "hooks": [{ "type": "command", "command": command(program) }] })
}

fn command(program: &Path) -> String {
    let path = sh_quote(&program.to_string_lossy());
    let mend = "so this command was not run. Try it again. If it stays so, a person installs \
                agent-fleet again, or restarts this agent with `agent-fleet restart`.";
    let none = sh_quote(&format!(
        "agent-fleet: the fleet's guard is not at {} and not on the PATH, {mend}",
        program.display()
    ));
    let bad = sh_quote(&format!(
        "agent-fleet: the fleet's guard did not end well, {mend}"
    ));
    let secs = crate::program::start::HOOK_SECS;
    format!(
        "{PATH_IS}{path}{THEN}\
         until [ -x \"$af_p\" ] || af_p=$(command -v agent-fleet); do \
         [ $af_n -lt {LOOKS} ] || {{ printf '%s\\n' {none} >&2; exit 2; }}; \
         sleep 1; af_n=$((af_n+1)); af_p={path}; done; \
         {secs}={OWN_SECS} \"$af_p\" hook bash; af_c=$?; \
         case $af_c in 0|2) exit $af_c;; esac; \
         printf '%s\\n' {bad} >&2; exit 2"
    )
}

/// The path in the guard's entry of `settings`; `None` for one that looks on the `PATH` alone,
/// as every entry did before.
pub(crate) fn named_in(settings: &Value) -> Option<PathBuf> {
    let groups = settings["hooks"]["PreToolUse"].as_array()?;
    let commands = groups
        .iter()
        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
        .filter_map(|h| h["command"].as_str());
    let word = commands
        .filter_map(|c| c.strip_prefix(PATH_IS)?.split_once(THEN))
        .map(|(word, _)| word)
        .next()?;
    let bare = word.strip_prefix('\'').and_then(|w| w.strip_suffix('\''));
    Some(bare.map_or_else(|| word.into(), |w| w.replace(r"'\''", "'").into()))
}

/// Puts the guard's entry for `program` in place of the one in `settings`. One that refuses by
/// another matcher (`super::wide_hooks`) stays.
pub(super) fn renew(settings: &mut Value, program: &Path) {
    let groups = settings["hooks"]["PreToolUse"].as_array_mut();
    for group in groups.into_iter().flatten() {
        let guards = group["hooks"].as_array().is_some_and(|hooks| {
            let mut commands = hooks.iter().filter_map(|h| h["command"].as_str());
            commands.any(|c| c.contains(" hook bash"))
        });
        if guards && group["matcher"] == MATCHER {
            *group = entry(program);
        }
    }
}

/// Where the guard of a claude is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    AtItsPath,
    /// Not where the entry names it, but its `PATH` has one.
    OnPath,
    Nowhere,
}

pub(crate) fn found(program: Option<&Path>, path: &OsStr) -> Found {
    if program.is_some_and(crate::update::runs) {
        Found::AtItsPath
    } else if crate::update::on_path(path).is_empty() {
        Found::Nowhere
    } else {
        Found::OnPath
    }
}

/// Refuses a start of a claude whose guard would not be found: `path` is the `PATH` it starts
/// with, `None` this process's own.
pub(crate) async fn admitted(path: Option<&str>) -> Result<()> {
    let program = program()?;
    let path = match path {
        Some(p) => p.into(),
        // The machine's own may have one, which a test must not find.
        None if cfg!(test) => OsString::new(),
        None => std::env::var_os("PATH").unwrap_or_default(),
    };
    let pause = Duration::from_secs(if cfg!(test) { 0 } else { 1 });
    tokio::task::spawn_blocking(move || admit_at(&program, &path, pause))
        .await
        .context("the look for the fleet's guard")?
}

fn admit_at(program: &Path, path: &OsStr, pause: Duration) -> Result<()> {
    for look in 0..=LOOKS {
        if look > 0 {
            std::thread::sleep(pause);
        }
        if found(Some(program), path) != Found::Nowhere {
            return Ok(());
        }
    }
    anyhow::bail!("claude is not started: {}", missing(program))
}

/// What is wrong, and what a person does about it.
pub(crate) fn missing(program: &Path) -> String {
    let install = match homebrew_opt(program) {
        Some(_) => "`brew upgrade agent-fleet`, or `brew reinstall agent-fleet`",
        None => "`cargo install --locked --path .` in its clone",
    };
    format!(
        "the fleet's guard is not at {} and not on the PATH. Install agent-fleet again: {install}",
        program.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Output};

    fn put(file: &Path, body: &str) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let new = file.with_extension("new");
        std::fs::write(&new, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&new, file).unwrap();
    }

    /// The entry's command as claude runs it, with `bin` before the system's own folders, and a
    /// `sleep` of the test's that runs `meanwhile` and takes no time.
    fn run(program: &Path, bin: &Path, meanwhile: &str) -> Output {
        put(
            &bin.join("sleep"),
            &format!("echo >> '{}/slept'\n{meanwhile}", bin.display()),
        );
        Command::new("/bin/sh")
            .args(["-c", &command(program)])
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .output()
            .unwrap()
    }

    fn slept(bin: &Path) -> usize {
        std::fs::read_to_string(bin.join("slept")).map_or(0, |s| s.lines().count())
    }

    fn said(o: &Output) -> String {
        String::from_utf8_lossy(&o.stderr).into_owned()
    }

    #[test]
    fn the_guards_answer_is_handed_on_and_every_other_end_refuses() {
        for folder in ["plain", "with a space", "it's"] {
            let d = tempfile::tempdir().unwrap();
            let bin = d.path().join("bin");
            let program = d.path().join(folder).join("agent-fleet");
            put(
                &program,
                "[ \"$*\" = 'hook bash' ] && [ \"$AGENT_FLEET_HOOK_SECS\" = 20 ]",
            );
            let o = run(&program, &bin, "");
            assert_eq!(
                (o.status.code(), said(&o).as_str()),
                (Some(0), ""),
                "{folder}"
            );

            put(&program, "echo its own words >&2; exit 2");
            let o = run(&program, &bin, "");
            assert_eq!(o.status.code(), Some(2));
            assert_eq!(said(&o), "its own words\n", "{folder}");

            // One on the PATH does not stand in for a guard that is there and fails.
            put(&bin.join("agent-fleet"), "exit 0");
            for end in ["exit 101", "exit 1", "exit 134"] {
                put(&program, end);
                let o = run(&program, &bin, "");
                assert_eq!(o.status.code(), Some(2), "{folder}: {end}");
                assert!(said(&o).contains("did not end well"), "{}", said(&o));
            }
            assert_eq!(slept(&bin), 0);
        }
    }

    #[test]
    fn a_missing_guard_is_waited_for_and_then_refuses() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        let program = d.path().join("it's gone/agent-fleet");
        let o = run(&program, &bin, "");
        assert_eq!(o.status.code(), Some(2));
        assert!(
            said(&o).contains(&format!("is not at {}", program.display())),
            "{}",
            said(&o)
        );
        assert_eq!(slept(&bin), LOOKS as usize);

        // It comes back at the first wait.
        std::fs::remove_file(bin.join("slept")).unwrap();
        let back = d.path().join("back");
        put(&back, "exit 0");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        let o = run(
            &program,
            &bin,
            &format!("cp -p '{}' \"$af_to\"", back.display())
                .replace("$af_to", &program.display().to_string()),
        );
        assert_eq!(o.status.code(), Some(0), "{}", said(&o));
        assert_eq!(slept(&bin), 1);
    }

    #[test]
    fn the_one_on_the_path_serves_at_once_where_the_named_one_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        let program = d.path().join("gone/agent-fleet");
        for (end, want) in [("exit 0", 0), ("exit 2", 2), ("exit 101", 2)] {
            put(&bin.join("agent-fleet"), end);
            let o = run(&program, &bin, "");
            assert_eq!(o.status.code(), Some(want), "{end}: {}", said(&o));
        }
        assert_eq!(slept(&bin), 0);
    }

    #[test]
    fn a_start_is_refused_only_where_neither_is_there() {
        let d = tempfile::tempdir().unwrap();
        let program = d.path().join("its/agent-fleet");
        let bin = d.path().join("bin");
        let path = bin.to_str().unwrap();
        let e = admit_at(&program, path.as_ref(), Duration::ZERO).unwrap_err();
        let e = e.to_string();
        assert!(
            e.starts_with("claude is not started: the fleet's guard is not at"),
            "{e}"
        );
        assert!(e.contains("cargo install"), "{e}");
        put(&bin.join("agent-fleet"), "exit 0");
        assert_eq!(found(Some(&program), path.as_ref()), Found::OnPath);
        admit_at(&program, path.as_ref(), Duration::ZERO).unwrap();
        put(&program, "exit 0");
        assert_eq!(found(Some(&program), path.as_ref()), Found::AtItsPath);
        // A file that cannot run is none.
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(found(Some(&program), "".as_ref()), Found::Nowhere);
        let brew = Path::new("/opt/homebrew/Cellar/agent-fleet/1.0/bin/agent-fleet");
        assert!(missing(brew).contains("brew upgrade"));
    }

    #[test]
    fn the_path_is_read_back_from_the_entry_and_an_old_entry_is_renewed() {
        for path in [
            "/opt/a/agent-fleet",
            "/opt/a b/agent-fleet",
            "/opt/it's/agent-fleet",
        ] {
            let old = json!({ "hooks": { "PreToolUse": [
                { "matcher": MATCHER, "hooks": [{ "type": "command", "command":
                    "command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook bash" }] },
                { "matcher": "Bash", "hooks": [{ "type": "command", "command": "mine" }] },
            ] }, "statusLine": 1 });
            assert_eq!(named_in(&old), None);
            let mut new = old.clone();
            renew(&mut new, Path::new(path));
            assert_eq!(named_in(&new).unwrap(), Path::new(path));
            assert_eq!(new["hooks"]["PreToolUse"][1], old["hooks"]["PreToolUse"][1]);
            assert_eq!(new["statusLine"], 1);
            let once = new.clone();
            renew(&mut new, Path::new(path));
            assert_eq!(new, once);
        }
        let wide = json!({ "hooks": super::super::wide_hooks("agent-fleet") });
        let mut same = wide.clone();
        renew(&mut same, Path::new("/x"));
        assert_eq!(same, wide);
    }

    /// Linux names a program whose file was exchanged under it `<path> (deleted)`.
    #[test]
    fn a_program_exchanged_while_it_runs_is_named_by_the_new_files_place() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().canonicalize().unwrap().join("agent-fleet");
        let running = PathBuf::from(format!("{} (deleted)", file.display()));
        // While the file is away, and once the new one is there.
        assert_eq!(
            crate::tree_hook::installed(&crate::cmdline::not_deleted(running.clone())).ok(),
            None
        );
        put(&file, "exit 0");
        let named = crate::tree_hook::installed(&crate::cmdline::not_deleted(running)).unwrap();
        assert_eq!(named, file);
    }
}
