//! `<checkout>/.agent-fleet/fleet.toml`, or the machine's: its shape (`FleetConfig`, `Profile`,
//! `Rule`), its validation, and which file a CLI or a host reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::event::Level;
use crate::program::account::own_account;
use crate::program::start::{browser_arg_conflict, chosen_log, claude_setup};

pub(crate) mod layers;
mod machine;
mod project;
mod roles;

pub(crate) use machine::*;
pub(crate) use project::*;
#[allow(unused_imports)] // `Model` and `SetIn` are the board's (#2823, part 14)
pub use roles::{Class, Classes, Estimate, Model, Role, Roles, SetIn, word};

/// `brief` is required; `session` defaults to the caller's herdr session, `base` to `origin/main`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetConfig {
    /// The herdr session agents run in; absent, the session the CLI runs in (`with_session`).
    #[serde(default = "default_session")]
    pub session: String,
    /// The branch point for a new worktree.
    #[serde(default = "default_base")]
    pub base: String,
    /// Refuse a host whose 5-minute load per online core is above this; when the rule leaves
    /// the host open, take a host under the limit instead. Default 2.0.
    #[serde(default = "default_max_load_per_core")]
    pub max_load_per_core: f64,
    /// Refuse a host whose last statvfs sample leaves less than this many GB free. Default 5.
    #[serde(default = "default_min_disk_free_gb")]
    pub min_disk_free_gb: f64,
    /// Refuse a host whose last heartbeat leaves less than this many GB of memory available.
    /// Default 2.
    #[serde(default = "default_min_memory_free_gb")]
    pub min_memory_free_gb: f64,
    /// Refuse a host using more than this many GB of swap: a swapping host refuses spawns.
    /// Off by default — cold swap use says nothing about thrashing; set it on a host that
    /// actually swaps under load.
    #[serde(default)]
    pub max_swap_used_gb: Option<f64>,
    /// The brief template next to fleet.toml; `@@KEY@@` placeholders.
    pub brief: String,
    /// A script run inside a NEW worktree with its path as $1, before the agent starts.
    #[serde(default)]
    pub ready: Option<String>,
    /// A script run with a closed agent's worktree path as $1, symmetric to `ready`: its pane
    /// closed any way (close, kill, crash, a handoff's final agent, a failed spawn). It refuses
    /// what it must keep (a dirty tree, unpushed commits); the host reports that, never forces.
    /// The `[retire]` table form also turns `transcripts` on — TOML cannot hold both spellings
    /// for one key, so the table carries the hook as `script`.
    #[serde(default)]
    pub retire: Option<Retire>,
    /// Where `agent-fleet retire --decide=stash` writes a closed worktree's uncommitted changes
    /// as a patch before retiring it: an absolute path or `~/…`; default `retired-patches` in
    /// the instance's data dir.
    #[serde(default)]
    pub retire_patches: Option<String>,
    /// The reviewer brief template next to fleet.toml, for a profile's `review`; absent, the
    /// generic one (`review::GENERIC`).
    #[serde(default)]
    pub review_brief: Option<String>,
    /// Extra brief tokens.
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    /// `[classes]`: the profiles of each class, a model by role (#2823). Read now; setup writes
    /// none.
    #[serde(default)]
    pub classes: Classes,
    /// `[roles]`: a role's class where it is not the built-in one.
    #[serde(default)]
    pub roles: Roles,
    /// The roles the repository's own file sets.
    #[serde(skip)]
    // lint-allow(wire): skipped by serde, so no file has the key.
    pub repo_roles: std::collections::BTreeSet<Role>,
    /// First match wins; a rule with no `match` is the default.
    #[serde(default)]
    pub rules: Vec<Rule>,
    /// `[orphan_pr]`: which repos `doctor` looks at for PRs no live agent owns.
    #[serde(default)]
    pub orphan_pr: OrphanPrConfig,
    /// `[chores]`: the host's nudges, spawn queue and sweep command for this project.
    #[serde(default)]
    // lint-allow(wire): an old key; only the path of its type changed.
    pub chores: ChoresConfig,
    /// `[idle]`: when the host rings a lead about an idle agent, and whether it retires a
    /// finished one.
    #[serde(default)]
    pub idle: IdleConfig,
    /// `[widen]`: how far the fleet may let an agent go that keeps asking for permissions
    /// (#2894). Read now; nothing acts on it yet, and no writer writes it.
    #[serde(default)]
    #[allow(dead_code)]
    pub widen: WidenConfig,
    /// `[slow]`: when an open task outlives its expected duration.
    #[serde(default)]
    // lint-allow(wire): an old key; only the path of its type changed.
    pub slow: SlowConfig,
    /// `[tells]`: host-wide doorbell delivery. Only the machine's fleet.toml sets it.
    #[serde(default)]
    pub tells: TellsConfig,
    /// `[hub]`: the hub's own switches (`fleet_config::hub_config`). Only the machine's fleet.toml sets
    /// it; accepted and ignored in a checkout's.
    #[serde(default)]
    #[allow(dead_code)]
    pub hub: HubConfig,
    /// `[log]`: the daemons' own log file (`fleet_config::log_config`), of the machine's
    /// fleet.toml alone; accepted and ignored in a checkout's.
    #[serde(default)]
    #[allow(dead_code)]
    // lint-allow(wire): a table a person writes into the machine's file; GUIDE says to remove it before a rollback.
    pub log: LogConfig,
    /// `[phones]`: the port the hub opens for paired phones (`fleet_config::phones_config`).
    /// Read only from the machine's own fleet.toml. Untyped here: a later key inside it must not
    /// make this binary refuse the whole file.
    #[serde(default)]
    #[allow(dead_code)]
    pub phones: Option<toml::Value>,
    /// `[sweep]`: stale cargo target caches under disk pressure (the machine's fleet.toml only)
    /// and `clean`, a checkout's own cleanup argv, honored only from its committed file (#430).
    #[serde(default)]
    #[allow(dead_code)]
    pub sweep: SweepConfig,
    /// `[coordinator]`: the root coordinator's upkeep. Only the machine's fleet.toml sets it;
    /// a checkout's is parsed off but never read.
    #[serde(default)]
    #[allow(dead_code)]
    pub coordinator: CoordinatorConfig,
    /// `[coordinator_tick]`: the machine's scheduler-run coordinator probe. Ignored in a
    /// checkout's own fleet.toml, but accepted so the machine file remains a valid fleet config.
    #[serde(default)]
    #[allow(dead_code)]
    pub coordinator_tick: TickConfig,
    /// `[doctor]`: the machine's `heavy` limits (`setup::heavy_limits`). Ignored in a checkout's
    /// own fleet.toml, but accepted so the machine file remains a valid fleet config.
    #[serde(default)]
    #[allow(dead_code)]
    pub doctor: DoctorConfig,
    /// `[priority]`: whether agents' work runs below the person's programs (`lower_priority`).
    /// Only the machine's fleet.toml sets it; a checkout's is accepted and never read.
    #[serde(default)]
    #[allow(dead_code)]
    // lint-allow(wire): a key a person writes into the machine's file; GUIDE says to remove it before a rollback.
    pub priority: Option<toml::Value>,
    /// `[heavy]`: in the machine's fleet.toml, the heavy-job queue (`fleet_config::heavy_config`);
    /// in either file, heavy `commands` (`fleet_config::heavy_commands`, `repo_heavy_commands`).
    /// Both read the file themselves, so nothing reads this field.
    #[serde(default)]
    #[allow(dead_code)]
    // lint-allow(wire): an old key; only the path of its type changed.
    pub heavy: Option<HeavyConfig>,
    /// `[comeback]`: the switch of the return after a crash (#2215), in the machine's fleet.toml
    /// (`fleet_config::comeback_start`). Untyped: a later key in it must not refuse the file.
    #[serde(default)]
    #[allow(dead_code)]
    // lint-allow(wire): a table a person writes into the machine's file, read before it is used.
    pub comeback: Option<toml::Value>,
    /// `[repos]`: `owner/repo` → this machine's checkout. Read only from the machine's own
    /// fleet.toml (`agent-fleet repo add`); ignored in a checkout's. The host reads it through
    /// `fleet_config::registered`, which needs no valid rules.
    #[serde(default)]
    #[allow(dead_code)]
    pub repos: BTreeMap<String, PathBuf>,
    /// `[forge."owner/repo"]` (`fleet_config::forge_kinds`): where a repository is, when its
    /// checkout's origin does not say it. Read only from the machine's own fleet.toml; raw, and
    /// accepted and ignored in a checkout's, as `phones` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub forge: Option<toml::Value>,
    /// `[limits]` (`limits::read`): what agents may hold on this machine. Read only from the
    /// machine's own fleet.toml; raw, and accepted and ignored in a checkout's, as `phones` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub limits: Option<toml::Value>,
    /// `[prices."<model>"]`: rows over `src/prices.toml` (#1721). Read only from the machine's
    /// own fleet.toml; raw, and accepted and ignored in a checkout's, as `phones` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub prices: Option<toml::Value>,
    /// `[update]` (`fleet_config::update_config`): what this machine's self-update takes. Read
    /// only from the machine's own fleet.toml; raw, and accepted and ignored in a checkout's, as
    /// `phones` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub update: Option<toml::Value>,
    /// `[watch_prs]` (`fleet_config::watch_prs`). Read only from the machine's own fleet.toml; accepted
    /// and ignored in a checkout's, as `repos` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub watch_prs: WatchPrs,
    /// `[leads."owner/repo"]`: the repository's standing lead (#1265). Read only from the
    /// machine's own fleet.toml: by its host (`standing::serve`), which declares it to the hub and
    /// starts it when it is missing, and by `doctor` (`fleet_config::leads`). Ignored in a checkout's.
    #[serde(default)]
    pub leads: BTreeMap<String, LeadDecl>,
    /// `[lead_limits."owner/repo"]`: when a lead of the repository is overloaded (#2009). Read
    /// by `agent-fleet leads` from the machine's own fleet.toml; ignored in a checkout's.
    #[serde(default)]
    #[allow(dead_code)]
    pub lead_limits: BTreeMap<String, LeadLimits>,
    /// `[merge]`: `agent-fleet merge`'s gate and host. `merge` reads it from the PR's base
    /// branch through `gh`, never from this copy, so a PR cannot change its own gate; the machine's
    /// own copy is the fallback for a repository with no fleet.toml on its base (#1051).
    #[serde(default)]
    #[allow(dead_code)]
    pub merge: MergeConfig,
    /// `mux`: the multiplexer this machine's host runs agents in (`fleet_config::mux_kind`). Read only
    /// from the machine's own fleet.toml; accepted and ignored in a checkout's, as `repos` is, so
    /// the machine file stays a valid `FleetConfig`.
    #[serde(default)]
    #[allow(dead_code)]
    pub mux: MuxKind,
    /// `[t3code]`: where T3 Code is, for `mux = "t3code"` (`fleet_config::t3code_config`). Read only
    /// from the machine's own fleet.toml, as `mux` is.
    #[serde(default)]
    #[allow(dead_code)]
    pub t3code: Option<T3Config>,
    /// `[decide]`: `user_sees`, `deploy`, `test_server`, `code` = `"you"` or `"lead"` (#2823).
    /// Any word and any other key load. [`crate::decide::answers`] alone says what they do.
    #[allow(dead_code)] // read from the file's own text there
    #[serde(default)]
    pub decide: BTreeMap<String, toml::Value>,
    /// `[checks]`: the compiled-in check presets this project turns on (`ios_on`).
    #[serde(default)]
    pub checks: Checks,
    /// `[review]`: how far implementation may run ahead of review (#565).
    #[serde(default)]
    pub review: ReviewLimits,
}

/// Which open PRs of a repository the fleet watches (#1360).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Watch {
    /// The machine's `gh` account wrote it, or an agent of this fleet holds its head branch.
    #[default]
    Ours,
    All,
}

