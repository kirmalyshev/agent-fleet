//! Routing: which profile and host a spawn takes (`decide`). fleet.toml's rules match an issue's
//! title and labels, and the pick is held to its host's load, disk, memory and quota limits.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};

use super::quota_kind;
use crate::brief::Issue;
use crate::cmdline::has_word;
use crate::event::*;
use crate::fleet_config::{Class, Estimate, Role, word};
use crate::fleet_config::{FleetConfig, SPAWN_DISK};
use crate::state::State;
pub(crate) use crate::state::quota_block_reason;

/// Whether the spawn runs in the host's own checkout: `--in-place` asks for it outright, and
/// a lead — a domain-lead or the root coordinator, which writes no code — runs there by
/// default; `--branch` is the opt-out.
pub fn in_place(flag: bool, branch: &Option<String>, level: Level) -> bool {
    flag || (branch.is_none() && matches!(level, Level::DomainLead | Level::RootCoordinator))
}

/// `<owner/repo>#<issue>`.
pub fn parse_target(s: &str) -> Result<(String, Option<u64>)> {
    let (repo, n) = match s.rsplit_once('#') {
        Some((repo, n)) => (repo, Some(n)),
        None => (s, None),
    };
    if repo.split('/').count() != 2 || repo.split('/').any(str::is_empty) {
        bail!("not <owner/repo>#<issue> or <owner/repo>: {s}");
    }
    let n = n
        .map(|n| {
            n.parse::<u64>()
                .with_context(|| format!("not an issue number: {n}"))
        })
        .transpose()?;
    Ok((repo.to_string(), n))
}

/// [`parse_target`] for a command that names a pull request: `#pr<n>` is taken too, the form
/// a tell writes where `#<n>` is an issue.
pub fn parse_pr_target(s: &str) -> Result<(String, Option<u64>)> {
    parse_target(&s.replacen("#pr", "#", 1))
}

/// The first keyword of the rule that hits, if any. Only the issue routes: `--scope` narrows the
/// work and never picks the worker.
fn rule_match(kws: &[String], issue: &Issue) -> Option<String> {
    for kw in kws {
        let hit = match kw.strip_prefix("label:") {
            Some(l) => issue.labels.iter().any(|x| x.eq_ignore_ascii_case(l)),
            None => has_word(&issue.title, kw) || issue.labels.iter().any(|l| has_word(l, kw)),
        };
        if hit {
            return Some(kw.clone());
        }
    }
    None
}

/// Where a spawn goes: the profile after the fallback walk, its host and level, and `why`.
#[derive(Debug)]
pub struct Decision {
    pub profile: String,
    pub host: String,
    pub level: Level,
    /// The class the profile was chosen by, where `[classes]` chose.
    pub class: Option<Class>,
    /// Every step of the decision.
    pub why: String,
}

/// What `spawn.requested` records of a choice by role: nothing until `on`, as an older hub or
/// host reads neither (`writers::WRITERS_ON`).
pub fn recorded(
    class: Option<Class>,
    estimate: Option<Estimate>,
    role: Option<Role>,
    on: bool,
) -> (Option<String>, Option<String>, Option<String>) {
    (
        class.filter(|_| on).map(word),
        estimate.filter(|_| on).map(word),
        role.filter(|_| on).map(word),
    )
}

/// `--profile`/`--host`/`--level` overrides from the CLI.
#[derive(Default)]
pub struct Overrides<'a> {
    pub profile: Option<&'a str>,
    pub host: Option<&'a str>,
    pub level: Option<Level>,
    pub role: Option<Role>,
    pub estimate: Option<Estimate>,
    /// Why this estimate or this profile.
    pub reason: Option<&'a str>,
    /// The spawn reads a pull request (`--reviews`).
    pub reviews: bool,
}

#[derive(Debug, Clone)]
enum HostRule {
    /// `--host`, or a rule naming one host: overload refuses, never reroutes.
    Strict(String),
    /// The rule's open host choice: `preferred` first, then the other hosts it allows. Used only
    /// when `preferred` is over the machine-pressure limits.
    Open {
        preferred: String,
        allowed: Vec<String>,
    },
    /// Neither the command nor a rule names a host: the one it runs on, and no other. `by_rule`:
    /// a rule chose, so its `host` list could name more.
    Unnamed { here: String, by_rule: bool },
}

impl HostRule {
    fn preferred(&self) -> &str {
        match self {
            Self::Strict(h) => h,
            Self::Open { preferred, .. } => preferred,
            Self::Unnamed { here, .. } => here,
        }
    }
}
/// A spawn refused because its host, and every host its rule allows, is over the load, disk,
/// memory or swap limits: `agent-fleet spawn` queues it rather than failing (#374).
#[derive(Debug)]
pub struct OverLimits(pub String);

impl std::fmt::Display for OverLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OverLimits {}

/// No profile of the role's class is free (#2823): `agent-fleet spawn` queues it as over limits,
/// but in the queue only this entry waits, for another class may have a seat.
#[derive(Debug)]
pub struct ClassHeld(pub String);

impl std::fmt::Display for ClassHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClassHeld {}

/// The only hosts that could take the spawn cannot start an agent (#1644): refused at once;
/// one already queued waits.
#[derive(Debug)]
pub struct CannotStart(pub String);

impl std::fmt::Display for CannotStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CannotStart {}

/// Load per core within which hosts count as equal, so spawns do not flip between them (#738).
const LOAD_MARGIN: f64 = 0.1;

/// The free disk a spawn asks for: the floor, and the room for its own tree and build.
fn spawn_disk_needed(floor: u64) -> u64 {
    floor.saturating_add(SPAWN_DISK)
}

/// The free disk of `host` less the room kept for the trees its last report may not show yet,
/// and the spawns those are of (#2830). A spawn into a given tree or the checkout makes none.
fn disk_left<'a>(
    state: &'a State,
    host: &'a str,
    h: &crate::state::Host,
) -> (u64, Vec<&'a crate::state::Spawn>) {
    let trees: Vec<_> = state
        .unseen_spawns(host, h.ts, Utc::now())
        .filter(|sp| sp.request.worktree.is_none() && !sp.request.in_place)
        .collect();
    let kept = (trees.len() as u64).saturating_mul(SPAWN_DISK);
    let left = h.disk_free.saturating_sub(kept);
    (left, trees)
}

/// `(free, needed)` bytes where `host` has too little disk for a spawn. Unlike load, memory and
/// swap, this does not pass within the hour.
pub(crate) fn too_full(cfg: &FleetConfig, state: &State, host: &str) -> Option<(u64, u64)> {
    let h = state.hosts.get(host)?;
    let needed = spawn_disk_needed(cfg.limits().min_disk_free);
    let (left, _) = disk_left(state, host, h);
    (h.disk_total > 0 && left < needed).then_some((left, needed))
}

pub(crate) fn host_pressure(cfg: &FleetConfig, state: &State, host: &str) -> Vec<String> {
    let Some(h) = state.hosts.get(host) else {
        return Vec::new();
    };
    let limits = cfg.limits();
    let mut out = h.pressure(&limits);
    // A spawn that would take the host under its floor is refused like one already under it.
    let (left, trees) = disk_left(state, host, h);
    if h.disk_total > 0
        && h.disk_free >= limits.min_disk_free
        && left < spawn_disk_needed(limits.min_disk_free)
    {
        // Each by name and since when, so that one which is stuck shows (#3033).
        let named: Vec<String> = trees
            .iter()
            .map(|sp| {
                let since = sp.start().map_or(sp.since, |s| s.at);
                format!("{} since {} UTC", sp.request.name, since.format("%H:%M"))
            })
            .collect();
        let kept = match named.len() {
            0 => String::new(),
            n => format!(
                ", {:.1} GB of it kept for {n} just started ({})",
                (h.disk_free - left) as f64 / 1e9,
                named.join(", ")
            ),
        };
        out.push(format!(
            "disk free {:.1} GB{kept}: a spawn's tree and build ({:.1} GB) would take it under the {:.1} GB floor",
            h.disk_free as f64 / 1e9,
            SPAWN_DISK as f64 / 1e9,
            limits.min_disk_free as f64 / 1e9
        ));
    }
    out
}

/// `quota_block_reason`, except that an `Unknown` quota (#1077) lets one probe spawn through:
/// the first of that kind on the host after the reset. Its use refreshes the reading; the rest
/// wait for it. Without a probe nothing would use the account and the hold would never end.
/// A probe that failed to start does not count.
pub(crate) fn quota_gate(
    cfg: &FleetConfig,
    state: &State,
    host: &str,
    kind: &str,
    now: DateTime<Utc>,
) -> Option<String> {
    let reason = quota_block_reason(state, host, kind, now)?;
    let q = state.quotas.get(&format!("{host}:{kind}"))?;
    if q.state_at(now) != crate::state::QuotaState::Unknown {
        return Some(reason);
    }
    let reset = q
        .windows
        .iter()
        .filter(|w| w.used_pct >= 100.0)
        .filter_map(|w| w.resets_at)
        .filter(|r| *r <= now)
        .max()?;
    let probing = state.spawns.values().any(|sp| {
        sp.request.host == host
            && sp.since > reset
            && sp.result().is_none_or(|r| r.ok)
            && cfg
                .profiles
                .get(&sp.request.profile)
                .is_some_and(|p| quota_kind(p) == kind)
    });
    probing.then(|| format!("{reason}; one probe spawn is running"))
}

