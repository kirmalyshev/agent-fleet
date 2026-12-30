//! `fleet.toml` per key (#2823): the machine's section for the repository, the repository's file,
//! the machine's file, built in; the first that has the key wins. Before, a repository's own file
//! and a `[merge.repos]` table were each read whole. Where the new reading would loosen a gate or
//! a protection, the old value stays and is named (`Difference::held`).

use std::collections::BTreeSet;
use std::path::Path;

use toml::{Table, Value};

use super::{DEFAULT_MAX_LOAD_PER_CORE, DEFAULT_MIN_DISK_FREE_GB, DEFAULT_MIN_MEMORY_FREE_GB};

/// Where a value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    MachineRepo,
    Repository,
    Machine,
}

impl Source {
    pub fn words(self) -> &'static str {
        match self {
            Source::MachineRepo => "the machine's section for the repository",
            Source::Repository => "the repository's fleet.toml",
            Source::Machine => "the machine's fleet.toml",
        }
    }
}

/// One key the old reading and the new one disagree on.
#[derive(Debug, Clone, PartialEq)]
pub struct Difference {
    pub key: String,
    /// The old reading's value; `None`: the key was unset (built in).
    pub before: Option<String>,
    /// What the new reading finds, and where.
    pub after: String,
    pub from: Source,
    /// Why `after` is not taken and `before` stays.
    pub held: Option<&'static str>,
    /// What is wrong with taking it, for a value that is taken.
    pub note: Option<&'static str>,
}

impl std::fmt::Display for Difference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let before = self.before.as_deref().unwrap_or("unset (built in)");
        let (key, after, from) = (&self.key, &self.after, self.from.words());
        match self.held {
            None => {
                write!(f, "{key}: before {before}, after {after}, from {from}")?;
                match self.note {
                    Some(note) => write!(f, "; {note}"),
                    None => Ok(()),
                }
            }
            Some(why) => write!(
                f,
                "{key}: stays {before}; {after} from {from} is not taken: {why}"
            ),
        }
    }
}

/// Tables of named entries: a name is one key, and its entry comes whole from one file.
const NAMED: [&str; 2] = ["profiles", "vars"];
/// Tables of settings: each of their keys is one.
const SETTINGS: [&str; 8] = [
    "orphan_pr",
    "widen",
    "idle",
    "slow",
    "checks",
    "review",
    "roles",
    "decide",
];
/// Keys that come whole from one file.
const SCALARS: [&str; 11] = [
    "session",
    "base",
    "max_load_per_core",
    "min_disk_free_gb",
    "min_memory_free_gb",
    "max_swap_used_gb",
    "brief",
    "ready",
    "retire_patches",
    "review_brief",
    "rules",
];