/// `[watch_prs]`: `owner/repo` → `"ours"` (the default) or `"all"`, read only from the
/// machine's own fleet.toml. Slugs compare without case.
#[derive(Debug, Clone, Default)]
pub struct WatchPrs(BTreeMap<String, Watch>);

impl WatchPrs {
    pub fn of(&self, repo: &str) -> Watch {
        let found = self.0.get(&repo.to_ascii_lowercase());
        found.copied().unwrap_or_default()
    }
}

impl<'de> Deserialize<'de> for WatchPrs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let mut out = BTreeMap::new();
        for (repo, value) in BTreeMap::<String, toml::Value>::deserialize(d)? {
            let watch = match value.as_str() {
                Some("ours") => Watch::Ours,
                Some("all") => Watch::All,
                _ => {
                    return Err(D::Error::custom(format!(
                        "watch_prs.\"{repo}\" must be \"ours\" or \"all\", got {value}"
                    )));
                }
            };
            if out.insert(repo.to_ascii_lowercase(), watch).is_some() {
                return Err(D::Error::custom(format!(
                    "watch_prs.\"{repo}\" is set twice: slugs compare without case"
                )));
            }
        }
        Ok(Self(out))
    }
}

/// fleet.toml's `[merge]`, read from the PR's base branch so a PR cannot change its own gate.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeConfig {
    /// A script in the repository, run in this machine's checkout with the head sha as $1.
    /// Absent: the repository's required CI checks decide.
    #[serde(default)]
    pub gate: Option<String>,
    /// The fleet host that runs the merge (and so the gate). Absent: the host the CLI runs on.
    #[serde(default)]
    pub host: Option<String>,
    /// Refuse a PR whose head does not contain the base's tip (#595). Set it only once every
    /// host runs a binary that knows the key: an older one refuses the whole table.
    #[serde(default)]
    pub up_to_date: bool,
    /// Checks a PR's labels ask for (#1563). Set it only once every machine that merges runs a
    /// binary that knows the key: an older one refuses the whole `[merge]`, so before a rollback
    /// the key comes out.
    #[serde(default)]
    pub label_checks: Vec<LabelCheck>,
    /// The workflows, by the name GitHub shows, whose push runs of a merge `merge --batch` cancels
    /// once it has merged over it (#2696). Off when empty: elsewhere a push run may be a deploy.
    /// Set it only once every machine that merges runs a binary that knows the key, as above.
    #[serde(default)]
    pub ends_older_runs: Vec<String>,
    /// Machine fleet.toml only (#1062): `[merge.repos."owner/repo"]`, a repository's own keys,
    /// over the repository's file and the machine-wide keys (`layers::merge_layers`). A
    /// repository's file refuses it.
    #[serde(default)]
    pub repos: BTreeMap<String, MergeConfig>,
    /// What the machine's file says under a repository's own, set by `merge::machine_config`.
    #[serde(skip)]
    // lint-allow(wire): never read from a file and never written.
    pub under: layers::Under,
    /// The gate comes from the machine-wide keys over a repository's own that set none, set
    /// where the two are read together (#2823): it adds to the checks and does not stand for them.
    #[serde(skip)]
    // lint-allow(wire): never read from a file and never written.
    pub gate_inherited: bool,
    /// The checkout and the base's tip, set by a merge on a server of its own: what a merge
    /// reads of the head comes from there and `gh` is not asked.
    #[serde(skip)]
    // lint-allow(wire): never read from a file and never written.
    pub on_server: Option<(std::path::PathBuf, String)>,
    /// Who says yes to a merge (#2823): `ask`, `visible`, `leads` or `never`, read by
    /// `mode()`. Absent: no program holds anyone to it. Read now, written by nothing yet: an
    /// older binary refuses the whole `[merge]` with it.
    #[serde(default)]
    pub mode: Option<String>,
    /// Filled from `[review]` of the same files, not a key of `[merge]`.
    #[serde(skip)]
    pub review: ReviewAsks,
}

/// Who says yes to a merge, the looser first: a stricter one compares greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MergeMode {
    /// The lead of the work, with the proofs.
    Leads,
    /// The operator for what users see, the lead for the rest.
    Visible,
    /// The operator, for that pull request at that head.
    Ask,
    /// The fleet merges nothing.
    Never,
}

impl MergeMode {
    /// A word this binary does not know is the careful mode.
    pub fn of(word: &str) -> Self {
        match word {
            "leads" => Self::Leads,
            "visible" => Self::Visible,
            "never" => Self::Never,
            _ => Self::Ask,
        }
    }

    pub fn known(word: &str) -> bool {
        ["ask", "visible", "leads", "never"].contains(&word)
    }
}

impl MergeConfig {
    /// Whether the gate alone proves a head of a repository that requires no check.
    pub(crate) fn gate_proves(&self) -> bool {
        self.gate.is_some() && !self.gate_inherited
    }

    pub(crate) fn mode(&self) -> Option<MergeMode> {
        self.mode.as_deref().map(MergeMode::of)
    }
}

/// A PR with `label` merges only when the newest run, at the head that merges, of `check` succeeded.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelCheck {
    pub label: String,
    pub check: String,
    /// A head with no run of the check passes: one the label starts only for some changes.
    #[serde(default)]
    pub if_run: bool,
}

/// `[idle]` in fleet.toml.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct IdleConfig {
    /// Minutes an agent may sit not working before its lead is rung `IDLE`/`HELD`; rung again
    /// (`HELD` with unchanged text is never rung again, #456).
    pub stale_min: u64,
    /// The `task.ended` retire (#903): the fleet retires a finished agent once its pane sat
    /// untouched `QUIET_BEFORE_RETIRE` (#1390). On by default; `false` turns it off. A repo
    /// whose fleet.toml does not load counts as `false`.
    pub auto_retire: bool,
    /// Agents never rung or retired: a name, or the basename of the worktree they work in.
    pub exempt: Vec<String>,
    /// `[idle.repos]`: `auto_retire` per repository, over both the line above and the
    /// repository's own fleet.toml. The host reads it from the machine's file only.
    pub repos: IdleRepos,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            stale_min: 20,
            auto_retire: true,
            exempt: Vec::new(),
            repos: Default::default(),
        }
    }
}

/// `[orphan_pr]` in fleet.toml.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrphanPrConfig {
    /// `owner/repo` list to look at; absent = the repos connected on this machine
    /// (`agent-fleet repo add`), filled in by `config_in`; empty = the check is off.
    #[serde(default)]
    pub repos: Option<Vec<String>>,
    /// Quiet this many days before a PR is an orphan.
    #[serde(default = "default_days")]
    pub days: u32,
    /// A PR touching one of these waits for a person. `dir/` is a prefix, anything else a file
    /// name (at any depth) or exact path.
    #[serde(default = "default_guarded")]
    pub guarded: Vec<String>,
    /// The host's watch loop runs the `doctor --apply` step itself (close superseded PRs, tell
    /// the root coordinator of the rest). Off unless set.
    #[serde(default)]
    pub apply: bool,
    /// The machine's `[watch_prs]`, filled in by `config_in`: no key of `[orphan_pr]`.
    #[serde(skip)]
    pub watch: WatchPrs,
}

fn default_days() -> u32 {
    3
}

fn default_guarded() -> Vec<String> {
    ["AGENTS.md", "CLAUDE.md", "README.md", "docs/", "schema/"]
        .map(String::from)
        .into()
}

impl OrphanPrConfig {
    /// The repos to look at; none when unset and not yet filled in.
    pub fn repos(&self) -> &[String] {
        self.repos.as_deref().unwrap_or_default()
    }
}

impl Default for OrphanPrConfig {
    fn default() -> Self {
        Self {
            repos: None,
            days: default_days(),
            guarded: default_guarded(),
            apply: false,
            watch: WatchPrs::default(),
        }
    }
}

/// `[idle.repos]`: `owner/repo` or `owner/*` → `{ auto_retire = … }`, the machine's word on the
/// `task.ended` retire of one repository (#1422). Read only from the machine's own fleet.toml
/// (`idle_repos`). Slugs compare without case.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IdleRepos(BTreeMap<String, bool>);

impl IdleRepos {
    /// The entry naming `repo`, else its owner's pattern, else none.
    pub fn auto_retire(&self, repo: &str) -> Option<bool> {
        let repo = repo.to_ascii_lowercase();
        let found = self.0.get(&repo).or_else(|| {
            let (owner, _) = repo.split_once('/')?;
            self.0.get(&format!("{owner}/*"))
        });
        found.copied()
    }
}

impl<'de> Deserialize<'de> for IdleRepos {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Entry {
            auto_retire: bool,
        }
        let mut out = BTreeMap::new();
        for (repo, value) in BTreeMap::<String, toml::Value>::deserialize(d)? {
            // A key that can match no repository would leave the default, on, in force.
            let slug = repo.split_once('/').is_some_and(|(owner, name)| {
                !owner.is_empty()
                    && !owner.contains('*')
                    && !name.is_empty()
                    && !name.contains('/')
                    && (name == "*" || !name.contains('*'))
            });
            if !slug {
                return Err(D::Error::custom(format!(
                    "idle.repos.\"{repo}\" must be \"owner/repo\" or \"owner/*\""
                )));
            }
            let entry: Entry = value.try_into().map_err(|e: toml::de::Error| {
                D::Error::custom(format!("idle.repos.\"{repo}\": {}", e.message()))
            })?;
            if out
                .insert(repo.to_ascii_lowercase(), entry.auto_retire)
                .is_some()
            {
                return Err(D::Error::custom(format!(
                    "idle.repos.\"{repo}\" is set twice: slugs compare without case"
                )));
            }
        }
        Ok(Self(out))
    }
}

/// `[review]` in fleet.toml.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewLimits {
    /// A new implementer spawn for the repository is queued while this many of its PRs wait for
    /// a review (flow state `Ready` or `InReview`). Absent: no limit.
    #[serde(default)]
    pub max_waiting: Option<usize>,
    /// `keep` (default) or `ready` (#566): whether a finished implementer that cannot run review
    /// subagents is released at READY (`review::release`).
    #[serde(default)]
    pub release: Release,
    /// Read for [`ReviewAsks`] (#2823); nothing writes them yet.
    #[serde(default)]
    #[allow(dead_code)] // read as `ReviewAsks`
    pub also: Option<String>,
    #[serde(default)]
    #[allow(dead_code)] // read as `ReviewAsks`
    pub readers: Option<usize>,
    #[serde(default)]
    #[allow(dead_code)] // read as `ReviewAsks`
    pub one_more_for: Vec<String>,
}

/// What `[review]` adds to the check of a PR (#2823). The machine's file and the base branch's
/// both count: a repository only adds.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ReviewAsks {
    /// A file added to the reviewer's brief.
    pub also: Option<String>,
    /// How many agents' posted reviews a merge asks for. Absent: none beyond today's.
    pub readers: Option<usize>,
    /// Paths (`*` globs) a PR touches to ask for one reader more.
    #[serde(default)]
    pub one_more_for: Vec<String>,
}

impl ReviewAsks {
    /// The `[review]` of a fleet.toml's text; other keys of the table are not its concern.
    pub fn of(src: &str) -> anyhow::Result<Self> {
        let mut file: toml::Table = src.parse()?;
        let Some(table) = file.remove("review") else {
            return Ok(Self::default());
        };
        Ok(table.try_into()?)
    }

    /// Both together: the larger number and both lists.
    pub fn and(&self, other: &Self) -> Self {
        let mut one_more_for = self.one_more_for.clone();
        one_more_for.extend(other.one_more_for.iter().cloned());
        Self {
            also: None,
            readers: self.readers.max(other.readers),
            one_more_for,
        }
    }
}

/// `[review] release`: what happens to the implementer's seat at READY.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Release {
    /// The implementer keeps its seat while the review runs (today's behaviour).
    #[default]
    Keep,
    /// The implementer's pane closes at READY; the tree stays, with the reviewer in it.
    Ready,
}

