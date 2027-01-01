//! The machine's own config dir: `agent-fleet init` writes `fleet.toml` and `brief.md` from the
//! templates in `docs/`, and `agent-fleet repo add|ls|rm` edit the `[repos]` table of that
//! `fleet.toml`: which checkout serves each connected repository on this machine.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::fleet_config::{
    MuxKind, coordinator_config, coordinator_model, coordinator_rules, registered, repos_of,
};
use crate::program::start::{At, Coordinator, Fit, Guard, coordinates, coordinator_args};
use crate::program::{self, Offer, Program};
use anyhow::{Context, Result, bail};

/// Grok Build installs itself as `cursor-agent` too, so that name is no proof of Cursor's CLI.
/// The first line of `--version` when it is proof of Grok; `None` when the program says anything
/// else or cannot be asked.
fn grok_line(said: &[u8]) -> Option<String> {
    let line = String::from_utf8_lossy(said)
        .lines()
        .next()?
        .trim()
        .to_string();
    line.starts_with("grok ").then_some(line)
}

fn version_of(program: &Path) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    c.arg("--version")
        .stdin(std::process::Stdio::null())
        .env("GROK_DISABLE_AUTOUPDATER", "1");
    c
}

/// `path`'s `name`, the one a shell would start.
pub(crate) fn on(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// A program the fleet needs that this machine lacks, or a `gh` that cannot do its work: its
/// name, and the line a person reads (what is wrong and what fixes it).
pub type Missing = (&'static str, String);

/// How long `gh auth status`, which asks GitHub, may take.
const GH_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// What `init` and `doctor` report as missing: `git`, `gh` and its sign-in, the multiplexer of
/// `mux` and `lsof` (#1882). It only reads: nothing is installed or signed in. `mux` is `None`
/// when `fleet.toml` names none that can be read.
pub fn missing(path: &std::ffi::OsStr, mux: Option<MuxKind>) -> Vec<Missing> {
    let (gh, lsof) = (crate::forge::program(), crate::scan::lsof_path());
    missing_within(path, mux, &gh, lsof, GH_LIMIT)
}

/// The multiplexer's program and where to get it.
fn mux_program(mux: MuxKind) -> Option<(&'static str, &'static str)> {
    match mux {
        MuxKind::Herdr => Some(("herdr", "https://herdr.dev")),
        MuxKind::Tmux => Some(("tmux", "https://github.com/tmux/tmux/wiki/Installing")),
        MuxKind::Orca => Some((crate::mux::ORCA_BIN, "https://orca.dev")),
        // A server it is told the address of: no program here.
        MuxKind::T3Code => None,
    }
}

/// The programs [`missing`] looks for, by the names it reports them under.
pub fn needed(mux: Option<MuxKind>) -> Vec<&'static str> {
    let mux = mux.and_then(mux_program).map(|(program, _)| program);
    ["git", "gh"]
        .into_iter()
        .chain(mux)
        .chain(["lsof"])
        .collect()
}

/// `gh` and `lsof` are names looked for on `path`, or absolute paths taken as they are.
fn missing_within(
    path: &std::ffi::OsStr,
    mux: Option<MuxKind>,
    gh: &str,
    lsof: &str,
    limit: std::time::Duration,
) -> Vec<Missing> {
    let mut out = Vec::new();
    let mut say = |program, line: String| out.push((program, line));
    let absent = |program: &str, page: &str| format!("`{program}` is not installed: {page}");
    if on(path, "git").is_none() {
        say("git", absent("git", "https://git-scm.com/downloads"));
    }
    match on(path, gh) {
        None => say("gh", absent("gh", "https://cli.github.com")),
        Some(gh) => {
            if let Some(line) = crate::forge::sign_in(&gh, limit) {
                say("gh", line);
            }
        }
    }
    if let Some((program, page)) = mux.and_then(mux_program)
        && on(path, program).is_none()
    {
        say(program, absent(program, page));
    }
    if on(path, lsof).is_none() {
        say("lsof", absent("lsof", "https://github.com/lsof-org/lsof"));
    }
    out
}

/// Why `path`'s `cursor-agent` cannot be started as Cursor's CLI: it is proven to be Grok.
pub(crate) async fn cursor_is_grok(path: &std::ffi::OsStr) -> Option<String> {
    let program = on(path, crate::kill::CURSOR)?;
    let out = ask_version(&program).await.ok()?;
    grok_line(&out.stdout).map(|v| refuse_grok(&program, &v))
}

async fn ask_version(program: &Path) -> Result<std::process::Output> {
    let c = tokio::process::Command::from(version_of(program));
    crate::kill::limited(c, std::time::Duration::from_secs(20)).await
}

/// `path`'s `grok`, only when its `--version` proves it is Grok Build: other programs install
/// themselves under that name.
pub(crate) async fn grok_build(path: &std::ffi::OsStr) -> Result<PathBuf> {
    let program = on(path, crate::kill::GROK).context(
        "grok is not on PATH: install Grok Build with `curl -fsSL https://x.ai/cli/install.sh | bash`",
    )?;
    let out = ask_version(&program)
        .await
        .with_context(|| format!("ask {} for its version", program.display()))?;
    if grok_line(&out.stdout).is_none() {
        let said = String::from_utf8_lossy(&out.stdout);
        bail!(
            "{} is not Grok Build: its `--version` says `{}`, not `grok …`. It is the first \
             `grok` on the host's PATH: put Grok Build's before it",
            program.display(),
            said.lines().next().unwrap_or_default().trim()
        );
    }
    Ok(program)
}

/// [`ask_version`] for a command a person runs and waits for, within `limit`. `None`: no answer.
fn version_line_now(program: &Path, limit: std::time::Duration) -> Option<String> {
    let out = crate::kill::limited_sync(version_of(program), limit).ok()?;
    grok_line(&out.stdout)
}

const VERSION_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// `path`'s `grok` and its `--version` line. The line is `None` for another program of that
/// name, and for one that does not answer.
pub(crate) fn grok_here(path: &std::ffi::OsStr) -> Option<(PathBuf, Option<String>)> {
    grok_here_within(path, VERSION_LIMIT)
}

fn grok_here_within(
    path: &std::ffi::OsStr,
    limit: std::time::Duration,
) -> Option<(PathBuf, Option<String>)> {
    let program = on(path, crate::kill::GROK)?;
    let line = version_line_now(&program, limit);
    Some((program, line))
}

/// [`cursor_is_grok`] for a command a person runs and waits for.
pub(crate) fn cursor_is_grok_now(path: &std::ffi::OsStr) -> Option<String> {
    let program = on(path, crate::kill::CURSOR)?;
    version_line_now(&program, VERSION_LIMIT).map(|v| refuse_grok(&program, &v))
}

fn refuse_grok(program: &Path, version: &str) -> String {
    format!(
        "{} is Grok Build (`{version}`), not Cursor's CLI, and the fleet cannot drive it as \
         cursor: use another profile or program, or put Cursor's own CLI first on PATH as \
         `cursor-agent`",
        program.display()
    )
}

/// The executable of a kind: its own name, but for Cursor's.
fn executable(kind: &str) -> &str {
    Program::of(kind).map_or(kind, |p| p.process)
}

/// The reference config is the template: what init writes is what the docs explain.
const FLEET: &str = include_str!("../docs/fleet.example.toml");
pub(crate) use crate::shipped::{BRIEF, COORDINATOR};

/// The kinds whose program is an executable on `PATH`.
pub fn kinds_on_path() -> Vec<&'static str> {
    kinds_in(&std::env::var_os("PATH").unwrap_or_default())
}

fn kinds_in(path: &std::ffi::OsStr) -> Vec<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    let grok = cursor_is_grok_now(path);
    if let Some(why) = &grok {
        eprintln!("agent-fleet: no cursor profile: {why}");
    }
    let not_build = grok_here(path).filter(|(_, line)| line.is_none());
    if let Some((program, _)) = &not_build {
        eprintln!(
            "agent-fleet: no grok profile: {} does not answer as Grok Build",
            program.display()
        );
    }
    crate::program::offered()
        .into_iter()
        .filter(|k| *k != "cursor" || grok.is_none())
        .filter(|k| *k != crate::kill::GROK || not_build.is_none())
        .filter(|k| {
            std::env::split_paths(path).any(|d| {
                std::fs::metadata(d.join(executable(k)))
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            })
        })
        .collect()
}

/// The value of a bare `key = "…"` line, parsed as TOML so a string is a string.
fn string_value(line: &str, key: &str) -> Option<String> {
    toml::from_str::<toml::Table>(line)
        .ok()?
        .get(key)?
        .as_str()
        .map(str::to_string)
}

