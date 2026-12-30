//! `agent-fleet prepare-downgrade` (#2823): what to do on this machine before its program goes
//! back to a release that does not read what this one writes. It lists every step that applies;
//! `--apply` does one of them, taking those keys out of the machine's fleet.toml, every other
//! line and comment kept.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use toml::{Table, Value};

use super::Ctx;
use crate::fleet_config::MergeMode;

/// The newest release without what #2823 added: it reads none of those keys, knows no
/// `--estimate`, and takes nothing from the machine's file for a repository that has its own.
const BEFORE: &str = "0.1.10";

/// Every key an older release refuses the file for, each with the newest release that does, as
/// the releases' own tags have it. A `*` is any name; a key covers what stands under it.
const REFUSED: [(&str, &str); 12] = [
    ("classes", BEFORE),
    ("roles", BEFORE),
    ("decide", BEFORE),
    ("widen", "0.1.12"),
    ("profiles.*.widen", "0.1.12"),
    ("merge.mode", BEFORE),
    ("merge.repos.*.mode", BEFORE),
    ("review.also", BEFORE),
    ("review.readers", BEFORE),
    ("review.one_more_for", BEFORE),
    ("tells.quiet_to_leads", BEFORE),
    ("coordinator.force_lead_handover", BEFORE),
];

/// The newest release that refuses a file for the key at `path`; `None` where every one reads it.
fn refused(path: &[String]) -> Option<&'static str> {
    let fits = |key: &str| {
        let parts: Vec<&str> = key.split('.').collect();
        parts.len() <= path.len() && parts.iter().zip(path).all(|(k, p)| *k == "*" || k == p)
    };
    REFUSED
        .iter()
        .find(|(key, _)| fits(key))
        .map(|(_, up_to)| *up_to)
}

/// The later of two releases, by their numbers.
fn later(a: &'static str, b: &'static str) -> &'static str {
    let numbers = |v: &str| {
        v.split('.')
            .map(|n| n.parse().unwrap_or(0))
            .collect::<Vec<u64>>()
    };
    if numbers(b) > numbers(a) { b } else { a }
}

/// The paths of the values `t` holds; an empty table is one.
fn leaves(t: &Table, at: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    for (k, v) in t {
        at.push(k.clone());
        match v {
            Value::Table(sub) if !sub.is_empty() => leaves(sub, at, out),
            _ => out.push(at.clone()),
        }
        at.pop();
    }
}

/// The tables a header names, outermost first.
fn header(line: &str) -> Vec<String> {
    let mut path = Vec::new();
    let Ok(mut t) = toml::from_str::<Table>(line) else {
        return path;
    };
    while let Some((k, v)) = t.into_iter().next() {
        path.push(k);
        t = match v {
            Value::Table(sub) => sub,
            Value::Array(mut a) => match a.pop() {
                Some(Value::Table(sub)) => sub,
                _ => break,
            },
            _ => break,
        };
    }
    path
}

/// `t` without the refused keys and the tables that leaves empty.
fn without(t: &mut Table, at: &mut Vec<String>) {
    t.retain(|k, v| {
        at.push(k.to_string());
        let keep = refused(at).is_none() && {
            if let Value::Table(sub) = v {
                without(sub, at);
                !sub.is_empty()
            } else {
                true
            }
        };
        at.pop();
        keep
    });
}

/// One thing taken out: where it stands, and how it is shown.
#[derive(Debug, PartialEq)]
struct Gone {
    line: usize,
    shown: String,
    /// The newest release that refuses it.
    up_to: &'static str,
}