/// `retire` in fleet.toml: `retire = "scripts/x.sh"` sets only the hook; a `[retire]` table
/// sets the hook as `script` and the transcripts switch.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Retire {
    /// The scalar form: `retire = "scripts/x.sh"`.
    Script(String),
    /// The table form: `[retire]`.
    Table(RetireTable),
}

/// The `[retire]` table.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetireTable {
    /// The retire hook, as the scalar form sets it.
    #[serde(default)]
    pub script: Option<String>,
    /// `keep` (default) or `delete`: a claude agent's transcript folder and scratch dir go
    /// with its worktree on retire, and the disk sweep takes their leftovers.
    #[serde(default)]
    pub transcripts: Transcripts,
    /// An agent may retire another without the person's card (#2674); the machine's file alone
    /// says it, and every binary on a machine must know the key before it is set.
    #[serde(default)]
    pub by_agents: bool,
}

/// `[retire] transcripts`: whether a retire and the disk sweep remove Claude Code's
/// per-directory leftovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transcripts {
    /// Nothing is touched.
    #[default]
    Keep,
    /// The transcript folder and scratch dir of the retired worktree path go.
    Delete,
}

impl Retire {
    /// The hook path, whichever form set it.
    pub fn script(&self) -> Option<&str> {
        match self {
            Retire::Script(s) => Some(s),
            Retire::Table(t) => t.script.as_deref(),
        }
    }

    /// `[retire] transcripts = "delete"`: the agent's claude leftovers go with the tree.
    pub fn transcripts_delete(&self) -> bool {
        matches!(self, Retire::Table(t) if t.transcripts == Transcripts::Delete)
    }
}

/// `[checks]` in fleet.toml. Every preset is off unless the project turns it on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    /// The iOS preset: the host measures the Xcode, simulator, Maestro, Playwright and headless
    /// Chrome caches (`host::disk::IOS_CACHE_ROOTS`), and their tools are device tools
    /// (`scan::device_tool`): working while they run, strays once their session is dead.
    #[serde(default)]
    pub ios: bool,
}

/// The `ios` preset is on for a host when any checkout it serves turns it on, in the fleet.toml
/// the host reads for that checkout (`load_in`). A checkout whose fleet.toml cannot be read
/// turns nothing on.
pub fn ios_on(checkouts: &BTreeMap<String, PathBuf>, machine: Option<&Path>) -> bool {
    checkouts
        .values()
        .any(|c| load_in(c, machine).is_ok_and(|(f, _)| f.checks.ios))
}

fn default_session() -> String {
    std::env::var("HERDR_SESSION").unwrap_or_default()
}

fn default_base() -> String {
    "origin/main".into()
}

pub const DEFAULT_MAX_LOAD_PER_CORE: f64 = 2.0;
pub const DEFAULT_MIN_DISK_FREE_GB: f64 = 5.0;
pub const DEFAULT_MIN_MEMORY_FREE_GB: f64 = 2.0;

/// What a spawn's own worktree and build take (#577): 3-5 GB a cargo target, measured.
pub const SPAWN_DISK: u64 = 5_000_000_000;

fn default_max_load_per_core() -> f64 {
    DEFAULT_MAX_LOAD_PER_CORE
}

fn default_min_disk_free_gb() -> f64 {
    DEFAULT_MIN_DISK_FREE_GB
}

fn default_min_memory_free_gb() -> f64 {
    DEFAULT_MIN_MEMORY_FREE_GB
}

/// `gb` as bytes, using the same decimal GB the host views print.
pub fn disk_floor_bytes(gb: f64) -> u64 {
    (gb * 1e9).max(0.0) as u64
}

/// The `[widen]` table of a fleet.toml, or of one profile.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidenConfig {
    #[serde(default)]
    pub limit: Option<WidenLimit>,
}

/// Narrowest first, so the narrowest of several is their minimum. `guarded`: as far as the
/// fleet's guard is proved to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WidenLimit {
    Off,
    Auto,
    Guarded,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// The agent program: `agent.start`'s kind; a claude `env` can give `agent.quota` a separate account key.
    pub kind: String,
    /// Extra arguments for `agent.start`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Variables unset in the pane's shell before the agent starts.
    #[serde(default)]
    pub unset_env: Vec<String>,
    /// Variables exported in the pane's shell before the agent starts. A `~` exactly or a leading `~/`
    /// in a value expands to the host user's home directory.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Variables whose value the pane's shell reads from a file, after `env`: variable name to an
    /// absolute or `~/` path on the host. For a key: only the path is ever in this file or typed
    /// (#1694). The host checks each file before it makes anything (`spawn::check_env_files`).
    #[serde(default)]
    pub env_file: BTreeMap<String, String>,
    /// The default agent name is prefix + issue number.
    #[serde(default)]
    pub prefix: String,
    /// Live agents of this profile for this repo; absent = no cap.
    #[serde(default)]
    pub cap: Option<u32>,
    /// Used when this profile is out of quota, and for a handoff. At cap a spawn waits for a seat; it never walks the fallback (#297).
    #[serde(default)]
    pub fallback: Option<String>,
    /// Used when this profile's kind is out of quota and the reset is too far out to wait;
    /// the work moves only when the target's kind still has quota on this host.
    #[serde(default)]
    pub on_quota: Option<String>,
    /// Minutes after a successful spawn within which the agent must reach `working`,
    /// or it is handed to the fallback profile. Default 5.
    #[serde(default)]
    pub handoff_min: Option<u64>,
    /// Pin this profile to one host. An explicit `--host` still wins; without one the pin is
    /// strict — a pinned host over its spawn limits refuses rather than rerouting.
    #[serde(default)]
    pub host: Option<String>,
    /// Browser tools for the agent: its program's browser MCP servers (`BROWSER_MCP`) and, for
    /// claude, Claude in Chrome. On by default: workers read dashboards in the operator's
    /// Chrome. `false` drops them for a profile that has a reason to.
    #[serde(default = "browser_on")]
    pub browser: bool,
    /// Claude only: MCP servers its agents keep, by exact name, from the user scope and the
    /// local scopes of the worktree and the main checkout; the rest stay dropped (#1271).
    #[serde(default)]
    pub mcp: Vec<String>,
    /// `[profiles.<name>.widen]`: this profile's own limit (#2894).
    #[serde(default)]
    #[allow(dead_code)]
    pub widen: WidenConfig,
    /// For a worker that cannot run review subagents: at its `READY <slug>#<pr> ... <sha>` the
    /// host spawns one reviewer of this profile for that PR and sha (`review::due`). A list names
    /// candidates in order: the first that is not the author's profile and has a seat, quota and
    /// trust on the author's host takes it (#564).
    #[serde(default, deserialize_with = "one_or_many")]
    pub review: Vec<String>,
    /// A reviewer of this profile normally gets a light tree at the PR's commit with no
    /// provisioning: it only reads the diff. `true` runs the repository's ready hook in that
    /// tree anyway, for a repository whose review must build or run the gates (#713).
    #[serde(default)]
    pub review_ready: bool,
}

/// Whether a hand-written spawn presents itself as review work: an `rv` agent-name prefix, or
/// a title whose first word is `review`. Host-made reviewers carry their profile prefix before
/// `rv`, so this deliberately marks only names an operator chose.
fn review_marked(name: &str, title: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let rv_name = lower
        .strip_prefix("rv")
        .is_some_and(|rest| rest.is_empty() || !rest.as_bytes()[0].is_ascii_alphabetic());
    let review_title = title
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("review"));
    rv_name || review_title
}

/// The warning for a reviewer spawned by hand while no worker profile routes its independent
/// review to this profile. Such a reviewer is otherwise an ordinary implementer: the lifecycle
/// never names it, so its review evidence and READY verdict cannot count.
pub(crate) fn handmade_review_note(
    cfg: &FleetConfig,
    name: &str,
    title: &str,
    reviewer_profile: &str,
) -> Option<String> {
    if reviewer_profile == "reviewer"
        || !review_marked(name, title)
        || cfg
            .profiles
            .values()
            .any(|profile| profile.review.iter().any(|r| r == reviewer_profile))
    {
        return None;
    }
    Some(format!(
        "no `review` profile applies to this hand-spawned reviewer: its verdict will not count; set `review = \"{reviewer_profile}\"` on the worker's profile, start it with `agent-fleet spawn --reviews <owner/repo>#<pr>`, or the lead gives the verdict"
    ))
}

/// Why a `--title` spawn that says it reviews a PR (`review ... #7`) is refused: with any profile
/// but `reviewer` its verdict would not count (#1268). It names the command that starts one that
/// counts.
pub(crate) fn uncounted_review(repo: &str, title: &str, profile: &str) -> Option<String> {
    let mut words = title.split_whitespace();
    if profile == "reviewer" || !words.next()?.eq_ignore_ascii_case("review") {
        return None;
    }
    let (slug, pr) = words.find_map(|w| {
        let (slug, n) = w.trim_matches(crate::state::PUNCT).split_once('#')?;
        let slug = if slug.contains('/') { slug } else { repo };
        let n = n.strip_prefix("pr").unwrap_or(n);
        Some((slug, n.parse::<u64>().ok()?))
    })?;
    Some(format!(
        "the title says this agent reviews {slug}#{pr}, but its verdict would not count; run `agent-fleet spawn {repo} --reviews {slug}#{pr} --profile {profile}`"
    ))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Keywords, OR'd: case-insensitive whole words against the issue's title and
    /// its labels (`--scope` never routes); `label:x` matches only a label named x. Absent = the default rule.
    #[serde(rename = "match")]
    #[serde(default)]
    pub keywords: Option<Vec<String>>,
    /// The repositories (`owner/repo`, any case, each one in `[repos]`) whose spawns the rule
    /// applies to, together with `match`. Absent = every repository (#1347).
    #[serde(default)]
    pub repos: Option<Vec<String>>,
    /// One profile, or a list: the spawn takes the least-loaded listed profile that is under its
    /// `cap` and has quota on the host (list order breaks ties).
    #[serde(deserialize_with = "one_or_many")]
    pub profile: Vec<String>,
    /// The host to spawn on, or several hosts the rule allows [default: the host running the CLI].
    /// A list takes the host under the fleet's load and disk limits with the lowest 5-minute
    /// load per core; list order breaks ties within 0.1 per core (#738).
    #[serde(default, deserialize_with = "one_or_many")]
    pub host: Vec<String>,
    /// The `agent.role` level declared for the new agent [default: implementer].
    #[serde(default)]
    pub level: Option<Level>,
}

impl Rule {
    /// No `match`: it takes every issue of the repositories it applies to.
    pub fn is_default(&self) -> bool {
        self.keywords.as_ref().is_none_or(|k| k.is_empty())
    }

    fn applies_to(&self, repo: &str) -> bool {
        self.repos
            .as_ref()
            .is_none_or(|rs| rs.iter().any(|r| r.eq_ignore_ascii_case(repo)))
    }
}

/// One `[leads."owner/repo"]` entry (#1265).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeadDecl {
    /// The agent's name; its id is `agent:<host>/<session>/<name>`.
    pub name: String,
    /// The profile it starts with.
    pub profile: String,
    /// The host it runs on: only that host starts it.
    pub host: String,
    /// The brief file it is given, `~/…` allowed.
    pub brief: String,
}

/// One `[lead_limits."owner/repo"]` entry (#2009): when `agent-fleet leads` calls a lead of that
/// repository overloaded.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LeadLimits {
    /// At least this many reports up.
    pub reports: usize,
    /// And more agent-hours waited in 4 hours than this,
    pub waited_hours: f64,
    /// or three waiting, the oldest longer than this.
    pub oldest_min: i64,
    /// Either for this long, not for a moment.
    pub hold_min: i64,
}

