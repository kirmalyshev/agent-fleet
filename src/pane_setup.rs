//! The setup of a pane's shell before an agent program starts in it, at a spawn and when one is
//! put right after a loss (#2215): the readiness probe, the confirmed setup lines, the
//! profile's variables and key files, and who goes first when memory runs out.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};

use crate::fleet_config::expand_tilde;
use crate::mux::Mux;
use crate::pane_shell::{
    CONFIRM_TRIES, INPUT_RETRY_WAIT, INPUT_SETTLE, arithmetic_confirmation, pane_input,
    pane_interrupt, pane_wait_marker, permanent_pane_error,
};
use crate::program::Program;
use crate::program::start::Told;

/// How early the kernel takes an agent when memory runs out (`oom_score_adj`, 0 to 1000): before
/// the hub, the host, the multiplexer and the person's own programs, which stay at or near 0.
pub(crate) const AGENT_SCORE: u32 = 500;

/// What a pane's `agent-fleet` needs to know who it is. A herdr pane's CLI asks herdr (its
/// `HERDR_*` env); an Orca or tmux pane has no such env, so it is told its agent id and the
/// instance.
pub(crate) fn pane_identity(mux: &Mux, agent: &str) -> BTreeMap<String, String> {
    match mux.told_instance() {
        None => BTreeMap::new(),
        Some(instance) => BTreeMap::from([
            ("AGENT_FLEET_AGENT".to_string(), agent.to_string()),
            ("AGENT_FLEET_INSTANCE".to_string(), instance.to_string()),
        ]),
    }
}

/// One POSIX-shell export line for a profile's `env`, values quoted after tilde expansion.
pub(crate) fn env_export_line(env: &BTreeMap<String, String>, home: &Path) -> String {
    env.iter()
        .map(|(name, value)| {
            format!(
                "{name}={}",
                crate::cmdline::sh_quote(&expand_tilde(value, home))
            )
        })
        .fold("export".to_string(), |line, assignment| {
            format!("{line} {assignment}")
        })
}

/// Puts `bin` first on the pane's `PATH`.
pub(crate) fn path_first_line(bin: &Path) -> String {
    let bin = crate::cmdline::sh_quote(&bin.to_string_lossy());
    format!("export PATH={bin}:\"$PATH\"")
}

/// The platform's `lower_check` with `exe`, this program, in its place. A program that is not
/// there, or not known, says nothing and so never `low`.
fn lower_check(exe: Option<PathBuf>) -> String {
    let exe = exe.unwrap_or_default();
    let exe = crate::cmdline::sh_quote(&exe.to_string_lossy());
    crate::platform::FACTS.lower_check.replace("{exe}", &exe)
}

/// Put the shell of `pane`, and so the agent program and all it starts, below the person's own
/// programs (#2367). Call it first: where the shell is replaced, the new one reads its startup
/// files again, over which the setup lines must go. Errs when the shell does not say it is in
/// the lower class; the program starts all the same.
pub(crate) async fn lower(sock: &Mux, pane: &str, agent: &str) -> Result<()> {
    let Some(line) = crate::platform::FACTS.lower_shell else {
        return Ok(());
    };
    let guard = output_guard(&lower_check(crate::cmdline::this_exe().ok()), "low\n");
    let line = if crate::platform::FACTS.lower_replaces_shell {
        pane_input(sock, pane, line).await?;
        // Its own marker: the first probe's is still on the screen.
        shell_answers(sock, pane, agent, "lowered").await?;
        ""
    } else {
        line
    };
    pane_run_confirmed(sock, pane, agent, "lower class", line, &guard).await
}

/// Have the kernel take the agent in `pane` before the fleet itself when memory runs out, and
/// the agent's commands before its program (#2216). What the pane's shell starts afterwards
/// inherits it, so call this before the program starts. Nothing where the system has no such
/// number. It limits nothing: it only says who goes first.
pub(crate) async fn goes_first(
    sock: &Mux,
    pane: &str,
    agent: &str,
    program: Option<&Program>,
    data_dir: &Path,
) -> Result<()> {
    let Some(score) = crate::platform::FACTS.oom_score else {
        return Ok(());
    };
    let env = match program.and_then(|p| p.start.command_env) {
        Some(var) => Some((var, crate::limits::command_env_file(data_dir, score)?)),
        None => None,
    };
    let (line, guard) = goes_first_line(score, env.as_ref().map(|(var, f)| (*var, f.as_path())));
    pane_run_confirmed(sock, pane, agent, "out-of-memory order", &line, &guard).await
}