fn shown(v: &Value) -> String {
    match v {
        Value::Table(_) => "set".into(),
        Value::Array(a) if a.iter().any(Value::is_table) => format!("{} entries", a.len()),
        v => v.to_string(),
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
}

/// Whether `value` of `key` is what is built in: a file that writes it says nothing new.
fn is_built_in(key: &str, value: &Value) -> bool {
    let is_number = |n: f64| number(value) == Some(n);
    match key {
        "max_load_per_core" => is_number(DEFAULT_MAX_LOAD_PER_CORE),
        "min_disk_free_gb" => is_number(DEFAULT_MIN_DISK_FREE_GB),
        "min_memory_free_gb" => is_number(DEFAULT_MIN_MEMORY_FREE_GB),
        "base" => value.as_str() == Some(super::default_base().as_str()),
        "retire.transcripts" | "review.release" => value.as_str() == Some("keep"),
        "idle.auto_retire" => value.as_bool() == Some(true),
        "idle.stale_min" => is_number(super::IdleConfig::default().stale_min as f64),
        "orphan_pr.apply" => value.as_bool() == Some(false),
        "orphan_pr.days" => is_number(super::default_days().into()),
        "orphan_pr.guarded" => list(Some(value)) == guarded_built_in(),
        _ => false,
    }
}

fn guarded_built_in() -> Vec<Value> {
    super::default_guarded()
        .into_iter()
        .map(Value::String)
        .collect()
}

fn list(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

/// Why the machine's `value` of `key` would loosen a protection the repository's file has today
/// by leaving `key` out. `applies`: that file has `[orphan_pr] apply = true`.
fn loosens(key: &str, value: &Value, has_ready_sh: bool, applies: bool) -> Option<&'static str> {
    let looser = |limit: f64, higher_is_looser: bool| {
        number(value).is_some_and(|n| match higher_is_looser {
            true => n > limit,
            false => n < limit,
        })
    };
    match key {
        "max_load_per_core" if looser(DEFAULT_MAX_LOAD_PER_CORE, true) => {
            Some("it lets a busier host take a spawn")
        }
        "min_disk_free_gb" if looser(DEFAULT_MIN_DISK_FREE_GB, false) => {
            Some("it lets a fuller disk take a spawn")
        }
        "min_memory_free_gb" if looser(DEFAULT_MIN_MEMORY_FREE_GB, false) => {
            Some("it lets a host with less memory take a spawn")
        }
        "ready" if has_ready_sh => Some("the checkout has its own .agent-fleet/ready.sh"),
        "retire.script" => Some("it replaces how this repository's worktrees are retired"),
        "retire.transcripts" if value.as_str() == Some("delete") => {
            Some("it deletes transcripts that are kept today")
        }
        "review.release" if value.as_str() == Some("ready") => {
            Some("it closes panes that stay open today")
        }
        "orphan_pr.apply" if value.as_bool() == Some(true) => Some("it closes pull requests"),
        "orphan_pr.days" if applies && looser(super::default_days().into(), false) => {
            Some("it closes pull requests sooner")
        }
        "orphan_pr.guarded"
            if applies
                && !guarded_built_in()
                    .iter()
                    .all(|g| list(Some(value)).contains(g)) =>
        {
            Some("a pull request that waits for a person today would be closed")
        }
        "chores" => Some("it starts commands and spawns for this repository"),
        _ => None,
    }
}

/// `retire` as its table, whichever way it is written.
fn retire_table(v: Option<&Value>) -> Table {
    match v {
        Some(Value::Table(t)) => t.clone(),
        Some(v) => Table::from_iter([("script".to_string(), v.clone())]),
        None => Table::new(),
    }
}

fn prefix(profile: &Value) -> &str {
    profile.get("prefix").and_then(Value::as_str).unwrap_or("")
}

/// A repository's own file over the machine's, per key. `machine_dir` holds the machine's file,
/// and a template it names stays there. `[merge]` is read apart (`merge_layers`), and every table
/// only the machine's file is read for stays as the repository's file has it.
pub(crate) fn over_machine(
    repo: &Table,
    machine: &Table,
    machine_dir: &Path,
    has_ready_sh: bool,
) -> (Table, Vec<Difference>) {
    let mut out = repo.clone();
    let mut found = Vec::new();
    let applies = repo
        .get("orphan_pr")
        .and_then(|t| t.get("apply"))
        .and_then(Value::as_bool)
        == Some(true);
    let mut note = |key: String, after: &Value, held| {
        found.push(Difference {
            key,
            before: None,
            after: shown(after),
            from: Source::Machine,
            held,
            note: None,
        });
    };
    for key in SCALARS {
        let Some(value) = machine.get(key).filter(|_| !repo.contains_key(key)) else {
            continue;
        };
        if is_built_in(key, value) {
            continue;
        }
        let held = loosens(key, value, has_ready_sh, applies);
        note(key.into(), value, held);
        if held.is_none() {
            let value = match (key, value.as_str()) {
                ("brief" | "review_brief", Some(file)) => {
                    Value::String(machine_dir.join(file).to_string_lossy().into_owned())
                }
                _ => value.clone(),
            };
            out.insert(key.into(), value);
        }
    }
    for table in NAMED.into_iter().chain(SETTINGS) {
        let Some(theirs) = machine.get(table).and_then(Value::as_table) else {
            continue;
        };
        let mut ours = repo
            .get(table)
            .and_then(Value::as_table)
            .cloned()
            .unwrap_or_default();
        for (name, value) in theirs {
            // `[idle.repos]` is the machine's word, read from its file apart.
            if ours.contains_key(name) || (table == "idle" && name == "repos") {
                continue;
            }
            let key = format!("{table}.{name}");
            if is_built_in(&key, value) {
                continue;
            }
            let mut held = loosens(&key, value, has_ready_sh, applies);
            if table == "profiles"
                && !prefix(value).is_empty()
                && ours.values().any(|p| prefix(p) == prefix(value))
            {
                held = Some("its prefix is another profile's here");
            }
            note(key, value, held);
            if held.is_none() {
                ours.insert(name.clone(), value.clone());
            }
        }
        if !ours.is_empty() {
            out.insert(table.into(), Value::Table(ours));
        }
    }
    let theirs = retire_table(machine.get("retire"));
    let mut ours = retire_table(repo.get("retire"));
    for (name, value) in &theirs {
        // `by_agents` is the machine's alone, read from its own file: no repository gains it.
        if name == "by_agents" || ours.contains_key(name) {
            continue;
        }
        let key = format!("retire.{name}");
        if is_built_in(&key, value) {
            continue;
        }
        let held = loosens(&key, value, has_ready_sh, applies);
        note(key, value, held);
        if held.is_none() {
            ours.insert(name.clone(), value.clone());
        }
    }
    if !ours.is_empty() {
        out.insert("retire".into(), Value::Table(ours));
    }
    if let Some(chores) = machine.get("chores")
        && !repo.contains_key("chores")
    {
        let held = loosens("chores", chores, false, applies);
        note("chores".into(), chores, held);
    }
    // What the machine's rules name in `repos` is checked against its `[repos]`.
    if let Some(repos) = machine.get("repos")
        && !out.contains_key("repos")
    {
        out.insert("repos".into(), repos.clone());
    }
    // What the machine leaves to the person, a repository's file does not hand to a lead.
    let you = |v: &Value| v.as_str() == Some("you");
    if let (Some(Value::Table(theirs)), Some(Value::Table(ours))) =
        (machine.get("decide"), out.get_mut("decide"))
    {
        for (name, value) in theirs {
            let Some(own) = ours.get_mut(name).filter(|own| you(value) && !you(own)) else {
                continue;
            };
            found.push(Difference {
                key: format!("decide.{name}"),
                before: Some(value.to_string()),
                after: own.to_string(),
                from: Source::Repository,
                held: Some("it takes a decision from you"),
                note: None,
            });
            *own = value.clone();
        }
    }
    (out, found)
}

/// The machine's two places for one repository's `[merge]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Under {
    /// `[merge.repos."owner/repo"]`.
    pub section: Option<Table>,
    /// `[merge]` without `repos`.
    pub wide: Table,
}