impl Default for LeadLimits {
    fn default() -> Self {
        Self {
            reports: 10,
            waited_hours: 3.0,
            oldest_min: 30,
            hold_min: 30,
        }
    }
}

pub(crate) fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged, expecting = "a profile name or a list of profile names")]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

/// The first `needle` line, as ` (line 12: …)`, for an error that blames a line.
fn line_of(src: &str, needle: &str) -> String {
    src.lines()
        .enumerate()
        .find(|(_, l)| l.contains(needle))
        .map(|(n, l)| format!(" (line {}: {})", n + 1, l.trim()))
        .unwrap_or_default()
}

/// `^[A-Za-z_][A-Za-z0-9_]*$` — a name safe to `unset` in a shell.
fn is_env_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
}

/// `value` with `~` exactly or a leading `~/` expanded against `home`. Shell-style `~user` forms are
/// literal here: a profile values reproducibility over the host's user database.
pub(crate) fn expand_tilde(value: &str, home: &Path) -> String {
    if value == "~" {
        return home.to_string_lossy().into_owned();
    }
    value
        .strip_prefix("~/")
        .map(|rest| {
            home.join(rest.trim_start_matches('/'))
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| value.to_string())
}

/// The effective value `var` has in the pane: the profile's own `env` first, else the inherited
/// environment unless the profile unsets it. Empty values name no directory or account override.
pub(crate) fn profile_env_value(
    profile_env: &BTreeMap<String, String>,
    unset_env: &[String],
    home: &Path,
    var: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if let Some(value) = profile_env.get(var) {
        return (!value.is_empty()).then(|| expand_tilde(value, home).into());
    }
    env(var).filter(|v| !v.is_empty() && !unset_env.iter().any(|u| u == var))
}

/// The profile the request names, read from the host's checkout's fleet.toml, or the machine's
/// when it has none: the host decides `kind`, `args`, `unset_env`, `env` and `ready` itself — a request
/// never carries them. Errors name the file that was used.
pub(crate) fn host_profile(
    checkout: &Path,
    machine: Option<&Path>,
    r: &crate::event::SpawnRequested,
) -> Result<(FleetConfig, Profile)> {
    let (cfg, dir) = load_in(checkout, machine)?;
    let p = cfg
        .profiles
        .get(&r.profile)
        .with_context(|| {
            format!(
                "profile {:?} is not in {}",
                r.profile,
                dir.join("fleet.toml").display()
            )
        })?
        .clone();
    Ok((cfg, p))
}

/// The value one `env_file` entry holds, under the refusals of [`check_env_files`].
pub(crate) fn read_env_file(name: &str, path: &str, home: &Path) -> Result<String> {
    use std::os::unix::fs::PermissionsExt as _;
    let what = format!("env_file {name}: {path}");
    let at = expand_tilde(path, home);
    let meta = std::fs::metadata(&at).with_context(|| what.clone())?;
    if !meta.is_file() {
        bail!("{what} is not a file");
    }
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!("{what} is open to other users (mode {mode:o}): chmod 600 it");
    }
    // The error of a failed read is dropped: a decoding error can quote the bytes.
    let Ok(text) = std::fs::read_to_string(&at) else {
        bail!("{what} cannot be read as text");
    };
    let value = text.trim_end_matches('\n');
    if value.is_empty() {
        bail!("{what} is empty");
    }
    if value.chars().any(char::is_control) {
        bail!("{what} holds more than one line or a control character");
    }
    Ok(value.to_string())
}

/// `raw` as a reversible-ish quota-account label: printable path characters stay readable,
/// everything else percent-encodes so whitespace or separators cannot corrupt views.
fn quota_account_label(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || "._-~/".contains(c) {
            out.push(c);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

/// The start of the quota key of a profile that pays with its own key (`env_file`, #1694).
pub(crate) const KEY_ACCOUNT: &str = "key@";

/// The quota key a profile uses. A profile with an `env_file` pays with that key, not with its
/// program's account: it is keyed by the files, so profiles of two programs on one key share it.
/// Most other profiles share their program's one account; a claude
/// profile that explicitly exports `CLAUDE_CONFIG_DIR` names a separate account by that raw
/// configured value, so the key needs no knowledge of the target host's home directory.
pub(crate) fn quota_kind(profile: &Profile) -> String {
    if !profile.env_file.is_empty() {
        let files: BTreeSet<&String> = profile.env_file.values().collect();
        let labels: Vec<String> = files.iter().map(|f| quota_account_label(f)).collect();
        return format!("{KEY_ACCOUNT}{}", labels.join("+"));
    }
    if let Some(dir) = own_account(&profile.kind, &profile.env) {
        return format!("{}@{}", profile.kind, quota_account_label(dir));
    }
    profile.kind.clone()
}

/// No checkout of `repo` on this host: how to connect one.
pub fn no_checkout(repo: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "no checkout for {repo} on this host: run `agent-fleet repo add {repo} <dir>` there"
    )
}

/// The top keys a repository's fleet.toml may hold and still add to the machine's file (#2027).
const ADDED: [&str; 5] = ["ready", "retire", "sweep", "heavy", "coordinator"];

/// Whether `src` is a repository's fleet.toml that adds to the machine's and does not replace
/// it: it holds `ADDED` keys only. Its `[sweep]` is read from the file itself (`sweep`), and so is
/// its `[coordinator]` (`repo_rotate_at_tokens`).
pub(crate) fn is_addition(src: &str) -> bool {
    src.parse::<toml::Table>()
        .is_ok_and(|t| !t.is_empty() && t.keys().all(|k| ADDED.contains(&k.as_str())))
}

/// What an addition puts over the machine's `cfg`.
fn add(cfg: &mut FleetConfig, src: &str) -> Result<()> {
    #[derive(Deserialize)]
    struct Added {
        ready: Option<String>,
        retire: Option<Retire>,
        heavy: Option<HeavyConfig>,
    }
    let added: Added = toml::from_str(src).context("fleet.toml")?;
    for (key, value) in [
        ("ready", added.ready.as_deref()),
        ("retire", added.retire.as_ref().and_then(Retire::script)),
    ] {
        if let Some(v) = value {
            check_command(v).with_context(|| format!("fleet.toml: {key} {v:?}"))?;
        }
    }
    cfg.ready = added.ready.or(cfg.ready.take());
    cfg.retire = match (cfg.retire.take(), added.retire) {
        // `retire = "…"` over the machine's `[retire]` keeps its transcripts switch.
        (Some(Retire::Table(mut t)), Some(Retire::Script(s))) => {
            t.script = Some(s);
            Some(Retire::Table(t))
        }
        (machine, added) => added.or(machine),
    };
    cfg.heavy = added.heavy.or(cfg.heavy.take());
    Ok(())
}

/// A `ready` or `retire` value: a program of the checkout, then arguments, split at spaces, with
/// no shell. The program is a `check_ready` path, `./` before it allowed.
fn check_command(value: &str) -> Result<()> {
    let program = value.split_whitespace().next().unwrap_or_default();
    check_ready(program.strip_prefix("./").unwrap_or(program))
}

/// The program of a `ready` or `retire` value in `checkout`, and the arguments that go before the
/// fleet's own. A value that names a file as a whole is that file, spaces and all.
pub(crate) fn command_in<'a>(checkout: &Path, value: &'a str) -> (PathBuf, Vec<&'a str>) {
    let whole = checkout.join(value);
    if whole.is_file() {
        return (whole, Vec::new());
    }
    let mut words = value.split_whitespace();
    let program = words.next().unwrap_or_default();
    let program = program.strip_prefix("./").unwrap_or(program);
    (checkout.join(program), words.collect())
}

/// A `ready` path is relative and made only of normal components — no `..`, no root.
pub(crate) fn check_ready(r: &str) -> Result<()> {
    let p = Path::new(r);
    if r.is_empty()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        bail!("must be a relative path of plain components");
    }
    Ok(())
}

/// The line of the `n`th `[[rules]]` header.
fn nth_rule(src: &str, n: usize) -> String {
    src.lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "[[rules]]")
        .nth(n)
        .map(|(i, l)| format!(" (line {}: {})", i + 1, l.trim()))
        .unwrap_or_default()
}

impl FleetConfig {
    pub fn parse(src: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(src).context("fleet.toml")?;
        cfg.validate(src)?;
        Ok(cfg)
    }

    /// The `retire` hook path, whichever form set it (`retire = "…"` or `[retire] script`).
    pub fn retire_script(&self) -> Option<&str> {
        self.retire.as_ref().and_then(Retire::script)
    }

    /// `[retire] transcripts = "delete"`: a claude agent's leftovers go with the worktree.
    pub fn transcripts_delete(&self) -> bool {
        self.retire.as_ref().is_some_and(Retire::transcripts_delete)
    }