/// `src` without what an older release refuses, and what went. Fails where that cannot be done
/// line by line, as with a refused key inside a table written on one line beside another.
fn taken_out(src: &str) -> Result<(String, Vec<Gone>)> {
    let lines: Vec<&str> = src.lines().collect();
    let mut keep = vec![true; lines.len()];
    let mut gone: Vec<Gone> = Vec::new();
    let mut table: Vec<String> = Vec::new();
    // The row of `gone` the lines under a refused table add to.
    let mut block: Option<usize> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if line.is_empty() || line.starts_with('#') {
            i += 1;
            continue;
        }
        if line.starts_with('[') {
            table = header(line);
            block = refused(&table).map(|up_to| {
                keep[i] = false;
                gone.push(Gone {
                    line: i + 1,
                    shown: format!("[{}]", table.join(".")),
                    up_to,
                });
                gone.len() - 1
            });
            i += 1;
            continue;
        }
        // One entry: as many lines as make it TOML.
        let mut end = i + 1;
        let entry = loop {
            match toml::from_str::<Table>(&lines[i..end].join("\n")) {
                Ok(t) => break t,
                Err(e) if end == lines.len() => return Err(e).context("not TOML"),
                Err(_) => end += 1,
            }
        };
        let mut paths = Vec::new();
        leaves(&entry, &mut table.clone(), &mut paths);
        let of: Vec<&str> = paths.iter().filter_map(|p| refused(p)).collect();
        if of.len() == paths.len()
            && let Some(up_to) = of.into_iter().reduce(later)
        {
            keep[i..end].fill(false);
            if block.is_none() {
                let shown = match table.is_empty() {
                    true => line.to_string(),
                    false => format!("[{}] {line}", table.join(".")),
                };
                gone.push(Gone {
                    line: i + 1,
                    shown,
                    up_to,
                });
            }
        }
        i = end;
    }
    let mut out: String = (lines.iter().zip(&keep))
        .filter(|(_, k)| **k)
        .map(|(l, _)| format!("{l}\n"))
        .collect();
    if !src.ends_with('\n') {
        out.pop();
    }
    let said = |text: &str| -> Result<Table> {
        let mut t: Table = text.parse()?;
        without(&mut t, &mut Vec::new());
        Ok(t)
    };
    let after: Table = out.parse().context("what is left is not TOML")?;
    let mut left = Vec::new();
    leaves(&after, &mut Vec::new(), &mut left);
    if left.iter().any(|p| refused(p).is_some()) || said(&out)? != said(src)? {
        bail!("cannot take the keys out line by line; edit the file by hand");
    }
    Ok((out, gone))
}

/// The merge choices the file holds, in the choice's own words.
fn merge_choices(src: &str) -> Vec<&'static str> {
    let Ok(t) = src.parse::<Table>() else {
        return Vec::new();
    };
    let merge = t.get("merge");
    let repos = merge.and_then(|m| m.get("repos")?.as_table());
    let mut words: Vec<&str> = std::iter::once(merge)
        .chain(repos.into_iter().flat_map(|r| r.values().map(Some)))
        .filter_map(|m| m?.get("mode")?.as_str())
        .map(|w| match MergeMode::of(w) {
            MergeMode::Ask => "Ask me every time",
            MergeMode::Visible => "Ask me about what a user sees",
            MergeMode::Leads => "Leads decide",
            MergeMode::Never => "The fleet does not merge",
        })
        .collect();
    words.sort_unstable();
    words.dedup();
    words
}

/// What applies to this machine.
#[derive(Default)]
struct Found {
    file: PathBuf,
    gone: Vec<Gone>,
    choices: Vec<&'static str>,
    chat: bool,
    services: bool,
    rules: bool,
    /// The coordinator.md that tells its agent to say `--estimate`, which 0.1.10 refuses, and
    /// whether the person edited it.
    coordinator: Option<(PathBuf, bool)>,
    /// A connected repository's own fleet.toml with such a key, or one that cannot be read:
    /// this command changes none of them.
    repos: Vec<(String, Theirs)>,
}