/// The `[merge]` keys a repository merges by. `section`: the machine's
/// `[merge.repos."owner/repo"]`. `repo`: the `[merge]` of the repository's own file, when it has
/// a whole one. `wide`: the machine's `[merge]` without `repos`.
pub(crate) fn merge_layers(
    section: Option<&Table>,
    repo: Option<&Table>,
    wide: &Table,
) -> (Table, Vec<Difference>) {
    let empty = Table::new();
    // What was read whole before.
    let (old, old_from) = match (repo, section) {
        (Some(r), _) => (r, Source::Repository),
        (None, Some(s)) => (s, Source::MachineRepo),
        (None, None) => (wide, Source::Machine),
    };
    let layers = [
        (section.unwrap_or(&empty), Source::MachineRepo),
        (repo.unwrap_or(&empty), Source::Repository),
        (wide, Source::Machine),
    ];
    let mut out = Table::new();
    let mut found = Vec::new();
    // A key is decided by the first layer that has it, also when nothing is set for it.
    let mut decided = BTreeSet::new();
    for (layer, from) in layers {
        for (key, value) in layer {
            if !decided.insert(key.as_str()) {
                continue;
            }
            let before = old.get(key);
            let mut take = Some(value);
            if before != Some(value) && !(from == old_from && before.is_some()) {
                let held = merge_loosens(key, before, value);
                found.push(Difference {
                    key: format!("merge.{key}"),
                    before: before.map(shown_checks),
                    after: shown_checks(value),
                    from,
                    held,
                    note: None,
                });
                if held.is_some() {
                    take = before;
                }
            }
            if let Some(v) = take {
                out.insert(key.clone(), v.clone());
            }
        }
    }
    // A repository's own file makes the mode of all the machine's projects stricter, never
    // looser (#2823). The machine's section for the repository still counts first.
    let strictness = |t: &Table| {
        let word = t.get("mode").and_then(Value::as_str);
        word.map(super::MergeMode::of)
    };
    let from_repo = !section.is_some_and(|s| s.contains_key("mode"));
    if let Some(theirs) = repo.and_then(strictness)
        && let Some(ours) = strictness(wide)
        && from_repo
        && theirs < ours
        && let Some(value) = wide.get("mode")
    {
        found.retain(|d| d.key != "merge.mode");
        found.push(Difference {
            key: "merge.mode".into(),
            before: Some(value.to_string()),
            after: repo
                .and_then(|r| r.get("mode"))
                .map_or_else(String::new, ToString::to_string),
            from: Source::Repository,
            held: Some("it merges with less of a yes"),
            note: None,
        });
        out.insert("mode".into(), value.clone());
    }
    (out, found)
}