/// Why `profile` cannot start on `host` for its own sake: its account's quota or login, or agents
/// of it that never started. `decide` walks past it; `doctor` says it (#2876).
pub(crate) fn profile_refused(
    cfg: &FleetConfig,
    state: &State,
    host: &str,
    profile: &str,
    now: DateTime<Utc>,
) -> Option<String> {
    let kind = quota_kind(cfg.profiles.get(profile)?);
    quota_gate(cfg, state, host, &kind, now).or_else(|| state.profile_held(host, profile, now))
}

/// Why no agent of any profile can start on `host` now: down, no multiplexer, or over a limit.
pub(crate) fn host_refused(cfg: &FleetConfig, state: &State, host: &str) -> Vec<String> {
    match host_down(state, host, Utc::now()).or_else(|| no_start(state, host)) {
        Some(why) => vec![why],
        None => host_pressure(cfg, state, host),
    }
}

/// The host a spawn may use after machine pressure is applied. A strict host refuses; an open
/// one reroutes to a fresh-reporting allowed host under the limits where this profile's quota
/// account is not out. Missing measurements never condemn the preferred host (the fleet may be
/// mid-upgrade), but an alternate must have machine stats to be provably under the limit.
fn choose_host(
    cfg: &FleetConfig,
    state: &State,
    repo: &str,
    profile: &str,
    rule: &HostRule,
    why: &mut Vec<String>,
) -> Result<String> {
    let preferred = rule.preferred().to_string();
    // A host that stopped reporting is down, not loaded: a plain refusal, never `OverLimits`
    // (which `spawn` queues for a host that would come back) (#109).
    let down = host_down(state, &preferred, Utc::now());
    let cannot = down
        .is_none()
        .then(|| no_start(state, &preferred))
        .flatten();
    let preferred_pressure = host_refused(cfg, state, &preferred);
    if preferred_pressure.is_empty() && matches!(rule, HostRule::Strict(_)) {
        return Ok(preferred);
    }
    if let (Some(d), HostRule::Strict(_)) = (&down, rule) {
        bail!("{d}");
    }
    if let (Some(d), HostRule::Strict(_)) = (&cannot, rule) {
        return Err(CannotStart(d.clone()).into());
    }
    let mut detail = format!(
        "host {preferred} is over its spawn limits: {}",
        preferred_pressure.join("; ")
    );
    if preferred_pressure
        .iter()
        .any(|r| r.starts_with("disk free"))
        && let Some(h) = state.hosts.get(&preferred)
    {
        let top = h.disk_breakdown(3);
        if !top.is_empty() {
            detail += &format!("; largest: {}", top.join(", "));
        }
    }
    if matches!(rule, HostRule::Strict(_)) {
        return Err(OverLimits(detail).into());
    }
    let allowed: &[String] = match rule {
        HostRule::Open { allowed, .. } => allowed,
        HostRule::Strict(_) | HostRule::Unnamed { .. } => &[],
    };
    // Every host the rule allows that is under its limits competes on 5-minute load per core
    // (#738); list order breaks ties within `LOAD_MARGIN`. Missing measurements never condemn
    // the preferred host, so it counts as idle; an alternate must have machine stats.
    let load_of = |h: &str| state.hosts.get(h).and_then(|x| x.load5_per_core());
    let mut eligible: Vec<(String, f64)> = Vec::new();
    if preferred_pressure.is_empty() {
        eligible.push((preferred.clone(), load_of(&preferred).unwrap_or(0.0)));
    }
    for host in allowed {
        match alternate(cfg, state, repo, profile, host) {
            Ok(()) => eligible.push((host.clone(), load_of(host).unwrap_or(f64::MAX))),
            Err(Some(reason)) => why.push(format!("{host} skipped: {reason}")),
            Err(None) => {}
        }
    }
    let lightest = eligible.iter().map(|(_, l)| *l).fold(f64::MAX, f64::min);
    if let Some((host, load)) = eligible.iter().find(|(_, l)| *l <= lightest + LOAD_MARGIN) {
        let loads: Vec<String> = eligible
            .iter()
            .map(|(h, l)| format!("{h} {l:.2}/core"))
            .collect();
        if preferred_pressure.is_empty() {
            why.push(format!(
                "load5 per core [{}]: {host} wins at {load:.2}",
                loads.join(", ")
            ));
            if *host != preferred {
                why.push(format!("rerouted to {host}"));
            }
        } else {
            why.push(format!(
                "{preferred} skipped: {}; rerouted to {host} (load5 per core [{}])",
                preferred_pressure.join("; "),
                loads.join(", ")
            ));
        }
        return Ok(host.clone());
    }
    if let Some(d) = down {
        bail!("{d}; no allowed host can take it");
    }
    if let Some(d) = cannot {
        let none = if allowed.is_empty() {
            ""
        } else {
            " No allowed host can take it."
        };
        return Err(CannotStart(format!("{d}{none}")).into());
    }
    let hint = match rule {
        HostRule::Unnamed { by_rule, .. } => state
            .hosts
            .keys()
            .filter(|h| **h != preferred && alternate(cfg, state, repo, profile, h).is_ok())
            .min_by(|a, b| {
                let load = |h: &str| load_of(h).unwrap_or(f64::MAX);
                load(a).total_cmp(&load(b))
            })
            .map(|h| elsewhere(&preferred, h, repo, *by_rule)),
        _ => None,
    };
    let hint = hint.unwrap_or_default();
    Err(OverLimits(format!("{detail}; no allowed host can take it{hint}")).into())
}

/// What a refusal says when nobody named a host and `other` has room (#3033): the fleet moves no
/// spawn to a machine nobody chose.
fn elsewhere(here: &str, other: &str, repo: &str, by_rule: bool) -> String {
    let list = match by_rule {
        true => format!(", or list both in the rule: host = [{here:?}, {other:?}]"),
        false => String::new(),
    };
    format!(
        ". Host {other} serves {repo} and has room, and nothing named it: spawn with --host \
         {other} (`agent-fleet unqueue` a queued one first){list}"
    )
}

/// Whether `host`, not the preferred one, can take a spawn of `profile` in `repo` now: it reports,
/// serves the repository and is under its limits. `Err` says why not, where there is more to say
/// than that it is no candidate.
fn alternate(
    cfg: &FleetConfig,
    state: &State,
    repo: &str,
    profile: &str,
    host: &str,
) -> Result<(), Option<String>> {
    let now = Utc::now();
    let h = state.hosts.get(host).ok_or(None)?;
    // A new-format host reports the repositories it serves; an empty list means none. A
    // pre-upgrade report has no machine stats and proves nothing either way.
    if now - h.ts > HOST_DOWN_AFTER || h.machine.is_none() || !h.repos.iter().any(|r| r == repo) {
        return Err(None);
    }
    if let Some(reason) = no_start(state, host) {
        return Err(Some(reason));
    }
    let pressure = host_pressure(cfg, state, host);
    if !pressure.is_empty() {
        return Err(Some(pressure.join("; ")));
    }
    match profile_refused(cfg, state, host, profile, now) {
        Some(reason) => Err(Some(reason)),
        None => Ok(()),
    }
}

/// Why no agent can start on `host`, if its report says so.
pub(crate) fn no_start(state: &State, host: &str) -> Option<String> {
    let why = state.hosts.get(host)?.mux_down.as_ref()?;
    Some(format!("host {host}: {why}"))
}

pub(crate) use crate::state::HOST_DOWN_AFTER;
fn host_down(state: &State, host: &str, now: chrono::DateTime<Utc>) -> Option<String> {
    let h = state.hosts.get(host)?;
    (now - h.ts > HOST_DOWN_AFTER).then(|| {
        format!(
            "host {host} is down (last seen {} ago)",
            crate::ui::ago(now, h.ts)
        )
    })
}

/// The seats of `profile` in `repo` that are held (`State::seat_holders`): what its `cap`
/// counts. A reviewer at rest whose review is recorded holds none (#2437): the cleanup is
/// about to close it.
pub(crate) fn profile_load(state: &State, profile: &str, repo: &str) -> usize {
    state
        .seat_holders(Utc::now())
        .iter()
        .filter(|s| s.request.profile == profile && s.request.repo == repo)
        .filter(|s| !crate::idle::rests_reviewed(state, &s.request.agent))
        .count()
}

/// Every profile of `class` is out of quota, at its cap or held: the queue keeps the spawn.
fn held(class: Class, why: &[String]) -> ClassHeld {
    ClassHeld(format!(
        "no profile of class {} is free now ({})",
        word(class),
        why.join("; ")
    ))
}