#[derive(Debug, PartialEq)]
enum Theirs {
    Refused {
        keys: Vec<(&'static str, String)>,
        /// No `brief`, and more than an addition: refused for that alone.
        no_brief: bool,
        /// What a file that is more than an addition lacks of its own `profiles` and `rules`:
        /// that release takes none from the machine's file.
        lacks: Option<&'static str>,
    },
    Unreadable,
}

/// The key at `path` as a person finds it; `[classes]`, `[roles]`, `[decide]` and `[widen]` go
/// whole.
fn named(path: &[String]) -> String {
    match path {
        [whole, ..] if ["classes", "roles", "decide", "widen"].contains(&whole.as_str()) => {
            format!("[{whole}]")
        }
        [table @ .., key] if !table.is_empty() => format!("[{}] {key}", table.join(".")),
        _ => path.join("."),
    }
}

/// What an older release refuses in a repository's fleet.toml, `text`.
fn theirs(text: &str) -> Option<Theirs> {
    let Ok(t) = text.parse::<Table>() else {
        return Some(Theirs::Unreadable);
    };
    let mut paths = Vec::new();
    leaves(&t, &mut Vec::new(), &mut paths);
    let mut keys: Vec<(&str, String)> = (paths.iter())
        .filter_map(|p| Some((refused(p)?, named(p))))
        .collect();
    keys.dedup();
    let whole = !crate::fleet_config::is_addition(text);
    let no_brief = whole && !t.contains_key("brief");
    let lacks = match (t.contains_key("profiles"), t.contains_key("rules")) {
        _ if !whole => None,
        (false, false) => Some("profiles and rules"),
        (false, true) => Some("profiles"),
        (true, false) => Some("rules"),
        (true, true) => None,
    };
    (!keys.is_empty() || no_brief || lacks.is_some()).then_some(Theirs::Refused {
        keys,
        no_brief,
        lacks,
    })
}

/// The fleet.toml of `checkout` as it stands and as its base branch has it: a review and a
/// merge read the second.
fn repo_files(checkout: &Path) -> Vec<(String, Theirs)> {
    const FILE: &str = ".agent-fleet/fleet.toml";
    let git = |args: &[&str]| crate::worktree::git(checkout, args);
    let base =
        git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]).unwrap_or_else(|| "origin/main".into());
    let path = checkout.join(FILE);
    let here = match std::fs::read_to_string(&path) {
        Ok(text) => theirs(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(Theirs::Unreadable),
    };
    let there = git(&["show", &format!("{base}:{FILE}")]).and_then(|text| theirs(&text));
    let on_base = format!("{base}:{FILE} of {}", checkout.display());
    (here.map(|t| (path.display().to_string(), t)).into_iter())
        .chain(there.map(|t| (on_base, t)))
        .collect()
}

const FIRST: &str = "This command does not install the older version. Do all of this before \
                     it starts: with a key it refuses no agent starts there, and with some of \
                     them its host does not start either, and its hub runs without your \
                     fleet.toml, on defaults, and says nothing.";

const COSTS: &str = "These settings stop counting as soon as they are out, on this version too.";