/// `label_checks` entries are tables, and which check they ask for is what matters.
fn shown_checks(v: &Value) -> String {
    match v {
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(|e| e.as_table().map_or_else(
                    || e.to_string(),
                    |t| t.to_string().trim().replace('\n', " ")
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        v => v.to_string(),
    }
}

fn merge_loosens(key: &str, before: Option<&Value>, after: &Value) -> Option<&'static str> {
    match key {
        "gate" if before.is_some() && before != Some(after) => Some("it replaces the gate"),
        "up_to_date"
            if before.and_then(Value::as_bool) == Some(true) && after.as_bool() == Some(false) =>
        {
            Some("a head behind its base would merge")
        }
        "label_checks" => {
            let new = list(Some(after));
            (!list(before).iter().all(|c| new.contains(c))).then_some("a check fewer")
        }
        "ends_older_runs" => {
            let old = list(before);
            (!list(Some(after)).iter().all(|w| old.contains(w)))
                .then_some("it cancels runs that run to their end today")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(src: &str) -> Table {
        src.parse().unwrap()
    }

    fn held(found: &[Difference]) -> Vec<&str> {
        let held = found.iter().filter(|d| d.held.is_some());
        held.map(|d| d.key.as_str()).collect()
    }

    #[test]
    fn a_listed_repository_with_no_gate_of_its_own_keeps_the_machine_wide_one() {
        let wide = table("gate = \"wide.sh\"\nhost = \"box\"\n");
        let section = table("host = \"other\"\n");
        let (got, found) = merge_layers(Some(&section), None, &wide);
        assert_eq!(got["gate"].as_str(), Some("wide.sh"));
        assert_eq!(got["host"].as_str(), Some("other"));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].to_string(),
            "merge.gate: before unset (built in), after \"wide.sh\", from the machine's fleet.toml"
        );
    }

    #[test]
    fn the_section_then_the_repository_then_the_machine_has_the_key() {
        let wide = table("host = \"wide\"\n");
        let repo = table("host = \"repo\"\n");
        let section = table("host = \"section\"\n");
        let at = |s, r| {
            merge_layers(s, r, &wide).0["host"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(at(Some(&section), Some(&repo)), "section");
        assert_eq!(at(None, Some(&repo)), "repo");
        assert_eq!(at(None, None), "wide");
    }

    #[test]
    fn nothing_that_loosens_the_merge_is_taken() {
        let repo = table(
            "gate = \"own.sh\"\nup_to_date = true\nlabel_checks = [{ label = \"mac\", check = \"b\" }]\n",
        );
        let section = table("gate = \"other.sh\"\nup_to_date = false\nlabel_checks = []\n");
        let wide = table("ends_older_runs = [\"Rust\"]\n");
        let (got, found) = merge_layers(Some(&section), Some(&repo), &wide);
        assert_eq!(got["gate"].as_str(), Some("own.sh"));
        assert_eq!(got["up_to_date"].as_bool(), Some(true));
        assert_eq!(got["label_checks"], repo["label_checks"]);
        assert!(!got.contains_key("ends_older_runs"), "{got:?}");
        let mut keys = held(&found);
        keys.sort();
        assert_eq!(
            keys,
            [
                "merge.ends_older_runs",
                "merge.gate",
                "merge.label_checks",
                "merge.up_to_date"
            ]
        );
    }

    #[test]
    fn a_stricter_value_of_the_section_is_taken() {
        let repo = table("up_to_date = false\n");
        let section = table("up_to_date = true\ngate = \"g.sh\"\n");
        let (got, found) = merge_layers(Some(&section), Some(&repo), &Table::new());
        assert_eq!(got["up_to_date"].as_bool(), Some(true));
        assert_eq!(got["gate"].as_str(), Some("g.sh"));
        assert!(held(&found).is_empty());
    }

    #[test]
    fn a_repository_file_takes_what_it_lacks_from_the_machines() {
        let repo = table(
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nprefix = \"p-\"\n[idle]\nstale_min = 5\n",
        );
        let machine = table(
            "brief = \"m.md\"\nreview_brief = \"rv.md\"\nbase = \"origin/dev\"\nmax_load_per_core = 1.0\n[profiles.p]\nkind = \"codex\"\n[profiles.q]\nkind = \"codex\"\nprefix = \"q-\"\n[idle]\nstale_min = 50\nexempt = [\"a\"]\n",
        );
        let (got, found) = over_machine(&repo, &machine, Path::new("/m"), false);
        assert_eq!(got["brief"].as_str(), Some("b.md"));
        assert_eq!(got["review_brief"].as_str(), Some("/m/rv.md"));
        assert_eq!(got["base"].as_str(), Some("origin/dev"));
        assert_eq!(got["max_load_per_core"].as_float(), Some(1.0));
        assert_eq!(got["profiles"]["p"]["kind"].as_str(), Some("claude"));
        assert_eq!(got["profiles"]["q"]["kind"].as_str(), Some("codex"));
        assert_eq!(got["idle"]["stale_min"].as_integer(), Some(5));
        assert!(held(&found).is_empty(), "{found:?}");
        assert!(found.iter().all(|d| d.key != "brief"));
    }

    #[test]
    fn nothing_of_the_machines_that_loosens_a_protection_is_taken() {
        let repo = table("brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\nprefix = \"p-\"\n");
        let machine = table(
            "max_load_per_core = 9.0\nmin_disk_free_gb = 1\nmin_memory_free_gb = 0.5\nready = \"r.sh\"\nretire = \"x.sh\"\n[chores]\n[review]\nrelease = \"ready\"\n[idle]\nauto_retire = true\n[orphan_pr]\napply = true\n[profiles.other]\nkind = \"codex\"\nprefix = \"p-\"\n",
        );
        let (got, found) = over_machine(&repo, &machine, Path::new("/m"), true);
        assert_eq!(got, repo);
        assert_eq!(held(&found).len(), found.len(), "{found:?}");
        // `idle.auto_retire = true` is what is built in, so it is no finding.
        assert_eq!(found.len(), 9, "{found:?}");
    }

    #[test]
    fn a_value_that_is_built_in_differs_in_nothing() {
        let machine = table(
            "max_load_per_core = 2\nmin_disk_free_gb = 5.0\nbase = \"origin/main\"\nretire = { transcripts = \"keep\" }\n[review]\nrelease = \"keep\"\n[idle]\nauto_retire = true\nstale_min = 20\n[orphan_pr]\napply = false\ndays = 3\n",
        );
        let (got, found) = over_machine(&Table::new(), &machine, Path::new("/m"), false);
        assert_eq!((got, found), (Table::new(), Vec::new()));
    }

    #[test]
    fn a_repository_that_closes_pull_requests_keeps_how_soon_and_which() {
        let machine = table("[orphan_pr]\ndays = 1\nguarded = [\"docs/\"]\n");
        let applies = table("[orphan_pr]\napply = true\n");
        let (got, found) = over_machine(&applies, &machine, Path::new("/m"), false);
        assert_eq!(got, applies);
        assert_eq!(held(&found), ["orphan_pr.days", "orphan_pr.guarded"]);
        let (got, found) = over_machine(&Table::new(), &machine, Path::new("/m"), false);
        assert_eq!(got["orphan_pr"]["days"].as_integer(), Some(1));
        assert!(held(&found).is_empty());
    }

    #[test]
    fn the_machines_leave_to_retire_is_no_repositorys_gain() {
        let machine = table("[retire]\nby_agents = true\n");
        let (got, found) = over_machine(&Table::new(), &machine, Path::new("/m"), false);
        assert!(found.is_empty(), "{found:?}");
        assert!(!got.contains_key("retire"), "{got:?}");
    }

    /// A repository makes the machine-wide mode stricter, never looser; the machine's section
    /// for the repository counts first (#2823).
    #[test]
    fn a_repositorys_file_only_strengthens_the_merge_mode() {
        let t = |mode: &str| Table::from_iter([("mode".to_string(), Value::String(mode.into()))]);
        let got = |section: Option<&Table>, repo: &Table, wide: &Table| {
            let (keys, found) = merge_layers(section, Some(repo), wide);
            let mode = keys["mode"].as_str().unwrap().to_string();
            (mode, found.iter().any(|d| d.held.is_some()))
        };
        assert_eq!(got(None, &t("leads"), &t("ask")), ("ask".into(), true));
        assert_eq!(got(None, &t("never"), &t("ask")), ("never".into(), false));
        assert_eq!(
            got(None, &t("leads"), &Table::new()),
            ("leads".into(), false)
        );
        assert_eq!(
            got(Some(&t("leads")), &t("never"), &t("ask")),
            ("leads".into(), false)
        );
    }

    /// #2823: `[decide]` is read key by key, and a repository's file only keeps more for you.
    #[test]
    fn a_repositorys_decide_keys_go_over_the_machines_and_never_take_from_you() {
        let repo = table("[decide]\ndeploy = \"lead\"\ncode = \"you\"\n");
        let machine = table("[decide]\ndeploy = \"you\"\ncode = \"lead\"\nuser_sees = \"lead\"\n");
        let (got, found) = over_machine(&repo, &machine, Path::new("/m"), false);
        let word = |k: &str| got["decide"][k].as_str().unwrap().to_string();
        assert_eq!(
            (word("deploy"), word("code"), word("user_sees")),
            ("you".into(), "you".into(), "lead".into())
        );
        assert_eq!(held(&found), ["decide.deploy"]);
    }
}