    fn validate(&self, src: &str) -> Result<()> {
        if self.profiles.is_empty() {
            bail!("fleet.toml: no [profiles] section");
        }
        if let Some(r) = &self.ready {
            check_command(r)
                .with_context(|| format!("fleet.toml: ready {r:?}{}", line_of(src, "ready")))?;
        }
        if let Some(r) = self.retire_script() {
            check_command(r)
                .with_context(|| format!("fleet.toml: retire {r:?}{}", line_of(src, "retire")))?;
        }
        if !self.max_load_per_core.is_finite() || self.max_load_per_core <= 0.0 {
            bail!(
                "fleet.toml: max_load_per_core must be positive{}",
                line_of(src, "max_load_per_core")
            );
        }
        if !self.min_disk_free_gb.is_finite() || self.min_disk_free_gb < 0.0 {
            bail!(
                "fleet.toml: min_disk_free_gb cannot be negative{}",
                line_of(src, "min_disk_free_gb")
            );
        }
        if !self.min_memory_free_gb.is_finite() || self.min_memory_free_gb < 0.0 {
            bail!(
                "fleet.toml: min_memory_free_gb cannot be negative{}",
                line_of(src, "min_memory_free_gb")
            );
        }
        if let Some(v) = self.max_swap_used_gb
            && (!v.is_finite() || v < 0.0)
        {
            bail!(
                "fleet.toml: max_swap_used_gb cannot be negative{}",
                line_of(src, "max_swap_used_gb")
            );
        }
        if self.slow.default_expect == 0 {
            bail!("fleet.toml: slow.default_expect must be positive");
        }
        if self.slow.k.iter().any(|k| !k.is_finite() || *k <= 0.0)
            || self.slow.k.windows(2).any(|w| w[0] >= w[1])
        {
            bail!("fleet.toml: slow.k must be positive and increasing");
        }
        if self.slow.digest_time().is_none() {
            bail!("fleet.toml: slow.digest_at must be HH:MM");
        }
        self.tells
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.sweep
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.coordinator
            .check()
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        self.chores
            .check(&self.profiles)
            .map_err(|e| anyhow::anyhow!("fleet.toml: {e}"))?;
        let mut by_prefix: BTreeMap<&str, &str> = BTreeMap::new();
        for (name, p) in &self.profiles {
            if let Some(f) = &p.fallback
                && !self.profiles.contains_key(f)
            {
                bail!(
                    "fleet.toml: profile {name:?} falls back to an unknown profile {f:?}{}",
                    line_of(src, &format!("fallback = \"{f}\""))
                );
            }
            for r in &p.review {
                if self.profiles.contains_key(r) {
                    continue;
                }
                bail!(
                    "fleet.toml: profile {name:?} names an unknown review profile {r:?}{}",
                    line_of(src, &format!("\"{r}\""))
                );
            }
            if let Some(o) = &p.on_quota
                && !self.profiles.contains_key(o)
            {
                bail!(
                    "fleet.toml: profile {name:?} hands quota overflow to an unknown profile {o:?}{}",
                    line_of(src, &format!("on_quota = \"{o}\""))
                );
            }
            for v in &p.unset_env {
                if !is_env_name(v) {
                    bail!(
                        "fleet.toml: profile {name:?} unset_env {v:?} is not a valid name{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
            }
            for (v, value) in &p.env {
                if !is_env_name(v) {
                    bail!(
                        "fleet.toml: profile {name:?} env {v:?} is not a valid name{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
                // A value is typed into a terminal: the line editor acts on a control character
                // before the quoting does.
                if value.chars().any(char::is_control) {
                    bail!(
                        "fleet.toml: profile {name:?} env {v:?} contains a control character{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
                if p.unset_env.iter().any(|u| u == v) {
                    bail!(
                        "fleet.toml: profile {name:?} names {v:?} in both env and unset_env{}",
                        line_of(src, &format!("\"{v}\""))
                    );
                }
            }
            for (v, path) in &p.env_file {
                let at = line_of(src, v);
                if !is_env_name(v) {
                    bail!("fleet.toml: profile {name:?} env_file {v:?} is not a valid name{at}");
                }
                if p.env.contains_key(v) || p.unset_env.iter().any(|u| u == v) {
                    bail!(
                        "fleet.toml: profile {name:?} names {v:?} in env_file and in env or unset_env{at}"
                    );
                }
                // The pane's shell would read a relative path inside the agent's worktree.
                if !(path.starts_with('/') || path.starts_with("~/"))
                    || path.chars().any(char::is_control)
                {
                    bail!(
                        "fleet.toml: profile {name:?} env_file {v:?} must be a path that starts with / or ~/{at}"
                    );
                }
            }
            if !p.browser
                && let Some(a) = browser_arg_conflict(&p.kind, &p.args)
            {
                bail!(
                    "fleet.toml: profile {name:?} passes {a:?}, which the host sets itself to keep browser tools off: drop it, or set browser = true{}",
                    line_of(src, &format!("[profiles.{name}]"))
                );
            }
            if !p.mcp.is_empty() && !claude_setup(&p.kind) {
                bail!(
                    "fleet.toml: profile {name:?} sets mcp, which only claude reads{}",
                    line_of(src, &format!("[profiles.{name}]"))
                );
            }
            if p.mcp.iter().any(|n| n.trim().is_empty()) {
                bail!(
                    "fleet.toml: profile {name:?} has an empty name in mcp{}",
                    line_of(src, &format!("[profiles.{name}]"))
                );
            }
            if let Some(flag) = chosen_log(&p.kind, &p.args) {
                bail!(
                    "fleet.toml: profile {name:?} may not choose {}'s {flag}: the host assigns one it can watch{}",
                    p.kind,
                    line_of(src, flag)
                );
            }
            if p.host.as_deref().is_some_and(str::is_empty) {
                bail!(
                    "fleet.toml: profile {name:?} has an empty host{}",
                    line_of(src, "host = \"\"")
                );
            }
            if !p.prefix.is_empty()
                && let Some(other) = by_prefix.insert(p.prefix.as_str(), name)
            {
                bail!(
                    "fleet.toml: profiles {other:?} and {name:?} share prefix {:?}{}",
                    p.prefix,
                    line_of(src, &format!("prefix = \"{}\"", p.prefix))
                );
            }
        }
        for name in self.profiles.keys() {
            // A fallback chain must end.
            let mut seen = BTreeSet::new();
            let mut at = name.as_str();
            while let Some(next) = self.profiles.get(at).and_then(|p| p.fallback.as_deref()) {
                if !seen.insert(at) {
                    bail!(
                        "fleet.toml: fallback cycle through {at:?}{}",
                        line_of(src, "fallback")
                    );
                }
                at = next;
            }
        }
        let mut defaults = 0;
        let mut repo_defaults = BTreeSet::new();
        for (i, r) in self.rules.iter().enumerate() {
            if r.profile.is_empty() {
                bail!(
                    "fleet.toml: rule {} names no profile{}",
                    i + 1,
                    nth_rule(src, i)
                );
            }
            if let Some(bad) = r.profile.iter().find(|p| !self.profiles.contains_key(*p)) {
                bail!(
                    "fleet.toml: rule {} names an unknown profile {:?}{}",
                    i + 1,
                    bad,
                    nth_rule(src, i)
                );
            }
            if let Some(dup) = r
                .profile
                .iter()
                .enumerate()
                .find_map(|(j, p)| r.profile[..j].contains(p).then_some(p))
            {
                bail!(
                    "fleet.toml: rule {} lists profile {:?} twice{}",
                    i + 1,
                    dup,
                    nth_rule(src, i)
                );
            }
            if r.repos.as_ref().is_some_and(|rs| rs.is_empty()) {
                bail!(
                    "fleet.toml: rule {} has an empty `repos`: name a repository, or drop the key for every one{}",
                    i + 1,
                    nth_rule(src, i)
                );
            }
            for repo in r.repos.iter().flatten() {
                if !self.repos.keys().any(|k| k.eq_ignore_ascii_case(repo)) {
                    bail!(
                        "fleet.toml: rule {} names an unknown repository {repo:?} in `repos`: it is not in [repos]{}",
                        i + 1,
                        nth_rule(src, i)
                    );
                }
                if r.is_default() && !repo_defaults.insert(repo.to_ascii_lowercase()) {
                    bail!(
                        "fleet.toml: a second default rule (no `match`) for {repo}{}",
                        nth_rule(src, i)
                    );
                }
            }
            if r.is_default() && r.repos.is_none() {
                defaults += 1;
                if defaults > 1 {
                    bail!(
                        "fleet.toml: a second default rule (no `match`){}",
                        nth_rule(src, i)
                    );
                }
            }
        }
        if self.rules.is_empty() || defaults == 0 {
            bail!("fleet.toml: no default rule — add a [[rules]] with no `match` and no `repos`");
        }
        Ok(())
    }
}

/// `dir/.agent-fleet/fleet.toml`, and the directory it lives in (the brief template sits there).
/// A checkout with no fleet.toml of its own uses the instance's: see `machine_dir`.
pub fn load(dir: &Path, instance: &str) -> Result<(FleetConfig, PathBuf)> {
    load_in(dir, machine_dir(instance).as_deref())
}

/// `load` with the machine's config dir given. A checkout's own fleet.toml is read over the
/// machine's, per key (`parse_over`); one that only adds to it (`is_addition`) keeps its keys
/// over it. Errors name the file that was read.
pub fn load_in(dir: &Path, machine: Option<&Path>) -> Result<(FleetConfig, PathBuf)> {
    let checkout = dir;
    let mut dir = dir.join(".agent-fleet");
    if !dir.join("fleet.toml").exists()
        && let Some(m) = machine.filter(|d| d.join("fleet.toml").exists())
    {
        dir = m.to_path_buf();
    }
    let file = dir.join("fleet.toml");
    let src = std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    // The machine's own file, where the checkout has none: its `[classes]` and `[roles]` are the
    // machine's word, not a repository's (#2823).
    if machine.is_some_and(|m| m == dir) {
        let cfg = FleetConfig::parse(&src).with_context(|| file.display().to_string())?;
        return Ok((cfg, dir));
    }
    let machine = machine.filter(|m| m.join("fleet.toml").exists());
    if let Some(m) = machine
        && is_addition(&src)
    {
        let base = m.join("fleet.toml");
        let read =
            std::fs::read_to_string(&base).with_context(|| format!("read {}", base.display()))?;
        let mut cfg = FleetConfig::parse(&read).with_context(|| base.display().to_string())?;
        add(&mut cfg, &src).with_context(|| file.display().to_string())?;
        return Ok((cfg, m.to_path_buf()));
    }
    let cfg = parse_over(&src, machine, checkout)
        .with_context(|| file.display().to_string())?
        .0;
    Ok((cfg, dir))
}

/// A repository's whole fleet.toml, `src`, over the machine's file in `machine`, per key
/// (`layers::over_machine`). Where the two cannot be read together, the repository's file alone,
/// as before, with why.
pub(crate) fn parse_over(
    src: &str,
    machine: Option<&Path>,
    checkout: &Path,
) -> Result<(FleetConfig, Vec<layers::Difference>, Option<String>)> {
    let alone = || -> Result<FleetConfig> {
        let mut cfg = FleetConfig::parse(src)?;
        cfg.keep_machines(src, None);
        Ok(cfg)
    };
    let Some(m) = machine.filter(|m| m.join("fleet.toml").exists()) else {
        return Ok((alone()?, Vec::new(), None));
    };
    let both = || -> Result<_> {
        let repo: toml::Table = src.parse()?;
        let file = m.join("fleet.toml");
        let read =
            std::fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
        let theirs: toml::Table = read.parse().with_context(|| file.display().to_string())?;
        let has_ready_sh = checkout.join(".agent-fleet/ready.sh").exists();
        let (table, found) = layers::over_machine(&repo, &theirs, m, has_ready_sh);
        let merged = toml::to_string(&table)?;
        let mut cfg = FleetConfig::parse(&merged)?;
        cfg.keep_machines(src, Some(&read));
        Ok((cfg, found))
    };
    match both() {
        Ok((cfg, found)) => Ok((cfg, found, None)),
        Err(why) => Ok((alone()?, Vec::new(), Some(format!("{why:#}")))),
    }
}

/// Where one instance's fleet.toml, brief.md and connected repos live: `AGENT_FLEET_CONFIG_DIR`
/// outright, else the platform's user config dir for agent-fleet for the default instance and
/// `instances/<name>` under it for every other one, as with the data dirs (`client::Paths`).
pub fn machine_dir(instance: &str) -> Option<PathBuf> {
    let dir = crate::tmpdir::config_dir()?;
    if std::env::var_os("AGENT_FLEET_CONFIG_DIR").is_some() {
        return Some(dir);
    }
    Some(crate::client::instance_dir(&dir, instance))
}

/// The top of the git checkout holding the current directory.
fn toplevel() -> Result<PathBuf> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("run git rev-parse --show-toplevel")?;
    if !out.status.success() {
        bail!("not in a git checkout; run spawn inside the project");
    }
    Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

/// `found` with a session: fleet.toml's or `HERDR_SESSION`, else, on a herdr machine, the one
/// herdr puts us in (`agent_id::session_here`, read by `var`).
fn with_session(
    mut found: (FleetConfig, PathBuf),
    machine: Option<&Path>,
    var: impl Fn(&str) -> Option<String>,
) -> Result<(FleetConfig, PathBuf)> {
    if found.0.session.is_empty() {
        let herdr = match machine {
            Some(dir) => mux_kind(dir)? == MuxKind::Herdr,
            None => true,
        };
        match herdr.then(|| crate::agent_id::session_here(var)).flatten() {
            Some(session) => found.0.session = session,
            None => bail!(
                "fleet.toml names no `session` and HERDR_SESSION is not set; run inside herdr or set `session`"
            ),
        }
    }
    Ok(found)
}

/// The fleet.toml of the git checkout holding the current directory.
pub fn find(instance: &str) -> Result<(FleetConfig, PathBuf)> {
    with_session(
        load(&toplevel()?, instance)?,
        machine_dir(instance).as_deref(),
        |k| std::env::var(k).ok(),
    )
}

/// The checkout whose fleet.toml routes work on `repo`, as the host resolves it: this machine's
/// `[repos]` checkout of `repo`, else `top` (the current checkout) when it is one of `repo`.
/// `None` when this machine has no checkout of `repo`.
pub fn checkout_for(
    repo: &str,
    registered: &BTreeMap<String, PathBuf>,
    top: &Path,
    top_slug: Option<&str>,
) -> Option<PathBuf> {
    registered
        .get(repo)
        .cloned()
        .or_else(|| (top_slug == Some(repo)).then(|| top.to_path_buf()))
}

/// The fleet config of this machine's checkout of `repo`, when there is one. Unlike `find_for`,
/// this never falls back to the current checkout's or the machine's file for another repository:
/// callers explaining evidence about `repo` must not attribute another repo's `review` setting to it.
pub(crate) fn config_for_repo_checkout(instance: &str, repo: &str) -> Result<Option<FleetConfig>> {
    let machine = machine_dir(instance);
    let registered = match &machine {
        Some(m) => registered(m)?,
        None => BTreeMap::new(),
    };
    let checkout = match toplevel() {
        Ok(top) => checkout_for(repo, &registered, &top, slug_of(&top).as_deref()),
        Err(_) => registered.get(repo).cloned(),
    };
    let Some(checkout) = checkout else {
        return Ok(None);
    };
    load_in(&checkout, machine.as_deref()).map(|found| Some(found.0))
}

/// The fleet.toml a spawn or handoff on `repo` routes by: the one the host reads, `repo`'s
/// checkout on this machine (`checkout_for`), else the machine's, so the CLI never picks a
/// profile from another repo's file (#249). With no checkout of `repo` here, the current
/// checkout's, and a note that the host routes by its own.
pub fn find_for(instance: &str, repo: &str) -> Result<(FleetConfig, PathBuf)> {
    // Outside a checkout (a coordinator in the folder above them, #1828) the registered one serves.
    let top = toplevel();
    let machine = machine_dir(instance);
    let registered = match &machine {
        Some(m) => registered(m)?,
        None => BTreeMap::new(),
    };
    let checkout = match &top {
        Ok(top) => checkout_for(repo, &registered, top, slug_of(top).as_deref()),
        Err(_) => registered.get(repo).cloned(),
    };
    let found = match checkout {
        Some(c) => load_in(&c, machine.as_deref())?,
        None => {
            let top = top?;
            let found = load_in(&top, machine.as_deref())?;
            eprintln!(
                "agent-fleet: no checkout of {repo} on this machine: routing by {}; the host routes by its own checkout of {repo} (`agent-fleet repo add {repo} <dir>` here makes them one)",
                found.1.join("fleet.toml").display()
            );
            found
        }
    };
    with_session(found, machine.as_deref(), |k| std::env::var(k).ok())
}

impl FleetConfig {
    /// The rules that can route work on `repo`, in order: those that apply to it, up to and
    /// including its default. A rule after that one is never reached.
    pub fn rules_for(&self, repo: &str) -> impl Iterator<Item = &Rule> {
        let mut ended = false;
        self.rules
            .iter()
            .filter(move |r| r.applies_to(repo))
            .take_while(move |r| !std::mem::replace(&mut ended, r.is_default()))
    }

    /// The machine-pressure limits a spawn holds the target host to.
    pub fn limits(&self) -> crate::state::Limits {
        crate::state::Limits {
            max_load_per_core: self.max_load_per_core,
            min_disk_free: disk_floor_bytes(self.min_disk_free_gb),
            min_memory_free: disk_floor_bytes(self.min_memory_free_gb),
            max_swap_used: self
                .max_swap_used_gb
                .map(disk_floor_bytes)
                .unwrap_or(u64::MAX),
        }
    }
}

pub(crate) fn browser_on() -> bool {
    true
}

/// `owner/repo` from a git remote URL, or `None` when it isn't a GitHub remote.
pub(crate) fn slug_from_url(url: &str) -> Option<String> {
    let rest = url.trim().strip_suffix(".git").unwrap_or(url.trim());
    let rest = rest
        .strip_prefix("git@github.com:")
        .or_else(|| rest.strip_prefix("https://github.com/"))
        .or_else(|| rest.strip_prefix("http://github.com/"))
        .or_else(|| rest.strip_prefix("ssh://git@github.com/"))?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// The `owner/repo` slug of a checkout's `origin` remote, for `--repo <dir>` without `slug=`.
pub fn slug_of(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| slug_from_url(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

/// `[coordinator] cwd` as both coordinator starts use it (#1828): resolved, a folder this user
/// can enter. `None` when the key is not set.
pub fn coordinator_folder(cfg_dir: &Path) -> Result<Option<PathBuf>> {
    let Some(dir) = crate::fleet_config::coordinator_config(cfg_dir)?.cwd else {
        return Ok(None);
    };
    let what = || format!("coordinator.cwd {}", dir.display());
    let real = std::fs::canonicalize(&dir).with_context(what)?;
    if !real.is_dir() {
        bail!("{}: not a folder", what());
    }
    rustix::fs::access(&real, rustix::fs::Access::EXEC_OK)
        .map_err(std::io::Error::from)
        .with_context(|| format!("{}: cannot be entered", what()))?;
    Ok(Some(real))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_title_with_the_pr_form_of_a_forge_that_numbers_apart_names_that_pr() {
        let why = uncounted_review("team/app", "review team/app#pr2", "opus").unwrap();
        assert!(why.contains("reviews team/app#2,"), "{why}");
    }

    #[test]
    fn a_widen_limit_is_read_of_a_repository_and_of_a_profile() {
        let base = "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n";
        let old: FleetConfig = toml::from_str(base).unwrap();
        assert_eq!(old.widen.limit, None);
        assert_eq!(old.profiles["p"].widen.limit, None);
        let text = format!("{base}widen = {{ limit = \"auto\" }}\n[widen]\nlimit = \"guarded\"\n");
        let new: FleetConfig = toml::from_str(&text).unwrap();
        assert_eq!(new.widen.limit, Some(WidenLimit::Guarded));
        assert_eq!(new.profiles["p"].widen.limit, Some(WidenLimit::Auto));
        // The narrowest is the least.
        assert!(WidenLimit::Off < WidenLimit::Auto && WidenLimit::Auto < WidenLimit::Guarded);
    }

    #[test]
    fn a_nameless_fleet_toml_takes_the_herdr_session_we_are_in() {
        let machine = tempfile::tempdir().unwrap();
        let found = || {
            (toml::from_str::<FleetConfig>(
            "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n",
        )
        .unwrap(), PathBuf::new())
        };
        let pane = |k: &str| (k == "HERDR_PANE_ID").then(|| "w:1".to_string());
        let session = |var: &dyn Fn(&str) -> Option<String>| {
            let mut nameless = found();
            nameless.0.session.clear();
            with_session(nameless, Some(machine.path()), var).map(|(f, _)| f.session)
        };
        assert_eq!(session(&pane).unwrap(), "default");
        let outside = session(&|_| None).unwrap_err().to_string();
        assert!(
            outside.contains("run inside herdr or set `session`"),
            "{outside}"
        );
        for mux in ["tmux", "orca"] {
            std::fs::write(
                machine.path().join("fleet.toml"),
                format!("mux = \"{mux}\"\n"),
            )
            .unwrap();
            assert!(session(&pane).is_err(), "{mux}");
        }
    }

    #[test]
    fn a_spawn_routes_by_the_target_repos_fleet_toml_not_the_callers() {
        // #249: run in one repo's checkout, a spawn on another picked a profile from the
        // caller's file, and the host, which reads the target's, refused it.
        let write = |d: &Path, profile: &str| {
            std::fs::create_dir(d.join(".agent-fleet")).unwrap();
            std::fs::write(
                d.join(".agent-fleet/fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.{profile}]\nkind = \"claude\"\n[[rules]]\nprofile = \"{profile}\"\n"
                ),
            )
            .unwrap();
        };
        let (caller, target) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(caller.path(), "callers");
        write(target.path(), "targets");
        let registered = BTreeMap::from([("o/target".to_string(), target.path().to_path_buf())]);
        let here = caller.path();

        // Connected on this machine: the target's checkout, the one the host reads.
        let co = checkout_for("o/target", &registered, here, Some("o/caller")).unwrap();
        let (cfg, _) = load_in(&co, None).unwrap();
        assert_eq!(cfg.profiles.keys().collect::<Vec<_>>(), ["targets"]);
        // Not connected, but the current checkout is the target's own.
        assert_eq!(
            checkout_for("o/caller", &registered, here, Some("o/caller")),
            Some(here.to_path_buf())
        );
        // Neither: this machine has no checkout of the target to read.
        assert_eq!(
            checkout_for("o/other", &registered, here, Some("o/caller")),
            None
        );
    }

    /// #704: a hand-made reviewer is only warned when no worker profile routes independent
    /// review to the profile it was spawned with.
    #[test]
    fn a_handmade_reviewer_warning_marks_name_or_title_and_stops_once_review_applies() {
        let toml = "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[profiles.opus]\nkind = \"claude\"\n[[rules]]\nprofile = \"devin\"\n";
        let cfg = FleetConfig::parse(toml).unwrap();
        let note = handmade_review_note(&cfg, "rv-7", "fix the bug", "opus")
            .expect("an rv name marks a reviewer");
        assert!(note.contains("verdict will not count"), "{note}");
        assert!(note.contains("review = \"opus\""), "{note}");
        assert!(note.contains("the lead gives the verdict"), "{note}");
        assert!(
            handmade_review_note(&cfg, "im-7", "Review PR #7", "opus").is_some(),
            "a review title marks a reviewer"
        );
        assert!(handmade_review_note(&cfg, "im-7", "fix the bug", "opus").is_none());
        assert!(
            handmade_review_note(&cfg, "im-7", "review: explain refusals", "opus").is_none(),
            "a review:-prefixed issue title does not mark a hand-made reviewer"
        );
        assert!(
            handmade_review_note(&cfg, "rv-7", "fix the bug", "reviewer").is_none(),
            "the legacy reviewer profile is a lead or root's deliberate reviewer escape hatch"
        );

        let cfg = FleetConfig::parse(&toml.replace(
            "[profiles.devin]\nkind = \"devin\"",
            "[profiles.devin]\nkind = \"devin\"\nreview = \"opus\"",
        ))
        .unwrap();
        assert!(handmade_review_note(&cfg, "rv-7", "fix the bug", "opus").is_none());
    }

    /// #1268: a title that says it reviews a PR is refused with the command that counts; work
    /// that names no PR, or only mentions one, is not.
    #[test]
    fn a_title_that_reviews_a_pr_is_refused_unless_it_counts() {
        for (title, pr) in [
            ("review #7", "o/r#7"),
            ("Review PR x/y#12, again", "x/y#12"),
        ] {
            let why = uncounted_review("o/r", title, "opus").expect(title);
            assert!(
                why.contains(&format!(
                    "`agent-fleet spawn o/r --reviews {pr} --profile opus`"
                )),
                "{why}"
            );
            assert_eq!(uncounted_review("o/r", title, "reviewer"), None);
        }
        for title in [
            "review the docs",
            "fix the review of #7",
            "review: #7 crashes",
        ] {
            assert_eq!(uncounted_review("o/r", title, "opus"), None, "{title}");
        }
    }

    #[test]
    fn the_ios_preset_is_on_when_any_served_checkout_turns_it_on() {
        let write = |d: &Path, extra: &str| {
            std::fs::create_dir_all(d.join(".agent-fleet")).unwrap();
            std::fs::write(
                d.join(".agent-fleet/fleet.toml"),
                format!(
                    "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[[rules]]\nprofile = \"p\"\n{extra}"
                ),
            )
            .unwrap();
        };
        let (off, on) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(off.path(), "");
        write(on.path(), "[checks]\nios = true\n");
        assert!(!cfg(CFG).unwrap().checks.ios, "off by default");
        let one = BTreeMap::from([("o/off".to_string(), off.path().to_path_buf())]);
        assert!(!ios_on(&one, None));
        let both = BTreeMap::from([
            ("o/off".to_string(), off.path().to_path_buf()),
            ("o/on".to_string(), on.path().to_path_buf()),
        ]);
        assert!(ios_on(&both, None));
        assert!(!ios_on(&BTreeMap::new(), None), "no checkout, no preset");
        assert!(cfg(&format!("{CFG}[checks]\nbogus = true\n")).is_err());
    }

    #[test]
    fn slow_config_defaults_and_validation() {
        assert_eq!(cfg(CFG).unwrap().slow, SlowConfig::default());
        let ok = format!(
            "{CFG}
[slow]
k = [1, 1.5, 2]
default_expect = 30
"
        );
        let parsed = cfg(&ok).unwrap().slow;
        assert_eq!(parsed.k, [1.0, 1.5, 2.0]);
        assert_eq!(parsed.default_expect, 30);

        for slow in [
            "k = [0.0, 1.5, 2.0]",
            "k = [1.5, 1.0, 2.0]",
            "default_expect = 0",
        ] {
            let src = format!(
                "{CFG}
[slow]
{slow}
"
            );
            assert!(
                cfg(&src).unwrap_err().to_string().contains("slow"),
                "{slow}"
            );
        }
    }

    #[test]
    fn a_machine_file_with_doctor_loads_as_a_fleet_config() {
        let c = cfg(&format!(
            "{CFG}\n[doctor]\nheavy_rss_gb = 2\nheavy_cpu_pct = 300\n"
        ))
        .unwrap();
        assert_eq!(c.doctor.heavy_rss_gb, Some(2.0));
        assert_eq!(c.doctor.heavy_cpu_pct, Some(300));
    }

    #[test]
    fn agents_work_is_lowered_unless_the_machines_file_says_not() {
        let machine = tempfile::tempdir().unwrap();
        assert!(lower_priority(machine.path()), "no file");
        for (src, lower) in [
            ("", true),
            ("[priority]\n", true),
            ("[priority]\nlower = false\n", false),
            ("[priority]\nlower = \"no\"\n", true),
        ] {
            let src = format!("{CFG}\n{src}");
            std::fs::write(machine.path().join("fleet.toml"), &src).unwrap();
            assert_eq!(lower_priority(machine.path()), lower, "{src}");
            cfg(&src).unwrap();
        }
    }

    #[test]
    fn a_comeback_table_does_not_refuse_the_file() {
        let src = format!("{CFG}\n[comeback]\nenabled = true\nlater = 1\n");
        assert!(cfg(&src).unwrap().comeback.is_some());
        assert!(cfg(CFG).unwrap().comeback.is_none());
    }

    #[test]
    fn heavy_reads_with_and_without_commands() {
        let machine = tempfile::tempdir().unwrap();
        for (keys, commands) in [
            ("max_load_per_core = 1.5", &[][..]),
            (
                r#"commands = ["bun run check", "test:pg"]"#,
                &["bun run check", "test:pg"][..],
            ),
        ] {
            let src = format!("{CFG}\n[heavy]\n{keys}\n");
            assert_eq!(cfg(&src).unwrap().heavy.unwrap().commands, commands);
            std::fs::write(machine.path().join("fleet.toml"), &src).unwrap();
            assert!(heavy_config(machine.path()).unwrap().is_some(), "{keys}");
        }
    }

    #[test]
    fn coordinator_config_defaults_parses_and_must_be_positive() {
        assert_eq!(cfg(CFG).unwrap().coordinator, CoordinatorConfig::default());
        let ok = format!(
            "{CFG}
[coordinator]
rotate_at_tokens = 150000
"
        );
        assert_eq!(
            cfg(&ok).unwrap().coordinator.rotate_at_tokens,
            Some(150_000)
        );
        let zero = format!(
            "{CFG}
[coordinator]
rotate_at_tokens = 0
"
        );
        assert!(
            cfg(&zero)
                .unwrap_err()
                .to_string()
                .contains("coordinator.rotate_at_tokens")
        );
    }

    #[test]
    fn tells_config_defaults_parses_and_must_be_positive() {
        assert_eq!(cfg(CFG).unwrap().tells, TellsConfig::default());
        let ok = format!(
            "{CFG}
[tells]
digest_sec = 30
"
        );
        assert_eq!(cfg(&ok).unwrap().tells.digest_sec, 30);
        let zero = format!(
            "{CFG}
[tells]
digest_sec = 0
"
        );
        assert!(
            cfg(&zero)
                .unwrap_err()
                .to_string()
                .contains("tells.digest_sec")
        );
    }

    #[test]
    fn chores_parse_and_the_queue_profile_needs_a_cap() {
        let on = format!(
            "{CFG}\n[chores.queue]\nfile = \"q\"\nprofile = \"opus\"\n[chores.sweep]\nrun = [\"x\"]\n"
        );
        let e = cfg(&on).unwrap_err().to_string();
        assert!(e.contains("no `cap`"), "{e}");
        assert!(cfg(&format!("{CFG}\n[chores.sweep]\nrun = [\"x\"]\n")).is_ok());
        let ok = format!("{CFG}\n[chores.queue]\nfile = \"q\"\nprofile = \"devin\"\n");
        assert!(cfg(&ok).is_ok());
    }

    #[test]
    fn a_config_with_a_leads_table_is_accepted_and_a_misspelled_key_in_it_is_not() {
        let lead = "\n[leads.\"o/r\"]\nname = \"lead-x\"\nprofile = \"claude\"\nhost = \"h\"\nbrief = \"~/b.md\"\n";
        assert_eq!(cfg(&format!("{CFG}{lead}")).unwrap().leads.len(), 1);
        assert!(cfg(&format!("{CFG}{lead}hosts = \"h\"\n")).is_err());
    }

    #[test]
    fn config_validation_names_the_wrong_line() {
        assert!(cfg(CFG).is_ok());
        let e = cfg(&CFG.replace("profile = \"opus\"", "profile = \"nope\""))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("unknown profile") && e.contains("[[rules]]"),
            "{e}"
        );
        let e = cfg(&CFG.replace("fallback = \"sonnet\"", "fallback = \"devin\""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("cycle"), "{e}");
        let e = cfg(&(CFG.to_string() + "[[rules]]\nprofile = \"devin\"\n"))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("second default") && e.contains("[[rules]]"),
            "{e}"
        );
        let e = cfg(&CFG.replace("[[rules]]\nprofile = \"devin\"\n", ""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("no default rule"), "{e}");
        assert!(
            cfg("session=\"s\"\nbrief=\"b\"\n")
                .unwrap_err()
                .to_string()
                .contains("no [profiles]")
        );
        assert!(
            cfg(&format!("max_load_per_core = 0.0\n{CFG}"))
                .unwrap_err()
                .to_string()
                .contains("max_load_per_core must be positive")
        );
        assert!(
            cfg(&format!("min_disk_free_gb = -1.0\n{CFG}"))
                .unwrap_err()
                .to_string()
                .contains("min_disk_free_gb cannot be negative")
        );
    }

    #[test]
    fn a_rules_repos_are_connected_ones_and_never_replace_the_default() {
        let with = |rule: &str| {
            cfg(&format!(
                "{}\n[repos]\n\"o/r\" = \"/r\"\n",
                CFG.replacen("[[rules]]", &format!("{rule}\n[[rules]]"), 1)
            ))
            .map_err(|e| e.to_string())
        };
        let scoped = "[[rules]]\nrepos = [\"O/r\"]\nprofile = \"opus\"";
        assert!(with(scoped).is_ok(), "names match in any case");
        let e = with(&scoped.replace("O/r", "o/nope")).unwrap_err();
        assert!(
            e.contains("unknown repository \"o/nope\"") && e.contains("[[rules]]"),
            "{e}"
        );
        let e = with(&scoped.replace("\"O/r\"", "")).unwrap_err();
        assert!(e.contains("empty `repos`"), "{e}");
        let e = with(&format!("{scoped}\n{scoped}")).unwrap_err();
        assert!(e.contains("second default") && e.contains("O/r"), "{e}");
        // A repository's default leaves every other repository without one.
        let e = cfg(&format!(
            "brief = \"b.md\"\n[profiles.opus]\nkind = \"claude\"\n{scoped}\n[repos]\n\"o/r\" = \"/r\"\n"
        ))
        .unwrap_err()
        .to_string();
        assert!(e.contains("no default rule"), "{e}");
    }

    #[test]
    fn a_profile_may_not_undo_the_browser_filter_with_its_args() {
        for (kind, args) in [
            ("claude", r#"["--mcp-config", "x.json"]"#),
            ("claude", r#"["--chrome"]"#),
            ("claude", r#"["--strict-mcp-config"]"#),
            ("codex", r#"["-c", "mcp_servers.pw.enabled=true"]"#),
        ] {
            let src = format!(
                "session = \"s\"\nbrief = \"b.md\"\n[profiles.p]\nkind = \"{kind}\"\nargs = {args}\n[[rules]]\nprofile = \"p\"\n"
            );
            let off = src.replace("[profiles.p]\n", "[profiles.p]\nbrowser = false\n");
            let e = cfg(&off).unwrap_err().to_string();
            assert!(e.contains("set browser = true"), "{kind} {args}: {e}");
            assert!(
                cfg(&src).is_ok(),
                "{kind} {args}: a browser profile chooses its own"
            );
        }
    }

    #[test]
    fn browser_is_a_profile_key_on_by_default() {
        // Workers read the operator's dashboards in Chrome: off only where a profile says so.
        let c = cfg(CFG).unwrap();
        assert!(c.profiles.values().all(|p| p.browser));
        let off =
            cfg(&CFG.replace("[profiles.devin]", "[profiles.devin]\nbrowser = false")).unwrap();
        assert!(!off.profiles["devin"].browser);
    }

    #[test]
    fn mcp_names_servers_of_a_claude_profile_only() {
        let with = |kind: &str, mcp: &str| {
            cfg(&format!(
                "brief = \"b.md\"\n[profiles.p]\nkind = \"{kind}\"\n{mcp}\n[[rules]]\nprofile = \"p\"\n"
            ))
        };
        assert!(with("claude", "").unwrap().profiles["p"].mcp.is_empty());
        let c = with("claude", "mcp = [\"db\"]").unwrap();
        assert_eq!(c.profiles["p"].mcp, ["db"]);
        for (kind, names) in [("codex", "\"db\""), ("claude", "\" \"")] {
            let e = format!("{:#}", with(kind, &format!("mcp = [{names}]")).unwrap_err());
            assert!(e.contains("mcp") && e.contains("\"p\""), "{e}");
        }
    }

    #[test]
    fn ready_and_retire_take_arguments() {
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\nready = \"dev ready\"\nretire = \"./dev retire --quick\"",
            1,
        );
        let c = cfg(&src).unwrap();
        let co = tempfile::tempdir().unwrap();
        let at = |v| command_in(co.path(), v);
        assert_eq!(
            at(c.ready.as_deref().unwrap()),
            (co.path().join("dev"), vec!["ready"])
        );
        let got = at(c.retire_script().unwrap());
        assert_eq!(got, (co.path().join("dev"), vec!["retire", "--quick"]));
        // The old shape: one file, though its name has a space.
        std::fs::write(co.path().join("a script"), "").unwrap();
        assert_eq!(at("a script"), (co.path().join("a script"), vec![]));
    }

    #[test]
    fn a_repository_file_of_keys_only_adds_to_the_machines() {
        let machine = tempfile::tempdir().unwrap();
        let co = tempfile::tempdir().unwrap();
        let base = "[retire]\ntranscripts = \"delete\"\n";
        let whole = CFG.replacen("brief = \"b.md\"", "brief = \"b.md\"\nready = \"r.sh\"", 1);
        std::fs::write(
            machine.path().join("fleet.toml"),
            format!("{whole}\n{base}"),
        )
        .unwrap();
        std::fs::create_dir(co.path().join(".agent-fleet")).unwrap();
        let own = co.path().join(".agent-fleet/fleet.toml");
        let load = |src: &str| {
            std::fs::write(&own, src).unwrap();
            load_in(co.path(), Some(machine.path()))
        };
        let (c, dir) =
            load("retire = \"./dev retire\"\n[sweep]\nclean = [\"./dev\", \"clean\"]\n").unwrap();
        assert_eq!(dir, machine.path());
        assert_eq!(c.ready.as_deref(), Some("r.sh"));
        assert_eq!(c.retire_script(), Some("./dev retire"));
        assert!(c.transcripts_delete());
        assert!(!c.profiles.is_empty());
        let e = load("retire = \"../x\"\n").unwrap_err();
        assert!(
            format!("{e:#}").contains(".agent-fleet/fleet.toml"),
            "{e:#}"
        );
        // Any other key makes it a whole file: its own keys over the machine's (#2823).
        let (c, dir) = load("base = \"origin/next\"\n[sweep]\nclean = [\"c\"]\n").unwrap();
        assert_eq!(dir, co.path().join(".agent-fleet"));
        assert_eq!(c.base, "origin/next");
        assert!(!c.profiles.is_empty());
        // What is not taken from the machine's stays out: its `retire` and its transcripts.
        assert!(!c.transcripts_delete());
        // A whole file that cannot be read with the machine's is read alone, and refused.
        let e = load("nope = 1\n").unwrap_err();
        assert!(format!("{e:#}").contains("unknown field `nope`"), "{e:#}");
    }

    #[test]
    fn retire_is_a_relative_script_like_ready() {
        let ok = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\nretire = \"bin/r.sh\"",
            1,
        );
        assert_eq!(cfg(&ok).unwrap().retire_script(), Some("bin/r.sh"));
        assert_eq!(cfg(CFG).unwrap().retire_script(), None);
        for bad in ["../x.sh", "/tmp/x.sh", ""] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\nretire = \"{bad}\""),
                1,
            );
            assert!(
                cfg(&src).unwrap_err().to_string().contains("retire"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_retire_table_carries_the_script_and_the_transcripts_switch() {
        // TOML cannot hold `retire = "x"` and `[retire]` together: the table's `script` is
        // the same hook in table form.
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\nscript = \"bin/r.sh\"\ntranscripts = \"delete\"",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(c.retire_script(), Some("bin/r.sh"));
        assert!(c.transcripts_delete());
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\ntranscripts = \"keep\"",
            1,
        );
        let c = cfg(&src).unwrap();
        assert_eq!(c.retire_script(), None);
        assert!(!c.transcripts_delete());
        assert!(!cfg(CFG).unwrap().transcripts_delete());
    }

    #[test]
    fn the_transcripts_switch_rejects_unknown_values_and_keys() {
        for bad in ["gone", "delet", "1"] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\n[retire]\ntranscripts = \"{bad}\""),
                1,
            );
            assert!(cfg(&src).is_err(), "{bad}");
        }
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\n[retire]\ntranscript = \"delete\"",
            1,
        );
        assert!(cfg(&src).is_err(), "a typo is no transcripts switch");
        // `retire = "x"` and `[retire]` in one file is a TOML duplicate key.
        let src = CFG.replacen(
            "brief = \"b.md\"",
            "brief = \"b.md\"\nretire = \"bin/r.sh\"\n[retire]\ntranscripts = \"delete\"",
            1,
        );
        assert!(cfg(&src).is_err());
    }

    #[test]
    fn an_env_file_names_an_absolute_or_home_path_for_a_variable_set_nowhere_else() {
        let with = |lines: &str| {
            cfg(&CFG.replacen("[profiles.devin]", &format!("[profiles.devin]\n{lines}"), 1))
        };
        for ok in ["~/k", "/etc/k"] {
            with(&format!("env_file = {{ KEY = \"{ok}\" }}")).unwrap();
        }
        for (bad, why) in [
            ("env_file = { \"A B\" = \"/k\" }", "valid name"),
            ("env_file = { KEY = \"k\" }", "starts with / or ~/"),
            ("env_file = { KEY = \"~other/k\" }", "starts with / or ~/"),
            (
                "env_file = { KEY = \"/k\" }\nenv = { KEY = \"v\" }",
                "in env_file and in env",
            ),
            (
                "env_file = { KEY = \"/k\" }\nunset_env = [\"KEY\"]",
                "in env_file and in env",
            ),
        ] {
            let e = format!("{:#}", with(bad).unwrap_err());
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    /// The commented API-key profiles of the example are meant to be uncommented as they are.
    #[test]
    fn the_examples_api_key_profiles_parse_uncommented() {
        let example = include_str!("../docs/fleet.example.toml");
        let (_, rest) = example.split_once("# [profiles.openrouter]\n").unwrap();
        let (block, _) = rest.split_once("\n# The chain below").unwrap();
        let profiles: String = block
            .lines()
            .map(|l| l.strip_prefix('#').unwrap_or(l).trim_start().to_string() + "\n")
            .collect();
        let src = example.replace(
            "# The chain below",
            &format!("[profiles.openrouter]\n{profiles}\n# The chain below"),
        );
        let c = cfg(&src).unwrap();
        let claude = &c.profiles["openrouter"];
        assert_eq!(claude.env["ANTHROPIC_API_KEY"], "");
        assert!(claude.env_file.contains_key("ANTHROPIC_AUTH_TOKEN"));
        let codex = &c.profiles["openrouter-codex"];
        assert!(codex.env_file.contains_key("OPENROUTER_API_KEY"));
    }

    #[test]
    fn a_profile_env_value_expands_only_a_leading_tilde() {
        assert_eq!(expand_tilde("~", Path::new("/h")), "/h");
        assert_eq!(expand_tilde("~/x y", Path::new("/h")), "/h/x y");
        assert_eq!(
            expand_tilde("~//tmp/x", Path::new("/h")),
            "/h/tmp/x",
            "slashes after ~/ cannot make the join escape home"
        );
        assert_eq!(expand_tilde("/~/x", Path::new("/h")), "/~/x");
        assert_eq!(expand_tilde("x~", Path::new("/h")), "x~");
    }

    #[test]
    fn an_unknown_fallback_anywhere_in_the_chain_is_an_error_not_a_panic() {
        // devin → sonnet → "nope": the chain walk must not index a missing profile.
        let src = CFG.replacen(
            "unset_env = [\"X\"]",
            "unset_env = [\"X\"]\nfallback = \"nope\"",
            1,
        );
        let e = cfg(&src).unwrap_err().to_string();
        assert!(e.contains("unknown profile"), "{e}");
    }

    #[test]
    fn config_rejects_bad_env_names_ready_paths_and_shared_prefixes() {
        for bad in ["1BAD", "A-B", "A B"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"{bad}\"]"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("unset_env"), "{bad}: {e}");
        }
        for bad in ["1BAD", "A-B", "A B"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"X\"]\nenv = {{ \"{bad}\" = \"x\" }}"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("env"), "{bad}: {e}");
        }
        for bad in ["\\u0000", "\\u0003", "\\u001b", "\\r", "\\n", "\\u007f"] {
            let src = CFG.replacen(
                "unset_env = [\"X\"]",
                &format!("unset_env = [\"X\"]\nenv = {{ X = \"a{bad}\" }}"),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("control character"), "{bad}: {e}");
        }
        let overlap = CFG.replacen(
            "unset_env = [\"X\"]",
            "unset_env = [\"X\"]\nenv = { X = \"x\" }",
            1,
        );
        let e = cfg(&overlap).unwrap_err().to_string();
        assert!(e.contains("both env and unset_env"), "{e}");
        for bad in ["../x.sh", "/tmp/x.sh", "a/../../b"] {
            let src = CFG.replacen(
                "brief = \"b.md\"",
                &format!("brief = \"b.md\"\nready = \"{bad}\""),
                1,
            );
            let e = cfg(&src).unwrap_err().to_string();
            assert!(e.contains("ready"), "{bad}: {e}");
        }
        let dup = CFG.replacen("prefix = \"s-\"", "prefix = \"dv-\"", 1);
        assert!(cfg(&dup).unwrap_err().to_string().contains("share prefix"));
    }

    pub(crate) const CFG: &str = r#"
session = "s"
brief = "b.md"
[profiles.devin]
kind = "devin"
prefix = "dv-"
cap = 2
fallback = "sonnet"
handoff_min = 5
[profiles.sonnet]
kind = "claude"
args = ["--model", "sonnet"]
unset_env = ["X"]
prefix = "s-"
[profiles.opus]
kind = "claude"
prefix = "o-"
[[rules]]
match = ["ios", "label:mobile"]
profile = "devin"
host = "mac.local"
level = "implementation-lead"
[[rules]]
match = ["research"]
profile = "opus"
[[rules]]
profile = "devin"
"#;

    pub(crate) fn cfg(src: &str) -> Result<FleetConfig> {
        FleetConfig::parse(src)
    }

    #[test]
    fn review_release_reads_keep_and_ready_and_refuses_the_rest() {
        let base = format!("{CFG}\n[review]\n");
        assert_eq!(cfg(CFG).unwrap().review.release, Release::Keep);
        let ready = cfg(&format!("{base}release = \"ready\"\n")).unwrap();
        assert_eq!(ready.review.release, Release::Ready);
        let keep = cfg(&format!("{base}release = \"keep\"\n")).unwrap();
        assert_eq!(keep.review.release, Release::Keep);
        assert!(cfg(&format!("{base}release = \"always\"\n")).is_err());
    }

    #[test]
    fn slug_from_remote_urls() {
        for url in [
            "git@github.com:acme/thing.git",
            "https://github.com/acme/thing.git",
            "https://github.com/acme/thing",
            "ssh://git@github.com/acme/thing",
        ] {
            assert_eq!(slug_from_url(url).as_deref(), Some("acme/thing"), "{url}");
        }
        assert_eq!(slug_from_url("git@example.org:acme/thing"), None);
        assert_eq!(slug_from_url("/local/path"), None);
    }

    #[test]
    fn phones_are_off_unless_one_address_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let with = |src: &str| {
            std::fs::write(dir.path().join("fleet.toml"), src).unwrap();
            phones_config(dir.path())
        };
        assert_eq!(phones_config(dir.path()).unwrap(), None);
        assert_eq!(with("mux = \"tmux\"\n").unwrap(), None);
        let on = with("[phones]\nlisten = \"127.0.0.1:7443\"\n").unwrap();
        assert_eq!(on.unwrap().listen.port(), 7443);
        for bad in [
            "0.0.0.0:7443",
            "[::]:7443",
            "[::ffff:0.0.0.0]:7443",
            "224.0.0.1:7443",
            "127.0.0.1:0",
            "localhost:7443",
        ] {
            let e = with(&format!("[phones]\nlisten = \"{bad}\"\n"));
            assert!(e.is_err(), "{bad}");
        }
        assert!(with("[phones]\nlisten = \"127.0.0.1:1\"\nport = 2\n").is_err());
        let named = |a: &str| {
            with(&format!(
                "[phones]\nlisten = \"127.0.0.1:1\"\naddress = \"{a}\"\n"
            ))
        };
        assert!(named("hub.example:7443").is_ok());
        assert!(named("[::1]:7443").is_ok());
        for bad in ["hub.example", "hub.example:0", "a&k=1:2", "a b:1", ""] {
            assert!(named(bad).is_err(), "{bad}");
        }
        // A bad section fails its own reader, not the others of the machine file.
        assert!(registered(dir.path()).unwrap().is_empty());
        for (name, ok) in [
            ("home-mac_2.lan", true),
            (&"n".repeat(32), true),
            (&"n".repeat(33), false),
            ("", false),
            ("home mac", false),
            ("a&c=1", false),
            ("büro", false),
        ] {
            std::fs::write(
                dir.path().join("fleet.toml"),
                format!("[phones]\nlisten = \"127.0.0.1:1\"\nname = \"{name}\"\n"),
            )
            .unwrap();
            assert_eq!(phones_config(dir.path()).is_ok(), ok, "{name:?}");
        }
    }

    /// The machine's file is also the fleet config of a checkout with none, so `[phones]`, and
    /// a key a later version puts in it, must not make the whole file unreadable.
    #[test]
    fn a_fleet_config_reads_with_a_phones_section() {
        let src = "brief = \"b.md\"\n[profiles.a]\nkind = \"claude\"\n[[rules]]\nprofile = \"a\"\n";
        FleetConfig::parse(src).unwrap();
        let with = format!("{src}[phones]\nlisten = \"127.0.0.1:7443\"\nlater = true\n");
        FleetConfig::parse(&with).unwrap();
    }
}
