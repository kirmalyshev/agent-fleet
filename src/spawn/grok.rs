//! Spawning Grok Build (#1693). It loads permission rules from `$HOME/.claude/settings.json`,
//! and no setting turns that off, so its agent gets a `HOME` of its own inside its scratch
//! folder (which retire removes). The fleet's guard is a hook of the agent's tree, so a
//! person's own Grok never runs it, and `failClosed` denies when it cannot run. The spawn goes
//! on only when `grok inspect`, run as the agent will run, shows that hook and no permission
//! rule at all. Grok runs under its own kernel sandbox, which keeps a shell or a file tool from
//! rewriting that hook, Grok's trust and settings files and the agent's `HOME`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The hook's file in the agent's tree, kept out of git by the repository's `info/exclude`.
const HOOK_FILE: &str = ".grok/hooks/agent-fleet.json";
const HOOK_ARGS: &str = "hook bash --grok";
/// Every `tell` takes this lock, on a read-only handle in the sandbox, so it must be there. The
/// agent writes nothing in the fleet's data folder: while the hub is down a `tell` fails instead
/// of queueing.
const SPOOL_LOCK: &str = "spool.lock";
/// `Bash` is proven live to reach the shell tool. `.*`, for the file tools and any other, is not,
/// so it stands beside it rather than replacing it.
const MATCHERS: [&str; 2] = ["Bash", ".*"];
/// The sandbox profile the agent runs under, defined in the tree as [`SANDBOX_FILE`].
const SANDBOX: &str = "agent-fleet";
const SANDBOX_FILE: &str = ".grok/sandbox.toml";
/// The first line of the fleet's profile: a file without it is someone else's.
const SANDBOX_MARK: &str = "# written by agent-fleet";

/// Whether a live run has proven that Grok honours `failClosed`, that the matcher catches its
/// shell tool and that the hook runs before an allow rule or a prompt. Until then no spawn
/// starts it, and no flag, variable or config key changes that.
fn proven() -> bool {
    #[cfg(test)]
    return PROVEN.get();
    #[cfg(not(test))]
    false
}

#[cfg(test)]
thread_local! {
    pub(super) static PROVEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What refuses a grok spawn before anything is made. A profile may pick the model and nothing
/// else: every other argument can widen what Grok runs without asking.
pub(super) fn admit(args: &[String], in_place: bool) -> Result<()> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let value = match a.split_once('=') {
            Some(("--model" | "--reasoning-effort" | "--effort", value)) => Some(value),
            None if matches!(
                a.as_str(),
                "--model" | "-m" | "--reasoning-effort" | "--effort"
            ) =>
            {
                it.next().map(String::as_str)
            }
            _ => None,
        };
        // A value that starts with `-` would be read as an option of its own.
        if value.is_none_or(|v| v.is_empty() || v.starts_with('-')) {
            bail!(
                "a grok profile may only pick the model and the reasoning effort, not {a:?} \
                 (args {args:?}): the fleet starts Grok in its asking mode"
            );
        }
    }
    if in_place {
        bail!(
            "grok cannot work in place: the fleet's hook would be written into a person's checkout"
        );
    }
    if !proven() {
        bail!(
            "grok is not proven yet on the fleet: no live run has shown that its guard refuses \
             and does not fail open (issue #1693), so no spawn starts it"
        );
    }
    Ok(())
}

/// The arguments the fleet adds: the tree is one Grok has not seen, only the asking mode, and
/// the sandbox.
pub(super) fn args() -> [&'static str; 5] {
    [
        "--trust",
        "--permission-mode",
        "default",
        "--sandbox",
        SANDBOX,
    ]
}