/// The source cut into blocks: contiguous non-blank lines, each block closed by its blank line.
/// The template's profiles and rules are written one per block, so a dropped block takes its
/// comments along.
fn blocks(src: &str) -> Vec<Vec<&str>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    for line in src.lines() {
        cur.push(line);
        if line.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The reference routing reduced to the agent programs in `found`: a profile whose kind is not
/// there is dropped with its block, and every mention of it — a profile's `fallback`, a rule's
/// `profile` — resolves down the fallback chain to the first program that is there. A mention
/// with no installed substitute drops its rule; a fallback line with none is removed. If the
/// whole default chain is missing, use a standalone profile (omp, else cursor, else grok). None found: ship
/// verbatim.
pub fn fleet_toml(found: &[&str]) -> String {
    // Pass 1: the profiles' kinds and the fallback chain, from the template's live blocks.
    let mut kind_of: BTreeMap<String, String> = BTreeMap::new();
    let mut fallback_of: BTreeMap<String, String> = BTreeMap::new();
    for block in blocks(FLEET) {
        let Some(name) = block[0]
            .strip_prefix("[profiles.")
            .and_then(|r| r.strip_suffix(']'))
        else {
            continue;
        };
        for line in &block {
            if let Some(k) = string_value(line, "kind") {
                kind_of.insert(name.to_string(), k);
            }
            if let Some(f) = string_value(line, "fallback") {
                fallback_of.insert(name.to_string(), f);
            }
        }
    }
    let kept = |name: &str| {
        found.is_empty()
            || kind_of
                .get(name)
                .is_some_and(|k| found.contains(&k.as_str()))
    };
    // The first installed profile in the chain starting at `name` (`name` itself when kept).
    let resolve = |name: &str| -> Option<String> {
        let mut at = name.to_string();
        let mut seen = BTreeSet::new();
        loop {
            if !kind_of.contains_key(&at) || !seen.insert(at.clone()) {
                return None;
            }
            if kept(&at) {
                return Some(at);
            }
            at = fallback_of.get(&at)?.clone();
        }
    };
    // Pass 2: drop or rewrite, block by block.
    let mut out = String::with_capacity(FLEET.len());
    for block in blocks(FLEET) {
        if let Some(name) = block[0]
            .strip_prefix("[profiles.")
            .and_then(|r| r.strip_suffix(']'))
        {
            if !kept(name) {
                continue;
            }
            for line in &block {
                if line.starts_with("fallback = ")
                    && let Some(target) = string_value(line, "fallback")
                    && !kept(&target)
                {
                    // The chain link is gone: shorten to the first substitute that is there.
                    if let Some(r) = resolve(&target) {
                        out.push_str(&format!("fallback = \"{r}\"\n"));
                    }
                    continue;
                }
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        if block[0] == "[[rules]]" {
            let parsed = block
                .iter()
                .position(|l| l.starts_with("profile = "))
                .and_then(|i| {
                    let value = toml::from_str::<toml::Table>(block[i])
                        .ok()
                        .and_then(|t| t.get("profile").cloned());
                    match value {
                        Some(toml::Value::String(s)) => Some((i, vec![s], false)),
                        Some(toml::Value::Array(a)) => Some((
                            i,
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect(),
                            true,
                        )),
                        _ => None,
                    }
                });
            let Some((i, names, listed)) = parsed else {
                // A rule this does not understand ships as written.
                for line in &block {
                    out.push_str(line);
                    out.push('\n');
                }
                continue;
            };
            let line = block[i];
            let mut resolved: Vec<String> = Vec::new();
            for n in &names {
                if let Some(r) = resolve(n)
                    && !resolved.contains(&r)
                {
                    resolved.push(r);
                }
            }
            if resolved.is_empty() {
                // Keep these (omp and cursor) out of the fallback chain, even when another program
                // runs out of quota. Only replace the default rule when its whole chain is absent:
                // its profile line goes, its stale chain comments too, other keys stay.
                let alone = program::all().iter().filter(|p| p.offered == Offer::Alone);
                let standalone = alone.map(|p| p.kind).find(|p| kept(p));
                if let Some(standalone) = standalone
                    && !block.iter().any(|l| l.starts_with("match = "))
                {
                    for line in &block {
                        if line.starts_with("profile = ") || line.starts_with('#') {
                            continue;
                        }
                        out.push_str(line);
                        out.push('\n');
                    }
                    out.push_str(&format!("profile = \"{standalone}\"\n"));
                }
                continue;
            }
            for line in &block[..i] {
                out.push_str(line);
                out.push('\n');
            }
            let unchanged = resolved == names;
            if unchanged {
                out.push_str(line);
            } else if listed {
                out.push_str(&format!(
                    "profile = [{}]",
                    resolved
                        .iter()
                        .map(|r| format!("\"{r}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            } else {
                out.push_str(&format!("profile = \"{}\"", resolved[0]));
            }
            out.push('\n');
            for line in &block[i + 1..] {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        for line in &block {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The block to paste into a `fleet.toml` kept from before, when a program found here has no
/// profile in it. Only for Grok Build, which `init` did not write until now.
pub fn missing_grok_block(dir: &Path, found: &[&str]) -> Option<String> {
    let has =
        |line: &str| string_value(line.trim(), "kind").is_some_and(|k| k == crate::kill::GROK);
    let there = std::fs::read_to_string(dir.join("fleet.toml")).ok()?;
    if !found.contains(&crate::kill::GROK) || there.lines().any(has) {
        return None;
    }
    let block = blocks(FLEET)
        .into_iter()
        .find(|b| b[0] == "[profiles.grok]")?;
    Some(block.join("\n").trim_end().to_string())
}

/// The `[classes]` of a new `fleet.toml`, `text` (#2823): Claude Code's three models, and beside
/// the medium one whatever else the default rule gives implementer work to. None where the file
/// lacks one of the three. Nothing until `on`: an older binary refuses the table
/// (`writers::WRITERS_ON`).
fn classes_toml(text: &str, on: bool) -> String {
    let Ok(cfg) = toml::from_str::<toml::Table>(text) else {
        return String::new();
    };
    let has = |p: &str| cfg.get("profiles").and_then(|t| t.get(p)).is_some();
    let (strong, medium, cheap) = ("opus", "sonnet", "haiku");
    if !on || ![strong, medium, cheap].iter().all(|p| has(p)) {
        return String::new();
    }
    let rules = cfg.get("rules").and_then(|r| r.as_array());
    let plain = (rules.into_iter().flatten())
        .find(|r| r.get("match").is_none() && r.get("repos").is_none());
    let beside = (plain.and_then(|r| r.get("profile")?.as_array()))
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .filter(|p| ![strong, medium, cheap].contains(p));
    let medium: Vec<String> = std::iter::once(medium)
        .chain(beside)
        .map(|p| format!("\"{p}\""))
        .collect();
    format!(
        "\n# A model by role: see above.\n[classes]\nstrong = [\"{strong}\"]\nmedium = [{}]\ncheap = [\"{cheap}\"]\n",
        medium.join(", ")
    )
}

/// Writes `fleet.toml`, `brief.md`, `coordinator.md` and `rules.md` into `dir`, each only if it
/// does not exist yet.
/// Returns each file and whether it was written.
pub fn init(dir: &Path, found: &[&str]) -> Result<Vec<(PathBuf, bool)>> {
    std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let mut out = Vec::new();
    for (name, body) in [
        ("fleet.toml", {
            let text = fleet_toml(found);
            let classes = classes_toml(&text, crate::writers::WRITERS_ON);
            text + &classes
        }),
        ("brief.md", BRIEF.to_string()),
        ("coordinator.md", COORDINATOR.to_string()),
        (crate::roles::RULES, crate::roles::RULES_START.to_string()),
    ] {
        let p = dir.join(name);
        let wrote = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
        {
            Ok(mut f) => {
                f.write_all(body.as_bytes())
                    .with_context(|| format!("write {}", p.display()))?;
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e).with_context(|| format!("create {}", p.display())),
        };
        out.push((p, wrote));
    }
    Ok(out)
}

/// `prompt` with the machine's rules file after it, when one is set.
pub fn with_rules(dir: &Path, prompt: String) -> Result<String> {
    Ok(match coordinator_rules(dir)? {
        Some(r) => format!("{prompt}\n\n{r}"),
        None => prompt,
    })
}

/// The machine's `[doctor]` heavy limits, the built-in ones for what it leaves unset.
pub fn heavy_limits(dir: &Path) -> Result<crate::doctor::HeavyLimits> {
    let c = crate::fleet_config::doctor_config(dir)?;
    let d = crate::doctor::HeavyLimits::default();
    Ok(crate::doctor::HeavyLimits {
        rss_kb: c
            .heavy_rss_gb
            .map_or(d.rss_kb, |g| (g * 1024.0 * 1024.0) as u64),
        cpu_pct: c.heavy_cpu_pct.unwrap_or(d.cpu_pct),
        swap_used: c.swap_used_gb.map(crate::fleet_config::disk_floor_bytes),
        quiet_tells: crate::fleet_config::tells_quiet(Some(dir)),
    })
}

/// The one key of a `key = value` line, if it is one.
pub(crate) fn key_of(line: &str) -> Option<String> {
    let t: toml::Table = toml::from_str(line).ok()?;
    let mut keys = t.into_iter().map(|(k, _)| k);
    keys.next().filter(|_| keys.next().is_none())
}

pub(crate) fn is_header(line: &str, name: Option<&str>) -> bool {
    let t = line.split('#').next().unwrap_or_default().trim();
    match name {
        Some(n) => t == format!("[{n}]"),
        None => t.starts_with('['),
    }
}

/// `src` with `slug` set to `dir` in its `[repos]` table, or removed when `dir` is `None`.
/// Every other line, comments included, is kept as it is; the result is re-read and must say
/// exactly that, or nothing is changed.
pub fn set_repo(src: &str, slug: &str, dir: Option<&Path>) -> Result<String> {
    let mut want = repos_of(src)?;
    let entry = match dir {
        Some(d) => {
            let s = d
                .to_str()
                .with_context(|| format!("{} is not valid UTF-8", d.display()))?;
            want.insert(slug.to_string(), d.to_path_buf());
            Some(format!(
                "{} = {}",
                toml::Value::String(slug.into()),
                toml::Value::String(s.into())
            ))
        }
        None => {
            want.remove(slug);
            None
        }
    };
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    match lines.iter().position(|l| is_header(l, Some("repos"))) {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let keys: Vec<(usize, String)> = (h + 1..end)
                .filter_map(|i| key_of(&lines[i]).map(|k| (i, k)))
                .collect();
            match (keys.iter().find(|(_, k)| k == slug), entry) {
                (Some(&(i, _)), Some(e)) => lines[i] = e,
                (Some(&(i, _)), None) => {
                    lines.remove(i);
                }
                // A new entry goes after the table's last key, before any comment that leads
                // into the next table.
                (None, Some(e)) => lines.insert(keys.last().map_or(h, |(i, _)| *i) + 1, e),
                (None, None) => {}
            }
        }
        None => {
            if let Some(e) = entry {
                lines.extend(["".into(), "[repos]".into(), e]);
            }
        }
    }
    let mut out = lines.join("\n");
    if src.ends_with('\n') || src.is_empty() {
        out.push('\n');
    }
    if repos_of(&out).ok().as_ref() != Some(&want) {
        bail!("cannot edit [repos] in place; edit it by hand");
    }
    Ok(out)
}

/// `owner/repo`: two non-empty parts.
fn check_slug(slug: &str) -> Result<()> {
    match slug.split_once('/') {
        Some((o, r)) if !o.is_empty() && !r.is_empty() && !r.contains('/') => Ok(()),
        _ => bail!("{slug:?} is not owner/repo"),
    }
}

fn has_origin(dir: &Path) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .is_ok_and(|out| out.status.success())
}

/// The toplevel of the git checkout holding `dir`.
pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

fn read_machine(cfg_dir: &Path) -> Result<(PathBuf, String)> {
    let p = cfg_dir.join("fleet.toml");
    match std::fs::read_to_string(&p) {
        Ok(s) => Ok((p, s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("no {}: run `agent-fleet init` first", p.display())
        }
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

/// Write through a temp file and a rename: a reader never sees half a file.
fn replace(p: &Path, body: &str) -> Result<()> {
    let tmp = p.with_extension("toml.tmp");
    std::fs::write(&tmp, body).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, p).with_context(|| format!("replace {}", p.display()))
}

/// The machine's fleet.toml with `edit` over it, written only when that changes it.
pub(crate) fn edit_machine(cfg_dir: &Path, edit: impl Fn(&str) -> Result<String>) -> Result<()> {
    let (p, src) = read_machine(cfg_dir)?;
    let new = edit(&src).with_context(|| p.display().to_string())?;
    if new == src {
        return Ok(());
    }
    replace(&p, &new)
}

/// Whether `checkout` has an `origin` of no forge the fleet knows and no `[forge."<slug>"]` says
/// yet what it is: only then is there something to ask (#2141).
pub fn unknown_forge(cfg_dir: &Path, slug: &str, checkout: &Path) -> bool {
    toplevel(checkout)
        .is_some_and(|top| has_origin(&top) && crate::fleet_config::slug_of(&top).is_none())
        && crate::fleet_config::forge_kinds(cfg_dir)
            .is_ok_and(|k| !k.keys().any(|name| name.eq_ignore_ascii_case(slug)))
}

/// `src` with `[forge."<slug>"]` saying there is none.
fn with_no_forge(src: &str, slug: &str) -> Result<String> {
    let name = toml::Value::String(slug.into());
    let new = format!("{}\n\n[forge.{name}]\nkind = \"none\"\n", src.trim_end());
    toml::from_str::<toml::Table>(&new)
        .with_context(|| format!("write `kind = \"none\"` for {slug} under [forge] by hand"))?;
    Ok(new)
}

/// `slug`'s entry of a server, if there is one.
pub fn server_entry(
    cfg_dir: &Path,
    slug: &str,
) -> Result<Option<crate::fleet_config::ForgeServer>> {
    for kind in ["onedev", "gitlab"] {
        let entries = crate::fleet_config::forge_entries(cfg_dir, kind)?;
        let found = entries
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(slug));
        if let Some((_, entry)) = found {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Whether a merge wants a job by name: an empty list says no more than none.
fn names_jobs(entry: &crate::fleet_config::ForgeServer) -> bool {
    entry.required_jobs.as_ref().is_some_and(|j| !j.is_empty())
}

/// `src` with `required_jobs` in `slug`'s `[forge]` table, which names none: its line is new, or
/// an empty list on one line is filled.
fn with_jobs(src: &str, slug: &str, jobs: &[String]) -> Result<String> {
    let named = |line: &str| {
        toml::from_str::<toml::Table>(line).is_ok_and(|t| {
            t.get("forge")
                .and_then(|f| f.as_table())
                .is_some_and(|f| f.keys().any(|k| k.eq_ignore_ascii_case(slug)))
        })
    };
    let by_hand = || format!("add required_jobs to {slug}'s entry under [forge] by hand");
    let mut lines: Vec<String> = src.lines().map(str::to_string).collect();
    let header = lines
        .iter()
        .position(|l| is_header(l, None) && named(l.trim()))
        .with_context(by_hand)?;
    let jobs: Vec<String> = jobs
        .iter()
        .map(|j| toml::Value::String(j.clone()).to_string())
        .collect();
    let jobs = jobs.join(", ");
    let end = (header + 1..lines.len()).find(|i| is_header(&lines[*i], None));
    let table = header + 1..end.unwrap_or(lines.len());
    let empty = |line: &str| {
        let t = toml::from_str::<toml::Table>(line).ok()?;
        let none = t.get("required_jobs")?.as_array()?.is_empty();
        none.then_some((line.find('[')?, line.find(']')?))
    };
    match table.clone().find_map(|i| Some((i, empty(&lines[i])?))) {
        Some((i, (open, close))) => lines[i].replace_range(open + 1..close, &jobs),
        None => lines.insert(header + 1, format!("required_jobs = [{jobs}]")),
    }
    let new = format!("{}\n", lines.join("\n").trim_end());
    toml::from_str::<toml::Table>(&new).with_context(by_hand)?;
    Ok(new)
}

/// Refuses when the entry `slug` has says something else than `server`.
fn same_entry(cfg_dir: &Path, slug: &str, server: &OnServer) -> Result<()> {
    let same = server_entry(cfg_dir, slug)?.is_some_and(|e| {
        e.kind == server.kind
            && e.url.as_deref() == Some(server.url.as_str())
            && (server.required_jobs.is_empty()
                || !names_jobs(&e)
                || e.required_jobs.as_ref() == Some(&server.required_jobs))
    });
    if !same {
        bail!(
            "[forge.\"{slug}\"] of {} says something else, and it is not written over: edit its kind, url and required_jobs there",
            cfg_dir.join("fleet.toml").display()
        );
    }
    Ok(())
}

/// `src` with `[forge."<slug>"]` naming `server`, the token's file under `cfg_dir`, whose folder
/// is made for this user alone.
fn with_server(cfg_dir: &Path, src: &str, slug: &str, server: &OnServer) -> Result<String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let file = std::path::absolute(crate::forge::connect::token_file(cfg_dir, &server.url)?)?;
    let folder = file.parent().context("a token file with no folder")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .with_context(|| format!("make {}", folder.display()))?;
    let text = |s: &str| toml::Value::String(s.into()).to_string();
    let at = file
        .to_str()
        .context("the config folder is not valid UTF-8")?;
    let mut new = format!(
        "{}\n\n[forge.{}]\nkind = {}\nurl = {}\ntoken_file = {}\n",
        src.trim_end(),
        text(slug),
        text(&server.kind),
        text(&server.url),
        text(at),
    );
    if !server.required_jobs.is_empty() {
        let jobs: Vec<String> = server.required_jobs.iter().map(|j| text(j)).collect();
        new.push_str(&format!("required_jobs = [{}]\n", jobs.join(", ")));
    }
    toml::from_str::<toml::Table>(&new)
        .with_context(|| format!("write {slug}'s entry under [forge] by hand"))?;
    Ok(new)
}

/// `src` without `slug`'s `[forge]` table: its header and the keys under it. Comments stay.
fn without_forge(src: &str, slug: &str) -> Result<String> {
    let named = |line: &str| {
        let Ok(t) = toml::from_str::<toml::Table>(line) else {
            return false;
        };
        t.get("forge")
            .and_then(|f| f.as_table())
            .is_some_and(|f| f.keys().any(|k| k.eq_ignore_ascii_case(slug)))
    };
    let mut lines: Vec<&str> = src.lines().collect();
    if let Some(h) = lines
        .iter()
        .position(|l| is_header(l, None) && named(l.trim()))
    {
        let end = (h + 1..lines.len())
            .find(|&i| is_header(lines[i], None))
            .unwrap_or(lines.len());
        let under = lines.split_off(end);
        let table = lines.split_off(h);
        lines.extend(table.into_iter().skip(1).filter(|l| key_of(l).is_none()));
        lines.extend(under);
    }
    let new = format!("{}\n", lines.join("\n").trim_end());
    // Written inline or as dotted keys, it cannot be edited by lines: refused, never mangled.
    let left: toml::Table = toml::from_str(&new)?;
    if left
        .get("forge")
        .and_then(|f| f.as_table())
        .is_some_and(|f| f.keys().any(|k| k.eq_ignore_ascii_case(slug)))
    {
        bail!("remove {slug}'s entry under [forge] by hand first");
    }
    Ok(new)
}

#[cfg(test)]
pub(crate) fn add(
    cfg_dir: &Path,
    slug: &str,
    dir: &Path,
    no_forge: bool,
) -> Result<(PathBuf, bool)> {
    add_on(cfg_dir, slug, dir, no_forge, None)
}

/// A server of one's own that a repository is on, as `repo add` was told.
#[derive(PartialEq)]
pub struct OnServer {
    pub kind: String,
    pub url: String,
    pub required_jobs: Vec<String>,
}

/// Records `dir`'s checkout as `slug`'s. Refuses a directory outside a git checkout, and a
/// checkout whose `origin` is not `slug`: the host would make that repository's worktrees and
/// branches for `slug`'s issues. `no_forge` connects an `origin` of no known forge and writes
/// `[forge."<slug>"]` saying so. Returns the checkout and whether the file changed. `server` is
/// written as `slug`'s `[forge]` entry. An entry that is there is never written over: the same one
/// again is no change, but for `required_jobs` added to one that names none; another is refused.
pub fn add_on(
    cfg_dir: &Path,
    slug: &str,
    dir: &Path,
    no_forge: bool,
    server: Option<&OnServer>,
) -> Result<(PathBuf, bool)> {
    check_slug(slug)?;
    let Some(top) = toplevel(dir) else {
        bail!(
            "{} is not a git checkout: clone {slug} first, then `agent-fleet repo add {slug} <checkout>`",
            dir.display()
        );
    };
    // Where `[forge."<slug>"]` says it is not on GitHub, `slug` is a name the person chose: the
    // origin only has to be there, to fetch and push.
    let said = crate::fleet_config::forge_kinds(cfg_dir)?
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(slug));
    let elsewhere = said.as_ref().is_some_and(|(_, kind)| kind != "github");
    let mut mark = false;
    if let Some(server) = server {
        if let Some(o) = crate::fleet_config::slug_of(&top) {
            bail!(
                "{}'s origin is on GitHub ({o}): connect it without --forge",
                top.display()
            );
        }
        if !has_origin(&top) {
            bail!(
                "{} has no origin remote; spawn needs one to fetch and push",
                top.display()
            );
        }
        if said.is_some() {
            same_entry(cfg_dir, slug, server)?;
        }
    }
    match crate::fleet_config::slug_of(&top) {
        _ if server.is_some() => {}
        _ if elsewhere && has_origin(&top) => {}
        Some(o) if o.eq_ignore_ascii_case(slug) && !no_forge => {}
        Some(o) if o.eq_ignore_ascii_case(slug) => bail!(
            "{}'s origin is on GitHub: connect it without --no-forge",
            top.display()
        ),
        Some(o) => bail!(
            "{}'s origin is {o}, not {slug}: the host would make {o}'s worktrees and branches for {slug}'s issues",
            top.display()
        ),
        None if !has_origin(&top) => bail!(
            "{} has no GitHub origin remote; spawn needs one to fetch and push",
            top.display()
        ),
        None if no_forge && said.is_none() => mark = true,
        None => bail!(
            "{} has no GitHub origin remote. Say what holds it: `agent-fleet repo add {slug} <checkout> --forge gitlab|onedev --url https://<server>/<project>`, or `--no-forge` on `repo add` or `setup` for only git: no pull requests, issues or checks",
            top.display()
        ),
    }
    let (p, src) = read_machine(cfg_dir)?;
    install_coordinator(cfg_dir)?;
    let mut new = set_repo(&src, slug, Some(&top)).with_context(|| format!("{}", p.display()))?;
    if mark {
        new = with_no_forge(&new, slug).with_context(|| format!("{}", p.display()))?;
    }
    if let Some(server) = server {
        if said.is_none() {
            new = with_server(cfg_dir, &new, slug, server)
                .with_context(|| format!("{}", p.display()))?;
        } else if !server.required_jobs.is_empty()
            && server_entry(cfg_dir, slug)?.is_some_and(|e| !names_jobs(&e))
        {
            new = with_jobs(&new, slug, &server.required_jobs)
                .with_context(|| format!("{}", p.display()))?;
        }
    }
    if new == src {
        return Ok((top, false));
    }
    replace(&p, &new)?;
    Ok((top, true))
}

/// The session the machine's fleet.toml names.
pub(crate) fn named_session(cfg_dir: &Path) -> Option<String> {
    let table: toml::Table = toml::from_str(&read_machine(cfg_dir).ok()?.1).ok()?;
    let named = table.get("session")?.as_str()?;
    Some(named.to_string()).filter(|s| !s.is_empty())
}

/// Writes `session` into the machine's fleet.toml when it names none: a spawn from a tmux window
/// has no other way to know it, as herdr's panes do.
pub(crate) fn name_session(cfg_dir: &Path, session: &str) -> Result<()> {
    if named_session(cfg_dir).is_some() {
        return Ok(());
    }
    let (p, src) = read_machine(cfg_dir)?;
    let line = toml::Value::String(session.into());
    replace(&p, &format!("session = {line}\n{src}"))
}

/// The card rule (#1538), as `agents/coordinator.md` and `docs/brief.example.md` state it.
const CARD_RULE: &str = "\
A question to the operator is a card in the same turn: raise it with `agent-fleet ask`; the
chat repeats it and says that it is on the board. Small, follow-up and repeated questions count. So
do approvals to merge, close or deploy, unless the repository's rules say who does it and on what
proof: that is a standing yes, so act and report. Prices, secrets, promises, new public texts and
destructive schema changes stay cards. A repeated question whose card is still open needs no second
card: name the card id. An answer in chat closes the card in the same turn:
`agent-fleet ask withdraw <ask-id> --reason \"<why>\"`. Some approvals count for a program only when
the operator types them in one agent's own window (sending mail, signing in): the card then says,
from the first time, in which window to answer and gives the sentence to paste.";

/// `text` with the card rule after it, unless it states it already. A machine's `coordinator.md`
/// and a repository's brief are never rewritten, so one written before the rule gets it here.
pub fn with_card_rule(mut text: String) -> String {
    let flat = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    if !flat(&text).contains("A question to the operator is a card in the same turn") {
        text = format!("{}\n\n{CARD_RULE}\n", text.trim_end());
    }
    text
}

/// Writes the machine's `coordinator.md` unless one is there (a config older than the file).
fn install_coordinator(cfg_dir: &Path) -> Result<()> {
    let p = cfg_dir.join("coordinator.md");
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
    {
        Ok(mut f) => f
            .write_all(COORDINATOR.as_bytes())
            .with_context(|| format!("write {}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e).with_context(|| format!("create {}", p.display())),
    }
}

/// Where a connected repository keeps rules that extend the generic coordinator, in reading
/// order; only the files that exist.
pub fn project_rules(checkout: &Path) -> Vec<PathBuf> {
    [".agent-fleet/coordinator.md", "AGENTS.md"]
        .iter()
        .map(|r| checkout.join(r))
        .filter(|p| p.is_file())
        .collect()
}

/// The one coordinator prompt for this machine's hub: the generic agent (the machine's own
/// `coordinator.md` when it has one), then each connected repository with the project rules to
/// read for it. Paths, not contents: the coordinator reads them fresh each time.
pub fn coordinator_prompt(cfg_dir: &Path) -> Result<String> {
    let path = cfg_dir.join("coordinator.md");
    let mut out = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => COORDINATOR.to_string(),
        Err(e) => return Err(e).context("read coordinator.md"),
    };
    out = with_card_rule(crate::shipped::in_force(&path, out));
    if let Some(theirs) = crate::roles::operators(cfg_dir)? {
        out = format!("{}\n\n{theirs}", out.trim_end());
    }
    out.push_str("\n\n## Connected repositories\n\n");
    let repos = registered(cfg_dir)?;
    if repos.is_empty() {
        out.push_str("There are no connected repositories yet (`agent-fleet init`, then `agent-fleet repo add`).\n");
    }
    for (slug, co) in repos {
        let slug = match crate::forge::to_ask(&slug) {
            crate::forge::Forge::None => {
                format!("{slug} [no forge: merge exactly the sha a worker reports, with git]")
            }
            _ => slug,
        };
        let rules = project_rules(&co);
        if rules.is_empty() {
            out.push_str(&format!("- {slug} ({}): no project rules\n", co.display()));
            continue;
        }
        out.push_str(&format!("- {slug} ({}): read first\n", co.display()));
        for r in rules {
            out.push_str(&format!("  - {}\n", r.display()));
        }
    }
    Ok(out)
}

/// The first message a started coordinator gets: what to do before the tick loop.
pub const COORDINATOR_OPENING: &str = "Run `agent-fleet role me root-coordinator`, then `agent-fleet repo ls`, then start your first tick.";

/// The coordinator's system prompt, as a file in the config dir: herdr cannot type a multi-line
/// argument into a shell (#402), so the prompt goes by path.
pub const PROMPT_FILE: &str = "coordinator-prompt.md";

/// Writes `prompt` to `file` in `cfg_dir`, readable by its owner only.
pub fn write_prompt(cfg_dir: &Path, file: &str, prompt: &str) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let p = cfg_dir.join(file);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&p)
        .with_context(|| format!("write {}", p.display()))?;
    // `mode` applies only to a new file.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod 600 {}", p.display()))?;
    f.write_all(prompt.as_bytes())
        .with_context(|| format!("write {}", p.display()))?;
    Ok(p)
}

/// Linux refuses one argv element at MAX_ARG_STRLEN (128 KiB): a prompt over it fails at
/// exec with E2BIG, so refuse it here with a reason.
const ARG_STRLEN_MAX: usize = 128 * 1024;

/// How `program` is told of a prompt it cannot take as an argument.
fn read_first(file: &Path) -> String {
    format!(
        "Your standing instructions are in the file `{}`: read it whole now and follow it, and read \
         it again after each compaction of your context.",
        file.display()
    )
}

/// Start a coordinator with the layered prompt and the same first assignment on any program that
/// may be one (`start::coordinates`). `folder` is where it will work.
pub fn coordinator_argv(
    program: &str,
    cfg_dir: &Path,
    prompt: String,
    pane: Option<(&str, &str)>,
    folder: &Path,
) -> Result<Vec<String>> {
    if let Fit::Refused(why) = coordinates(program, true) {
        bail!("{why}");
    }
    let p = Program::of(program).context("a program that coordinates is known")?;
    let file = |prompt| write_prompt(cfg_dir, PROMPT_FILE, &with_rules(cfg_dir, prompt)?);
    let (args, by_path) = match p.start.coordinator {
        Coordinator::PromptFile => {
            return Ok(claude_argv(
                &file(prompt)?,
                pane,
                COORDINATOR_OPENING,
                coordinator_model(cfg_dir)?.as_deref(),
                &lean_args(cfg_dir)?,
            ));
        }
        Coordinator::Args(args) => (args, pane.is_some()),
        Coordinator::ByPath(args) => (args, true),
    };
    if !by_path && prompt.len() >= ARG_STRLEN_MAX {
        bail!(
            "coordinator {program}: the prompt is {} bytes; one argument may not exceed 128 KiB",
            prompt.len()
        );
    }
    let mut argv = match pane {
        Some((pane, name)) => herdr_start(program, pane, name),
        None => vec![executable(program).to_string()],
    };
    if let Guard::OnStart(Some(guard)) = p.start.guard {
        argv.extend(guard(&At {
            tree: &folder.to_string_lossy(),
            real: crate::scan::real(&folder.to_string_lossy()),
            home: None,
            level: Some(crate::event::Level::RootCoordinator),
            scratch: None,
            args: &[],
            given: true,
        })?);
    }
    let prompt = match by_path {
        true => read_first(&file(prompt)?),
        false => prompt,
    };
    let filled = coordinator_args(args, &prompt, COORDINATOR_OPENING);
    // herdr types the command into a shell, and refuses an argument of more than one line.
    argv.extend(filled.into_iter().map(|a| {
        match pane {
            Some(_) => a
                .split('\n')
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            None => a,
        }
    }));
    Ok(argv)
}

/// herdr's start of a program of `kind` in `pane`, up to the program's own arguments.
fn herdr_start(kind: &str, pane: &str, name: &str) -> Vec<String> {
    [
        "herdr", "agent", "start", name, "--kind", kind, "--pane", pane, "--",
    ]
    .map(String::from)
    .into()
}

/// The root's lean flags (#1162): the spawned agents' own (`lean::root_args`), with the
/// settings and MCP files in `<cfg_dir>/lean`.
pub fn lean_args(cfg_dir: &Path) -> Result<Vec<String>> {
    let c = coordinator_config(cfg_dir)?;
    let received = crate::files::received_for(cfg_dir);
    let keep = crate::lean::Keep {
        received: received.as_deref(),
        mcp: &c.mcp,
        connectors: c.connectors,
        checkout: None,
    };
    crate::lean::root_args(&cfg_dir.join("lean"), &keep).context("lean start")
}

/// The program a rotation starts the fresh coordinator on.
pub(crate) const ROTATES_TO: &str = "claude";

/// Claude takes the prompt by file, including for a rotation. In a pane, herdr types the
/// command into a shell, so `opening` must be one line.
pub fn claude_argv(
    prompt_file: &Path,
    pane: Option<(&str, &str)>,
    opening: &str,
    model: Option<&str>,
    lean: &[String],
) -> Vec<String> {
    let file = prompt_file.to_string_lossy();
    // The session's display name (#466): every Claude coordinator session is `coordinator`.
    let mut args: Vec<String> = [
        "--name",
        "coordinator",
        "--append-system-prompt-file",
        &file,
    ]
    .map(String::from)
    .into();
    if let Some(m) = model {
        args.extend(["--model".into(), m.into()]);
    }
    args.extend(lean.iter().cloned());
    // `--mcp-config` is variadic in claude's CLI: without `--` the opening is read as a second
    // config path and the session dies at start (#1207).
    args.extend(["--".into(), opening.into()]);
    let mut argv: Vec<String> = match pane {
        Some((p, name)) => herdr_start(ROTATES_TO, p, name),
        None => vec![ROTATES_TO.into()],
    };
    argv.extend(args);
    argv
}

/// The brief a spawn at `level` gets: a root-coordinator's is the coordinator prompt over every
/// connected repository, anyone else's is the rendered `brief`.
pub fn brief_for(level: crate::event::Level, brief: String, cfg_dir: &Path) -> Result<String> {
    match level {
        crate::event::Level::RootCoordinator => coordinator_prompt(cfg_dir),
        _ => Ok(brief),
    }
}

/// Drops `slug` from `[repos]`; the checkout itself is left alone. Refuses when that would make
/// a valid fleet.toml invalid: a rule's `repos` may still name `slug` (#1347).
pub fn rm(cfg_dir: &Path, slug: &str) -> Result<()> {
    let (p, src) = read_machine(cfg_dir)?;
    if !repos_of(&src)
        .with_context(|| format!("{}", p.display()))?
        .contains_key(slug)
    {
        bail!("{slug} is not connected (agent-fleet repo ls)");
    }
    let new = set_repo(&src, slug, None)
        .and_then(|new| without_forge(&new, slug))
        .with_context(|| format!("{}", p.display()))?;
    if crate::fleet_config::FleetConfig::parse(&src).is_ok() {
        crate::fleet_config::FleetConfig::parse(&new)
            .with_context(|| format!("{slug} stays connected; fix {} first", p.display()))?;
    }
    replace(&p, &new)
}

/// Words that mark a skill as one that drives terminals and other agents' panes, as herdr does.
const TERMINAL_WORDS: [&str; 3] = ["herdr", "tmux", "cmux"];

/// Each agent program's user-level skills dir: `$CLAUDE_CONFIG_DIR` or `~/.claude`, and
/// `$CODEX_HOME` or `~/.codex`, each with `/skills`.
pub fn user_skill_dirs() -> Vec<(&'static str, PathBuf)> {
    skill_dirs_from(|v| std::env::var_os(v))
}

fn skill_dirs_from(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<(&'static str, PathBuf)> {
    let home = env("HOME").map(PathBuf::from);
    let dir = |var: &str, dot: &str| {
        env(var)
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(dot)))
    };
    program::all()
        .iter()
        .filter_map(|p| p.start.home.map(|h| (p.kind, h)))
        .filter_map(|(k, (var, dot))| Some((k, dir(var, dot)?.join("skills"))))
        .collect()
}

/// A checkout's project-level skills dirs.
pub fn project_skill_dirs(checkout: &Path) -> Vec<(&'static str, PathBuf)> {
    program::all()
        .iter()
        .filter_map(|p| p.start.home.map(|(_, dot)| (p.kind, dot)))
        .map(|(k, dot)| (k, checkout.join(dot).join("skills")))
        .collect()
}

/// The `<dir>/<skill>/SKILL.md` files that name a terminal multiplexer: (program, file, word).
/// A dir that cannot be read has none.
pub fn terminal_skills(
    dirs: &[(&'static str, PathBuf)],
) -> Vec<(&'static str, PathBuf, &'static str)> {
    let mut out = Vec::new();
    for (kind, dir) in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path().join("SKILL.md"))
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for f in files {
            let Ok(text) = std::fs::read_to_string(&f) else {
                continue;
            };
            if let Some(w) = TERMINAL_WORDS
                .into_iter()
                .find(|w| crate::cmdline::has_word(&text, w))
            {
                out.push((*kind, f, w));
            }
        }
    }
    out
}

/// What `init` and `repo add` print about such skills: nothing when there are none.
pub fn skills_report(found: &[(&'static str, PathBuf, &'static str)]) -> String {
    if found.is_empty() {
        return String::new();
    }
    let mut out = String::from("\nSkills that drive terminals and other agents' panes:\n");
    for (kind, f, w) in found {
        out += &format!("  {kind:<7}{} ({w})\n", f.display());
    }
    out += "In a fleet, agents message each other with `agent-fleet tell` and start agents with \
            `agent-fleet spawn`. Check that these skills do not tell an agent to type into another \
            agent's pane or start agents by hand instead.\n";
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_config::*;

    /// A `PATH` of stand-ins for everything `missing` looks for, and the lines it then says.
    fn lines_with(gh: &str, without: &str, mux: MuxKind, limit_ms: u64) -> Vec<String> {
        let d = tempfile::tempdir().unwrap();
        for name in ["git", "gh", "herdr", "tmux", crate::mux::ORCA_BIN, "lsof"] {
            if name != without {
                let body = if name == "gh" { gh } else { "exit 0" };
                crate::write_script(&d.path().join(name), &format!("#!/bin/sh\n{body}\n"));
            }
        }
        let limit = std::time::Duration::from_millis(limit_ms);
        missing_within(d.path().as_os_str(), Some(mux), "gh", "lsof", limit)
            .into_iter()
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn nothing_is_missing_when_every_program_is_there_and_gh_is_signed_in() {
        for mux in [
            MuxKind::Herdr,
            MuxKind::Tmux,
            MuxKind::Orca,
            MuxKind::T3Code,
        ] {
            assert_eq!(lines_with("exit 0", "", mux, 20_000), Vec::<String>::new());
        }
    }

    #[test]
    fn each_absent_program_is_one_line_with_its_page() {
        for (absent, mux) in [
            ("git", MuxKind::Herdr),
            ("gh", MuxKind::Herdr),
            ("herdr", MuxKind::Herdr),
            ("tmux", MuxKind::Tmux),
            (crate::mux::ORCA_BIN, MuxKind::Orca),
            ("lsof", MuxKind::Herdr),
        ] {
            let got = lines_with("exit 0", absent, mux, 20_000);
            assert_eq!(got.len(), 1, "{absent}: {got:?}");
            let start = format!("`{absent}` is not installed: https://");
            assert!(got[0].starts_with(&start), "{got:?}");
        }
        // Only the multiplexer the machine names is looked for.
        assert!(lines_with("exit 0", "tmux", MuxKind::Herdr, 20_000).is_empty());
    }

    #[test]
    fn gh_is_not_signed_in_only_on_proof_and_its_output_is_not_repeated() {
        let out = ["`gh` is not signed in: run `gh auth login`"];
        let unchecked = ["could not check that `gh` is signed in: run `gh auth status`"];
        let says = |gh: &str| lines_with(gh, "", MuxKind::Herdr, 20_000);
        let none = "echo 'You are not logged into any GitHub hosts.' >&2; exit 1";
        assert_eq!(says(none), out);
        let refused = "echo 'account someone: 401 Bad credentials'; exit 1";
        assert_eq!(says(refused), out);
        let offline = "echo 'account someone: token is invalid: connection refused'; exit 1";
        assert_eq!(says(offline), unchecked);
        let second = "echo 'Logged in to h account a'; echo 'Bad credentials'; exit 1";
        assert_eq!(says(second), unchecked);
        let hangs = lines_with("sleep 600", "", MuxKind::Herdr, 200);
        assert_eq!(hangs, unchecked);
    }

    #[test]
    fn mux_is_herdr_unless_the_machine_file_says_orca_or_tmux() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::Herdr, "no file");
        let f = d.path().join("fleet.toml");
        std::fs::write(&f, "[repos]\n\"o/r\" = \"/x\"\n").unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::Herdr, "no key");
        std::fs::write(&f, "mux = \"orca\"\n[repos]\n").unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::Orca);
        std::fs::write(&f, "mux = \"tmux\"\n").unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::Tmux);
        std::fs::write(&f, "mux = \"t3code\"\n[t3code]\nurl = \"http://127.0.0.1:3773\"\ntoken_file = \"/t\"\nproject = \"p\"\n").unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::T3Code);
        let c = t3code_config(d.path()).unwrap().unwrap();
        assert_eq!(
            (c.url.as_str(), c.project.as_str()),
            ("http://127.0.0.1:3773", "p")
        );
        std::fs::write(&f, "mux = \"t3code\"\n[t3code]\nurl = \"u\"\n").unwrap();
        assert!(
            t3code_config(d.path()).is_err(),
            "a [t3code] with no token_file or project"
        );
        std::fs::write(&f, "mux = \"orca\"\n").unwrap();
        assert!(t3code_config(d.path()).unwrap().is_none());
        std::fs::write(&f, "mux = \"orca\"\n[sweep]\nno_such_key = 1\n").unwrap();
        assert_eq!(
            mux_kind(d.path()).unwrap(),
            MuxKind::Orca,
            "only mux is read: another table's mistake is its own reader's"
        );
        // A file that does not parse at all says nothing of `mux`: herdr, as before `mux`
        // existed, and the file's other readers report it.
        std::fs::write(&f, "mux = \"orca\"\n[repos\n").unwrap();
        assert_eq!(mux_kind(d.path()).unwrap(), MuxKind::Herdr, "broken file");
        std::fs::write(&f, "mux = \"screen\"\n").unwrap();
        assert!(
            mux_kind(d.path()).is_err(),
            "an unknown multiplexer is refused"
        );
    }

    #[test]
    fn lock_notify_reads_the_locks_that_set_it() {
        let d = tempfile::tempdir().unwrap();
        assert!(lock_notify(d.path()).unwrap().is_empty());
        std::fs::write(
            d.path().join("fleet.toml"),
            "[[locks]]\nname = \"mac-sim\"\nnotify = [\"build-slot\", \"repo:o/r\"]\n[[locks]]\nname = \"quiet\"\n",
        )
        .unwrap();
        let n = lock_notify(d.path()).unwrap();
        assert_eq!(n.len(), 1);
        assert_eq!(n["mac-sim"], ["build-slot", "repo:o/r"]);
    }

    #[test]
    fn the_coordinator_starts_on_the_model_the_machine_names() {
        let dir = tempfile::tempdir().unwrap();
        // Unset: claude's own default model, whatever the operator's settings say.
        assert_eq!(coordinator_model(dir.path()).unwrap(), None);
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 400000\nmodel = \"opus\"\n",
        )
        .unwrap();
        let model = coordinator_model(dir.path()).unwrap();
        assert_eq!(model.as_deref(), Some("opus"));
        let f = Path::new("/cfg/coordinator-prompt.md");
        let a = claude_argv(f, Some(("p1", "c")), "GO", model.as_deref(), &[]);
        assert_eq!(a[a.len() - 4..], ["--model", "opus", "--", "GO"]);
        let a = claude_argv(f, None, "GO", None, &[]);
        assert!(!a.iter().any(|x| x == "--model"), "{a:?}");
    }

    #[test]
    fn doctor_temp_min_defaults_and_reads_the_machine_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            temp_min_bytes(dir.path()).unwrap(),
            crate::tempscan::TEMP_MIN
        );
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[doctor]\ntemp_min_mb = 50\n",
        )
        .unwrap();
        assert_eq!(temp_min_bytes(dir.path()).unwrap(), 50 << 20);
    }

    #[test]
    fn the_machine_leads_are_read_from_a_file_with_no_profiles() {
        let dir = tempfile::tempdir().unwrap();
        assert!(leads(dir.path()).unwrap().is_empty());
        let f = dir.path().join("fleet.toml");
        std::fs::write(&f, "[doctor]\nheavy_cpu_pct = 300\n").unwrap();
        assert!(leads(dir.path()).unwrap().is_empty());
        let lead = "[leads.\"o/r\"]\nname = \"lead-x\"\nprofile = \"claude\"\nhost = \"h\"\n";
        std::fs::write(&f, format!("{lead}brief = \"~/b.md\"\n")).unwrap();
        assert_eq!(leads(dir.path()).unwrap()["o/r"].name, "lead-x");
        std::fs::write(&f, lead).unwrap();
        assert!(leads(dir.path()).is_err(), "no brief");
    }

    #[test]
    fn doctor_heavy_limits_default_and_read_from_the_machine_file() {
        let dir = tempfile::tempdir().unwrap();
        let d = crate::doctor::HeavyLimits::default();
        assert_eq!(heavy_limits(dir.path()).unwrap(), d);
        let w = |t: &str| std::fs::write(dir.path().join("fleet.toml"), t).unwrap();
        w("[doctor]\nheavy_rss_gb = 2\n");
        let l = heavy_limits(dir.path()).unwrap();
        assert_eq!((l.rss_kb, l.cpu_pct), (2 * 1024 * 1024, d.cpu_pct));
        w("[doctor]\nheavy_cpu_pct = 300\n");
        assert_eq!(heavy_limits(dir.path()).unwrap().cpu_pct, 300);
        assert_eq!(heavy_limits(dir.path()).unwrap().swap_used, None);
        w("[doctor]\nswap_used_gb = 2\n");
        assert_eq!(
            heavy_limits(dir.path()).unwrap().swap_used,
            Some(2_000_000_000)
        );
        w("[doctor]\nswap_used_gb = -1\n");
        assert!(heavy_limits(dir.path()).is_err());
        for bad in ["heavy_rss_gb = 0", "heavy_rss_gb = -1", "heavy_cpu_pct = 0"] {
            w(&format!("[doctor]\n{bad}\n"));
            assert!(heavy_limits(dir.path()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_rotation_threshold_defaults_unless_the_machine_sets_it() {
        let dir = tempfile::tempdir().unwrap();
        let default = Some(DEFAULT_ROTATE_AT_TOKENS);
        assert_eq!(coordinator_rotate_at_tokens(dir.path()).unwrap(), default);
        std::fs::write(dir.path().join("fleet.toml"), "").unwrap();
        assert_eq!(coordinator_rotate_at_tokens(dir.path()).unwrap(), default);
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 400000\n",
        )
        .unwrap();
        assert_eq!(
            coordinator_rotate_at_tokens(dir.path()).unwrap(),
            Some(400_000)
        );
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        assert_eq!(
            coordinator_rotate_at_tokens(dir.path()).unwrap(),
            Some(150_000)
        );
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 0\n",
        )
        .unwrap();
        assert!(
            coordinator_rotate_at_tokens(dir.path())
                .unwrap_err()
                .to_string()
                .contains("coordinator.rotate_at_tokens")
        );
        for bad in ["\"\"", "\"  \"", "\"opus\\nx\""] {
            std::fs::write(
                dir.path().join("fleet.toml"),
                format!("[coordinator]\nmodel = {bad}\n"),
            )
            .unwrap();
            assert!(coordinator_model(dir.path()).is_err(), "{bad}");
        }
    }

    /// #761: `[hub] open_asks` is off unless the machine's file turns it on, and the file stays a
    /// valid fleet config for `spawn`.
    #[test]
    fn the_hub_opens_asks_only_when_the_machine_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!hub_config(dir.path()).unwrap().open_asks);
        let src = "brief = \"brief.md\"\n[hub]\nopen_asks = true\n";
        std::fs::write(dir.path().join("fleet.toml"), src).unwrap();
        assert!(hub_config(dir.path()).unwrap().open_asks);
        toml::from_str::<crate::fleet_config::FleetConfig>(src).unwrap();
        assert!(!hub_config(dir.path()).unwrap().pane_message_field);
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[hub]\npane_message_field = true\n",
        )
        .unwrap();
        assert!(hub_config(dir.path()).unwrap().pane_message_field);
        std::fs::write(dir.path().join("fleet.toml"), "[hub]\nopen = true\n").unwrap();
        assert!(hub_config(dir.path()).is_err(), "an unknown key is refused");
    }

    /// `[heavy]` in the machine's file is the queue's switch and its ceiling; the file stays a
    /// valid fleet config for `spawn`, and a bad ceiling is an error.
    #[test]
    fn the_machine_heavy_rule_parses_and_must_not_be_negative() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(heavy_config(dir.path()).unwrap(), None);
        let src = "brief = \"brief.md\"\n[heavy]\nmax_load_per_core = 4.0\n";
        std::fs::write(dir.path().join("fleet.toml"), src).unwrap();
        let rule = heavy_config(dir.path()).unwrap().unwrap();
        assert_eq!(rule.max_load_per_core, 4.0);
        // The memory floor is the machine report's, not a `[heavy]` setting.
        assert_eq!(
            rule.min_memory_free,
            crate::state::Limits::default().min_memory_free
        );
        toml::from_str::<crate::fleet_config::FleetConfig>(src).unwrap();
        // A bare `[heavy]` table takes the default ceiling — the queue's own, not the
        // spawn rule's.
        std::fs::write(dir.path().join("fleet.toml"), "[heavy]\n").unwrap();
        assert_eq!(
            heavy_config(dir.path()).unwrap().unwrap().max_load_per_core,
            crate::fleet_config::DEFAULT_HEAVY_LOAD_PER_CORE
        );
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[heavy]\nmax_load_per_core = -1.0\n",
        )
        .unwrap();
        assert!(
            heavy_config(dir.path())
                .unwrap_err()
                .to_string()
                .contains("heavy.max_load_per_core")
        );
        std::fs::write(dir.path().join("fleet.toml"), "[heavy]\nbogus = 1\n").unwrap();
        assert!(
            heavy_config(dir.path()).is_err(),
            "an unknown key is refused"
        );
    }

    #[test]
    fn the_machine_tell_digest_window_defaults_parses_and_must_be_positive() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            tell_digest_sec(dir.path()).unwrap(),
            DEFAULT_TELL_DIGEST_SEC
        );
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[tells]
digest_sec = 30
",
        )
        .unwrap();
        assert_eq!(tell_digest_sec(dir.path()).unwrap(), 30);
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[tells]
digest_sec = 0
",
        )
        .unwrap();
        assert!(
            tell_digest_sec(dir.path())
                .unwrap_err()
                .to_string()
                .contains("tells.digest_sec")
        );
    }

    #[test]
    fn the_machine_sweep_config_defaults_parses_and_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let d = sweep_config(dir.path()).unwrap();
        assert_eq!(d, SweepConfig::default());
        assert_eq!(d.max_age().unwrap().as_secs(), 2 * 86_400);
        assert_eq!(d.dead_tree_after().unwrap().as_secs(), 6 * 3_600);
        assert_eq!(d.every().unwrap().as_secs(), 3 * 3_600);
        let asked = d.asked();
        assert!(
            asked.short_on_disk(u64::MAX, u64::MAX),
            "an ask takes caches with room to spare"
        );
        assert_eq!(
            asked.max_age().unwrap(),
            d.max_age().unwrap(),
            "the age proof stands"
        );
        let put = |t: &str| std::fs::write(dir.path().join("fleet.toml"), t).unwrap();
        put(
            "[sweep]\ntarget_cache_free_gb = 30\ntarget_cache_max_age = \"12h\"\ntarget_cache_globs = [\"x-*\"]\n",
        );
        let c = sweep_config(dir.path()).unwrap();
        put("[sweep]\nevery = \"1h\"\n");
        assert_eq!(
            sweep_config(dir.path()).unwrap().every().unwrap().as_secs(),
            3_600
        );
        assert_eq!(c.target_cache_free_gb, 30.0);
        assert_eq!(c.max_age().unwrap().as_secs(), 12 * 3_600);
        assert!(c.short_on_disk(29_999_999_999, 1), "just under 30 GB");
        assert!(!c.short_on_disk(30_000_000_000, 1), "at the limit");
        assert!(!c.short_on_disk(0, 0), "no disk sample yet");
        for bad in [
            "target_cache_free_gb = -1",
            "target_cache_max_age = \"soon\"",
            "target_cache_max_age = \"2д\"",
            "target_cache_max_age = \"\"",
            "target_cache_max_age = \"d\"",
            "target_cache_max_age = \"0h\"",
            "target_cache_max_age = \"0d\"",
            "dead_tree_after = \"soon\"",
            "dead_tree_after = \"30m\"",
            "every = \"30m\"",
            "every = \"0h\"",
            "target_cache_globs = [\"*\"]",
            "target_cache_globs = [\"../x-*\"]",
            "detached_tree_globs = [\"*\"]",
            "detached_tree_globs = [\"a/b-*\"]",
        ] {
            put(&format!("[sweep]\n{bad}\n"));
            assert!(sweep_config(dir.path()).is_err(), "{bad}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A checkout whose origin is `url` (none when empty).
    fn checkout(url: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        git(d.path(), &["init", "-q"]);
        if !url.is_empty() {
            git(d.path(), &["remote", "add", "origin", url]);
        }
        d
    }

    fn top(d: &tempfile::TempDir) -> PathBuf {
        toplevel(d.path()).unwrap()
    }

    fn parsed(src: &str) -> crate::fleet_config::FleetConfig {
        crate::fleet_config::FleetConfig::parse(src).unwrap()
    }

    fn words(m: &[String]) -> Vec<&str> {
        m.iter().map(String::as_str).collect()
    }

    #[test]
    fn the_shipped_example_is_the_routing_a_production_fleet_settled_on() {
        // The template as shipped parses and validates: a default rule exists, no fallback cycle.
        let cfg = parsed(FLEET);
        // Nothing found on PATH: init writes the template verbatim.
        assert_eq!(fleet_toml(&[]), FLEET);
        for (p, kind) in [
            ("devin", "devin"),
            ("sonnet", "claude"),
            ("haiku", "claude"),
            ("codex", "codex"),
            ("agy", "agy"),
            ("omp", "omp"),
            ("cursor", "cursor"),
            ("grok", "grok"),
            ("opus", "claude"),
        ] {
            assert_eq!(cfg.profiles[p].kind, kind, "{p}");
        }
        // The chain devin → sonnet → haiku → codex → agy; agy ends it.
        for (p, f) in [
            ("devin", "sonnet"),
            ("sonnet", "haiku"),
            ("haiku", "codex"),
            ("codex", "agy"),
        ] {
            assert_eq!(cfg.profiles[p].fallback.as_deref(), Some(f), "{p}");
        }
        assert_eq!(cfg.profiles["agy"].fallback, None);
        assert_eq!(cfg.profiles["opus"].fallback, None);
        // Grok's own review stops what looks dangerous to it.
        assert_eq!(cfg.profiles["grok"].args, ["--permission-mode", "auto"]);
        // Caps seat the implementers, in chain order; opus stands uncapped.
        for (p, cap) in [
            ("devin", 5),
            ("sonnet", 3),
            ("haiku", 2),
            ("codex", 2),
            ("agy", 2),
        ] {
            assert_eq!(cfg.profiles[p].cap, Some(cap), "{p}");
        }
        assert_eq!(cfg.profiles["opus"].cap, None);
        // A public template pins no host, in profiles or rules.
        assert!(cfg.profiles.values().all(|p| p.host.is_none()));
        assert!(cfg.rules.iter().all(|r| r.host.is_empty()));

        let rules: Vec<(Vec<String>, Vec<String>)> = cfg
            .rules
            .iter()
            .map(|r| (r.keywords.clone().unwrap_or_default(), r.profile.clone()))
            .collect();
        // A label pins its program.
        for (label, p) in [
            ("label:agy", "agy"),
            ("label:codex", "codex"),
            ("label:sonnet", "sonnet"),
            ("label:haiku", "haiku"),
        ] {
            assert!(
                rules
                    .iter()
                    .any(|(m, ps)| words(m) == [label] && words(ps) == [p]),
                "{label} → {p}"
            );
        }
        // No shipped rule matches a bare word: keywords pin labels, because a bare word in a
        // title is not intent — "review" in "App Review rejected" is implementation work.
        for (m, _) in rules.iter().filter(|(m, _)| !m.is_empty()) {
            assert!(
                m.iter().all(|k| k.starts_with("label:")),
                "bare word in {m:?}"
            );
        }
        // label:design is implementation; the research, audit and review labels are opus's.
        let design = rules
            .iter()
            .position(|(m, _)| words(m) == ["label:design"])
            .unwrap();
        let opus = rules
            .iter()
            .position(|(_, ps)| words(ps) == ["opus"])
            .unwrap();
        assert_eq!(words(&rules[design].1), ["devin"]);
        assert_eq!(
            words(&rules[opus].0),
            ["label:research", "label:audit", "label:review"]
        );
        // The default rule, last: the least-loaded implementer with a seat and quota.
        let last = rules.last().unwrap();
        assert!(last.0.is_empty(), "the default rule has no match");
        assert_eq!(words(&last.1), ["devin", "sonnet", "haiku"]);
        assert_eq!(rules.iter().filter(|(m, _)| m.is_empty()).count(), 1);
    }

    /// #2823: the classes of a new file name only profiles it has, and nothing while off.
    #[test]
    fn the_classes_of_a_new_fleet_toml_load_with_it() {
        for found in [&[][..], &["claude"], &["claude", "devin", "codex"]] {
            let text = fleet_toml(found);
            assert_eq!(classes_toml(&text, false), "");
            let cfg = parsed(&(text.clone() + &classes_toml(&text, true)));
            assert_eq!(cfg.classes.len(), 3, "{found:?}");
            for names in cfg.classes.values() {
                for n in names {
                    assert!(cfg.profiles.contains_key(n), "{found:?} {n}");
                }
            }
        }
        assert_eq!(classes_toml(&fleet_toml(&["codex"]), true), "");
    }

    #[test]
    fn init_writes_a_valid_fleet_toml_for_every_set_of_programs_on_path() {
        let kinds = crate::program::offered();
        for mask in 0..(1usize << kinds.len()) {
            let found: Vec<&str> = kinds
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, k)| *k)
                .collect();
            let src = fleet_toml(&found);
            crate::fleet_config::FleetConfig::parse(&src)
                .unwrap_or_else(|e| panic!("{found:?}: {e}\n{src}"));
        }
    }

    #[test]
    fn a_missing_programs_mentions_resolve_down_the_fallback_chain() {
        // claude only: sonnet, haiku and opus stay; the chain ends at haiku, and work meant
        // for a missing program lands on the chain's first installed substitute.
        let cfg = parsed(&fleet_toml(&["claude"]));
        assert_eq!(
            cfg.profiles.keys().collect::<Vec<_>>(),
            ["haiku", "opus", "sonnet"]
        );
        assert_eq!(cfg.profiles["sonnet"].fallback.as_deref(), Some("haiku"));
        assert_eq!(cfg.profiles["haiku"].fallback, None, "codex is gone");
        let design = cfg
            .rules
            .iter()
            .find(|r| r.keywords.as_deref() == Some(&["label:design".into()][..]))
            .unwrap();
        assert_eq!(design.profile, ["sonnet"], "devin's chain substitute");
        assert_eq!(cfg.rules.last().unwrap().profile, ["sonnet", "haiku"]);
        assert!(
            !cfg.rules
                .iter()
                .any(|r| r.profile.iter().any(|p| p == "agy" || p == "codex")),
            "no mention of a program that is not there"
        );

        // devin + codex: devin's fallback chain shortens to codex, and codex ends it.
        let cfg = parsed(&fleet_toml(&["codex", "devin"]));
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["codex", "devin"]);
        assert_eq!(cfg.profiles["devin"].fallback.as_deref(), Some("codex"));
        assert_eq!(cfg.profiles["codex"].fallback, None);
        assert_eq!(cfg.rules.last().unwrap().profile, ["devin", "codex"]);

        // agy alone: everything resolves down to it.
        let cfg = parsed(&fleet_toml(&["agy"]));
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["agy"]);
        assert_eq!(cfg.rules.last().unwrap().profile, ["agy"]);
    }

    #[test]
    fn cursor_is_the_default_only_when_no_chain_program_is_there() {
        for found in [
            vec!["cursor"],
            vec!["omp", "cursor"],
            vec!["claude", "cursor"],
        ] {
            let cfg = parsed(&fleet_toml(&found));
            let default = &cfg.rules.last().unwrap().profile;
            match found[0] {
                "cursor" => assert_eq!(default, &["cursor"]),
                "omp" => assert_eq!(default, &["omp"]),
                _ => assert!(!default.iter().any(|p| p == "cursor"), "{default:?}"),
            }
            assert_eq!(cfg.profiles["cursor"].fallback, None);
        }
    }

    #[test]
    fn a_dropped_profile_takes_its_comments_along() {
        assert!(!fleet_toml(&["claude"]).contains("trust this folder"));
        assert!(fleet_toml(&["agy"]).contains("trust this folder"));
    }

    #[test]
    fn init_writes_the_routing_reduced_to_the_found_kinds_and_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("agent-fleet");
        let wrote = init(&dir, &["codex", "devin"]).unwrap();
        assert!(wrote.iter().all(|(_, w)| *w), "{wrote:?}");
        let src = std::fs::read_to_string(dir.join("fleet.toml")).unwrap();
        let cfg = crate::fleet_config::FleetConfig::parse(&src).unwrap();
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["codex", "devin"]);
        assert_eq!(cfg.rules.last().unwrap().profile, ["devin", "codex"]);
        assert!(cfg.repos.is_empty());
        assert!(
            src.contains("#   handoff_min "),
            "the comments explain every key"
        );
        let brief = std::fs::read_to_string(dir.join("brief.md")).unwrap();
        assert!(brief.contains("@@TASK@@"));

        std::fs::write(dir.join("fleet.toml"), "mine").unwrap();
        std::fs::remove_file(dir.join("brief.md")).unwrap();
        let again = init(&dir, &["claude"]).unwrap();
        assert_eq!(
            again.iter().map(|(_, w)| *w).collect::<Vec<_>>(),
            [false, true, false, false]
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("fleet.toml")).unwrap(),
            "mine"
        );
    }

    /// #1750: the shipped texts send an implementer's question to its lead, and have a lead or
    /// the coordinator write "bring it to me" into what it hands on.
    #[test]
    fn the_shipped_texts_send_an_agents_question_to_its_lead() {
        let flat = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat(BRIEF).contains("`agent-fleet ask @@TASK@@ \"<question>\"`"));
        for text in [COORDINATOR, BRIEF] {
            assert!(flat(text).contains("`agent-fleet ask answer <id> \"<text>\"`"));
        }
        for text in [COORDINATOR, BRIEF] {
            assert!(flat(text).contains("says \"bring it to me\", never \"ask the operator\""));
        }
    }

    /// #1538: the coordinator's file, the brief and `init`'s copies of them state the card rule in
    /// the same words, and a text written before it gets it once.
    #[test]
    fn every_brief_of_a_lead_states_the_card_rule_once() {
        let flat = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
        for text in [COORDINATOR, BRIEF] {
            assert!(flat(text).contains(&flat(CARD_RULE)));
            assert_eq!(with_card_rule(text.into()), text);
        }
        let old = with_card_rule("my own brief\n".into());
        assert_eq!(old, format!("my own brief\n\n{CARD_RULE}\n"));
        assert_eq!(with_card_rule(old.clone()), old);
    }

    #[test]
    fn init_writes_the_generic_coordinator_and_it_names_no_project() {
        let d = tempfile::tempdir().unwrap();
        init(d.path(), &["claude"]).unwrap();
        let c = std::fs::read_to_string(d.path().join("coordinator.md")).unwrap();
        assert!(c.starts_with("---\nname: coordinator\n"), "agent format");
        assert!(c.contains("agent-fleet merge"));
        for private in ["/users/", "/home/", "http://", "https://"] {
            assert!(
                !c.to_lowercase().contains(private),
                "{private} in a public file"
            );
        }
    }

    #[test]
    fn coordinator_prompt_layers_each_repos_own_rules_and_a_bare_repo_still_works() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &["claude"]).unwrap();
        let (a, b) = (
            checkout("git@github.com:o/a.git"),
            checkout("git@github.com:o/b.git"),
        );
        std::fs::create_dir_all(a.path().join(".agent-fleet")).unwrap();
        std::fs::write(a.path().join(".agent-fleet/coordinator.md"), "A rules").unwrap();
        std::fs::write(a.path().join("AGENTS.md"), "A agents").unwrap();
        add(cfg.path(), "o/a", a.path(), false).unwrap();
        add(cfg.path(), "o/b", b.path(), false).unwrap();

        let out = coordinator_prompt(cfg.path()).unwrap();
        assert!(
            out.contains("name: coordinator"),
            "the generic agent comes first"
        );
        let (ta, tb) = (top(&a), top(&b));
        let rules = ta.join(".agent-fleet/coordinator.md");
        assert!(out.contains("o/a"), "{out}");
        assert!(out.contains(&rules.display().to_string()), "{out}");
        assert!(out.contains(&ta.join("AGENTS.md").display().to_string()));
        // o/b has no project rules: listed, nothing invented.
        assert!(out.contains("o/b"));
        assert!(!out.contains(&tb.join("AGENTS.md").display().to_string()));
        assert!(out.contains("no project rules"));
        // The rules extend the generic text, never replace it.
        assert!(out.find("name: coordinator").unwrap() < out.find("o/a").unwrap());
    }

    #[test]
    fn coordinator_prompt_with_no_repos_is_the_generic_agent_and_prefers_the_machines_copy() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &["claude"]).unwrap();
        let none = coordinator_prompt(cfg.path()).unwrap();
        assert!(none.contains("name: coordinator") && none.contains("no connected repositor"));
        std::fs::write(cfg.path().join("coordinator.md"), "my own coordinator").unwrap();
        assert!(
            coordinator_prompt(cfg.path())
                .unwrap()
                .starts_with("my own coordinator")
        );
    }

    #[test]
    fn project_rules_are_the_files_that_exist_in_reading_order() {
        let d = tempfile::tempdir().unwrap();
        assert!(project_rules(d.path()).is_empty());
        std::fs::write(d.path().join("AGENTS.md"), "a").unwrap();
        assert_eq!(project_rules(d.path()), [d.path().join("AGENTS.md")]);
        std::fs::create_dir(d.path().join(".agent-fleet")).unwrap();
        std::fs::write(d.path().join(".agent-fleet/coordinator.md"), "c").unwrap();
        std::fs::create_dir_all(d.path().join("docs")).unwrap();
        std::fs::write(d.path().join("docs/coordinator.md"), "x").unwrap();
        assert_eq!(
            project_rules(d.path()),
            [
                d.path().join(".agent-fleet/coordinator.md"),
                d.path().join("AGENTS.md")
            ],
            "project layout beyond the convention is not read"
        );
    }

    fn machine(d: &Path, toml: &str) {
        std::fs::write(d.join("fleet.toml"), toml).unwrap();
    }

    #[test]
    fn the_roots_keep_keys_default_to_the_lean_start() {
        let d = tempfile::tempdir().unwrap();
        let c = CoordinatorConfig::default();
        assert!(c.mcp.is_empty() && !c.connectors && c.rules.is_none());
        let a = coordinator_argv("claude", d.path(), "P".into(), None, d.path()).unwrap();
        assert!(a.contains(&"--strict-mcp-config".to_string()));
        assert_eq!(
            std::fs::read_to_string(d.path().join(PROMPT_FILE)).unwrap(),
            "P"
        );
    }

    #[test]
    fn coordinator_connectors_leaves_the_strict_flag_off_for_the_root() {
        let d = tempfile::tempdir().unwrap();
        machine(d.path(), "[coordinator]\nconnectors = true\n");
        let a = lean_args(d.path()).unwrap();
        assert!(!a.contains(&"--strict-mcp-config".to_string()), "{a:?}");
        assert!(a.contains(&"--mcp-config".to_string()));
    }

    #[test]
    fn coordinator_mcp_names_an_unknown_server_in_the_error() {
        let d = tempfile::tempdir().unwrap();
        machine(d.path(), "[coordinator]\nmcp = [\"no-such-server\"]\n");
        let e = lean_args(d.path()).unwrap_err();
        assert!(format!("{e:#}").contains("no-such-server"), "{e:#}");
        let e = coordinator_argv("claude", d.path(), "P".into(), None, d.path()).unwrap_err();
        assert!(format!("{e:#}").contains("no-such-server"), "{e:#}");
    }

    #[test]
    fn coordinator_rules_are_appended_to_the_prompt_and_a_missing_file_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        machine(d.path(), "[coordinator]\nrules = \"root-rules.md\"\n");
        let e = coordinator_argv("claude", d.path(), "P".into(), None, d.path()).unwrap_err();
        assert!(format!("{e:#}").contains("root-rules.md"), "{e:#}");
        std::fs::write(d.path().join("root-rules.md"), "RULES").unwrap();
        coordinator_argv("claude", d.path(), "P".into(), None, d.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join(PROMPT_FILE)).unwrap(),
            "P\n\nRULES"
        );
        // A rotation's prompt takes the same text.
        assert_eq!(with_rules(d.path(), "Q".into()).unwrap(), "Q\n\nRULES");
        for bad in ["", "..", "a/b"] {
            let c = CoordinatorConfig {
                rules: Some(bad.into()),
                ..Default::default()
            };
            assert!(c.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn install_coordinator_creates_once_and_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        install_coordinator(d.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("coordinator.md")).unwrap(),
            COORDINATOR
        );
        std::fs::write(d.path().join("coordinator.md"), "mine").unwrap();
        install_coordinator(d.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("coordinator.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn the_root_claude_starts_lean_with_the_fleet_hooks() {
        let d = tempfile::tempdir().unwrap();
        for a in [
            coordinator_argv("claude", d.path(), "P".into(), None, d.path()).unwrap(),
            // A rotation builds its argv from the same lean flags.
            claude_argv(
                Path::new("/p.md"),
                Some(("p1", "coordinator")),
                "GO",
                None,
                &lean_args(d.path()).unwrap(),
            ),
        ] {
            let at = |f: &str| {
                a.iter()
                    .position(|x| x == f)
                    .unwrap_or_else(|| panic!("{f}: {a:?}"))
            };
            assert_eq!(a[at("--setting-sources") + 1], "project,local");
            assert!(a.contains(&"--strict-mcp-config".to_string()));
            assert!(a.contains(&"--no-chrome".to_string()));
            let settings = &a[at("--settings") + 1];
            assert!(settings.ends_with("lean/fleet-settings.json"), "{settings}");
            let v: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(settings).unwrap()).unwrap();
            assert!(v["hooks"]["Stop"].is_array() && v["statusLine"].is_object());
            let mcp = &a[at("--mcp-config") + 1];
            assert_eq!(
                std::fs::read_to_string(mcp).unwrap(),
                r#"{"mcpServers":{}}"#
            );
            // The opening stays last, after `--`: `--mcp-config` is variadic and would take it
            // as another path (#1207).
            let n = a.len();
            assert_eq!(a[n - 2], "--", "{a:?}");
            assert!(at("--mcp-config") + 1 < n - 2, "{a:?}");
        }
    }

    #[test]
    fn claude_takes_the_prompt_by_file_and_in_a_pane_through_herdr() {
        let f = Path::new("/cfg/coordinator-prompt.md");
        let a = claude_argv(f, None, COORDINATOR_OPENING, None, &[]);
        // Every coordinator session is named `coordinator` (#466): /resume and the app list it so.
        let file = [
            "--name",
            "coordinator",
            "--append-system-prompt-file",
            "/cfg/coordinator-prompt.md",
        ];
        assert_eq!(a[0], "claude");
        assert_eq!(a[1..5], file);
        assert_eq!(a[5], "--");
        assert_eq!(a[6], COORDINATOR_OPENING);
        let a = claude_argv(f, Some(("p1", "coordinator")), "GO", None, &[]);
        let head = [
            "herdr",
            "agent",
            "start",
            "coordinator",
            "--kind",
            "claude",
            "--pane",
            "p1",
            "--",
        ];
        assert_eq!(a[..9], head);
        assert_eq!(a[9..13], file);
        assert_eq!(a[13..], ["--", "GO"]);
        // herdr 0.9.5 refuses an agent argument with a newline (#402); tried live, it takes
        // quotes, backticks, `;` and spaces. No argument may carry one.
        for opening in [COORDINATOR_OPENING, crate::rotate::ROTATED_OPENING] {
            let a = claude_argv(f, Some(("p1", "c")), opening, None, &[]);
            assert!(a.iter().all(|x| !x.contains('\n')), "{a:?}");
        }
    }

    #[test]
    fn omp_takes_the_prompt_as_one_argument_and_writes_no_file() {
        let d = tempfile::tempdir().unwrap();
        let a = coordinator_argv("omp", d.path(), "PROMPT".into(), None, d.path()).unwrap();
        assert_eq!(
            a,
            [
                "omp",
                "--append-system-prompt",
                "PROMPT",
                COORDINATOR_OPENING
            ]
        );
        assert!(!d.path().join(PROMPT_FILE).exists());
        // Linux caps one argv element at 128 KiB: a huge prompt is refused before exec.
        let huge = "x".repeat(128 * 1024);
        let err = coordinator_argv("omp", d.path(), huge, None, d.path()).unwrap_err();
        assert!(err.to_string().contains("128 KiB"), "{err}");
    }

    #[test]
    fn cursor_takes_the_rules_as_its_first_message() {
        let d = tempfile::tempdir().unwrap();
        let a = coordinator_argv("cursor", d.path(), "PROMPT".into(), None, d.path()).unwrap();
        assert_eq!(
            a,
            ["cursor-agent", &format!("PROMPT\n\n{COORDINATOR_OPENING}")]
        );
        assert!(!d.path().join(PROMPT_FILE).exists());
    }

    /// The live coordinator runs on this: the general start leaves claude's as it was, word for
    /// word.
    #[test]
    fn claudes_start_is_what_it_was() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(PROMPT_FILE).display().to_string();
        let own = [
            "--name",
            "coordinator",
            "--append-system-prompt-file",
            &file,
        ];
        let words = |w: &[&str]| w.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let pane = "herdr agent start coordinator --kind claude --pane p1 --";
        let pane: Vec<&str> = pane.split(' ').collect();
        for (at, head) in [
            (None, &["claude"][..]),
            (Some(("p1", "coordinator")), &pane),
        ] {
            let got = coordinator_argv("claude", d.path(), "P".into(), at, d.path()).unwrap();
            let want = [
                words(head),
                words(&own),
                lean_args(d.path()).unwrap(),
                words(&["--", COORDINATOR_OPENING]),
            ];
            assert_eq!(got, want.concat());
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "P");
    }

    /// The prompt by its file's name, one opening line, and the guard with the start.
    #[test]
    fn codex_reads_its_prompt_from_the_file_and_starts_with_the_guard() {
        let d = tempfile::tempdir().unwrap();
        machine(d.path(), "[coordinator]\nrules = \"r.md\"\n");
        std::fs::write(d.path().join("r.md"), "RULES").unwrap();
        let guard = crate::program::codex_guard_args();
        let file = d.path().join(PROMPT_FILE);
        let pane = "herdr agent start coordinator --kind codex --pane p1 --";
        let pane: Vec<&str> = pane.split(' ').collect();
        for (at, head) in [(None, &["codex"][..]), (Some(("p1", "coordinator")), &pane)] {
            let got = coordinator_argv("codex", d.path(), "P\nQ".into(), at, d.path()).unwrap();
            let (own, last) = got[head.len()..].split_at(guard.len());
            assert_eq!(
                (&got[..head.len()], own),
                (
                    head.iter()
                        .map(|a| a.to_string())
                        .collect::<Vec<_>>()
                        .as_slice(),
                    guard.as_slice()
                )
            );
            assert_eq!((last.len(), last[0].as_str()), (2, "--"));
            assert!(
                last[1].contains(&format!("`{}`", file.display())),
                "{last:?}"
            );
            assert!(last[1].ends_with(COORDINATOR_OPENING), "{last:?}");
            assert!(got.iter().all(|a| !a.contains('\n')), "{got:?}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "P\nQ\n\nRULES");
    }

    /// herdr types one line into the pane, so the prompt goes there by its file's name.
    #[test]
    fn a_program_that_takes_its_prompt_as_an_argument_starts_in_a_pane_too() {
        let d = tempfile::tempdir().unwrap();
        let at = Some(("p1", "coordinator"));
        let huge = "x\n".repeat(128 * 1024);
        for (program, flag) in [("omp", Some("--append-system-prompt")), ("cursor", None)] {
            let got = coordinator_argv(program, d.path(), huge.clone(), at, d.path()).unwrap();
            assert_eq!(
                got[..9].join(" "),
                format!("herdr agent start coordinator --kind {program} --pane p1 --")
            );
            assert_eq!(
                got.get(9)
                    .map(String::as_str)
                    .filter(|a| a.starts_with("--")),
                flag
            );
            assert!(
                got.iter().all(|a| !a.contains('\n') && a.len() < 4096),
                "{got:?}"
            );
            assert!(
                got.last().unwrap().ends_with(COORDINATOR_OPENING),
                "{got:?}"
            );
            assert!(got.concat().contains(PROMPT_FILE), "{got:?}");
        }
    }

    #[test]
    fn a_program_the_guard_does_not_reach_in_place_is_refused_before_anything_is_written() {
        let d = tempfile::tempdir().unwrap();
        for (program, why) in [
            ("grok", "does not reach `grok` there"),
            ("agy", "does not reach `agy` there"),
            ("devin", "does not reach `devin` there"),
            ("opencode", "does not reach `opencode` there"),
            ("no-such", "is not supported"),
        ] {
            let e = coordinator_argv(program, d.path(), "P".into(), None, d.path()).unwrap_err();
            let e = e.to_string();
            assert!(e.contains(why), "{e}");
            assert!(e.contains("use `claude`, `codex`"), "{e}");
            assert!(!d.path().join(PROMPT_FILE).exists());
        }
    }

    #[test]
    fn the_prompt_file_holds_the_prompt_and_only_its_owner_reads_it() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(PROMPT_FILE), "an older, longer prompt").unwrap();
        let p = write_prompt(d.path(), PROMPT_FILE, "RULES\nline two").unwrap();
        assert_eq!(p, d.path().join(PROMPT_FILE));
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "RULES\nline two");
        let mode = std::fs::metadata(&p).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_shipped_rules_carry_the_general_lessons_and_no_project_specific_string() {
        let c = COORDINATOR.to_lowercase();
        for lesson in [
            "same step",
            "only the human drops",
            "one card",
            "read back",
            "page link",
            "one design",
            "root-cause",
            "least-loaded",
            "unread stop or hold",
            "route around",
            "natural spoken phrasing",
        ] {
            assert!(c.contains(lesson), "missing rule: {lesson}");
        }
        for private in [
            "testflight",
            "app store",
            "simulator",
            "/users/",
            "/home/",
            "http://",
            "https://",
            "claude.ai",
            "@",
        ] {
            assert!(!c.contains(private), "project-specific string: {private}");
        }
    }

    #[test]
    fn a_root_coordinator_spawn_gets_the_coordinator_prompt_and_others_their_brief() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &["claude"]).unwrap();
        let l = crate::event::Level::RootCoordinator;
        let got = brief_for(l, "implementer brief".into(), cfg.path()).unwrap();
        assert!(got.contains("name: coordinator") && !got.contains("implementer brief"));
        let l = crate::event::Level::Implementer;
        assert_eq!(
            brief_for(l, "implementer brief".into(), cfg.path()).unwrap(),
            "implementer brief"
        );
    }

    #[test]
    fn the_repo_ships_the_coordinator_for_other_harnesses_as_links_to_the_one_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for link in [".agents/coordinator.md", ".claude/agents/coordinator.md"] {
            let got = std::fs::read_to_string(root.join(link)).unwrap();
            assert_eq!(got, COORDINATOR, "{link}");
        }
    }

    #[test]
    fn repo_add_installs_the_coordinator_an_older_config_lacks() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &["claude"]).unwrap();
        std::fs::remove_file(cfg.path().join("coordinator.md")).unwrap();
        let co = checkout("git@github.com:o/r.git");
        add(cfg.path(), "o/r", co.path(), false).unwrap();
        assert!(cfg.path().join("coordinator.md").is_file());
        std::fs::write(cfg.path().join("coordinator.md"), "mine").unwrap();
        add(cfg.path(), "o/r", co.path(), false).unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.path().join("coordinator.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn repo_add_records_a_checkout_keeps_comments_and_is_idempotent() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &["claude"]).unwrap();
        let co = checkout("git@github.com:o/r.git");
        std::fs::create_dir(co.path().join("sub")).unwrap();
        let before = std::fs::read_to_string(cfg.path().join("fleet.toml")).unwrap();

        // A subdirectory records its checkout's toplevel.
        let (got, changed) = add(cfg.path(), "o/r", &co.path().join("sub"), false).unwrap();
        assert!(changed);
        assert_eq!(got, top(&co));
        let after = std::fs::read_to_string(cfg.path().join("fleet.toml")).unwrap();
        let mut rest: Vec<&str> = after.lines().collect();
        let same = before
            .lines()
            .zip(after.lines())
            .take_while(|(a, b)| a == b);
        rest.remove(same.count());
        assert_eq!(
            rest,
            before.lines().collect::<Vec<_>>(),
            "only a line is added:\n{after}"
        );
        assert_eq!(
            registered(cfg.path()).unwrap(),
            BTreeMap::from([("o/r".into(), top(&co))])
        );
        crate::fleet_config::FleetConfig::parse(&after).unwrap();

        assert!(
            !add(cfg.path(), "o/r", co.path(), false).unwrap().1,
            "the same again: no change"
        );
        assert_eq!(
            std::fs::read_to_string(cfg.path().join("fleet.toml")).unwrap(),
            after
        );

        let two = checkout("https://github.com/o/s");
        add(cfg.path(), "o/s", two.path(), false).unwrap();
        rm(cfg.path(), "o/r").unwrap();
        assert_eq!(
            registered(cfg.path()).unwrap(),
            BTreeMap::from([("o/s".into(), top(&two))])
        );
        assert!(rm(cfg.path(), "o/r").is_err(), "not connected");

        // A repository a rule names stays: without it the whole file would be refused (#1347).
        let file = cfg.path().join("fleet.toml");
        let plain = std::fs::read_to_string(&file).unwrap();
        let ruled = plain.replacen(
            "[[rules]]\n",
            "[[rules]]\nrepos = [\"o/s\"]\nprofile = \"sonnet\"\n\n[[rules]]\n",
            1,
        );
        std::fs::write(&file, &ruled).unwrap();
        let e = format!("{:#}", rm(cfg.path(), "o/s").unwrap_err());
        assert!(e.contains("unknown repository \"o/s\""), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), ruled);
        std::fs::write(&file, &plain).unwrap();

        rm(cfg.path(), "o/s").unwrap();
        assert_eq!(
            std::fs::read_to_string(cfg.path().join("fleet.toml")).unwrap(),
            before
        );
    }

    #[test]
    fn repo_add_refuses_a_non_checkout_a_wrong_origin_and_a_missing_init() {
        let cfg = tempfile::tempdir().unwrap();
        let co = checkout("https://github.com/o/r.git");
        let e = add(cfg.path(), "o/r", co.path(), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("agent-fleet init"), "{e}");
        init(cfg.path(), &[]).unwrap();

        let plain = tempfile::tempdir().unwrap();
        let e = add(cfg.path(), "o/r", plain.path(), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a git checkout"), "{e}");
        let e = add(cfg.path(), "o/other", co.path(), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("origin is o/r"), "{e}");
        let e = add(cfg.path(), "o/r", checkout("").path(), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("no GitHub origin"), "{e}");
        assert!(add(cfg.path(), "nope", co.path(), false).is_err());
        assert!(registered(cfg.path()).unwrap().is_empty());
    }

    /// #2141: with `[forge]` saying a repository is not on GitHub, a plain bare remote connects,
    /// under the name the person gave it; the entry stays as written.
    #[test]
    fn repo_add_takes_a_bare_remote_that_the_forge_entry_names() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &[]).unwrap();
        let co = checkout("/srv/git/app.git");
        assert!(add(cfg.path(), "team/app", co.path(), false).is_err());
        let file = cfg.path().join("fleet.toml");
        let entry = "\n[forge.\"team/app\"]\nkind = \"none\"\n";
        let src = std::fs::read_to_string(&file).unwrap() + entry;
        std::fs::write(&file, src).unwrap();
        let e = add(cfg.path(), "team/app", checkout("").path(), false).unwrap_err();
        assert!(e.to_string().contains("no GitHub origin"), "{e}");
        assert!(add(cfg.path(), "team/app", co.path(), false).unwrap().1);
        let src = std::fs::read_to_string(&file).unwrap();
        assert!(src.contains(entry), "{src}");
        assert!(registered(cfg.path()).unwrap().contains_key("team/app"));
        crate::fleet_config::FleetConfig::parse(&src).unwrap();
    }

    /// An empty `required_jobs` counts as none: the jobs named later are written into it.
    #[test]
    fn required_jobs_go_into_an_entry_that_names_none() {
        let url = "https://git.example.com/team/app";
        let asked = |job: &str| OnServer {
            kind: "gitlab".into(),
            url: url.into(),
            required_jobs: vec![job.into()],
        };
        let co = checkout("https://git.example.com/team/app.git");
        for (was, now) in [
            ("", "required_jobs = [\"check\"]\n"),
            (
                "required_jobs = [ ] # none [yet]\n",
                "required_jobs = [\"check\"] # none [yet]\n",
            ),
        ] {
            let cfg = tempfile::tempdir().unwrap();
            init(cfg.path(), &[]).unwrap();
            let file = cfg.path().join("fleet.toml");
            let head = format!("\n[forge.\"team/app\"]\nkind = \"gitlab\"\nurl = \"{url}\"\n");
            let src = std::fs::read_to_string(&file).unwrap() + &head + was + "\n[limits]\n";
            std::fs::write(&file, src).unwrap();
            let on = |job| add_on(cfg.path(), "team/app", co.path(), false, Some(&asked(job)));
            assert!(on("check").unwrap().1);
            let src = std::fs::read_to_string(&file).unwrap();
            assert!(
                src.contains(now) && src.matches("required_jobs = [\"").count() == 1,
                "{src}"
            );
            let entry = server_entry(cfg.path(), "team/app").unwrap().unwrap();
            assert_eq!(entry.required_jobs, Some(vec!["check".to_string()]));
            // The same again is no change, and another one is still refused.
            assert!(!on("check").unwrap().1);
            let e = on("other").unwrap_err();
            assert!(e.to_string().contains("something else"), "{e}");
        }
    }

    /// #2141 PR 2: `--no-forge` writes the entry, only there; `repo rm` takes it away again.
    #[test]
    fn repo_add_no_forge_writes_the_entry_and_rm_takes_it() {
        let cfg = tempfile::tempdir().unwrap();
        init(cfg.path(), &[]).unwrap();
        let file = cfg.path().join("fleet.toml");
        let read = || std::fs::read_to_string(&file).unwrap();
        let co = checkout("https://someone:hunter2x@git.example.org/team/app.git");
        assert!(unknown_forge(cfg.path(), "team/app", co.path()));
        let e = add(cfg.path(), "team/app", co.path(), false).unwrap_err();
        assert!(e.to_string().contains("--no-forge"), "{e}");
        assert!(add(cfg.path(), "team/app", co.path(), true).unwrap().1);
        let src = read();
        assert!(
            src.ends_with("\n\n[forge.\"team/app\"]\nkind = \"none\"\n"),
            "{src}"
        );
        assert!(!src.contains("hunter2x"), "{src}");
        crate::fleet_config::FleetConfig::parse(&src).unwrap();
        assert!(!unknown_forge(cfg.path(), "team/app", co.path()));
        // Again, with and without the flag: nothing changes.
        assert!(!add(cfg.path(), "team/app", co.path(), true).unwrap().1);
        assert!(!add(cfg.path(), "team/app", co.path(), false).unwrap().1);
        rm(cfg.path(), "team/app").unwrap();
        assert!(!read().contains("forge."), "{}", read());
        crate::fleet_config::FleetConfig::parse(&read()).unwrap();

        // GitHub is known by its address: nothing is written, and the flag is refused.
        let gh = checkout("git@github.com:o/r.git");
        assert!(!unknown_forge(cfg.path(), "o/r", gh.path()));
        assert!(add(cfg.path(), "o/r", gh.path(), true).is_err());
        assert!(add(cfg.path(), "o/r", gh.path(), false).unwrap().1);
        assert!(!read().contains("forge."), "{}", read());
    }

    #[test]
    fn without_forge_keeps_comments_and_refuses_what_it_cannot_edit() {
        let src = "[forge.\"o/r\"] # mine\nkind = \"none\"\n# next\n[other]\nb = 2\n";
        assert_eq!(
            without_forge(src, "O/R").unwrap(),
            "# next\n[other]\nb = 2\n"
        );
        assert_eq!(without_forge(src, "o/s").unwrap(), src);
        assert!(without_forge("[forge]\n\"o/r\".kind = \"none\"\n", "o/r").is_err());
    }

    #[test]
    fn set_repo_edits_only_the_repos_table() {
        let src = "a = 1\n[repos] # mine\n\"o/r\" = \"/x\" # keep\n\n# next\n[other]\nb = 2\n";
        let out = set_repo(src, "o/s", Some(Path::new("/y"))).unwrap();
        assert_eq!(
            out,
            "a = 1\n[repos] # mine\n\"o/r\" = \"/x\" # keep\n\"o/s\" = \"/y\"\n\n# next\n[other]\nb = 2\n"
        );
        let out = set_repo(&out, "o/r", Some(Path::new("/z"))).unwrap();
        assert!(
            out.contains("\"o/r\" = \"/z\"") && !out.contains("/x"),
            "{out}"
        );
        assert_eq!(set_repo("a = 1\n", "o/r", None).unwrap(), "a = 1\n");
        assert_eq!(
            set_repo("a = 1\n", "o/r", Some(Path::new("/x"))).unwrap(),
            "a = 1\n\n[repos]\n\"o/r\" = \"/x\"\n"
        );
        // An inline table cannot be edited by lines: refused, never mangled.
        assert!(
            set_repo(
                "repos = { \"o/r\" = \"/x\" }\n",
                "o/s",
                Some(Path::new("/y"))
            )
            .is_err()
        );
    }

    fn host_cfg(config_dir: &Path, flags: &[(&str, &str)]) -> crate::host::Config {
        crate::host::Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr("/nonexistent"),
            replica: config_dir.join("replica.db"),
            data_dir: config_dir.to_path_buf(),
            repos: Vec::new(),
            checkouts: flags
                .iter()
                .map(|(r, d)| (r.to_string(), PathBuf::from(d)))
                .collect(),
            config_dir: Some(config_dir.to_path_buf()),
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        }
    }

    #[test]
    fn a_scratch_host_connects_only_checkouts_that_are_disposable() {
        let cfg = tempfile::tempdir().unwrap();
        let own = cfg.path().to_str().unwrap();
        let mut host = host_cfg(cfg.path(), &[("o/own", own), ("o/live", "/")]);
        assert_eq!(host.checkouts_now().unwrap().len(), 2);
        host.scratch = Some("/tmp".into());
        assert_eq!(
            host.checkouts_now().unwrap(),
            BTreeMap::from([("o/own".into(), cfg.path().to_path_buf())])
        );
    }

    #[test]
    fn the_host_picks_up_a_repo_connected_after_it_started_and_its_flags_win() {
        let cfg = tempfile::tempdir().unwrap();
        let host = host_cfg(cfg.path(), &[("o/flag", "/f"), ("o/both", "/from-flag")]);
        // No machine config yet: the flags alone.
        assert_eq!(host.checkouts_now().unwrap().len(), 2);
        init(cfg.path(), &["claude"]).unwrap();
        let p = cfg.path().join("fleet.toml");
        let src = std::fs::read_to_string(&p).unwrap();
        let src = set_repo(&src, "o/late", Some(Path::new("/late"))).unwrap();
        let src = set_repo(&src, "o/both", Some(Path::new("/from-config"))).unwrap();
        std::fs::write(&p, src).unwrap();
        assert_eq!(
            host.checkouts_now().unwrap(),
            BTreeMap::from([
                ("o/both".into(), PathBuf::from("/from-flag")),
                ("o/flag".into(), PathBuf::from("/f")),
                ("o/late".into(), PathBuf::from("/late")),
            ])
        );
    }

    #[test]
    fn a_repos_own_fleet_toml_goes_over_the_machines_per_key() {
        let machine = tempfile::tempdir().unwrap();
        init(machine.path(), &["codex"]).unwrap();
        let co = tempfile::tempdir().unwrap();
        let (cfg, dir) = crate::fleet_config::load_in(co.path(), Some(machine.path())).unwrap();
        assert_eq!(dir, machine.path());
        assert!(cfg.profiles.contains_key("codex"));

        let own = co.path().join(".agent-fleet");
        std::fs::create_dir(&own).unwrap();
        std::fs::write(
            own.join("fleet.toml"),
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n",
        )
        .unwrap();
        let (cfg, dir) = crate::fleet_config::load_in(co.path(), Some(machine.path())).unwrap();
        assert_eq!(dir, own);
        // Its rules route; the machine's other profiles come along (#2823).
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["codex", "p"]);
        assert_eq!(cfg.rules.len(), 1);
        assert_eq!(cfg.rules[0].profile, ["p"]);
        // An error names the file that was read.
        std::fs::write(own.join("fleet.toml"), "nope = 1").unwrap();
        let e = format!(
            "{:#}",
            crate::fleet_config::load_in(co.path(), Some(machine.path())).unwrap_err()
        );
        assert!(
            e.contains(&own.join("fleet.toml").display().to_string()),
            "{e}"
        );
    }

    #[test]
    fn a_cursor_agent_that_is_grok_is_named_and_gets_no_profile() {
        let bin = tempfile::tempdir().unwrap();
        let program = bin.path().join("cursor-agent");
        let path = bin.path().as_os_str();
        for (says, grok) in [
            ("grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]", true),
            ("2026.10.01-e373342", false),
        ] {
            crate::write_script(&program, &format!("#!/bin/sh\necho '{says}'\n"));
            let why = cursor_is_grok_now(path);
            assert_eq!(why.is_some(), grok, "{says}: {why:?}");
            assert_eq!(kinds_in(path).contains(&"cursor"), !grok, "{says}");
        }
    }

    #[test]
    fn orphan_prs_default_to_the_connected_repos() {
        let machine = tempfile::tempdir().unwrap();
        init(machine.path(), &["claude"]).unwrap();
        let co = checkout("https://github.com/o/r");
        add(machine.path(), "o/r", co.path(), false).unwrap();
        let c = crate::orphanpr::config_in(co.path(), Some(machine.path()))
            .unwrap()
            .unwrap();
        assert_eq!(c.repos(), ["o/r"]);

        // An explicit list still wins, and `[]` turns the check off.
        let p = machine.path().join("fleet.toml");
        let src = std::fs::read_to_string(&p).unwrap();
        for (list, want) in [("[\"o/x\"]", vec!["o/x"]), ("[]", vec![])] {
            std::fs::write(&p, format!("{src}\n[orphan_pr]\nrepos = {list}\n")).unwrap();
            let c = crate::orphanpr::config_in(co.path(), Some(machine.path()))
                .unwrap()
                .unwrap();
            assert_eq!(c.repos(), want);
        }
    }

    #[test]
    fn programs_are_found_only_as_executables_on_path() {
        use std::os::unix::fs::PermissionsExt;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let file = |d: &Path, name: &str, mode: u32| {
            let p = d.join(name);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        file(a.path(), "codex", 0o755);
        file(a.path(), "devin", 0o644); // not executable
        std::fs::create_dir(a.path().join("claude")).unwrap(); // a dir, not a program
        file(b.path(), "claude", 0o700);
        file(b.path(), "agy", 0o755);
        file(b.path(), "omp", 0o755);
        // The desktop app's launcher is `cursor`; the agent program is `cursor-agent`.
        file(a.path(), "cursor", 0o755);
        file(b.path(), "cursor-agent", 0o755);
        let path = std::env::join_paths([a.path(), Path::new("/no/such/dir"), b.path()]).unwrap();
        assert_eq!(kinds_in(&path), ["claude", "codex", "agy", "omp", "cursor"]);
        assert!(kinds_in(std::ffi::OsStr::new("")).is_empty());
    }

    #[test]
    fn skill_dirs_honour_claude_config_dir_and_codex_home() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                vars.iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| std::ffi::OsString::from(v))
            }
        };
        assert_eq!(
            skill_dirs_from(env(&[("HOME", "/h")])),
            [
                ("claude", PathBuf::from("/h/.claude/skills")),
                ("codex", PathBuf::from("/h/.codex/skills")),
            ]
        );
        assert_eq!(
            skill_dirs_from(env(&[("CLAUDE_CONFIG_DIR", "/c"), ("CODEX_HOME", "/x")])),
            [
                ("claude", PathBuf::from("/c/skills")),
                ("codex", PathBuf::from("/x/skills")),
            ]
        );
        assert!(skill_dirs_from(env(&[])).is_empty());
    }

    #[test]
    fn terminal_skills_are_found_per_program_and_reported() {
        let d = tempfile::tempdir().unwrap();
        let skill = |root: &str, name: &str, body: &str| {
            let s = d.path().join(root).join(name);
            std::fs::create_dir_all(&s).unwrap();
            std::fs::write(s.join("SKILL.md"), body).unwrap();
        };
        skill(
            "claude",
            "herdr",
            "---\nname: herdr\n---\nControl Herdr panes.",
        );
        skill(
            "claude",
            "other",
            "Write docs. Not herdrish, no tmuxy words.",
        );
        skill("codex", "mux", "Drives tmux send-keys.");
        std::fs::write(d.path().join("claude/README"), "herdr").unwrap();
        let dirs = vec![
            ("claude", d.path().join("claude")),
            ("codex", d.path().join("codex")),
            ("codex", d.path().join("missing")),
        ];
        let found = terminal_skills(&dirs);
        assert_eq!(
            found,
            [
                ("claude", d.path().join("claude/herdr/SKILL.md"), "herdr"),
                ("codex", d.path().join("codex/mux/SKILL.md"), "tmux"),
            ]
        );
        let r = skills_report(&found);
        assert!(
            r.contains("herdr/SKILL.md (herdr)") && r.contains("agent-fleet tell"),
            "{r}"
        );
        assert_eq!(skills_report(&[]), "");
        assert_eq!(
            project_skill_dirs(Path::new("/co"))[0].1,
            Path::new("/co/.claude/skills")
        );
    }

    #[test]
    fn coordinator_tick_config_defaults_to_prs_without_probes() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(tick_config(d.path()).unwrap(), TickConfig::default());
        std::fs::write(
            d.path().join("fleet.toml"),
            "[coordinator_tick]\nprs = false\n[coordinator_tick.probes]\ndecisions = \"bin/watermark\"\n",
        )
        .unwrap();
        let c = tick_config(d.path()).unwrap();
        assert!(!c.prs);
        assert_eq!(c.probes["decisions"], "bin/watermark");
    }

    #[test]
    fn the_tick_table_keeps_the_machine_fleet_config_spawnable() {
        let d = tempfile::tempdir().unwrap();
        init(d.path(), &["claude"]).unwrap();
        let p = d.path().join("fleet.toml");
        let src = std::fs::read_to_string(&p).unwrap();
        std::fs::write(
            &p,
            format!("{src}\n[coordinator_tick]\nprs = false\n[coordinator_tick.probes]\ndecisions = \"true\"\n"),
        )
        .unwrap();
        crate::fleet_config::FleetConfig::parse(&std::fs::read_to_string(&p).unwrap()).unwrap();
    }

    #[test]
    fn coordinator_tick_probe_names_and_commands_must_be_usable() {
        let d = tempfile::tempdir().unwrap();
        for (name, command, error) in [
            ("bad name", "true", "no whitespace"),
            ("bad.name", "true", "no whitespace"),
            ("ok", "", "empty command"),
        ] {
            std::fs::write(
                d.path().join("fleet.toml"),
                format!("[coordinator_tick.probes]\n{name:?} = {command:?}\n"),
            )
            .unwrap();
            let e = tick_config(d.path()).unwrap_err().to_string();
            assert!(e.contains(error), "{e}");
        }
    }

    /// #1422: exact name over owner pattern over no entry, without case; every bad shape is an
    /// error that names its key.
    #[test]
    fn idle_repos_reads_exact_over_pattern_and_names_a_bad_key() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(idle_repos(dir.path()).unwrap().auto_retire("o/r"), None);
        let write = |toml: &str| {
            std::fs::write(dir.path().join("fleet.toml"), toml).unwrap();
            toml.to_string()
        };
        let src = write(
            "[idle]\nstale_min = 5\n[idle.repos]\n\"O/*\" = { auto_retire = false }\n\
             \"o/Mine\" = { auto_retire = true }\n",
        );
        repos_of(&src).unwrap();
        let r = idle_repos(dir.path()).unwrap();
        assert_eq!(r.auto_retire("o/mine"), Some(true));
        assert_eq!(r.auto_retire("O/MINE"), Some(true));
        assert_eq!(r.auto_retire("o/other"), Some(false));
        assert_eq!(r.auto_retire("p/mine"), None);
        for (bad, key) in [
            ("\"o/r\" = true", "idle.repos.\"o/r\""),
            ("\"o/r\" = {}", "idle.repos.\"o/r\""),
            ("\"o/r\" = { auto_retire = \"yes\" }", "idle.repos.\"o/r\""),
            (
                "\"o/r\" = { auto_retire = true, stale_min = 1 }",
                "idle.repos.\"o/r\"",
            ),
            ("\"o\" = { auto_retire = true }", "idle.repos.\"o\""),
            ("\"o/r*\" = { auto_retire = false }", "idle.repos.\"o/r*\""),
            (
                "\"o/r\" = { auto_retire = true }\n\"O/R\" = { auto_retire = false }",
                "idle.repos.\"o/r\"",
            ),
        ] {
            // A bad value never takes `[repos]` down with it.
            repos_of(&write(&format!("[idle.repos]\n{bad}\n"))).unwrap();
            let e = format!("{:#}", idle_repos(dir.path()).unwrap_err());
            assert!(e.to_lowercase().contains(key), "{bad}: {e}");
            let finding = crate::doctor::idle_findings(dir.path()).unwrap();
            assert!(finding.detail.to_lowercase().contains(key), "{finding:?}");
        }
    }

    /// #1360: both parsers of the machine file take `[watch_prs]`, and a bad value names its key.
    #[test]
    fn watch_prs_is_ours_unless_the_machine_file_says_all() {
        use crate::fleet_config::{FleetConfig, Watch};
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(watch_prs(dir.path()).unwrap().of("o/r"), Watch::Ours);
        let base =
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n";
        let write = |tail: &str| {
            let src = format!("{base}{tail}");
            std::fs::write(dir.path().join("fleet.toml"), &src).unwrap();
            src
        };
        let src = write("[watch_prs]\n\"O/All\" = \"all\"\n\"o/mine\" = \"ours\"\n");
        FleetConfig::parse(&src).unwrap();
        let w = watch_prs(dir.path()).unwrap();
        assert_eq!(w.of("o/all"), Watch::All);
        assert_eq!(w.of("o/mine"), Watch::Ours);
        assert_eq!(w.of("o/unset"), Watch::Ours);
        for bad in [
            "[watch_prs]\n\"o/r\" = \"mine\"\n",
            "[watch_prs]\n\"o/r\" = true\n",
            "[watch_prs]\n\"o/r\" = \"all\"\n\"O/R\" = \"ours\"\n",
        ] {
            let src = write(bad);
            for e in [
                format!("{:#}", watch_prs(dir.path()).unwrap_err()),
                format!("{:#}", FleetConfig::parse(&src).unwrap_err()),
            ] {
                assert!(e.to_lowercase().contains("watch_prs.\"o/r\""), "{e}");
            }
            // The host's `[repos]` does not depend on this setting.
            registered(dir.path()).unwrap();
        }
    }

    #[test]
    fn a_grok_that_never_answers_is_not_waited_for() {
        let t = tempfile::tempdir().unwrap();
        crate::write_script(&t.path().join("grok"), "#!/bin/sh\nsleep 60\n");
        let path = std::env::join_paths([t.path(), Path::new("/usr/bin"), Path::new("/bin")]);
        let started = std::time::Instant::now();
        let got = grok_here_within(&path.unwrap(), std::time::Duration::from_millis(200));
        assert!(matches!(got, Some((_, None))), "{got:?}");
        assert!(started.elapsed().as_secs() < 30);
    }
}