/// The releases named, each once, the newest first.
fn releases(all: impl Iterator<Item = &'static str>) -> Vec<&'static str> {
    let mut all: Vec<&str> = all.collect();
    all.sort_by_key(|v| {
        std::cmp::Reverse(
            v.split('.')
                .map(|n| n.parse().unwrap_or(0))
                .collect::<Vec<u64>>(),
        )
    });
    all.dedup();
    all
}

/// The report: every step that applies, in the order to take them, each command naming the
/// fleet `instance`.
fn report(f: &Found, applied: bool, instance: &str) -> String {
    let mut steps: Vec<String> = Vec::new();
    if f.rules {
        let mut s = String::from(
            "Run: agent-fleet rules --undo --all\n   an older release does not read rules.md",
        );
        // The undo puts the person's own file back, so nothing is said of the one that stands.
        if let Some((file, _)) = &f.coordinator {
            s += &format!(
                "\n   After the undo, run `agent-fleet prepare-downgrade` again: it then says \
                 whether {} needs a step.",
                file.display()
            );
        }
        steps.push(s);
    }
    if !f.gone.is_empty() && !applied {
        let mut s = String::from("Run: agent-fleet prepare-downgrade --apply\n");
        for choice in &f.choices {
            s += &format!(
                "   Your merge choice, \"{choice}\", goes too: {BEFORE} does not know it. There a \
                 lead's yes and the checks are enough to merge.\n"
            );
        }
        let releases = releases(f.gone.iter().map(|g| g.up_to));
        for up_to in &releases {
            s += &format!("   {}: {up_to} and older refuse:\n", f.file.display());
            for g in f.gone.iter().filter(|g| g.up_to == *up_to) {
                s += &format!("     line {}  {}\n", g.line, g.shown);
            }
        }
        // Where two are named, `--apply` takes more than the newer one needs.
        if let [newer, _, ..] = releases[..] {
            s += &format!(
                "   Going back to {newer} only? Take out just its lines, by hand: it reads the \
                 others, and they still count there. `--apply` takes all of them out.\n"
            );
        }
        s += &format!("   {COSTS}");
        steps.push(s);
    }
    let mut out = String::new();
    if !steps.is_empty() {
        let head = match applied {
            true => "Still to do",
            false => "Before this machine goes back",
        };
        // The newest release anything here is for: rules.md is of no one release.
        let newest = f.gone.iter().map(|g| g.up_to).fold(BEFORE, later);
        out += &format!("{head} to {newest} or older, in this order:\n");
        for (n, s) in steps.iter().enumerate() {
            out += &format!("{}. {s}\n", n + 1);
        }
    }
    if !f.repos.is_empty() {
        out += "Files of a repository, which this command does not change; mend these in the \
                repository:\n";
    }
    for (file, what) in &f.repos {
        match what {
            Theirs::Unreadable => {
                out += &format!("  {file}: cannot be read, so look at it yourself\n")
            }
            Theirs::Refused {
                keys,
                no_brief,
                lacks,
            } => {
                for up_to in releases(keys.iter().map(|(up_to, _)| *up_to)) {
                    let of: Vec<&str> = (keys.iter())
                        .filter(|(mine, _)| *mine == up_to)
                        .map(|(_, key)| key.as_str())
                        .collect();
                    out += &format!(
                        "  {file}: {up_to} and older refuse {}: take them out\n",
                        of.join(", ")
                    );
                }
                if *no_brief {
                    out += &format!("  {file}: no `brief`, so {BEFORE} refuses it\n");
                }
                if let Some(what) = lacks {
                    out += &format!(
                        "  {file}: no {what} of its own, so {BEFORE} has nothing to start an \
                         agent with there\n"
                    );
                }
            }
        }
    }
    if let Some((file, true)) = &f.coordinator
        && !f.rules
    {
        out += &format!(
            "{} is your own and names --estimate, which {BEFORE} refuses: take that passage out, \
             and keep the rest.\n",
            file.display()
        );
    }
    let needed = !out.is_empty();
    // [`BEFORE`] reads the seat file and the services record as this version writes them.
    if f.chat || f.services {
        out += &format!("Only if you go back further than {BEFORE}:\n");
        if f.chat {
            out += "  Run: agent-fleet coordinator move --to herdr\n     an older version does \
                    not see the chat and may start a second coordinator\n";
        }
        if f.services {
            out += "  Run: agent-fleet setup --no-service\n     an older setup does not know the \
                    services, and its --remove leaves them running\n";
        }
    }
    if !needed {
        out = format!(
            "{}: nothing an older version refuses.\n{out}",
            f.file.display()
        );
    }
    if !out.starts_with(&f.file.display().to_string()) {
        out = format!("{FIRST}\n{out}");
    }
    // Only the older program can write its own text: a host of this one would write it again.
    if let Some((file, false)) = &f.coordinator
        && !f.rules
    {
        let file = file.display();
        out += &format!(
            "After {BEFORE} is installed:\n  {file} tells the coordinator to say --estimate, \
             which {BEFORE} refuses. Run: mv '{file}' '{file}.newer'\n  Run: agent-fleet init\n     \
             it writes {BEFORE}'s own text and keeps the other files\n"
        );
    }
    if (needed || f.chat || f.services || f.coordinator.is_some()) && !applied {
        out += "Nothing is changed.\n";
    }
    crate::cli::remote_board::in_fleet(&out, instance)
}

/// The coordinator.md of `dir`, where it names `--estimate`, and whether it is the person's.
fn coordinator(dir: &Path) -> Option<(PathBuf, bool)> {
    let file = dir.join("coordinator.md");
    let text = std::fs::read_to_string(&file).ok()?;
    let edited = (crate::shipped::copies(dir).into_iter())
        .any(|(name, edited)| name == "coordinator.md" && edited != Some(false));
    text.contains("--estimate").then_some((file, edited))
}

/// Whether a `rules --take` of this machine is not undone: `file` lists one, or cannot be read.
fn taken(file: &Path) -> bool {
    let text = match std::fs::read_to_string(file) {
        Ok(t) => t,
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
    };
    let json = serde_json::from_str::<serde_json::Value>(&text);
    !json.is_ok_and(|j| j["takes"].as_array().is_some_and(Vec::is_empty))
}

fn look(ctx: &Ctx, dir: &Path) -> Result<(Found, String, String)> {
    let file = dir.join("fleet.toml");
    let src = match std::fs::read_to_string(&file) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let (new, gone) = taken_out(&src).with_context(|| file.display().to_string())?;
    let chat = match crate::seat::read(&ctx.paths.dir) {
        crate::seat::Read::Missing => false,
        crate::seat::Read::Seat(s) => s.at != crate::seat::At::Home,
        crate::seat::Read::Unreadable(_) => true,
    };
    let repos = crate::fleet_config::registered(dir)
        .unwrap_or_default()
        .into_values()
        .flat_map(|checkout| repo_files(&checkout))
        .collect();
    let coordinator = coordinator(dir);
    let found = Found {
        coordinator,
        choices: merge_choices(&src),
        gone,
        chat,
        services: !super::run::services(&ctx.paths.dir)?.units.is_empty(),
        rules: taken(&dir.join("rules-taken.json")),
        repos,
        file,
    };
    Ok((found, src, new))
}

/// Keeps `src` beside `file`, never over an earlier one, then writes `new` where `file` is,
/// through a link to the file it points to. Returns where `src` is kept.
fn replace(file: &Path, src: &str, new: &str) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let real = std::fs::canonicalize(file).with_context(|| format!("{}", file.display()))?;
    // Both new files have the rights of fleet.toml: a person may have closed it to others.
    let rights = std::fs::metadata(&real)?.permissions();
    let make = |at: &Path, body: &str| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(rights.mode())
            .open(at)?;
        // The mode at open is narrowed by the umask.
        f.set_permissions(rights.clone())?;
        f.write_all(body.as_bytes())
    };
    let mut n = 1;
    let kept = loop {
        let mut name = file.as_os_str().to_owned();
        name.push(".before-downgrade");
        if n > 1 {
            name.push(format!(".{n}"));
        }
        let kept = PathBuf::from(name);
        match make(&kept, src) {
            Ok(()) => break kept,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e).with_context(|| format!("write {}", kept.display())),
        }
    };
    let tmp = real.with_extension("toml.tmp");
    let _ = std::fs::remove_file(&tmp);
    make(&tmp, new).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &real).with_context(|| format!("replace {}", real.display()))?;
    Ok(kept)
}