/// The agent's environment: `HOME` moved into `scratch`, and every other place a tool keeps its
/// files left where it was. `var` reads the host's environment, `home` is the host's.
pub(super) fn env(
    var: &dyn Fn(&str) -> Option<String>,
    home: &Path,
    scratch: &Path,
    data_dir: &Path,
) -> BTreeMap<String, String> {
    let at = |name: &str, under: &str| {
        var(name)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| home.join(under).display().to_string())
    };
    let config = at("XDG_CONFIG_HOME", ".config");
    let gh = var("GH_CONFIG_DIR").unwrap_or_else(|| format!("{config}/gh"));
    let mut env: BTreeMap<String, String> = [
        ("HOME", scratch.join("home").display().to_string()),
        ("GROK_HOME", at("GROK_HOME", ".grok")),
        ("XDG_CONFIG_HOME", config),
        ("XDG_DATA_HOME", at("XDG_DATA_HOME", ".local/share")),
        ("XDG_STATE_HOME", at("XDG_STATE_HOME", ".local/state")),
        ("XDG_CACHE_HOME", at("XDG_CACHE_HOME", ".cache")),
        // A cargo home of its own: the host's holds programs on every `PATH`, `agent-fleet`
        // among them, and the sources the fleet builds itself from.
        (
            "CARGO_HOME",
            scratch.join("tmp/cargo").display().to_string(),
        ),
        ("RUSTUP_HOME", at("RUSTUP_HOME", ".rustup")),
        ("GH_CONFIG_DIR", gh),
        // Its own folder under the scratch: the sandbox writes this and not `home` beside it.
        ("TMPDIR", scratch.join("tmp").display().to_string()),
        ("AGENT_FLEET_HOME", data_dir.display().to_string()),
        ("GROK_DISABLE_AUTOUPDATER", "1".to_string()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let gitconfig = home.join(".gitconfig");
    if let Some(g) = var("GIT_CONFIG_GLOBAL")
        .or_else(|| gitconfig.is_file().then(|| gitconfig.display().to_string()))
    {
        env.insert("GIT_CONFIG_GLOBAL".into(), g);
    }
    env
}

/// The file the hook starts: this binary, named by its full path so that nothing earlier on the
/// agent's `PATH` can stand in for it.
pub(super) fn guard_program() -> Result<PathBuf> {
    // A test's spawn names a file every machine has, outside what the sandbox writes.
    let exe = if cfg!(test) {
        PathBuf::from("/usr/bin/env")
    } else {
        crate::cmdline::this_exe()?
    };
    let real = exe
        .canonicalize()
        .with_context(|| format!("find the guard's program {}", exe.display()))?;
    // A Homebrew install: the resolved path is gone after the next `brew upgrade`.
    Ok(crate::cmdline::homebrew_opt(&real).unwrap_or(real))
}

fn hook_command(program: &Path) -> String {
    let program = crate::cmdline::sh_quote(&program.to_string_lossy());
    format!("{program} {HOOK_ARGS}")
}

/// Refuses a guard's program the agent could write, remove or replace: one in the tree, in a
/// temp folder, in the agent's own or in Grok's.
fn out_of_reach(program: &Path, tree: &Path, env: &BTreeMap<String, String>) -> Result<()> {
    let written = ["TMPDIR", "GROK_HOME"]
        .iter()
        .filter_map(|k| env.get(*k).map(PathBuf::from));
    let temps = ["/tmp", "/var/tmp", "/private/var/folders"].map(PathBuf::from);
    for folder in written.chain(temps).chain([tree.to_path_buf()]) {
        // As given and as resolved: on macOS `/tmp` is a link into `/private`.
        let real = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        if program.starts_with(&folder) || program.starts_with(&real) {
            bail!(
                "{} is under {}, which the agent writes: it could replace the guard. Run the \
                 host from an installed agent-fleet",
                program.display(),
                real.display()
            );
        }
    }
    Ok(())
}

fn hook_body(command: &str) -> String {
    let hook = json!({"type": "command", "command": command, "failClosed": true,
                      "timeout": 20});
    let entries = MATCHERS.map(|matcher| json!({"matcher": matcher, "hooks": [hook.clone()]}));
    let body = json!({"hooks": {"PreToolUse": entries}});
    format!("{body:#}\n")
}

/// Beyond the tree, `/tmp` and Grok's own folders, the agent writes its temp folder, cargo's
/// home in it. A file listed here is ignored by Grok 2.0.25, so only folders are.
fn sandbox_body(env: &BTreeMap<String, String>) -> String {
    let write: Vec<String> = env
        .get("TMPDIR")
        .map(|p| toml::Value::String(p.clone()).to_string())
        .into_iter()
        .collect();
    format!(
        "{SANDBOX_MARK}\n[profiles.{SANDBOX}]\nextends = \"workspace\"\nread_write = [{}]\n",
        write.join(", ")
    )
}

/// Writes the fleet's hook and sandbox profile into `tree` and keeps them out of git. A symlink
/// on the way is refused: a repository could commit one that leads to the person's own `~/.grok`.
pub(super) async fn write_hook(
    tree: &Path,
    env: &BTreeMap<String, String>,
    program: &Path,
) -> Result<()> {
    out_of_reach(program, tree, env)?;
    // The agent cannot make it.
    if let Some(data) = env.get("AGENT_FLEET_HOME") {
        let lock = Path::new(data).join(SPOOL_LOCK);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&lock)
            .with_context(|| format!("make {}", lock.display()))?;
    }
    for file in [HOOK_FILE, SANDBOX_FILE] {
        let mut path = tree.to_path_buf();
        for part in Path::new(file) {
            path.push(part);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                bail!(
                    "{} is a symlink: the fleet writes nothing through it",
                    path.display()
                );
            }
        }
    }
    let hook = hook_body(&hook_command(program));
    place(&tree.join(HOOK_FILE), &hook, |old| old == hook)?;
    // An earlier agent's profile, in a tree handed on, names that agent's folders.
    place(&tree.join(SANDBOX_FILE), &sandbox_body(env), |old| {
        old.starts_with(SANDBOX_MARK)
    })?;
    let common = crate::spawn::git(
        tree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let exclude = PathBuf::from(common.trim()).join("info/exclude");
    for file in [HOOK_FILE, SANDBOX_FILE] {
        exclude_hook(&exclude, file)
            .with_context(|| format!("add {file} to {}", exclude.display()))?;
    }
    Ok(())
}