/// Pick the rule (or the `--profile` override), then walk fallbacks past a profile out of
/// quota on the target host (at `cap` it waits for a seat), and apply the target host's machine-pressure limits.
pub fn decide(
    cfg: &FleetConfig,
    issue: &Issue,
    o: &Overrides<'_>,
    state: &State,
    local_host: &str,
) -> Result<Decision> {
    let mut why = Vec::new();
    let mut rule_named = "the default rule".to_string();
    // The default rule that names no repository either says nothing about an account.
    let mut plain_rule = false;
    let (mut profile, rule_host, rule_level, mut listed) = match o.profile {
        Some(p) => {
            if !cfg.profiles.contains_key(p) {
                bail!("no profile {p:?} in fleet.toml");
            }
            why.push(format!("--profile {p}"));
            (p.to_string(), Vec::new(), None, Vec::new())
        }
        None => {
            let (rule, kw) = cfg
                .rules_for(&issue.repo)
                .map(|r| (r, r.keywords.as_deref().and_then(|k| rule_match(k, issue))))
                .find(|(r, kw)| r.is_default() || kw.is_some())
                .context("fleet.toml: no rule applies")?;
            let mut step = match &kw {
                Some(k) => {
                    rule_named = format!("the rule that matched {k:?}");
                    format!("matched {k:?}")
                }
                None => "default rule".into(),
            };
            if rule.repos.is_some() {
                step.push_str(&format!(" for {}", issue.repo));
            }
            plain_rule = rule.is_default() && rule.repos.is_none();
            why.push(step);
            (
                rule.profile
                    .first()
                    .cloned()
                    .context("fleet.toml: rule names no profile")?,
                rule.host.clone(),
                rule.level,
                rule.profile.clone(),
            )
        }
    };
    let host_rule = if let Some(h) = o.host {
        // A host of another instance reports to another hub: its agents would answer there, and
        // this spawn would wait on a host that never sees it (#736). No host reports at all
        // (a hub just up, no fleet state) proves nothing, so that case passes.
        if !state.hosts.is_empty() && !state.hosts.contains_key(h) {
            bail!(
                "host {h} is not a host of this instance; a spawn cannot cross instances. \
                 Run it from a lead of the instance that host serves (`--instance <name>`, see `agent-fleet instances`)"
            );
        }
        HostRule::Strict(h.to_string())
    } else if rule_host.len() == 1 {
        HostRule::Strict(rule_host[0].clone())
    } else if !rule_host.is_empty() {
        HostRule::Open {
            preferred: rule_host[0].clone(),
            allowed: rule_host[1..].to_vec(),
        }
    } else {
        HostRule::Unnamed {
            here: local_host.to_string(),
            by_rule: o.profile.is_none(),
        }
    };
    // A profile may pin its host. An explicit `--host` wins; otherwise the pin replaces the
    // rule's host choice for that profile and is strict. Quota is read on each candidate's
    // effective preferred host while the profile is chosen. Machine-pressure rerouting happens
    // once the profile (and therefore its kind) is fixed.
    let rule_for = |profile: &str| {
        if let Some(h) = o.host {
            HostRule::Strict(h.to_string())
        } else if let Some(h) = cfg.profiles[profile].host.as_ref() {
            HostRule::Strict(h.clone())
        } else {
            host_rule.clone()
        }
    };
    let level = o.level.or(rule_level).unwrap_or(Level::Implementer);
    // A model by role (#2823): with `[classes]`, the rule's list is cut to the profiles of the
    // role's class, and no fallback leaves that. A rule may keep a repository on one account, so
    // one with no profile of the class holds as it is; a reader is refused there. The default
    // rule that names no repository either keeps nothing: it gives the class's list instead.
    let mut classed = None;
    let mut estimate_said = false;
    if o.profile.is_none() && !cfg.classes.is_empty() {
        let role = o.role.unwrap_or_else(|| Role::of(level, o.reviews));
        let class = role.class(o.estimate, &cfg.roles);
        let mut step = format!("role {}", word(role));
        if let Some(e) = o.estimate.filter(|_| role == Role::Implementer) {
            estimate_said = true;
            step.push_str(&format!(", estimate {}", word(e)));
        }
        why.push(format!("{step}: class {}", word(class)));
        let of_class = cfg.of_class(class);
        let kept: Vec<String> = (listed.iter())
            .filter(|p| of_class.contains(p))
            .cloned()
            .collect();
        if !kept.is_empty() {
            profile = kept[0].clone();
            listed = kept;
            classed = Some(class);
        } else if plain_rule {
            if of_class.is_empty() {
                bail!(
                    "[classes] {0} of fleet.toml names no profile that there is, and a {1} takes that class",
                    word(class),
                    word(role)
                );
            }
            profile = of_class[0].clone();
            listed = of_class;
            classed = Some(class);
        } else if role == Role::Reader {
            bail!(
                "a reader takes a profile of class {}, and {rule_named} of fleet.toml has none ([classes])",
                word(class)
            );
        } else {
            why.push(format!(
                "{rule_named} has no profile of class {}: its list holds",
                word(class)
            ));
        }
    }
    // An estimate that chose nothing is kept beside its reason all the same.
    if let Some(e) = o.estimate.filter(|_| !estimate_said) {
        why.push(format!("estimate {}", word(e)));
    }
    if let Some(reason) = o.reason {
        why.push(format!("reason: {reason}"));
    }
    // Review backlog (#565): queued like a load refusal, retried until a merge or review drains
    // it. The host's reviewers never come through here, and `spawn --reviews` sets no `max_waiting`;
    // leads are not implementers.
    if level == Level::Implementer
        && let Some(max) = cfg.review.max_waiting
        && let Some(w) =
            crate::flow::waiting(state, Utc::now()).get(&issue.repo.to_ascii_lowercase())
        && w.len() >= max
    {
        let prs: Vec<String> = w.iter().map(|w| format!("#{}", w.pr)).collect();
        return Err(OverLimits(format!(
            "review backlog {}/{max}: {}",
            w.len(),
            prs.join(" ")
        ))
        .into());
    }
    let load = |profile: &str| profile_load(state, profile, &issue.repo);
    let no_quota = |profile: &str| {
        let host = rule_for(profile).preferred().to_string();
        let now = Utc::now();
        profile_refused(cfg, state, &host, profile, now)
    };
    // A rule that lists several profiles: the least-loaded one with a seat and quota; the list
    // order breaks ties. Load counts this repo's agents and pending requests on every host,
    // quota is the target host's.
    if listed.len() > 1 {
        let mut pick: Option<(usize, &String)> = None;
        let mut any_full = false;
        for p in &listed {
            let cap = cfg.profiles[p].cap;
            let n = load(p);
            let full = cap.is_some_and(|c| n >= c as usize);
            let out = no_quota(p);
            if full {
                any_full = true;
                why.push(format!("{p} at cap {}", cap.unwrap_or(0)));
            }
            if let Some(reason) = &out {
                why.push(format!(
                    "{p} skipped: {reason} on {}",
                    rule_for(p).preferred()
                ));
            }
            if !full && out.is_none() && pick.is_none_or(|(m, _)| n < m) {
                pick = Some((n, p));
            }
        }
        if let Some((n, p)) = pick {
            why.push(format!(
                "picked {p} ({n} in use) of [{}]",
                listed.join(", ")
            ));
            let profile = p.clone();
            let host = choose_host(
                cfg,
                state,
                &issue.repo,
                &profile,
                &rule_for(&profile),
                &mut why,
            )?;
            return Ok(Decision {
                profile,
                host,
                level,
                class: classed,
                why: why.join("; "),
            });
        }
        // All of the class held just now: queued and tried again, not lost.
        if let Some(class) = classed {
            return Err(held(class, &why).into());
        }
        // A seat may free up: wait. Only when every one is out of quota does the first one's
        // fallback chain take over.
        if any_full {
            bail!(
                "no seat among [{}]: {}; wait for one to free",
                listed.join(", "),
                why.join("; ")
            );
        }
        // The first listed profile with a fallback names the chain's tail (#1135).
        match listed
            .iter()
            .find_map(|l| cfg.profiles[l].fallback.as_ref())
        {
            Some(f) => profile = f.clone(),
            None => bail!("no profile can take it ({})", why.join("; ")),
        }
    }
    loop {
        let p = &cfg.profiles[&profile];
        let full = p.cap.is_some_and(|cap| load(&profile) >= cap as usize);
        let out = no_quota(&profile);
        if !full && out.is_none() {
            break;
        }
        if full {
            why.push(format!("{profile} at cap {}", p.cap.unwrap_or(0)));
            if let Some(class) = classed {
                return Err(held(class, &why).into());
            }
            bail!("no seat: {}; wait for one to free", why.join("; "));
        }
        why.push(format!(
            "{profile} skipped: {} on {}",
            out.unwrap_or_else(|| "quota unavailable".into()),
            rule_for(&profile).preferred()
        ));
        if o.profile.is_some() {
            bail!("--profile {profile} cannot start: {}", why.join("; "));
        }
        if let Some(class) = classed {
            return Err(held(class, &why).into());
        }
        match &p.fallback {
            Some(f) => profile = f.clone(),
            None => bail!("no profile can take it ({})", why.join("; ")),
        }
    }
    let host = choose_host(
        cfg,
        state,
        &issue.repo,
        &profile,
        &rule_for(&profile),
        &mut why,
    )?;
    Ok(Decision {
        profile,
        host,
        level,
        class: classed,
        why: why.join("; "),
    })
}