pub(crate) async fn prepare_downgrade(ctx: &Ctx, apply: bool) -> Result<()> {
    let dir = crate::fleet_config::machine_dir(&ctx.cli.instance)
        .context("no config dir on this machine")?;
    let (found, src, new) = look(ctx, &dir)?;
    if !apply || found.gone.is_empty() {
        print!("{}", report(&found, false, &ctx.cli.instance));
        return Ok(());
    }
    if super::merge_mode::an_agents(ctx).await? {
        let refusal = "an agent of the fleet does not take these keys out: a merge choice goes \
                       with them. The person runs, in a terminal of their own: agent-fleet \
                       prepare-downgrade --apply";
        bail!(crate::cli::remote_board::in_fleet(
            refusal,
            &ctx.cli.instance
        ));
    }
    let kept = replace(&found.file, &src, &new)?;
    let file = found.file.display();
    println!("Taken out of {file}. {COSTS}");
    println!("The way back: cp '{}' '{file}'", kept.display());
    println!("Every other line and comment is as it was.");
    let left = report(&found, true, &ctx.cli.instance);
    let also = found.chat || found.services || found.rules || found.coordinator.is_some();
    if also || !found.repos.is_empty() {
        print!("{left}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"# mine
brief = "b.md"

[merge]
# who says yes
mode = "ask"
host = "h"

[merge.repos."o/r"]
mode = "never"

[review]
readers = 2
one_more_for = [
  "src/*",  # these
]
release = "ready"

[tells]
quiet_to_leads = true

[coordinator]
force_lead_handover = true

[classes]
# a model by role
strong = ["opus"]

[roles]
goal-lead = "strong"

[profiles.opus]
kind = "claude"
"#;

    /// The keys a table reads, as its own refusal of another names them.
    fn keys<T: serde::de::DeserializeOwned>() -> Vec<String> {
        let why = toml::from_str::<T>("zz_no = 1").err().unwrap().to_string();
        let (_, known) = why.split_once("expected").expect(&why);
        known
            .split('`')
            .skip(1)
            .step_by(2)
            .map(String::from)
            .collect()
    }

    /// Every key of these tables is one [`BEFORE`] reads, listed here, or one [`REFUSED`] names
    /// with its release. A new key goes into `REFUSED`, not into these lists.
    #[test]
    fn every_key_an_older_release_refuses_is_known() {
        use crate::fleet_config as c;
        let tables = [
            (
                "",
                keys::<c::FleetConfig>(),
                "session base max_load_per_core min_disk_free_gb min_memory_free_gb \
                 max_swap_used_gb brief ready retire retire_patches review_brief vars profiles \
                 rules orphan_pr chores idle slow tells hub log phones sweep coordinator \
                 coordinator_tick doctor priority heavy comeback repos forge limits prices update \
                 watch_prs leads lead_limits merge mux t3code checks review",
            ),
            (
                "profiles.p",
                keys::<c::Profile>(),
                "kind args unset_env env env_file prefix cap fallback on_quota handoff_min host \
                 browser mcp review review_ready",
            ),
            (
                "merge",
                keys::<c::MergeConfig>(),
                "gate host up_to_date label_checks ends_older_runs repos",
            ),
            ("review", keys::<c::ReviewLimits>(), "max_waiting release"),
            ("tells", keys::<c::TellsConfig>(), "digest_sec"),
            (
                "coordinator",
                keys::<c::CoordinatorConfig>(),
                "rotate_at_tokens model mcp connectors rules cwd",
            ),
        ];
        for (table, mine, read) in tables {
            for key in mine {
                let path: Vec<String> = (table.split('.').filter(|t| !t.is_empty()))
                    .chain([key.as_str()])
                    .map(String::from)
                    .collect();
                assert!(
                    read.split_whitespace().any(|k| k == key) || refused(&path).is_some(),
                    "`{}` is new: add it to `REFUSED` with the newest release that refuses it",
                    path.join(".")
                );
            }
        }
    }

    #[test]
    fn only_what_an_older_release_refuses_goes_and_comments_stay() {
        let (new, gone) = taken_out(FILE).unwrap();
        assert_eq!(
            new,
            "# mine\nbrief = \"b.md\"\n\n[merge]\n# who says yes\nhost = \"h\"\n\n[merge.repos.\"o/r\"]\n\n\
             [review]\nrelease = \"ready\"\n\n[tells]\n\n[coordinator]\n\n# a model by role\n\n\n\
             [profiles.opus]\nkind = \"claude\"\n"
        );
        let lines: Vec<(usize, &str)> = gone.iter().map(|g| (g.line, g.shown.as_str())).collect();
        assert_eq!(lines[0], (6, "[merge] mode = \"ask\""));
        assert_eq!(lines.len(), 8, "{lines:?}");
        assert_eq!(taken_out(&new).unwrap(), (new, Vec::new()), "a second run");
        assert_eq!(
            merge_choices(FILE),
            ["Ask me every time", "The fleet does not merge"]
        );
    }

    #[test]
    fn a_take_not_undone_is_one_listed_or_a_file_nothing_can_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rules-taken.json");
        assert!(!taken(&file));
        for (text, not_undone) in [
            (r#"{"takes": []}"#, false),
            (r#"{"takes": [{"phase": "taken"}]}"#, true),
            ("half", true),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(taken(&file), not_undone, "{text}");
        }
    }

    #[test]
    fn a_key_beside_another_on_one_line_is_left_to_a_person() {
        let e = taken_out("tells = { quiet_to_leads = true, digest_sec = 3 }\n").unwrap_err();
        assert!(e.to_string().contains("by hand"), "{e}");
        let (new, gone) = taken_out("merge.mode = \"ask\"\nbrief = \"b\"").unwrap();
        assert_eq!((new.as_str(), gone.len()), ("brief = \"b\"", 1));
    }

    #[test]
    fn going_back_to_0_1_12_is_about_widen_and_not_about_classes() {
        let text = "[classes]\nstrong = [\"o\"]\n\n[widen]\nlimit = \"off\"\n\n\
                    [profiles.p]\nkind = \"claude\"\nwiden = { limit = \"off\" }\n";
        let (_, gone) = taken_out(text).unwrap();
        let of = |up_to| {
            let mine = gone.iter().filter(|g| g.up_to == up_to);
            mine.map(|g| g.shown.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(
            of("0.1.12"),
            ["[widen]", "[profiles.p] widen = { limit = \"off\" }"]
        );
        assert_eq!(of(BEFORE), ["[classes]"]);
        let found = Found {
            file: "/c/fleet.toml".into(),
            gone,
            repos: vec![("/r/fleet.toml".into(), theirs(text).unwrap())],
            ..Found::default()
        };
        let said = report(&found, false, "default");
        let at = |what: &str| said.find(what).unwrap_or_else(|| panic!("{what}: {said}"));
        assert!(at("goes back to 0.1.12 or older") < at("/c/fleet.toml: 0.1.12 and older refuse:"));
        assert!(at("[widen]") < at("/c/fleet.toml: 0.1.10 and older refuse:"));
        assert!(at("/c/fleet.toml: 0.1.10 and older refuse:") < at("[classes]"));
        at(
            "   Going back to 0.1.12 only? Take out just its lines, by hand: it reads the others, \
             and they still count there. `--apply` takes all of them out.\n",
        );
        at(
            "/r/fleet.toml: 0.1.12 and older refuse [profiles.p.widen] limit, [widen]: take them out\n",
        );
        at("/r/fleet.toml: 0.1.10 and older refuse [classes]: take them out\n");
    }

    #[test]
    fn with_one_release_named_there_is_no_part_to_take_out_by_hand() {
        let found = Found {
            file: "/c/fleet.toml".into(),
            gone: taken_out("[widen]\nlimit = \"off\"\n").unwrap().1,
            ..Found::default()
        };
        let said = report(&found, false, "default");
        assert!(!said.contains("only?"), "{said}");
    }

    #[test]
    fn the_steps_stand_in_order_and_nothing_says_so() {
        let file = PathBuf::from("/c/fleet.toml");
        let none = Found {
            file: file.clone(),
            ..Default::default()
        };
        assert_eq!(
            report(&none, false, "default"),
            "/c/fleet.toml: nothing an older version refuses.\n"
        );
        let all = Found {
            file,
            gone: taken_out(FILE).unwrap().1,
            choices: merge_choices(FILE),
            chat: true,
            services: true,
            rules: false,
            coordinator: Some(("/c/coordinator.md".into(), false)),
            repos: vec![
                (
                    "/r/fleet.toml".into(),
                    theirs("brief = \"b\"\n[merge]\nmode = \"ask\"\ngate = \"g\"").unwrap(),
                ),
                ("/s/fleet.toml".into(), theirs("[roles").unwrap()),
                (
                    "/t/fleet.toml".into(),
                    theirs("[merge]\ngate = \"g\"").unwrap(),
                ),
            ],
        };
        let said = report(&all, false, "default");
        let at = |what: &str| said.find(what).unwrap_or_else(|| panic!("{what}: {said}"));
        assert!(at("does not install") < at("prepare-downgrade --apply"));
        assert!(at("goes too") < at("0.1.10 and older refuse"));
        assert!(at("further than 0.1.10") < at("move --to herdr"));
        assert!(at("move --to herdr") < at("--no-service"));
        at(COSTS);
        assert!(at("further than 0.1.10") < at("After 0.1.10 is installed"));
        assert!(at("mv '/c/coordinator.md'") < at("Run: agent-fleet init"));
        at("/r/fleet.toml: 0.1.10 and older refuse [merge] mode: take them out\n");
        at("/s/fleet.toml: cannot be read");
        at("/t/fleet.toml: no `brief`, so 0.1.10 refuses it\n");
        at("/t/fleet.toml: no profiles and rules of its own");
        assert!(said.ends_with("Nothing is changed.\n"));
        let other = report(&all, false, "dev");
        for command in ["prepare-downgrade", "coordinator", "setup", "init"] {
            assert!(
                other.contains(&format!("agent-fleet --instance dev {command}")),
                "{command}: {other}"
            );
        }
        assert_eq!(
            theirs("ready = \"make\""),
            None,
            "an addition needs no brief"
        );
    }

    /// 0.1.10 takes nothing from the machine's file for a repository that has its own.
    #[test]
    fn a_repositorys_file_without_its_own_profiles_or_rules_is_named() {
        let lacks = |text: &str| match theirs(text) {
            Some(Theirs::Refused {
                no_brief, lacks, ..
            }) => (no_brief, lacks),
            other => panic!("{text}: {other:?}"),
        };
        let both = Some("profiles and rules");
        assert_eq!(lacks("brief = \"b\""), (false, both), "brief alone");
        assert_eq!(
            lacks("brief = \"b\"\n[profiles.p]\nkind = \"claude\""),
            (false, Some("rules"))
        );
        assert_eq!(lacks(""), (true, both));
    }

    #[test]
    fn a_coordinator_text_is_named_where_it_says_estimate_and_moved_only_if_unedited() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("coordinator.md");
        assert_eq!(coordinator(dir.path()), None);
        for (text, found) in [
            (crate::setup::COORDINATOR, Some(false)),
            ("mine: say --estimate", Some(true)),
            ("mine", None),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(coordinator(dir.path()).map(|c| c.1), found);
        }
    }

    #[test]
    fn a_take_to_undo_or_an_edited_text_moves_nothing_and_needs_no_older_program() {
        let found = |rules, edited| Found {
            file: "/c/fleet.toml".into(),
            rules,
            coordinator: Some(("/c/coordinator.md".into(), edited)),
            ..Found::default()
        };
        for edited in [false, true] {
            let said = report(&found(true, edited), false, "dev");
            let at = |what: &str| said.find(what).unwrap_or_else(|| panic!("{what}: {said}"));
            assert!(
                at("rules --undo --all")
                    < at(
                        "After the undo, run `agent-fleet --instance dev prepare-downgrade` again"
                    )
            );
            for not in ["mv '", " init", "is installed", "is your own"] {
                assert!(!said.contains(not), "{not}: {said}");
            }
        }
        assert!(
            report(&found(true, false), false, "dev")
                .contains("agent-fleet --instance dev rules --undo --all")
        );
        let said = report(&found(false, true), false, "default");
        assert!(said.contains("is your own and names --estimate"), "{said}");
        assert!(!said.contains("nothing an older version refuses"), "{said}");
        assert!(
            !said.contains("is installed") && !said.contains("mv '"),
            "{said}"
        );
    }

    #[test]
    fn the_old_file_is_kept_beside_and_a_link_is_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.toml");
        let link = dir.path().join("fleet.toml");
        std::fs::write(&real, "old").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let first = replace(&link, "old", "new").unwrap();
        let second = replace(&link, "new", "newer").unwrap();
        assert_eq!(first, dir.path().join("fleet.toml.before-downgrade"));
        assert_eq!(second, dir.path().join("fleet.toml.before-downgrade.2"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "newer");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    }
}