/// The pane's line for [`goes_first`], and the guard that it took. `env` is the program's
/// variable and the file it is to name.
pub(crate) fn goes_first_line(score: &str, env: Option<(&str, &Path)>) -> (String, String) {
    // `>|`: a shell with `noclobber` set refuses `>` on a file that is there.
    let mut line = format!("echo {AGENT_SCORE} >| \"{score}\"");
    if let Some((var, file)) = env {
        let file = crate::cmdline::sh_quote(&file.to_string_lossy());
        // A file of the person's own stays; their agent's commands then rank as its program.
        line += &format!(" && {{ [ -n \"${var}\" ] || export {var}={file}; }}");
    }
    let guard = output_guard(&format!("/bin/cat {score}"), &format!("{AGENT_SCORE}\n"));
    (line, guard)
}

/// A word that must start one checked file in a pane, and no other program of that name: the pane
/// has a `PATH` and start-up files of its own.
pub(crate) struct Checked {
    pub(crate) word: &'static str,
    /// As it was found, a shim or a link itself: an update swaps what lies behind it.
    pub(crate) file: PathBuf,
    /// The agent's own folder, first on the pane's `PATH`; the word is a link in it.
    pub(crate) bin: PathBuf,
    /// Variables whose values the start depends on.
    pub(crate) vars: &'static [&'static str],
}

impl Checked {
    pub(crate) fn link(&self) -> PathBuf {
        self.bin.join(self.word)
    }

    /// Makes the word start the file, and returns what the shell `told`. Call it after every other
    /// setup line, and type nothing between it and the start.
    pub(crate) async fn first(&self, sock: &Mux, pane: &str, agent: &str) -> Result<Told> {
        let (bin, link) = (&self.bin, self.link());
        std::fs::create_dir_all(bin).with_context(|| format!("make {}", bin.display()))?;
        if let Err(e) = std::fs::remove_file(&link)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e).with_context(|| format!("replace {}", link.display()));
        }
        std::os::unix::fs::symlink(&self.file, &link)
            .with_context(|| format!("link {}", self.file.display()))?;
        let use_ = format!("{} PATH export", self.word);
        pane_run_confirmed(sock, pane, agent, &use_, &path_first_line(bin), "").await?;
        self.told(sock, pane, agent).await
    }

    /// What the next start meets, by a line of its own: what a shell runs at each prompt may
    /// change the `PATH` or a variable again after the line that set it. Errs when the word is not
    /// the link, or there is no whole and new answer.
    pub(crate) async fn told(&self, sock: &Mux, pane: &str, agent: &str) -> Result<Told> {
        let Checked {
            word, file, vars, ..
        } = self;
        let said = self.bin.join(format!(".{word}-told"));
        let _ = std::fs::remove_file(&said);
        let mark = ulid::Ulid::new().to_string();
        let line = told_line(word, vars, &mark, &said);
        // With the mark: an earlier line's confirmation may still be on the screen.
        let use_ = format!("what {word} starts {mark}");
        let ran = pane_run_confirmed(sock, pane, agent, &use_, &line, "").await;
        let text = std::fs::read_to_string(&said);
        let _ = std::fs::remove_file(&said);
        ran?;
        let (means, told) = text
            .ok()
            .and_then(|t| read_told(&t, vars, &mark))
            .with_context(|| format!("the pane's shell does not say what `{word}` starts"))?;
        if Path::new(&means) != self.link() {
            bail!(
                "`{word}` in the pane's shell is not the program that was checked ({}), but \
                 {means}. A start-up file of that shell sets it: take it out there, or leave it \
                 out where the shell is not a person's own",
                file.display()
            );
        }
        Ok(told)
    }
}