/// Why no host would ever take a request for `session` on `host`: its host runs another one, and
/// skips the request without a word (#1902). None for a host that has not said which it runs.
pub fn session_refused(state: &State, host: &str, session: &str) -> Option<String> {
    let runs = &state.hosts.get(host)?.session;
    (!runs.is_empty() && runs != session).then(|| {
        format!(
            "the agent-fleet host on {host} runs herdr session `{runs}`, not `{session}`, so it \
             would never start this agent; set `session = \"{runs}\"` in fleet.toml, or run this \
             in that session"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spawn::tests::{CFG, actor, agy_valid, cfg, issue, machine_host, req};

    #[test]
    fn the_pr_form_of_a_forge_that_numbers_apart_is_no_spawn_target() {
        assert!(parse_target("team/app#pr2").is_err());
    }

    #[test]
    fn nothing_of_a_role_is_recorded_until_the_writers_are_on() {
        let (c, e) = (Some(Class::Strong), Some(Estimate::Hard));
        let r = Some(Role::Reader);
        assert_eq!(recorded(c, e, r, false), (None, None, None));
        let all = (
            Some("strong".into()),
            Some("hard".into()),
            Some("reader".into()),
        );
        assert_eq!(recorded(c, e, r, true), all);
    }

    /// A rule listing two classes, a single account's rule, and no `[classes]` at all.
    #[test]
    fn a_role_takes_its_class_inside_the_rules_list() {
        let base = "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\nfallback = \"mid\"\n\
            [profiles.mid]\nkind = \"claude\"\n[profiles.small]\nkind = \"claude\"\n\
            [[rules]]\nmatch = [\"own\"]\nprofile = [\"small\"]\n\
            [[rules]]\nprofile = [\"big\", \"mid\"]\n";
        let classed = cfg(&format!(
            "{base}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\ncheap = [\"small\"]\n"
        ))
        .unwrap();
        let pick = |c: &FleetConfig, s: &State, title: &str, estimate, role| {
            let o = Overrides {
                estimate,
                role,
                ..Default::default()
            };
            decide(c, &issue(title, &[]), &o, s, "h")
        };
        let held = |s: &mut State, p: &str| {
            s.breakers.insert(
                format!("h:{p}"),
                crate::stall::Breaker::Open {
                    opened: Utc::now(),
                    since: Utc::now(),
                },
            );
        };
        let mut s = State::default();
        let plain = cfg(base).unwrap();
        let today = pick(&plain, &s, "x", Some(Estimate::Hard), None).unwrap();
        assert_eq!(today.profile, "big");
        assert!(!today.why.contains("class"), "{}", today.why);
        let o = Overrides {
            estimate: Some(Estimate::Hard),
            reason: Some("on the fold"),
            ..Default::default()
        };
        let why = decide(&plain, &issue("x", &[]), &o, &s, "h").unwrap().why;
        assert!(why.contains("estimate hard; reason: on the fold"), "{why}");
        let named = |profile| {
            let o = Overrides {
                profile,
                estimate: Some(Estimate::Hard),
                reason: Some("on the fold"),
                ..Default::default()
            };
            let why = decide(&classed, &issue("x", &[]), &o, &s, "h").unwrap().why;
            assert_eq!(why.matches("estimate hard").count(), 1, "{why}");
            why
        };
        assert!(named(Some("mid")).contains("estimate hard; reason: on the fold"));
        named(None);
        let ordinary = pick(&classed, &s, "x", None, None).unwrap();
        assert_eq!(ordinary.profile, "mid");
        assert!(ordinary.why.contains("class medium"), "{}", ordinary.why);
        let hard = pick(&classed, &s, "x", Some(Estimate::Hard), None).unwrap();
        assert_eq!(hard.profile, "big");

        // The rule's list holds where it has none of the class; a reader is refused.
        let own = pick(&classed, &s, "own", None, None).unwrap();
        assert_eq!(own.profile, "small");
        assert!(own.why.contains("its list holds"), "{}", own.why);
        let e = pick(&classed, &s, "own", None, Some(Role::Reader)).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("class strong") && e.contains("\"own\""), "{e}");

        // `big` falls back to `mid` today, and never out of its class.
        held(&mut s, "big");
        assert_eq!(pick(&plain, &s, "x", None, None).unwrap().profile, "mid");
        let e = pick(&classed, &s, "x", Some(Estimate::Hard), None).unwrap_err();
        assert!(e.downcast_ref::<ClassHeld>().is_some(), "{e:#}");

        // The plain default rule with no profile of the class gives the class's list, a reader
        // too; a class that names none that is there is a plain refusal.
        let narrow = cfg(&format!(
            "{}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n",
            base.replace("[\"big\", \"mid\"]", "[\"mid\"]")
        ))
        .unwrap();
        let none = State::default();
        let got = pick(&narrow, &none, "x", Some(Estimate::Hard), None).unwrap();
        assert_eq!(got.profile, "big");
        let got = pick(&narrow, &none, "x", None, Some(Role::Reader)).unwrap();
        assert_eq!(got.profile, "big");
        let e = pick(&narrow, &none, "x", Some(Estimate::Small), None).unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_none(), "{e:#}");
        assert!(format!("{e:#}").contains("names no profile"), "{e:#}");
    }

    /// #1881: a profile whose agents never start is routed round, like one out of quota.
    #[test]
    fn a_held_profile_falls_back_or_is_refused_with_the_reason() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        let pick = |s: &State, profile: Option<&str>| {
            let o = Overrides {
                profile,
                ..Default::default()
            };
            decide(&c, &issue("x", &[]), &o, s, "h")
        };
        let usual = pick(&s, None).unwrap();
        let fallback = c.profiles[&usual.profile].fallback.clone();
        s.breakers.insert(
            format!("{}:{}", usual.host, usual.profile),
            crate::stall::Breaker::Open {
                opened: Utc::now(),
                since: Utc::now(),
            },
        );
        let e = format!("{:#}", pick(&s, Some(&usual.profile)).unwrap_err());
        assert!(e.contains("never started work"), "{e}");
        let got = pick(&s, None).unwrap();
        assert_eq!(Some(got.profile), fallback);
        assert!(got.why.contains("never started work"), "{}", got.why);

        // Half an hour on, the probe goes through.
        s.breakers.insert(
            format!("{}:{}", usual.host, usual.profile),
            crate::stall::Breaker::Open {
                opened: Utc::now() - crate::stall::BREAKER_WAIT,
                since: Utc::now() - crate::stall::BREAKER_WAIT,
            },
        );
        assert_eq!(pick(&s, None).unwrap().profile, usual.profile);
    }

    /// #2830: a tree a spawn is still to make, or made since the last report, is not free disk.
    #[test]
    fn disk_is_kept_for_the_trees_the_last_report_does_not_show() {
        let c = cfg(CFG).unwrap();
        let floor = c.limits().min_disk_free;
        let now = Utc::now();
        let full = |spawn: serde_json::Value, age: i64, ok: Option<bool>| {
            let mut s = State::default();
            let mut h = machine_host(0.1);
            h.disk_free = floor + SPAWN_DISK + 1;
            h.ts = now;
            s.hosts.insert("h".into(), h);
            let mut req = serde_json::json!({
                "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
                "branch": "b", "profile": "p", "brief": "x", "why": "t"
            });
            for (k, v) in spawn.as_object().unwrap() {
                req[k] = v.clone();
            }
            let at = now - chrono::Duration::minutes(age);
            let by = |kind, id: &str| crate::event::Actor {
                kind,
                id: id.into(),
            };
            let req = serde_json::from_value(req).unwrap();
            let mut ask = crate::event::Envelope::new(
                by(crate::event::ActorKind::Agent, "agent:h/s/lead"),
                "p",
                crate::event::Known::SpawnRequested(Box::new(req)),
            );
            ask.ts = at;
            let re = ask.id.clone();
            s.apply(&ask.into_event());
            if let Some(ok) = ok {
                let mut res = crate::event::Envelope::new(
                    by(crate::event::ActorKind::Host, "host:h"),
                    "p",
                    crate::event::Known::SpawnResult(crate::event::SpawnResult {
                        branch: None,
                        agent: "agent:h/s/a".into(),
                        ok,
                        pane: None,
                        worktree: None,
                        error: None,
                        model: None,
                    }),
                )
                .re(&re);
                res.ts = at;
                s.apply(&res.into_event());
            }
            (too_full(&c, &s, "h").is_some(), host_pressure(&c, &s, "h"))
        };
        let none = serde_json::json!({});
        let (kept, why) = full(none.clone(), 0, None);
        assert!(kept, "asked: {why:?}");
        assert!(why[0].starts_with("disk free") && why[0].contains("kept for 1 just started"));
        assert!(full(none.clone(), 1, Some(true)).0, "started");
        assert!(!full(none.clone(), 1, Some(false)).0, "failed");
        assert!(!full(none, 9, Some(true)).0, "the report shows it");
        for given in [
            serde_json::json!({ "worktree": "/w/x" }),
            serde_json::json!({ "in_place": true }),
        ] {
            assert!(!full(given.clone(), 0, None).0, "{given} makes no tree");
        }
    }

    /// #3033: what keeps the room of two spawns asked 56 minutes ago, each case folded.
    /// `started`, `answered` and `report` are minutes ago.
    fn decide_3033(started: Option<i64>, answered: Option<i64>, report: i64) -> Result<Decision> {
        use crate::event::{Actor, ActorKind, Envelope, Known, SpawnResult, SpawnStarted};
        let now = Utc::now();
        let ago = |m| now - chrono::Duration::minutes(m);
        let mut s = State::default();
        let mut h = machine_host(0.1);
        h.disk_free = 10_700_000_000;
        h.ts = ago(report);
        s.hosts.insert("h".into(), h);
        let by_host = || Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        for n in ["a", "b"] {
            let agent = format!("agent:h/s/{n}");
            let req = serde_json::from_value(serde_json::json!({
                "name": n, "agent": agent, "host": "h", "session": "s", "repo": "o/r",
                "branch": n, "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap();
            let lead = Actor {
                kind: ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            let mut ask = Envelope::new(lead, "p", Known::SpawnRequested(Box::new(req)));
            ask.ts = ago(56);
            let id = ask.id.clone();
            s.apply(&ask.into_event());
            if let Some(m) = started {
                let k = Known::SpawnStarted(SpawnStarted {
                    agent: agent.clone(),
                    run: "run1".into(),
                });
                let mut e = Envelope::new(by_host(), "p", k).re(&id);
                e.ts = ago(m);
                s.apply(&e.into_event());
            }
            if let Some(m) = answered {
                let k = Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent,
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                });
                let mut e = Envelope::new(by_host(), "p", k).re(&id);
                e.ts = ago(m);
                s.apply(&e.into_event());
            }
        }
        let o = Overrides {
            host: Some("h"),
            ..Default::default()
        };
        decide(&cfg(CFG).unwrap(), &issue("x", &[]), &o, &s, "h")
    }

    const KEPT_3033: &str = "disk free 10.7 GB, 10.0 GB of it kept for 2 just started";

    /// The one case that holds for 56 minutes: started, and never answered.
    #[test]
    fn room_is_given_back_of_a_start_that_was_never_answered() {
        let got = decide_3033(Some(55), None, 0);
        assert!(got.is_ok(), "{:#}", got.unwrap_err());
        // The edges: the last step of a slow start, at minute 34, still has its room.
        let limit = crate::state::START_KEEPS_ROOM.num_minutes();
        assert_eq!(limit, 35);
        let e = decide_3033(Some(limit - 1), None, 0).unwrap_err();
        assert!(e.to_string().contains(KEPT_3033), "{e:#}");
        assert!(decide_3033(Some(limit), None, 0).is_ok());
    }

    #[test]
    fn no_other_case_keeps_room_for_an_hour() {
        // Asked and never started: 15 minutes at most.
        assert!(decide_3033(None, None, 0).is_ok());
        // Answered: the five minutes of `UNSEEN`, whatever the age of a report that still counts.
        assert!(decide_3033(Some(55), Some(54), 0).is_ok());
        assert!(decide_3033(Some(55), Some(6), 2).is_ok());
        let e = decide_3033(Some(55), Some(4), 2).unwrap_err();
        assert!(e.to_string().contains(KEPT_3033), "{e:#}");
        // Each is named with the time it began.
        let e = decide_3033(Some(7), None, 0).unwrap_err().to_string();
        let at = (Utc::now() - chrono::Duration::minutes(7)).format("%H:%M");
        let before = (Utc::now() - chrono::Duration::minutes(8)).format("%H:%M");
        let named = |t| format!("just started (a since {t} UTC, b since {t} UTC)");
        assert!(e.contains(&named(at)) || e.contains(&named(before)), "{e}");
        // A report from before the answer: the host is down, which no queue waits for.
        let e = decide_3033(Some(55), Some(54), 55).unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_none(), "{e:#}");
        assert!(e.to_string().contains("is down"), "{e:#}");
    }

    /// #3033: nobody named a host, and another has room: said, never taken.
    #[test]
    fn a_refusal_names_the_host_with_room_only_where_nobody_named_one() {
        let full = || {
            let mut h = machine_host(0.1);
            h.disk_free = 6_000_000_000;
            h
        };
        let mut s = State::default();
        s.hosts.insert("h".into(), full());
        s.hosts.insert("far".into(), machine_host(0.1));
        let c = cfg(CFG).unwrap();
        let refusal = |s: &State, o: &Overrides| {
            let e = decide(&c, &issue("x", &[]), o, s, "h").unwrap_err();
            assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
            e.to_string()
        };
        let none = Overrides::default();
        let e = refusal(&s, &none);
        assert!(e.contains("spawn with --host far"), "{e}");
        assert!(e.contains("host = [\"h\", \"far\"]"), "{e}");
        // A profile given by hand goes past the rules: a rule's list would not help.
        let by_hand = Overrides {
            profile: Some("devin"),
            ..Default::default()
        };
        let e = refusal(&s, &by_hand);
        assert!(e.contains("--host far") && !e.contains("the rule"), "{e}");
        let named = Overrides {
            host: Some("h"),
            ..Default::default()
        };
        assert!(!refusal(&s, &named).contains("far"));
        // It has no room itself, or does not serve the repository.
        let mut no_repo = machine_host(0.1);
        no_repo.repos.clear();
        for far in [full(), no_repo] {
            s.hosts.insert("far".into(), far);
            assert!(!refusal(&s, &none).contains("far"));
        }
    }

    #[test]
    fn a_name_herdr_would_refuse_is_refused_with_the_rule_and_an_example() {
        for ok in ["r-1154", "s-294", "a", "dv_303", &"x".repeat(32)] {
            assert_eq!(crate::state::name_problem(ok), None, "{ok}");
        }
        let why = crate::state::name_problem("r-1.1.54").unwrap();
        assert!(why.contains("r-1154, not r-1.1.54"), "{why}");
        for bad in ["", "R-1", "1-r", "-r", "r 1", "r/1", &"x".repeat(33)] {
            assert!(crate::state::name_problem(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn a_target_with_no_issue_parses_and_a_title_makes_a_name() {
        assert_eq!(parse_target("o/r#12").unwrap(), ("o/r".into(), Some(12)));
        assert_eq!(parse_target("o/r").unwrap(), ("o/r".into(), None));
        assert!(parse_target("o/r#x").is_err());
        assert!(parse_target("just-a-name").is_err());
        assert_eq!(
            crate::brief::title_slug("Directory: sort NEW options!", 30),
            "directory-sort-new-options"
        );
        assert_eq!(
            crate::brief::title_slug("Directory: sort new options", 10),
            "directory"
        );
    }

    #[test]
    fn rules_match_words_and_labels() {
        let c = cfg(CFG).unwrap();
        let pick = |t: &str, labels: &[&str]| {
            decide(
                &c,
                &issue(t, labels),
                &Overrides::default(),
                &State::default(),
                "h",
            )
            .unwrap()
        };
        assert_eq!(pick("Fix the iOS thing", &[]).host, "mac.local");
        assert_eq!(pick("bios update", &[]).profile, "devin"); // whole words: "ios" ≠ "bios"
        assert_eq!(pick("x", &["mobile"]).host, "mac.local");
        assert_eq!(pick("x", &["design"]).profile, "devin"); // label:design needs rule's label
        assert_eq!(pick("do some research", &[]).profile, "opus");
    }

    /// #1347: `repos` limits a rule to those repositories, and holds together with `match`.
    #[test]
    fn a_rule_with_repos_routes_only_those_repositories() {
        let c = cfg(r#"
session = "s"
brief = "b.md"
[repos]
"o/r" = "/r"
"o/other" = "/other"
[profiles.devin]
kind = "devin"
prefix = "dv-"
[profiles.sonnet]
kind = "claude"
prefix = "s-"
[profiles.opus]
kind = "claude"
prefix = "o-"
[[rules]]
match = ["research"]
repos = ["o/r"]
profile = "opus"
[[rules]]
repos = ["o/r"]
profile = "sonnet"
host = "mac.local"
[[rules]]
profile = "devin"
"#)
        .unwrap();
        let pick = |repo: &str, title: &str| {
            let i = Issue {
                repo: repo.into(),
                ..issue(title, &[])
            };
            decide(&c, &i, &Overrides::default(), &State::default(), "h").unwrap()
        };
        let d = pick("o/r", "x");
        assert_eq!((&*d.profile, &*d.host), ("sonnet", "mac.local"));
        assert!(d.why.contains("default rule for o/r"), "{}", d.why);
        assert_eq!(pick("O/R", "x").profile, "sonnet", "any case");
        let d = pick("o/other", "x");
        assert_eq!((&*d.profile, &*d.host), ("devin", "h"));
        // `repos` and `match`: both must hold.
        assert_eq!(pick("o/r", "some research").profile, "opus");
        assert_eq!(pick("o/other", "some research").profile, "devin");
    }

    #[test]
    fn omp_is_the_default_only_when_it_is_the_only_program() {
        let pick = |found: &[&str], profile: Option<&str>| {
            let c = cfg(&crate::setup::fleet_toml(found)).unwrap();
            let overrides = Overrides {
                profile,
                ..Overrides::default()
            };
            decide(&c, &issue("x", &[]), &overrides, &State::default(), "h")
                .map(|d| d.profile)
                .map_err(|e| e.to_string())
        };
        assert_eq!(pick(&["omp"], None), Ok("omp".into()));
        for partner in ["claude", "codex", "devin", "agy"] {
            let mixed = [partner, "omp"];
            assert_eq!(
                pick(&mixed, None),
                pick(&[partner], None),
                "{mixed:?}: omp must not become the default"
            );
            let c = cfg(&crate::setup::fleet_toml(&mixed)).unwrap();
            assert!(
                c.profiles
                    .values()
                    .all(|p| p.fallback.as_deref() != Some("omp")),
                "{mixed:?}: omp must not join a fallback chain"
            );
        }
        let mixed = ["claude", "omp"];
        assert_eq!(pick(&mixed, Some("omp")), Ok("omp".into()));
        let c = cfg(&crate::setup::fleet_toml(&mixed)).unwrap();
        assert_eq!(c.profiles["haiku"].fallback, None);
        assert_eq!(c.profiles["omp"].fallback, None);
    }

    /// #1644: a host that does not reach its multiplexer takes no spawn; only where a spawn
    /// goes changes.
    #[test]
    fn a_host_where_no_agent_can_start_is_refused_or_rerouted_from() {
        let host = |mux_down: Option<&str>| {
            let mut h: crate::state::Host = serde_json::from_value(serde_json::json!({
                "agents": 0, "disk_free": 50_000_000_000u64, "disk_total": 100_000_000_000u64,
                "repos": ["o/r"], "ts": Utc::now(), "mux_down": mux_down,
            }))
            .unwrap();
            h.machine = Some(
                serde_json::from_value(serde_json::json!({
                    "load1": 1.0, "load5": 1.0, "load15": 1.0, "cores": 8,
                    "memory_used": 1, "memory_total": 32_000_000_000u64,
                }))
                .unwrap(),
            );
            h
        };
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        let why = "no agent can start here: the herdr session `s` is not running.";
        s.hosts.insert("laptop".into(), host(Some(why)));
        s.hosts.insert("backup".into(), host(None));
        let pinned = Overrides {
            host: Some("laptop"),
            ..Default::default()
        };
        // Named, or the rule's only one: refused with the sentence, and not for the limits,
        // which `spawn` would queue.
        for o in [pinned, Overrides::default()] {
            let e = decide(&c, &issue("x", &[]), &o, &s, "laptop").unwrap_err();
            assert!(e.downcast_ref::<CannotStart>().is_some(), "{e:#}");
            assert_eq!(e.to_string(), format!("host laptop: {why}"));
        }
        let open = cfg(&CFG.replace(
            "[[rules]]\nprofile = \"devin\"",
            "[[rules]]\nprofile = \"devin\"\nhost = [\"laptop\", \"backup\"]",
        ))
        .unwrap();
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup", "{:?}", d.why);
        s.hosts.insert("backup".into(), host(Some(why)));
        let e = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<CannotStart>().is_some(), "{e:#}");
        assert!(
            e.to_string().ends_with("No allowed host can take it."),
            "{e:#}"
        );
    }

    #[test]
    fn machine_pressure_refuses_or_reroutes_a_spawn_host() {
        let host = |load5, cores, disk_free| crate::state::Host {
            session: String::new(),
            with_cleanup: Vec::new(),
            rotate_refused: Vec::new(),
            disk_free,
            disk_total: 100_000_000_000,
            agents: 0,
            machine: Some(MachineStats {
                load1: load5,
                load5,
                load15: load5,
                cores,
                memory_used: 1_000_000_000,
                memory_total: 32_000_000_000,
                ..Default::default()
            }),
            disk: Some(DiskReport {
                sampled_at: Utc::now(),
                breakdown_at: Some(Utc::now()),
                breakdown: vec![DiskEntry {
                    root: "home".into(),
                    path: "/u/big".into(),
                    bytes: 8_000_000_000,
                    agent: None,
                }],
            }),
            repos: vec!["o/r".into()],
            mux_down: None,
            away: None,
            no_check: None,
            claude_untrusted: None,
            commit: None,
            behind_since: None,
            held: None,
            renames: false,
            succeeds: false,
            gives: false,
            scanned_at: None,
            heavy_running: None,
            heavy: None,
            homebrew: false,
            ts: Utc::now(),
            started: None,
            programs: Vec::new(),
        };
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        s.hosts
            .insert("backup".into(), host(1.0, 8, 50_000_000_000));

        // The default rule names no other host: an overloaded local host refuses, and says it
        // is a refusal for the limits, which `spawn` queues (#374).
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
        let e = e.to_string();
        assert!(e.contains("host laptop is over its spawn limits"), "{e}");

        // A host that stopped reporting is down: refused at once, not queued as OverLimits.
        s.hosts.get_mut("laptop").unwrap().ts = Utc::now() - chrono::Duration::minutes(12);
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_none(), "{e:#}");
        assert!(
            e.to_string()
                .contains("host laptop is down (last seen 12m ago)"),
            "{e:#}"
        );
        s.hosts.get_mut("laptop").unwrap().ts = Utc::now();

        // A rule's host list permits the reroute: first choice first, then the others by load.
        let open = cfg(&CFG.replace(
            "[[rules]]
profile = \"devin\"",
            "[[rules]]
profile = \"devin\"
host = [\"laptop\", \"backup\"]",
        ))
        .unwrap();
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");
        assert!(d.why.contains("rerouted to backup"), "{}", d.why);

        // Both under their limits: the less loaded takes it (#738); a near tie keeps list order;
        // a host over its limits never wins, however light the other is.
        s.hosts
            .insert("laptop".into(), host(4.0, 8, 50_000_000_000));
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup", "{}", d.why);
        s.hosts
            .insert("laptop".into(), host(1.5, 8, 50_000_000_000));
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "laptop", "within the margin: {}", d.why);
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));

        // A rule that names one host still means that host: it refuses instead of moving.
        let strict_src = CFG.replace(
            "[[rules]]\nprofile = \"devin\"",
            "[[rules]]\nprofile = \"devin\"\nhost = \"backup\"",
        );
        let strict = cfg(&strict_src).unwrap();
        s.hosts
            .insert("backup".into(), host(30.0, 8, 50_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("5-minute load 30.0 on 8 cores"),
            "{e}"
        );

        // A low-disk refusal carries the cached dust breakdown.
        s.hosts.insert("backup".into(), host(1.0, 8, 1_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("disk free 1.0 GB below 5.0 GB") && e.contains("/u/big 8.0 GB"),
            "{e}"
        );

        // Above the floor, but a spawn's own tree and build would take it under (#577).
        s.hosts.insert("backup".into(), host(1.0, 8, 7_000_000_000));
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("disk free 7.0 GB: a spawn's tree and build (5.0 GB) would take it under the 5.0 GB floor"),
            "{e}"
        );

        // A reroute holds an alternate to the same line: one a spawn would take under its
        // floor is skipped, and the refusal says why.
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        let e = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
        s.hosts
            .insert("backup".into(), host(1.0, 8, 10_000_000_000));
        let d = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(
            d.host, "backup",
            "exactly floor + a spawn's build is enough"
        );

        // Both limits are fleet.toml settings.
        let c = cfg(&format!(
            "max_load_per_core = 4.0
min_disk_free_gb = 0.5
{strict_src}"
        ))
        .unwrap();
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");

        // A host low on memory is refused.
        let mut low_mem = host(0.0, 8, 50_000_000_000);
        low_mem.machine.as_mut().unwrap().memory_used = 31_000_000_000;
        s.hosts.insert("backup".into(), low_mem);
        let e = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("memory available 1.0 GB below 2.0 GB"),
            "{e}"
        );

        // Swap use is off by default: only a fleet.toml that sets a limit refuses a
        // swapping host.
        let mut swapping = host(0.0, 8, 50_000_000_000);
        let m = swapping.machine.as_mut().unwrap();
        m.swap_used = 5_000_000_000;
        m.swap_total = 8_000_000_000;
        s.hosts.insert("backup".into(), swapping);
        let d = decide(
            &strict,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap();
        assert_eq!(d.host, "backup", "cold swap alone condemns nothing");
        let swap_gate = cfg(&format!("max_swap_used_gb = 1\n{strict_src}")).unwrap();
        let e = decide(
            &swap_gate,
            &issue("x", &[]),
            &Overrides::default(),
            &s,
            "laptop",
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("host backup is over its spawn limits")
                && e.contains("swap used 5.0 GB over 1.0 GB"),
            "{e}"
        );
        s.hosts
            .insert("backup".into(), host(1.0, 8, 50_000_000_000));

        // An alternate must serve the repository when its new-format heartbeat says what it serves.
        s.hosts
            .insert("laptop".into(), host(30.0, 8, 50_000_000_000));
        s.hosts.get_mut("backup").unwrap().repos = vec!["o/other".into()];
        let e = decide(&open, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap_err();
        assert!(
            e.downcast_ref::<OverLimits>().is_some(),
            "queued too: {e:#}"
        );
        let e = e.to_string();
        assert!(e.contains("no allowed host can take it"), "{e}");

        // A claude profile with its own config dir keeps its own quota account on a reroute:
        // the stock account being out on the alternate does not condemn it.
        s.hosts.get_mut("backup").unwrap().repos = vec!["o/r".into()];
        let work = cfg(r#"session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
prefix = "w-"
[[rules]]
profile = "work"
host = ["laptop", "backup"]
"#)
        .unwrap();
        let now = Utc::now();
        s.quotas.insert(
            "backup:claude".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: now,
                ts: now,
                exhausted_since: Some(now),
            },
        );
        let d = decide(&work, &issue("x", &[]), &Overrides::default(), &s, "laptop").unwrap();
        assert_eq!(d.host, "backup");
    }

    #[test]
    fn a_profile_host_pin_is_strict_and_an_explicit_host_wins() {
        let src = r#"
session = "s"
brief = "b.md"
[profiles.agy]
kind = "agy"
prefix = "ag-"
host = "pin-host"
[[rules]]
profile = "agy"
host = ["rule-a", "rule-b"]
"#;
        let c = cfg(src).unwrap();
        let e = cfg(&src.replace("host = \"pin-host\"", "host = \"\""))
            .unwrap_err()
            .to_string();
        assert!(e.contains("empty host"), "{e}");
        let mut s = State::default();
        s.quotas
            .insert("pin-host:agy".into(), agy_valid("pin-host"));
        s.quotas
            .insert("other-host:agy".into(), agy_valid("other-host"));
        let o = Overrides {
            profile: Some("agy"),
            ..Overrides::default()
        };
        let d = decide(&c, &issue("x", &[]), &o, &s, "local").unwrap();
        assert_eq!(d.host, "pin-host");
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "local").unwrap();
        assert_eq!(d.host, "pin-host", "the pin beats the rule's host list");
        let explicit = Overrides {
            profile: Some("agy"),
            host: Some("other-host"),
            ..Overrides::default()
        };
        let d = decide(&c, &issue("x", &[]), &explicit, &s, "local").unwrap();
        assert_eq!(d.host, "other-host");
        // #736: once this instance's hosts report, a host it does not know is another instance's.
        s.hosts.insert("pin-host".into(), machine_host(0.1));
        let e = decide(&c, &issue("x", &[]), &explicit, &s, "local")
            .unwrap_err()
            .to_string();
        assert!(e.contains("cannot cross instances"), "{e}");
        s.hosts.clear();
        // Strict means strict: pressure on the pin refuses instead of using the rule's hosts.
        s.hosts.insert("pin-host".into(), machine_host(30.0));
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "local")
            .unwrap_err()
            .to_string();
        assert!(e.contains("host pin-host is over its spawn limits"), "{e}");
    }

    /// #1077: a 4-day-old "week 100%" whose reset has passed proves nothing about the new window.
    #[test]
    fn a_stale_full_reading_past_its_reset_does_not_count_as_free() {
        let now = Utc::now();
        let four_days = chrono::Duration::days(4);
        let quota = |read_at| crate::state::Quota {
            windows: vec![crate::event::QuotaWindow {
                name: "week".into(),
                used_pct: 100.0,
                resets_at: Some(now - chrono::Duration::hours(2)),
            }],
            plan: None,
            exhausted: false,
            read_at,
            ts: now,
            exhausted_since: None,
        };
        let mut s = State::default();
        s.quotas.insert("h:codex".into(), quota(now - four_days));
        let why = quota_block_reason(&s, "h", "codex", now).expect("held");
        assert!(why.contains("predates its reset"), "{why}");
        s.quotas
            .insert("h:codex".into(), quota(now - chrono::Duration::hours(1)));
        assert_eq!(quota_block_reason(&s, "h", "codex", now), None);
    }

    /// #1077: holding for good would stop a single-profile rule, since only use refreshes a
    /// reading. The first spawn after the reset is the probe; the second waits.
    #[test]
    fn one_probe_spawn_passes_an_unknown_quota_and_the_next_is_held() {
        let c = cfg("session = \"s\"\nbrief = \"b.md\"\n[profiles.codex]\nkind = \"codex\"\nprefix = \"x-\"\n[[rules]]\nprofile = \"codex\"\n").unwrap();
        let now = Utc::now();
        let reset = now - chrono::Duration::hours(2);
        let mut s = State::default();
        s.quotas.insert(
            "h:codex".into(),
            crate::state::Quota {
                windows: vec![crate::event::QuotaWindow {
                    name: "week".into(),
                    used_pct: 100.0,
                    resets_at: Some(reset),
                }],
                plan: None,
                exhausted: false,
                read_at: now - chrono::Duration::days(4),
                ts: now,
                exhausted_since: None,
            },
        );
        assert_eq!(quota_gate(&c, &s, "h", "codex", now), None, "the probe");
        let req = SpawnRequested {
            class: None,
            estimate: None,
            role: None,
            expect: None,
            name: "p".into(),
            agent: "agent:h/s/p".into(),
            host: "h".into(),
            session: "s".into(),
            repo: "o/r".into(),
            issue: None,
            branch: "b".into(),
            profile: "codex".into(),
            brief: String::new(),
            level: None,
            lead: None,
            worktree: None,
            replaces: None,
            handoff: None,
            takes_name: None,
            in_place: false,
            mcp: Vec::new(),
            needs: None,
            why: String::new(),
        };
        let at = |t| crate::state::Spawn::requested(req.clone(), "a".into(), "o/r".into(), t);
        s.spawns
            .insert("old".into(), at(reset - chrono::Duration::hours(1)));
        assert_eq!(
            quota_gate(&c, &s, "h", "codex", now),
            None,
            "before the reset"
        );
        s.spawns
            .insert("probe".into(), at(now - chrono::Duration::minutes(1)));
        let why = quota_gate(&c, &s, "h", "codex", now).expect("held");
        assert!(why.contains("one probe spawn is running"), "{why}");
        s.quotas.get_mut("h:codex").unwrap().read_at = now;
        assert_eq!(quota_gate(&c, &s, "h", "codex", now), None, "fresh reading");
    }

    #[test]
    fn a_claude_profile_envs_quota_is_separate_from_the_stock_accounts() {
        let src = r#"
session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
prefix = "w-"
[[rules]]
profile = "work"
"#;
        let c = cfg(src).unwrap();
        let now = Utc::now();
        let quota = |exhausted| crate::state::Quota {
            windows: vec![],
            plan: None,
            exhausted,
            read_at: now,
            ts: now,
            exhausted_since: exhausted.then_some(now),
        };
        let mut s = State::default();
        s.quotas.insert("h:claude".into(), quota(true));
        s.quotas
            .insert("h:claude@~/.claude-work".into(), quota(false));
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "work");
        s.quotas
            .insert("h:claude@~/.claude-work".into(), quota(true));
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("claude@~/.claude-work quota exhausted"), "{e}");
    }

    #[test]
    fn fallbacks_skip_cap_and_quota() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        let up = |s: &mut State, id: &str, profile: &str| {
            s.agents.insert(
                id.into(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: Some("devin".into()),
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let req = SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                expect: None,
                name: id.into(),
                agent: id.into(),
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: profile.into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                replaces: None,
                handoff: None,
                takes_name: None,
                in_place: false,
                mcp: Vec::new(),
                needs: None,
                why: String::new(),
            };
            s.apply(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: "agent:h/s/x".into(),
                    },
                    "p",
                    Known::SpawnRequested(Box::new(req)),
                )
                .into_event(),
            );
        };
        // quota exhausted on the devin's kind → its fallback takes it
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "sonnet");
        assert!(
            d.why.contains("devin skipped: devin quota exhausted on h"),
            "{}",
            d.why
        );
        // an explicit --profile never falls back
        let o = Overrides {
            profile: Some("devin"),
            ..Overrides::default()
        };
        let e = decide(&c, &issue("x", &[]), &o, &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("--profile devin cannot start"), "{e}");
        // a full cap is no seat, never another profile
        up(&mut s, "agent:h/s/a", "devin");
        up(&mut s, "agent:h/s/b", "devin");
        s.quotas.clear();
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("devin at cap 2; wait for one to free"), "{e}");
        // quota exhausted on both kinds → no fallback left: bail
        s.agents.clear();
        s.spawns.clear();
        s.quotas.insert(
            "h:devin".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        s.quotas.insert(
            "h:claude".into(),
            crate::state::Quota {
                windows: vec![],
                plan: None,
                exhausted: true,
                read_at: Utc::now(),
                ts: Utc::now(),
                exhausted_since: Some(Utc::now()),
            },
        );
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("sonnet skipped: claude quota exhausted on h"),
            "{e}"
        );
        assert!(e.contains("no profile can take it"), "{e}");
    }

    #[test]
    fn a_rule_may_name_several_profiles() {
        const LIST: &str = r#"
brief = "b.md"
[profiles.devin]
kind = "devin"
cap = 2
prefix = "dv-"
fallback = "sonnet"
[profiles.codex]
kind = "codex"
cap = 2
prefix = "cx-"
[profiles.agy]
kind = "agy"
cap = 2
prefix = "ag-"
[profiles.sonnet]
kind = "claude"
prefix = "s-"
[[rules]]
profile = ["devin", "codex", "agy"]
"#;
        let c = cfg(LIST).unwrap();
        // a single string still parses
        assert!(cfg(&CFG.replace("profile = \"opus\"", "profile = [\"opus\"]")).is_ok());
        // an unknown or empty list is refused
        let e = cfg(&LIST.replace("\"agy\"]", "\"nope\"]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("unknown profile") && e.contains("nope"), "{e}");
        let e = cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "[]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("names no profile"), "{e}");

        let mut s = State::default();
        let pick = |s: &State| {
            // agy is conservative without a fresh account report; the list test is about load,
            // so every state that does not deliberately set one carries a valid report.
            let mut s = s.clone();
            s.quotas
                .entry("h:agy".into())
                .or_insert_with(|| agy_valid("h"));
            decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
        };
        let quota_out = |s: &mut State, kind: &str| {
            let windows = if kind == "agy" {
                vec![
                    QuotaWindow {
                        name: "gemini 5h".into(),
                        used_pct: 100.0,
                        resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
                    },
                    QuotaWindow {
                        name: "gemini week".into(),
                        used_pct: 20.0,
                        resets_at: Some(Utc::now() + chrono::Duration::days(2)),
                    },
                ]
            } else {
                vec![]
            };
            s.quotas.insert(
                format!("h:{kind}"),
                crate::state::Quota {
                    windows,
                    plan: None,
                    exhausted: true,
                    read_at: Utc::now(),
                    ts: Utc::now(),
                    exhausted_since: Some(Utc::now()),
                },
            );
        };
        let up = |s: &mut State, name: &str, profile: &str, done: bool| {
            let id = format!("agent:h/s/{name}");
            s.agents.insert(
                id.clone(),
                crate::state::Agent {
                    bg_job: false,
                    life: String::new(),
                    host: "h".into(),
                    kind: None,
                    pane: None,
                    state: AgentState::Idle,
                    since: Utc::now(),
                    worked: None,
                    finished: None,
                    session: String::new(),
                    usage: None,
                },
            );
            let req = SpawnRequested {
                class: None,
                estimate: None,
                role: None,
                expect: None,
                name: name.into(),
                agent: id,
                host: "h".into(),
                session: "s".into(),
                repo: "o/r".into(),
                issue: Some(1),
                branch: "b".into(),
                profile: profile.into(),
                brief: String::new(),
                level: None,
                lead: None,
                worktree: None,
                replaces: None,
                handoff: None,
                takes_name: None,
                in_place: false,
                mcp: Vec::new(),
                needs: None,
                why: String::new(),
            };
            let req_ev = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: "agent:h/s/x".into(),
                },
                "p",
                Known::SpawnRequested(Box::new(req)),
            )
            .into_event();
            s.apply(&req_ev);
            let res = Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                Known::SpawnResult(SpawnResult {
                    branch: None,
                    agent: format!("agent:h/s/{name}"),
                    ok: true,
                    pane: None,
                    worktree: None,
                    error: None,
                    model: None,
                }),
            )
            .re(&req_ev.id)
            .into_event();
            if done {
                s.apply(&res);
            }
        };
        // all idle: list order breaks the tie
        assert_eq!(pick(&s).unwrap().profile, "devin");
        // least-loaded wins: devin has one, codex and agy none → codex
        up(&mut s, "a", "devin", true);
        let d = pick(&s).unwrap();
        assert_eq!(d.profile, "codex");
        assert!(
            d.why.contains("default rule") && d.why.contains("codex"),
            "{}",
            d.why
        );
        // a profile at cap is skipped, not fatal
        up(&mut s, "b", "devin", true);
        up(&mut s, "c", "codex", true);
        up(&mut s, "d", "agy", true);
        up(&mut s, "e", "agy", true);
        let d = pick(&s).unwrap();
        assert_eq!(d.profile, "codex");
        assert!(d.why.contains("devin at cap 2"), "{}", d.why);
        assert!(d.why.contains("agy at cap 2"), "{}", d.why);
        // quota out is skipped
        let mut s3 = State::default();
        up(&mut s3, "f", "devin", true);
        quota_out(&mut s3, "codex");
        let d = pick(&s3).unwrap();
        assert_eq!(d.profile, "agy");
        assert!(
            d.why.contains("codex skipped: codex quota exhausted on h"),
            "{}",
            d.why
        );
        // every listed profile full: no seat
        up(&mut s, "g", "codex", true);
        let e = pick(&s).unwrap_err().to_string();
        assert!(e.contains("no seat"), "{e}");
        // a pending request counts like a live agent
        let mut sp = State::default();
        up(&mut sp, "p1", "devin", false);
        up(&mut sp, "p2", "devin", false);
        up(&mut sp, "p3", "codex", false);
        assert_eq!(pick(&sp).unwrap().profile, "agy");
        // cap and quota in one decision: both reasons, then the free one
        let mut mixed = State::default();
        up(&mut mixed, "m1", "devin", true);
        up(&mut mixed, "m2", "devin", true);
        quota_out(&mut mixed, "codex");
        let d = pick(&mixed).unwrap();
        assert_eq!(d.profile, "agy");
        assert!(
            d.why.contains("devin at cap 2") && d.why.contains("codex skipped"),
            "{}",
            d.why
        );
        // full and out of quota: wait for the seat, never the fallback
        up(&mut mixed, "m3", "agy", true);
        up(&mut mixed, "m4", "agy", true);
        let e = pick(&mixed).unwrap_err().to_string();
        assert!(e.contains("no seat among [devin, codex, agy]"), "{e}");
        // every one out of quota: the first one's fallback, and the line says why
        let mut s2 = State::default();
        for k in ["devin", "codex", "agy"] {
            quota_out(&mut s2, k);
        }
        let d = pick(&s2).unwrap();
        assert_eq!(d.profile, "sonnet");
        assert!(
            d.why
                .contains("agy skipped: agy Gemini 5-hour quota has 0% left"),
            "{}",
            d.why
        );
        // devin names no fallback: the tail of the list (agy) does (#1135)
        let tail = cfg(&LIST.replace("fallback = \"sonnet\"\n", "").replace(
            "prefix = \"ag-\"",
            "prefix = \"ag-\"\nfallback = \"sonnet\"",
        ))
        .unwrap();
        let d = decide(&tail, &issue("x", &[]), &Overrides::default(), &s2, "h").unwrap();
        assert_eq!(d.profile, "sonnet");
        // a one-element list is the single-name rule
        let one = cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "[\"codex\"]")).unwrap();
        assert_eq!(one.rules[0].profile, ["codex"]);
        assert_eq!(
            decide(
                &one,
                &issue("x", &[]),
                &Overrides::default(),
                &State::default(),
                "h"
            )
            .unwrap()
            .profile,
            "codex"
        );
        // a list names a profile twice: refused, on the rule's line
        let e = cfg(&LIST.replace("\"codex\", \"agy\"]", "\"devin\"]"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("twice") && e.contains("[[rules]]"), "{e}");
        // a wrong type names `profile`'s rule
        assert!(cfg(&LIST.replace("[\"devin\", \"codex\", \"agy\"]", "5")).is_err());
        // --profile still bypasses the list
        let o = Overrides {
            profile: Some("agy"),
            ..Overrides::default()
        };
        let mut fresh = State::default();
        fresh.quotas.insert("h:agy".into(), agy_valid("h"));
        assert_eq!(
            decide(&c, &issue("x", &[]), &o, &fresh, "h")
                .unwrap()
                .profile,
            "agy"
        );
    }

    #[test]
    fn another_repos_agents_do_not_fill_the_cap() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        for n in ["a", "b"] {
            let mut r = req(None);
            r.name = n.into();
            r.agent = format!("agent:h/s/{n}");
            r.repo = "o/other".into();
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        }
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "devin", "{}", d.why);
    }

    #[test]
    fn pending_requests_count_toward_the_cap() {
        let c = cfg(CFG).unwrap();
        let mut s = State::default();
        for n in ["a", "b"] {
            let mut r = req(None);
            r.name = n.into();
            r.agent = format!("agent:h/s/{n}");
            s.apply(&Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(r))).into_event());
        }
        let e = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h")
            .unwrap_err()
            .to_string();
        assert!(e.contains("at cap 2"), "{e}");
        // A pending request older than the request max age does not count.
        let mut old = req(None);
        old.name = "stale".into();
        old.agent = "agent:h/s/stale".into();
        let mut oe = Envelope::new(actor(), "p", Known::SpawnRequested(Box::new(old))).into_event();
        oe.ts = Utc::now() - chrono::Duration::minutes(30);
        let mut s = State::default();
        s.apply(&oe);
        let d = decide(&c, &issue("x", &[]), &Overrides::default(), &s, "h").unwrap();
        assert_eq!(d.profile, "devin", "{}", d.why);
    }

    #[test]
    fn a_lead_level_defaults_to_in_place_and_branch_or_another_level_to_a_worktree() {
        for level in [Level::DomainLead, Level::RootCoordinator] {
            assert!(in_place(false, &None, level), "{level}");
            assert!(
                !in_place(false, &Some("b".into()), level),
                "{level} --branch"
            );
        }
        for level in [Level::ImplementationLead, Level::Implementer] {
            assert!(!in_place(false, &None, level), "{level}");
        }
        assert!(in_place(true, &None, Level::Implementer), "--in-place");
    }

    /// #565: the Nth waiting PR queues the next implementer with the backlog as the reason; a
    /// review or a merge drains it; a lead-level spawn and other repositories are not held.
    #[test]
    fn a_review_backlog_queues_the_next_implementer_until_it_drains() {
        use crate::pr_lifecycle::{OpenPr, PrLifecycle, Ready, ReviewState};
        let sha = "a".repeat(40);
        let mut s = State::default();
        for (n, repo) in [(1, "o/r"), (2, "o/r"), (3, "o/other")] {
            s.prs.insert(
                format!("{repo}#{n}"),
                PrLifecycle::Open(Box::new(OpenPr {
                    ready: Some(Ready {
                        told: None,
                        sha: sha.clone(),
                        worker: "w".into(),
                        profile: None,
                        repo: None,
                        lead: None,
                        at: Utc::now(),
                    }),
                    review: ReviewState::Due {
                        sha: sha.clone(),
                        worker: "w".into(),
                        since: Utc::now(),
                    },
                    ..Default::default()
                })),
            );
        }
        let run = |toml: &str, s: &State, level: Option<Level>| {
            decide(
                &cfg(toml).unwrap(),
                &issue("x", &[]),
                &Overrides {
                    level,
                    ..Overrides::default()
                },
                s,
                "h",
            )
        };
        let capped = format!("{CFG}\n[review]\nmax_waiting = 2\n");
        let e = run(&capped, &s, None).unwrap_err();
        assert!(e.downcast_ref::<OverLimits>().is_some(), "{e:#}");
        let reason = e.to_string();
        assert!(reason.contains("review backlog 2/2: #"), "{reason}");
        // #1223: the backlog is the repository's however the issue spells it.
        let mut spelled = issue("x", &[]);
        spelled.repo = spelled.repo.to_ascii_uppercase();
        let o = Overrides::default();
        let e = decide(&cfg(&capped).unwrap(), &spelled, &o, &s, "h").unwrap_err();
        assert!(e.to_string().contains("review backlog"), "{e:#}");
        assert!(reason.contains("#1") && reason.contains("#2"), "{reason}");
        // Reviewers and fixes are not implementer spawns; a lead is no implementer.
        assert!(run(&capped, &s, Some(Level::ImplementationLead)).is_ok());
        // No limit, or a limit above the backlog: today's behaviour.
        assert!(run(CFG, &s, None).is_ok());
        assert!(run(&format!("{CFG}\n[review]\nmax_waiting = 3\n"), &s, None).is_ok());
        // One of the two PRs merged: the backlog drains and the spawn goes through.
        s.prs.remove("o/r#1");
        assert!(run(&capped, &s, None).is_ok());
    }
}