/// Writes `body` to `path` unless a file is there that `ours` does not know.
fn place(path: &Path, body: &str, ours: impl Fn(&str) -> bool) -> Result<()> {
    match std::fs::read_to_string(path) {
        Ok(old) if old == body => return Ok(()),
        Ok(old) if ours(&old) => {}
        Ok(_) => bail!("{} exists and is not the fleet's", path.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path.parent().context("the file has no folder")?)?;
        }
        Err(e) => return Err(e).context(format!("read {}", path.display())),
    }
    std::fs::write(path, body).with_context(|| format!("write {}", path.display()))
}

/// Appends the hook's line to a person's `info/exclude`. The file is never rewritten, and only
/// a missing one reads as empty.
fn exclude_hook(exclude: &Path, file_name: &str) -> Result<()> {
    use std::io::Write as _;
    let said = match std::fs::read(exclude) {
        Ok(said) => said,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    let line = format!("/{file_name}");
    if said.split(|&b| b == b'\n').any(|l| l == line.as_bytes()) {
        return Ok(());
    }
    let gap = if said.is_empty() || said.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    std::fs::create_dir_all(exclude.parent().context("info/exclude has no folder")?)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(exclude)?;
    file.write_all(format!("{gap}{line}\n").as_bytes())?;
    Ok(())
}

/// Runs `grok --trust inspect` in `tree` with the agent's environment and checks what it loaded.
/// `--trust` records the folder, which is what lets the tree's hook run.
pub(super) async fn check(
    grok: &Path,
    tree: &Path,
    env: &BTreeMap<String, String>,
    unset: &[String],
    program: &Path,
) -> Result<()> {
    let mut c = tokio::process::Command::new(grok);
    c.args(["--trust", "inspect", "--json"]).current_dir(tree);
    for name in unset {
        c.env_remove(name);
    }
    c.env_remove("GROK_DEFAULT_PERMISSION_MODE").envs(env);
    let out = crate::kill::limited(c, Duration::from_secs(60))
        .await
        .context("run grok inspect")?;
    if !out.status.success() {
        bail!("grok inspect exited {}", out.status);
    }
    let said: Value = serde_json::from_slice(&out.stdout).context("read grok inspect")?;
    guarded(&said, tree, &hook_command(program))
}

/// `Ok` only on proof: the folder trusted, the fleet's hook loaded and on, no permission rule.
fn guarded(said: &Value, tree: &Path, command: &str) -> Result<()> {
    let permissions = &said["permissions"];
    let sources = permissions["sources"].as_array();
    if permissions["loaded"].as_u64() != Some(0) || sources.is_none_or(|s| !s.is_empty()) {
        bail!(
            "grok would load permission rules the fleet did not give it ({}): the agent could \
             run commands without asking",
            permissions["sources"]
        );
    }
    if said["projectTrusted"].as_bool() != Some(true) {
        bail!("grok does not trust the tree, so its hooks would not run");
    }
    let dir = tree.join(".grok/hooks");
    let same = |p: &str| {
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        real(Path::new(p)) == real(&dir)
    };
    let loaded = |matcher: &str| {
        said["hooks"].as_array().is_some_and(|hooks| {
            hooks.iter().any(|h| {
                h["event"] == "pre_tool_use"
                    && h["matcher"] == matcher
                    && h["target"] == command
                    && h["source"]["type"] == "project"
                    && h["source"]["path"].as_str().is_some_and(same)
                    && h["disabled"].as_bool() != Some(true)
            })
        })
    };
    let ours = MATCHERS.iter().all(|m| loaded(m));
    if !ours {
        bail!("grok did not load the fleet's hook from {}", dir.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grok_profile_picks_the_model_and_nothing_else_and_is_refused_until_proven() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let e = admit(&[], false).unwrap_err().to_string();
        assert!(e.contains("not proven"), "{e}");
        PROVEN.set(true);
        admit(&args(&["-m", "x", "--effort=high"]), false).unwrap();
        for bad in [
            &["--always-approve"][..],
            &["--allow", "Bash"],
            &["--permission-mode=bypassPermissions"],
            &["--model", "x", "--yolo"],
            &["--model", "--always-approve"],
            &["-m", "--yolo"],
            &["--effort=--yolo"],
            &["--model"],
            &["--model="],
        ] {
            assert!(admit(&args(bad), false).is_err(), "{bad:?}");
        }
        assert!(admit(&[], true).is_err());
        PROVEN.set(false);
    }

    #[test]
    fn the_agents_home_moves_and_its_tools_keep_theirs() {
        let var = |k: &str| (k == "CARGO_HOME" || k == "RUSTUP_HOME").then(|| "/c".to_string());
        let e = env(&var, Path::new("/h"), Path::new("/s"), Path::new("/d"));
        assert_eq!(e["HOME"], "/s/home");
        assert_eq!(e["GROK_HOME"], "/h/.grok");
        assert_eq!(e["CARGO_HOME"], "/s/tmp/cargo");
        assert_eq!(e["GH_CONFIG_DIR"], "/h/.config/gh");
        assert_eq!(e["RUSTUP_HOME"], "/c");
        assert_eq!(e["AGENT_FLEET_HOME"], "/d");
        assert_eq!(e["TMPDIR"], "/s/tmp");
        assert!(!e.contains_key("GIT_CONFIG_GLOBAL"));
    }

    /// The shape `grok inspect --json` 2.0.25 printed for a trusted tree with this hook.
    #[test]
    fn only_a_trusted_tree_with_our_hook_and_no_rule_is_guarded() {
        let tree = Path::new("/t");
        let entry = |matcher: &str| {
            json!({"event": "pre_tool_use", "matcher": matcher, "target": "/x hook bash --grok",
                   "source": {"type": "project", "path": "/t/.grok/hooks"}})
        };
        let good = json!({
            "projectTrusted": true,
            "permissions": {"loaded": 0, "sources": []},
            "hooks": MATCHERS.map(entry),
        });
        let command = "/x hook bash --grok";
        guarded(&good, tree, command).unwrap();
        assert!(guarded(&good, tree, "agent-fleet hook bash --grok").is_err());
        for (at, value) in [
            ("/permissions/loaded", json!(1)),
            (
                "/permissions/sources",
                json!(["~/.claude/settings.json (settings)"]),
            ),
            ("/permissions", json!(null)),
            ("/projectTrusted", json!(false)),
            ("/hooks", json!([])),
            ("/hooks/0/source/type", json!("user")),
            ("/hooks/0/source/path", json!("/elsewhere")),
            ("/hooks/1/matcher", json!("Read")),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(at).unwrap() = value;
            assert!(guarded(&bad, tree, command).is_err(), "{at}: {bad}");
        }
        let mut off = good.clone();
        off["hooks"][0]["disabled"] = json!(true);
        assert!(guarded(&off, tree, command).is_err());
    }

    #[test]
    fn a_persons_exclude_file_is_appended_to_and_never_lost() {
        let t = tempfile::tempdir().unwrap();
        let exclude = t.path().join("exclude");
        std::fs::write(&exclude, b"caf\xe9/\nlast").unwrap();
        exclude_hook(&exclude, HOOK_FILE).unwrap();
        exclude_hook(&exclude, HOOK_FILE).unwrap();
        let want = [b"caf\xe9/\nlast\n/".as_slice(), HOOK_FILE.as_bytes(), b"\n"].concat();
        assert_eq!(std::fs::read(&exclude).unwrap(), want);
        // A file that cannot be read is left alone and fails the spawn: here, a folder.
        let unread = t.path().join("dir");
        std::fs::create_dir(&unread).unwrap();
        assert!(exclude_hook(&unread, HOOK_FILE).is_err());
    }

    #[test]
    fn a_guards_program_the_agent_could_replace_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let tree = t.path().join("tree");
        let scratch = t.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&scratch, t.path().join("link")).unwrap();
        let env = BTreeMap::from([
            (
                "TMPDIR".to_string(),
                t.path().join("link").display().to_string(),
            ),
            ("GROK_HOME".to_string(), "/h/.grok".to_string()),
        ]);
        let at = |p: &str| out_of_reach(Path::new(p), &tree, &env);
        at("/usr/local/bin/agent-fleet").unwrap();
        at("/h/.cargo/bin/agent-fleet").unwrap();
        let real = scratch.canonicalize().unwrap().join("agent-fleet");
        for reached in [
            real.display().to_string(),
            tree.join("target/debug/agent-fleet").display().to_string(),
            "/tmp/build/agent-fleet".to_string(),
            "/h/.grok/bin/agent-fleet".to_string(),
            t.path().join("link/agent-fleet").display().to_string(),
        ] {
            let e = at(&reached).unwrap_err().to_string();
            assert!(e.contains("replace the guard"), "{reached}: {e}");
        }
    }

    #[tokio::test]
    async fn the_hook_stays_out_of_git_and_is_never_written_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        let tree = t.path().join("r");
        std::fs::create_dir(&tree).unwrap();
        crate::spawn::git(&tree, &["init", "-q"]).await.unwrap();
        let data = t.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let data = data.display().to_string();
        let env = |tmp: &str| {
            BTreeMap::from([
                ("TMPDIR".to_string(), tmp.to_string()),
                ("AGENT_FLEET_HOME".to_string(), data.clone()),
            ])
        };
        let program = Path::new("/opt/a b/agent-fleet");
        write_hook(&tree, &env("/a \"b\""), program).await.unwrap();
        // The next agent of the same tree gets its own folders.
        write_hook(&tree, &env("/c"), program).await.unwrap();
        let profile = std::fs::read_to_string(tree.join(SANDBOX_FILE)).unwrap();
        let read: toml::Value = toml::from_str(&profile).unwrap();
        let ours = &read["profiles"][SANDBOX];
        assert_eq!(ours["extends"].as_str(), Some("workspace"));
        let lock = format!("{data}/spool.lock");
        assert!(Path::new(&lock).is_file());
        assert_eq!(ours["read_write"], toml::Value::from(vec!["/c"]));
        let hook = std::fs::read_to_string(tree.join(HOOK_FILE)).unwrap();
        assert!(
            hook.contains("'/opt/a b/agent-fleet' hook bash --grok"),
            "{hook}"
        );
        let said = crate::spawn::git(&tree, &["status", "--porcelain", "-uall"])
            .await
            .unwrap();
        assert_eq!(said.trim(), "");
        std::fs::write(tree.join(SANDBOX_FILE), "[profiles.x]\n").unwrap();
        assert!(
            write_hook(&tree, &env("/c"), program).await.is_err(),
            "not ours"
        );
        let outside = t.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::remove_dir_all(tree.join(".grok")).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".grok")).unwrap();
        assert!(write_hook(&tree, &env("/c"), program).await.is_err());
        assert!(std::fs::read_dir(&outside).unwrap().next().is_none());
    }
}