/// Writes into `said`, each after a `mark`: what kind of thing `word` is to the shell, or the path
/// of its file, then the value of each of `vars` a program gets, after a `=`. Never the text of an
/// alias or a function: people keep keys there, and this goes into the log. What `command -v`
/// prints is the same in sh, bash and zsh.
fn told_line(word: &str, vars: &[&str], mark: &str, said: &Path) -> String {
    let said = crate::cmdline::sh_quote(&said.to_string_lossy());
    let vars: String = vars
        .iter()
        .map(|v| {
            format!(
                "printf %s {mark}; if /usr/bin/printenv {v} > /dev/null; then printf =; \
                 /usr/bin/printenv {v}; fi; "
            )
        })
        .collect();
    format!(
        "( /usr/bin/printenv PATH > /dev/null || exit 1; printf %s {mark}; \
         m=$(command -v {word}); case \"$m\" in \"alias \"*) echo 'an alias';; \
         {word}) echo 'a function';; \
         /*) if [ -f \"$m\" ]; then printf '%s\\n' \"$m\"; else echo 'something else'; fi;; \
         *) echo 'something else';; esac; {vars}printf %s {mark} ) >| {said}"
    )
}

/// What [`told_line`] wrote, if it is whole and has this `mark`.
fn read_told(text: &str, vars: &[&str], mark: &str) -> Option<(String, Told)> {
    let parts: Vec<&str> = text.split(mark).collect();
    let [before, means, values @ .., after] = &parts[..] else {
        return None;
    };
    if !before.is_empty() || !after.is_empty() || values.len() != vars.len() {
        return None;
    }
    let mut told = Told::new();
    for (name, value) in vars.iter().zip(values) {
        let value = match *value {
            "" => None,
            v => Some(v.strip_prefix('=')?.strip_suffix('\n')?.to_string()),
        };
        told.insert(name.to_string(), value);
    }
    Some((means.strip_suffix('\n')?.to_string(), told))
}

/// Compares what `command` prints, as hex, with `said`; see [`env_arithmetic_guard`].
pub(crate) fn output_guard(command: &str, said: &str) -> String {
    let expr = crate::platform::FACTS.expr;
    let bytes = format!("x:{said}y");
    let expected = format!(
        "h{}",
        bytes
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let probe = format!(
        "printf h; {{ printf x:; {command}; printf y; }} | /usr/bin/od -An -v -tx1 | /usr/bin/tr -d ' \\n'"
    );
    let g = format!(" + 0/$({expr} \"$({probe})\" = {expected})");
    format!("{g}{g}")
}

/// Arithmetic guards proving each exported variable is visible to a child process at its exact
/// value. `printenv` is that child process: it sees only exported variables, without a shell
/// rewriting shell-special names first. Its output is wrapped in `x:` and `y` sentinels (the final
/// `y` keeps every newline of the value intact) and compared as `h` plus lowercase hex: some
/// `expr` builds ignore whitespace in `=`, and the `h` keeps a numeric-looking hex string a
/// string. `expr` prints `1` only when the output is exact and `0` otherwise. The comparison runs inside the arithmetic expansion itself: a terminal
/// reply can split the print off the export, but cannot make the print skip it.
pub(crate) fn env_arithmetic_guard(env: &BTreeMap<String, String>, home: &Path) -> String {
    env.iter()
        .map(|(name, value)| {
            let said = format!("{}\n", expand_tilde(value, home));
            output_guard(&format!("/usr/bin/printenv {name}"), &said)
        })
        .collect()
}

/// Refuses a profile's `env_file` the pane must not be given: a file that is missing, not a
/// regular file, open to other users, or holding no one-line value. An error names the variable
/// and the path as configured, never anything read from the file.
pub(crate) fn check_env_files(env_file: &BTreeMap<String, String>, home: &Path) -> Result<()> {
    for (name, path) in env_file {
        crate::fleet_config::read_env_file(name, path, home)?;
    }
    Ok(())
}

/// The line that exports each `env_file` variable. The pane's shell reads the file itself, so the
/// typed line, and so the screen and the shell's history, hold the path alone; `export` is a
/// builtin, so no process is started with the value in its arguments. Tracing is switched off
/// first: it would print the value.
pub(crate) fn env_file_line(env_file: &BTreeMap<String, String>, home: &Path) -> String {
    let exports: Vec<String> = env_file
        .iter()
        .map(|(name, path)| {
            let path = crate::cmdline::sh_quote(&expand_tilde(path, home));
            format!("{name}=\"$(/bin/cat {path})\" && export {name}")
        })
        .collect();
    format!("set +x +v; {}", exports.join(" && "))
}

/// Arithmetic guards proving a child process sees each `env_file` variable with its file's value.
/// Unlike [`env_arithmetic_guard`] no form of the value is typed: the shell compares the two
/// itself, with the builtin `test`.
pub(crate) fn env_file_guard(env_file: &BTreeMap<String, String>, home: &Path) -> String {
    env_file
        .iter()
        .flat_map(|(name, path)| {
            let path = crate::cmdline::sh_quote(&expand_tilde(path, home));
            let child = format!("\"$(/usr/bin/printenv {name})\"");
            let g = format!(
                " + 0/$(test -n {child} && test {child} = \"$(/bin/cat {path})\" && echo 1 || echo 0)"
            );
            [g.clone(), g]
        })
        .collect()
}

pub(crate) const READY_PROBES: u32 = 30;
pub(crate) const READY_WAIT: Duration = Duration::from_secs(60);
pub(crate) fn readiness_probe(agent: &str, use_: &str, attempt: u32) -> (String, String) {
    arithmetic_confirmation(agent, use_, attempt, "")
}

pub(crate) fn confirmed_line(
    agent: &str,
    use_: &str,
    attempt: u32,
    setup: &str,
    arithmetic_guard: &str,
) -> (String, String) {
    let (marker, print) = arithmetic_confirmation(agent, use_, attempt, arithmetic_guard);
    let line = if setup.is_empty() {
        print
    } else {
        format!("{setup} && {print}")
    };
    (marker, line)
}

/// Wait until the pane's shell has executed one complete disposable probe, then let it consume
/// whatever startup input was already queued and ctrl-c the resulting partial line. No ctrl-c is
/// sent before that first success: a shell still running its startup files may be slow, and
/// interrupting startup can remove the very PATH/environment setup the agent needs. The ctrl-c
/// is proved taken (`pane_interrupt`) before anything else is typed.
pub(crate) async fn pane_ready(sock: &Mux, pane: &str, agent: &str) -> Result<()> {
    shell_answers(sock, pane, agent, "ready").await
}

async fn shell_answers(sock: &Mux, pane: &str, agent: &str, use_: &str) -> Result<()> {
    let deadline = tokio::time::Instant::now() + READY_WAIT;
    let mut err = anyhow!("pane readiness probe never ran");
    for attempt in 0..READY_PROBES {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        let (marker, probe) = readiness_probe(agent, use_, attempt);
        match pane_input(sock, pane, &probe).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness probe rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => {
                tokio::time::sleep(INPUT_SETTLE).await;
                pane_interrupt(sock, pane, agent)
                    .await
                    .context("ctrl-c after the readiness probe")?;
                return Ok(());
            }
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("readiness wait rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context("the pane's shell never answered the readiness probe"))
}

/// Run one shell setup line and require its own arithmetic confirmation before believing it.
/// `unset_env` is security-relevant: herdr accepting the bytes is not enough, because a late
/// terminal-control reply can still corrupt or consume the line after readiness. On a timeout the
/// whole line is cleared and retried. `env` is correctness-relevant the same way. The caller's
/// operations are idempotent, so a partial or
/// corrupted attempt is corrected by a later one; the confirmation defines what must be true.
pub(crate) async fn pane_run_confirmed(
    sock: &Mux,
    pane: &str,
    agent: &str,
    use_: &str,
    setup: &str,
    arithmetic_guard: &str,
) -> Result<()> {
    let mut err = anyhow!("confirmed shell setup never ran");
    for attempt in 0..CONFIRM_TRIES {
        if attempt > 0 {
            pane_interrupt(sock, pane, agent)
                .await
                .with_context(|| format!("ctrl-c before the retry of {use_}"))?;
        }
        let (marker, line) = confirmed_line(agent, use_, attempt, setup, arithmetic_guard);
        match pane_input(sock, pane, &line).await {
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("shell setup rejected permanently"));
            }
            Err(e) => {
                err = e;
                tokio::time::sleep(INPUT_RETRY_WAIT).await;
                continue;
            }
            Ok(()) => {}
        }
        match pane_wait_marker(sock, pane, &marker).await {
            Ok(()) => return Ok(()),
            Err(e) if permanent_pane_error(&e) => {
                return Err(e.context("shell setup confirmation rejected permanently"));
            }
            Err(e) => err = e,
        }
    }
    Err(err.context(format!("the pane's shell never confirmed {use_}")))
}

/// What of a profile goes into the pane's shell. `name` is the profile's.
pub(crate) struct ProfileEnv<'a> {
    pub(crate) name: &'a str,
    pub(crate) unset_env: &'a [String],
    pub(crate) env: &'a BTreeMap<String, String>,
    pub(crate) env_file: &'a BTreeMap<String, String>,
}

/// A profile's shell setup, in the order every start makes it: `unset_env` scrubbed, `env`
/// exported, the key files of `env_file` exported. Each line is confirmed. `home` is where a `~`
/// points, `None` where this machine has no home.
pub(crate) async fn profile_env(
    sock: &Mux,
    pane: &str,
    agent: &str,
    prof: ProfileEnv<'_>,
    home: Option<PathBuf>,
) -> Result<()> {
    let ProfileEnv {
        name,
        unset_env,
        env,
        env_file,
    } = prof;
    if !unset_env.is_empty() {
        let scrub = format!("unset {}", unset_env.join(" "));
        // Repeat each guard: the startup reply itself contains a command separator, so the
        // confirmation must depend on the scrubbed state rather than merely on `&&` reaching
        // printf. If a scrubbed variable is still set, its expansion inserts division by zero into the
        // arithmetic and no confirmation can print. Duplication keeps one corrupted guard copy
        // from silently becoming a check of some other, unset variable.
        let arithmetic_guard = unset_env
            .iter()
            .flat_map(|var| {
                let g = format!(" ${{{var}+/0}}");
                [g.clone(), g]
            })
            .collect::<String>();
        pane_run_confirmed(sock, pane, agent, "env scrub", &scrub, &arithmetic_guard)
            .await
            .context("env scrub")?;
    }
    if !env.is_empty() {
        let needs_home = env.values().any(|v| v == "~" || v.starts_with("~/"));
        if needs_home && home.is_none() {
            bail!("profile {name:?} env uses ~ but the host has no home directory");
        }
        let home = home.clone().unwrap_or_else(|| PathBuf::from("/"));
        // Repeat each guard, as the scrub does: one corrupted copy still leaves the other.
        let setup = env_export_line(env, &home);
        let arithmetic_guard = env_arithmetic_guard(env, &home);
        pane_run_confirmed(sock, pane, agent, "env export", &setup, &arithmetic_guard)
            .await
            .context("env export")?;
    }
    if !env_file.is_empty() {
        let home = home.context("env_file: no home directory")?;
        pane_run_confirmed(
            sock,
            pane,
            agent,
            "key file export",
            &env_file_line(env_file, &home),
            &env_file_guard(env_file, &home),
        )
        .await
        .context("key file export")?;
    }
    Ok(())
}

/// The line that keeps a Rust worktree's `target/` bounded on macOS, where cargo's dev and
/// test profiles default to `split-debuginfo=unpacked`: each incremental build leaves its
/// codegen units' `.o` files in `target/debug/deps` and never removes the old ones (#303:
/// 20 GB in one worktree, ~90% stale objects). `packed` stops the growth. `None` off macOS,
/// without a `Cargo.toml`, or when any config cargo reads sets `split-debuginfo` itself (the
/// env var would override it): the worktree's `Cargo.toml`, each `.cargo/config{,.toml}` from
/// the worktree up to `/`, and `cargo_home`'s. A value already in the environment is kept.
pub fn cargo_debuginfo_line(
    wt: &std::path::Path,
    unpacked: bool,
    cargo_home: Option<&std::path::Path>,
) -> Option<String> {
    let sets = |p: &std::path::Path| {
        std::fs::read_to_string(p).is_ok_and(|c| c.contains("split-debuginfo"))
    };
    let configs = wt
        .ancestors()
        .map(|d| d.join(".cargo"))
        .chain(cargo_home.map(std::path::Path::to_path_buf))
        .flat_map(|d| [d.join("config.toml"), d.join("config")]);
    let set_by_config = sets(&wt.join("Cargo.toml")) || configs.into_iter().any(|p| sets(&p));
    (unpacked && wt.join("Cargo.toml").is_file() && !set_by_config).then(|| {
        ["DEV", "TEST"]
            .iter()
            .map(|p| {
                let v = format!("CARGO_PROFILE_{p}_SPLIT_DEBUGINFO");
                format!("{v}=\"${{{v}:-packed}}\"")
            })
            .fold("export".to_string(), |l, a| format!("{l} {a}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shells of this machine, as a person's: each shows prompts and runs its hooks there.
    fn shells() -> Vec<(&'static str, PathBuf, &'static [&'static str])> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let flags: [(&str, &[&str]); 3] = [
            ("sh", &["-i"]),
            ("bash", &["--norc", "--noprofile", "-i"]),
            ("zsh", &["-f", "-i"]),
        ];
        let found = flags
            .into_iter()
            .filter_map(|(name, flags)| Some((name, crate::setup::on(&path, name)?, flags)));
        found.collect()
    }

    /// A pane with a real shell in it, which has run `startup`.
    fn pane(dir: &Path, (shell, flags): (&Path, &[&str]), startup: &str) -> Mux {
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut shell = std::process::Command::new(shell);
        shell.args(flags).env_remove("ENV").env("HOME", dir);
        shell.env_remove("CODEX_HOME").env_remove("PROMPT_COMMAND");
        // SAFETY: setsid(2) is safe between fork and exec. An interactive shell would take the
        // terminal the tests run in.
        unsafe {
            shell.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut shell = shell
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut keys = shell.stdin.take().unwrap();
        let mut out = shell.stdout.take().unwrap();
        writeln!(keys, "{startup}").unwrap();
        let screen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let shown = screen.clone();
        std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = out.read(&mut buf) {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                shown.lock().unwrap().push_str(&text);
            }
            let _ = shell.wait();
        });
        let sock = dir.join("s");
        let _ = std::fs::remove_file(&sock);
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let call: serde_json::Value = serde_json::from_str(&line).unwrap();
                    let mut answer = serde_json::json!({ "id": call["id"], "result": {} });
                    if let Some(text) = call["params"]["text"].as_str() {
                        writeln!(keys, "{text}").unwrap();
                    }
                    if let Some(want) = call["params"]["match"]["value"].as_str() {
                        let until = std::time::Instant::now() + Duration::from_secs(2);
                        while !screen.lock().unwrap().contains(want) {
                            if std::time::Instant::now() > until {
                                answer = serde_json::json!({ "id": call["id"],
                                    "error": { "code": "timeout", "message": "timeout" } });
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    }
                    let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                }
            }
        });
        Mux::herdr(sock)
    }

    /// A checked codex in `dir`, and the folder of another one.
    fn checked(dir: &Path) -> (Checked, PathBuf) {
        let other = dir.join("other");
        std::fs::create_dir(&other).unwrap();
        crate::write_script(&other.join("codex"), "#!/bin/sh\n");
        let file = dir.join("found");
        std::os::unix::fs::symlink(other.join("codex"), &file).unwrap();
        let checked = Checked {
            word: "codex",
            file,
            bin: dir.join("a bin"),
            vars: &["CODEX_HOME", "HOME", "PATH"],
        };
        (checked, other)
    }

    /// Another program of the name on the `PATH` gives way to the checked one. A function, an
    /// alias or a `PATH` set anew at each prompt does not, and the refusal says what it is, with
    /// no text of an alias.
    #[tokio::test]
    async fn a_word_starts_the_checked_file_or_the_refusal_says_what_it_is() {
        let d = tempfile::tempdir().unwrap();
        let (it, other) = checked(d.path());
        let first = format!("PATH='{}':\"$PATH\"", other.display());
        let theirs = format!("but {}.", other.join("codex").display());
        let alias = "alias codex='OPENAI_API_KEY=made-up-key /opt/codex --made-up-key'";
        for (name, shell, flags) in shells() {
            let mut cases = vec![
                (first.clone(), None),
                ("codex() { :; }".into(), Some("but a function.")),
                (alias.into(), Some("but an alias.")),
            ];
            match name {
                "bash" => cases.push((
                    format!("PROMPT_COMMAND='{}'", first.replace('\'', "")),
                    Some(&theirs),
                )),
                "zsh" => cases.push((format!("precmd() {{ {first}; }}"), Some(&theirs))),
                _ => {}
            }
            for (startup, means) in cases {
                let mux = pane(d.path(), (&shell, flags), &startup);
                let done = it.first(&mux, "w:1", "cx-1").await;
                let left: Vec<_> = std::fs::read_dir(&it.bin).unwrap().flatten().collect();
                assert_eq!(left.len(), 1, "the link alone: {left:?}");
                let Some(means) = means else {
                    done.unwrap();
                    assert_eq!(std::fs::read_link(it.link()).unwrap(), it.file);
                    continue;
                };
                let why = format!("{:#}", done.unwrap_err());
                for said in [means, "start-up file", &*it.file.to_string_lossy()] {
                    assert!(why.contains(said), "{name} {startup}: {why}");
                }
                assert!(!why.contains("made-up"), "{why}");
            }
        }
    }

    /// What is told is what a program would get: exported values alone, as they are, and as they
    /// are after the shell's own work at a prompt.
    #[tokio::test]
    async fn the_shell_tells_what_a_program_gets() {
        let d = tempfile::tempdir().unwrap();
        let (it, _) = checked(d.path());
        let odd = "/a b'\"$x\n=/c\n";
        let odd_line = "export CODEX_HOME='/a b'\\''\"$x\n=/c\n'";
        for (name, shell, flags) in shells() {
            let mut cases = vec![
                ("unset CODEX_HOME", None),
                ("CODEX_HOME=/only/here", None),
                ("export CODEX_HOME=", Some("")),
                ("export CODEX_HOME='~/x'", Some("~/x")),
                (odd_line, Some(odd)),
            ];
            match name {
                "bash" => cases.push(("PROMPT_COMMAND='export CODEX_HOME=/late'", Some("/late"))),
                "zsh" => cases.push(("precmd() { export CODEX_HOME=/late; }", Some("/late"))),
                _ => {}
            }
            for (startup, want) in cases {
                let mux = pane(d.path(), (&shell, flags), startup);
                let told = it.first(&mux, "w:1", "cx-1").await;
                let told = told.unwrap_or_else(|e| panic!("{name} {startup}: {e:#}"));
                assert_eq!(told["CODEX_HOME"].as_deref(), want, "{name} {startup}");
                assert_eq!(told["HOME"].as_deref(), d.path().to_str(), "{name}");
                let path = told["PATH"].as_deref().unwrap();
                assert!(path.starts_with(&*it.bin.to_string_lossy()), "{path}");
                // Told again before another try: the same, by a new answer.
                assert_eq!(it.told(&mux, "w:1", "cx-1").await.unwrap(), told);
            }
        }
    }

    #[test]
    fn a_broken_or_an_old_answer_is_none() {
        let vars = ["A", "B"];
        let whole = "M/x/codex\nM=/h\nMM";
        let (means, told) = read_told(whole, &vars, "M").unwrap();
        assert_eq!(means, "/x/codex");
        assert_eq!((told["A"].as_deref(), &told["B"]), (Some("/h"), &None));
        for broken in [
            "",
            "M/x/codex\nM=/h\nM",
            "M/x/codex\nM=/hMM",
            "M/x/codex\nM/h\nMM",
            "xM/x\nMMM",
        ] {
            assert!(read_told(broken, &vars, "M").is_none(), "{broken:?}");
        }
        assert!(read_told(whole, &vars, "N").is_none());
    }

    /// #2481: macOS asks this program by its full path for the shell's own pid; Linux asks
    /// `nice`, as before.
    #[test]
    fn the_lower_check_is_this_program_by_its_full_path_on_a_mac_only() {
        let said = lower_check(Some("/opt/a b/agent-fleet".into()));
        if cfg!(target_os = "macos") {
            assert_eq!(said, "'/opt/a b/agent-fleet' lower-check $$");
            assert_eq!(lower_check(None), "'' lower-check $$");
        } else {
            assert_eq!(said, crate::platform::FACTS.lower_check);
        }
    }
}
