//! The coordinator's idle tick as a cheap probe: snapshot the state, wake only on change.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The `ref` and kind of the tell a tick injects. The exact ref is the pending-wake dedupe, so
/// the scheduler never queues a second copy of the same inspection prompt.
pub const TICK_REF: &str = "coordinator.tick";
pub const TICK_KIND: &str = "TICK";

/// The machine-local snapshot file, under the machine agent-fleet directory.
pub fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join("coordinator-tick.json")
}

/// A stable semantic snapshot of the external facts the coordinator's idle turn used to poll.
/// Wall-clock ages and volatile measurements are deliberately absent: they move every minute
/// without giving the coordinator anything new to decide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Snapshot {
    pub entries: BTreeMap<String, String>,
}

/// One entry difference, in key order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added {
        key: String,
        new: String,
    },
    Removed {
        key: String,
        old: String,
    },
    Changed {
        key: String,
        old: String,
        new: String,
    },
}

impl Change {
    pub fn key(&self) -> &str {
        match self {
            Self::Added { key, .. } | Self::Removed { key, .. } | Self::Changed { key, .. } => key,
        }
    }
}

/// One line, so a snapshot value cannot corrupt the key/value diff or carry terminal control
/// sequences into the coordinator prompt.
fn one_line(s: &str) -> String {
    s.split_whitespace()
        .map(|part| part.chars().filter(|c| !c.is_control()).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

fn short(s: &str, max: usize) -> String {
    let mut out = String::new();
    for ch in s.chars().take(max) {
        out.push(ch);
    }
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

impl Snapshot {
    /// The fleet facts only the scheduler can usefully watch. Host pressure and quota exhaustion
    /// are stable decision states; their noisy measurements are deliberately absent, and fleet
    /// mail or process findings are already the host's ringing path rather than a tick input.
    pub fn fleet_with_limits(s: &crate::state::State, limits: &crate::state::Limits) -> Self {
        let mut entries = BTreeMap::new();
        for (host, h) in &s.hosts {
            // Only the disk floor is the root's to act on (#803): load, memory and swap flap
            // with every build and are the host's own throttle, not a decision.
            let disk = h
                .pressure(limits)
                .iter()
                .any(|p| p.split_whitespace().next() == Some("disk"));
            entries.insert(
                format!("host.{host}"),
                format!("pressure={}", if disk { "disk" } else { "-" }),
            );
        }
        for (program, q) in &s.quotas {
            entries.insert(
                format!("quota.{program}"),
                format!("exhausted={}", q.exhausted),
            );
        }
        Self { entries }
    }

    /// Add one open PR the root owns, while it is red (#803). A green PR's heads, opening and
    /// merge are its agent's to report (`READY`, `DONE`) and wake nobody here; a draft is work in
    /// progress. So the entry is there only while the PR fails a check or conflicts. GitHub
    /// answers mergeability UNKNOWN while it recomputes; that transitional read keeps the
    /// previous value, so one recomputation is not two wakes.
    pub fn add_pr(&mut self, slug: &str, pr: &crate::prs::OpenPr, before: Option<&Snapshot>) {
        let key = format!("pr.{slug}#{}", pr.number);
        if pr.mergeable == "UNKNOWN"
            && let Some(old) = before.and_then(|b| b.entries.get(&key))
        {
            self.entries.insert(key, old.clone());
            return;
        }
        let health = match crate::prs::health(pr) {
            crate::prs::Health::Failing => "failing",
            crate::prs::Health::Conflict => "conflict",
            _ => return,
        };
        if pr.draft {
            return;
        }
        self.entries.insert(
            key,
            format!(
                "branch={} health={health} title={}",
                pr.branch,
                one_line(&pr.title)
            ),
        );
    }

    /// PR collection failed. Keep what was last known and add one stable marker, so the outage
    /// wakes once instead of silently freezing every PR in its old state.
    pub fn prs_unavailable(&mut self, slug: &str, before: &Snapshot) {
        let prefix = format!("pr.{slug}#");
        for (key, value) in &before.entries {
            if key.starts_with(&prefix) {
                self.entries.insert(key.clone(), value.clone());
            }
        }
        self.entries
            .insert(format!("prs.{slug}"), "unavailable".into());
    }

    /// A probe's complete output is semantic state. It changes when the external decision store or
    /// product surface changes, not when the tick's own runtime or timings do.
    pub fn add_probe(&mut self, name: &str, output: String) {
        self.entries.insert(format!("probe.{name}"), output);
    }

    /// A failed probe keeps its last value and gets one stable marker. The failure wakes once;
    /// repeating it does not rewrite the snapshot with error text or timings.
    pub fn probe_unavailable(&mut self, name: &str, before: &Snapshot) {
        let key = format!("probe.{name}");
        if let Some(old) = before.entries.get(&key) {
            self.entries.insert(key, old.clone());
        }
        self.entries
            .insert(format!("probes.{name}"), "unavailable".into());
    }

    /// Entries in `self` that differ from `before`, in deterministic key order.
    pub fn diff(&self, before: &Self) -> Vec<Change> {
        let mut out = Vec::new();
        for (key, new) in &self.entries {
            match before.entries.get(key) {
                None => out.push(Change::Added {
                    key: key.clone(),
                    new: new.clone(),
                }),
                Some(old) if old != new => out.push(Change::Changed {
                    key: key.clone(),
                    old: old.clone(),
                    new: new.clone(),
                }),
                _ => {}
            }
        }
        for (key, old) in &before.entries {
            if !self.entries.contains_key(key) {
                out.push(Change::Removed {
                    key: key.clone(),
                    old: old.clone(),
                });
            }
        }
        out.sort_by(|a, b| a.key().cmp(b.key()));
        out
    }
}

/// Whether the open PR on `branch` of `slug` belongs to an up agent with a `reporting_lead` (a
/// declared lead below the root, up and able to read): its heads, health and merge are that
/// lead's to watch, so the root's tick leaves it out (#803). The agent's spawn names its
/// repository; one with no spawn matches by branch alone.
pub fn lead_owned(
    s: &crate::state::State,
    slug: &str,
    branch: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    s.agents.iter().any(|(id, a)| {
        crate::doctor::worktree_of(s, a).and_then(|(_, w)| w.state.branch.as_deref())
            == Some(branch)
            && s.spawn_of(id)
                .is_none_or(|sp| sp.request.repo.eq_ignore_ascii_case(slug))
            && s.reporting_lead(id, now).is_some()
    })
}

impl Snapshot {
    /// Add `slug`'s open PRs (`add_pr`) but those a domain lead's agent works on
    /// (`lead_owned`).
    pub fn add_prs(
        &mut self,
        s: &crate::state::State,
        slug: &str,
        prs: &[crate::prs::OpenPr],
        before: Option<&Snapshot>,
    ) {
        let now = chrono::Utc::now();
        for pr in prs
            .iter()
            .filter(|pr| !lead_owned(s, slug, &pr.branch, now))
        {
            self.add_pr(slug, pr, before);
        }
    }
}

/// What one scheduler run does with a nonempty diff. The snapshot is written only after a wake
/// is sent: while a wake is pending, or while no coordinator exists to receive one, the diff must
/// survive as the next run's diff instead of becoming the baseline unreported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickPlan {
    Quiet,
    Wake,
    WithholdPending,
    WithholdNoCoordinator,
}

impl TickPlan {
    pub fn plan(changes: usize, coordinator_up: bool, pending: bool) -> Self {
        if changes == 0 {
            Self::Quiet
        } else if pending {
            Self::WithholdPending
        } else if !coordinator_up {
            Self::WithholdNoCoordinator
        } else {
            Self::Wake
        }
    }

    pub fn writes_snapshot(self) -> bool {
        self == Self::Wake
    }
}

/// Any already-queued tick wake. If one exists, writing another only duplicates work.
pub fn has_pending_tick(s: &crate::state::State) -> bool {
    let Some(root) = s.coordinator() else {
        return false;
    };
    s.msgs()
        .values()
        .any(|m| m.reference == TICK_REF && s.recipient(&m.to) == Some(root))
        || s.unread()
            .values()
            .any(|u| u.msg.reference == TICK_REF && s.recipient(&u.msg.to) == Some(root))
}

/// Human-readable one-line diff. Keys are never truncated; values are because a probe may be a
/// paragraph and the prompt is input, not a log dump.
pub fn render_changes(changes: &[Change]) -> String {
    changes
        .iter()
        .map(|c| match c {
            Change::Added { key, new } => {
                format!("+ {} = {}", one_line(key), short(&one_line(new), 240))
            }
            Change::Removed { key, old } => {
                format!("- {} = {}", one_line(key), short(&one_line(old), 240))
            }
            Change::Changed { key, old, new } => {
                format!(
                    "~ {}: {} -> {}",
                    one_line(key),
                    short(&one_line(old), 120),
                    short(&one_line(new), 120)
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The prompt injected into the coordinator on a change. It points at `read` and live state
/// first: the diff is evidence for the wake, not a complete replacement for the coordinator's
/// inspection, because later changes can fold into one already pending wake.
pub fn wake_prompt(changes: &[Change], snap: &Snapshot) -> String {
    let mut out = String::from(
        "coordinator tick: state changed since the last snapshot\n\n\
         Run `agent-fleet read` first, then inspect live state with `agent-fleet ps` and \
         `agent-fleet doctor`: this diff is a hint, and a wake already pending may cover later \
         changes too. Act on what needs you, write any replies, and end the turn if nothing does. \
         Do not poll in a loop.\n\n\
         Changed entries:\n",
    );
    out.push_str(&render_changes(changes));
    let changed_probes = changes
        .iter()
        .filter(|c| c.key().starts_with("probe."))
        .filter_map(|c| snap.entries.get(c.key()).map(|v| (c.key(), v)))
        .collect::<Vec<_>>();
    if !changed_probes.is_empty() {
        out.push_str("\n\nChanged probe output:");
        for (key, value) in changed_probes {
            out.push_str(&format!("\n[{}]\n{}", one_line(key), short(value, 2000)));
        }
    }
    if out.chars().count() > 12_000 {
        out = short(&out, 12_000);
        out.push_str("\n[truncated]");
    }
    out
}

pub fn read_snapshot(path: &Path) -> Result<Option<Snapshot>> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .context("parse coordinator tick snapshot"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("read coordinator tick snapshot"),
    }
}

/// Write through a temporary file and rename: cron may fire while an interactive tick is running,
/// and either winner must leave a complete snapshot, never half a JSON document.
pub fn write_snapshot(path: &Path, snap: &Snapshot) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("create coordinator tick state directory")?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).context("open temporary tick snapshot")?;
    use std::io::Write;
    f.write_all(&serde_json::to_vec_pretty(snap)?)
        .context("write temporary tick snapshot")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .context("restrict tick snapshot")?;
    }
    std::fs::rename(&tmp, path).context("replace coordinator tick snapshot")?;
    Ok(())
}

/// One tick at a time per machine config. Probes and GitHub calls have timeouts, but several of
/// them can still outlive a short scheduler interval; overlap must never write two wakes.
pub fn try_lock(dir: &Path) -> Result<Option<crate::client::Held>> {
    use rustix::fs::{FlockOperation, flock};
    let path = dir.join("coordinator-tick.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match flock(&f, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(crate::client::Held(f))),
        Err(e) if e == rustix::io::Errno::WOULDBLOCK => Ok(None),
        Err(e) => anyhow::bail!("lock {}: {e}", path.display()),
    }
}

/// Open PRs with the tick's timeout discipline. `gh` is a network call; an unbounded one would
/// make the cheap script the hang it exists to prevent.
pub async fn open_prs(gh: &str, slug: &str) -> Result<Vec<crate::prs::OpenPr>> {
    let mut cmd = tokio::process::Command::new(gh);
    cmd.args([
        "pr",
        "list",
        "-R",
        slug,
        "--state",
        "open",
        "--limit",
        "200",
        "--json",
        "number,title,headRefName,isDraft,url,mergeable,statusCheckRollup",
    ]);
    let out = crate::kill::limited(cmd, std::time::Duration::from_secs(15)).await?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Run one configured shell probe to completion, with the same process-group timeout discipline
/// as every other external command in the binary. Output is trimmed and bounded. `None` means the
/// probe failed; the caller keeps the previous value and marks it unavailable instead.
pub async fn run_probe(command: &str) -> Result<Option<String>> {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command);
    let out = crate::kill::limited(cmd, std::time::Duration::from_secs(15)).await?;
    if !out.status.success() {
        let stderr = one_line(&String::from_utf8_lossy(&out.stderr));
        if !stderr.is_empty() {
            eprintln!("agent-fleet: tick: probe failed: {stderr}");
        }
        return Ok(None);
    }
    let stdout = one_line(&String::from_utf8_lossy(&out.stdout));
    Ok(Some(short(&stdout, 4096)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentState, Level, QuotaWindow};
    use crate::state::{Agent, Host, Msg, Quota};
    use chrono::{DateTime, Utc};
    use std::collections::BTreeMap;

    fn at() -> DateTime<Utc> {
        "2026-12-04T12:00:00Z".parse().unwrap()
    }

    fn base_state() -> crate::state::State {
        let mut s = crate::state::State::default();
        s.agents.insert(
            "agent:h/s/root".into(),
            Agent {
                life: String::new(),
                host: "h".into(),
                kind: Some("claude".into()),
                pane: None,
                state: AgentState::Idle,
                since: at(),
                worked: None,
                finished: None,
                session: String::new(),
                usage: None,
            },
        );
        s.roles.insert(
            "agent:h/s/root".into(),
            crate::state::Role {
                level: Level::RootCoordinator,
                lead: None,
                domain: None,
                by: "agent:h/s/root".into(),
                since: at(),
            },
        );
        s.hosts.insert(
            "h".into(),
            Host {
                disk_free: 100_000_000_000,
                disk_total: 200_000_000_000,
                agents: 1,
                machine: None,
                disk: None,
                repos: Vec::new(),
                claude_untrusted: None,
                commit: Some("abc".into()),
                behind_since: None,
                renames: false,
                ts: at(),
                started: None,
            },
        );
        s
    }

    fn snap(s: &crate::state::State) -> Snapshot {
        Snapshot::fleet_with_limits(s, &crate::state::Limits::default())
    }

    #[test]
    fn the_tick_snapshot_is_only_host_pressure_and_quota_exhaustion() {
        let mut s = base_state();
        s.mail.insert(
            "m1".into(),
            crate::tell::Mail::sent(Msg {
                from: "agent:h/s/worker".into(),
                to: "coordinator".into(),
                kind: "READY".into(),
                reference: "owner/repo#1".into(),
                text: "ready".into(),
                since: at(),
            }),
        );
        let got = snap(&s);
        assert_eq!(got.entries.len(), 1, "{got:?}");
        assert!(got.entries.contains_key("host.h"), "{got:?}");
        assert!(!got.entries.get("host.h").unwrap().contains("free_gib"));
    }

    #[test]
    fn disk_noise_does_not_wake_but_crossing_the_pressure_limit_does() {
        let mut s = base_state();
        let limits = crate::state::Limits::default();
        s.hosts.get_mut("h").unwrap().disk_free = limits.min_disk_free + 2_000_000_000;
        let before = Snapshot::fleet_with_limits(&s, &limits);
        s.hosts.get_mut("h").unwrap().disk_free -= 1_000_000_000;
        assert!(
            Snapshot::fleet_with_limits(&s, &limits)
                .diff(&before)
                .is_empty()
        );
        s.hosts.get_mut("h").unwrap().disk_free = limits.min_disk_free - 1;
        let diff = Snapshot::fleet_with_limits(&s, &limits).diff(&before);
        assert!(
            render_changes(&diff).contains("pressure=disk"),
            "{}",
            render_changes(&diff)
        );
    }

    /// #803: load flapping over its limit is the host's throttle, not the root's decision.
    #[test]
    fn a_load_flap_does_not_wake_only_the_disk_floor_does() {
        let mut s = base_state();
        let limits = crate::state::Limits::default();
        let before = Snapshot::fleet_with_limits(&s, &limits);
        s.hosts.get_mut("h").unwrap().machine = Some(
            serde_json::from_value(serde_json::json!({
                "cores": 1, "load1": 1000.0, "load5": 1000.0, "load15": 1000.0, "memory_total": 0, "memory_used": 0,
                "swap_used": 0
            }))
            .unwrap(),
        );
        assert!(
            !s.hosts["h"].pressure(&limits).is_empty(),
            "the load is over its limit"
        );
        assert!(
            Snapshot::fleet_with_limits(&s, &limits)
                .diff(&before)
                .is_empty()
        );
    }

    /// #803: a check going pending -> ok wakes nobody; going red does.
    #[test]
    fn a_pr_check_finishing_green_is_no_change_but_failing_is() {
        let with = |checks: &str| -> crate::prs::OpenPr {
            serde_json::from_str(&format!(
                r#"{{"number":2,"title":"t","headRefName":"b","headRefOid":"abc","isDraft":false,"url":"u","mergeable":"MERGEABLE","statusCheckRollup":{checks}}}"#
            ))
            .unwrap()
        };
        let pending = with(r#"[{"status":"IN_PROGRESS","conclusion":""}]"#);
        let ok = with(r#"[{"status":"COMPLETED","conclusion":"SUCCESS"}]"#);
        let red = with(r#"[{"status":"COMPLETED","conclusion":"FAILURE"}]"#);
        assert_eq!(crate::prs::health(&pending), crate::prs::Health::Pending);
        let snap_of = |pr: &crate::prs::OpenPr| {
            let mut s = Snapshot::default();
            s.add_pr("o/r", pr, None);
            s
        };
        assert!(snap_of(&ok).diff(&snap_of(&pending)).is_empty());
        assert!(snap_of(&ok).entries.is_empty());
        let text = render_changes(&snap_of(&red).diff(&snap_of(&ok)));
        assert!(text.contains("health=failing"), "{text}");
    }

    /// #803: a PR an agent under a domain lead works on is that lead's; one the root leads,
    /// or no agent's, stays the root's.
    #[test]
    fn a_pr_of_a_domain_leads_agent_is_lead_owned() {
        let mut s = base_state();
        let agent = |cwd: &str| Agent {
            life: String::new(),
            host: "h".into(),
            kind: Some("claude".into()),
            pane: None,
            state: AgentState::Idle,
            since: at(),
            worked: None,
            finished: None,
            session: String::new(),
            usage: Some(crate::state::Usage {
                rss_kb: None,
                cpu_pct: None,
                procs: None,
                cwd: Some(cwd.into()),
                ts: at(),
            }),
        };
        let role = |level, lead: &str| crate::state::Role {
            level,
            lead: Some(lead.into()),
            domain: None,
            by: "x".into(),
            since: at(),
        };
        s.agents.insert("agent:h/s/lead".into(), agent("/w/lead"));
        s.roles.insert(
            "agent:h/s/lead".into(),
            role(Level::DomainLead, "agent:h/s/root"),
        );
        for (name, lead, branch) in [
            ("a", "agent:h/s/lead", "dv-a"),
            ("b", "agent:h/s/root", "dv-b"),
        ] {
            let id = format!("agent:h/s/{name}");
            let path = format!("/w/{name}");
            s.agents.insert(id.clone(), agent(&path));
            s.roles.insert(id, role(Level::Implementer, lead));
            s.worktrees.insert(
                format!("h:{path}"),
                serde_json::from_value(serde_json::json!({
                    "state": {
                        "host": "h", "path": path, "repo": "o/r", "branch": branch,
                        "head": "abc", "unpushed": 0, "dirty": 0, "files": [],
                        "last_commit": at()
                    },
                    "since": at()
                }))
                .unwrap(),
            );
        }
        assert!(lead_owned(&s, "o/r", "dv-a", at()));
        assert!(!lead_owned(&s, "o/r", "dv-b", at()));
        assert!(!lead_owned(&s, "o/r", "no-agent", at()));
        let red = |n: u64, branch: &str| -> crate::prs::OpenPr {
            serde_json::from_str(&format!(
                r#"{{"number":{n},"title":"t","headRefName":"{branch}","isDraft":false,"url":"u","mergeable":"CONFLICTING"}}"#
            ))
            .unwrap()
        };
        let mut snap = Snapshot::default();
        snap.add_prs(&s, "o/r", &[red(1, "dv-a"), red(2, "dv-b")], None);
        assert_eq!(
            snap.entries.keys().collect::<Vec<_>>(),
            vec!["pr.o/r#2"],
            "only the root's PR"
        );
        // A spawn names the agent's repository: the same branch in another one is not its.
        let req: crate::event::SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "dv-a", "profile": "p", "brief": "", "why": "t"
        }))
        .unwrap();
        s.spawns.insert(
            "sp".into(),
            crate::state::Spawn::requested(req, "agent:h/s/lead".into(), "p".into(), at()),
        );
        assert!(lead_owned(&s, "o/r", "dv-a", at()));
        assert!(!lead_owned(&s, "o/other", "dv-a", at()));
    }

    #[test]
    fn quota_noise_does_not_wake_but_exhaustion_does() {
        let mut s = base_state();
        let quota = |pct: f64, exhausted: bool| Quota {
            windows: vec![QuotaWindow {
                name: "5h".into(),
                used_pct: pct,
                resets_at: None,
            }],
            plan: None,
            exhausted,
            read_at: at(),
            ts: at(),
            exhausted_since: None,
        };
        s.quotas.insert("h:claude".into(), quota(20.0, false));
        let before = snap(&s);
        s.quotas.insert("h:claude".into(), quota(90.0, false));
        assert!(snap(&s).diff(&before).is_empty());
        s.quotas.insert("h:claude".into(), quota(90.0, true));
        let diff = snap(&s).diff(&before);
        assert!(
            render_changes(&diff).contains("exhausted=true"),
            "{}",
            render_changes(&diff)
        );
    }

    #[test]
    fn an_unsent_change_is_not_written_as_the_new_baseline() {
        assert_eq!(TickPlan::plan(0, false, false), TickPlan::Quiet);
        assert_eq!(TickPlan::plan(1, true, false), TickPlan::Wake);
        assert_eq!(TickPlan::plan(1, true, true), TickPlan::WithholdPending);
        assert_eq!(
            TickPlan::plan(1, false, false),
            TickPlan::WithholdNoCoordinator
        );
        assert!(TickPlan::Wake.writes_snapshot());
        assert!(!TickPlan::WithholdPending.writes_snapshot());
        assert!(!TickPlan::WithholdNoCoordinator.writes_snapshot());
    }

    #[test]
    fn a_pending_tick_counts_undelivered_unread_and_dead_lettered_wakes() {
        let mut s = base_state();
        for (id, kind) in [("plain", TICK_KIND), ("dead", crate::state::DEADLETTER)] {
            s.mail.insert(
                id.into(),
                crate::tell::Mail::sent(Msg {
                    from: "host:h".into(),
                    to: "coordinator".into(),
                    kind: kind.into(),
                    reference: TICK_REF.into(),
                    text: "wake".into(),
                    since: at(),
                }),
            );
            assert!(has_pending_tick(&s), "{kind}");
            s.mail.remove(id);
        }
        assert!(!has_pending_tick(&s));
    }

    fn pr(head: &str, draft: bool, mergeable: &str) -> crate::prs::OpenPr {
        serde_json::from_str(&format!(
            r#"{{"number":2,"title":"t","headRefName":"b","headRefOid":"{head}","isDraft":{draft},"url":"u","mergeable":"{mergeable}","statusCheckRollup":[]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn only_a_red_ready_pr_is_in_the_snapshot_and_its_head_is_no_change() {
        let mut green = Snapshot::default();
        green.add_pr("owner/repo", &pr("abc", false, "MERGEABLE"), None);
        assert!(green.entries.is_empty(), "{green:?}");
        let mut red = Snapshot::default();
        red.add_pr("owner/repo", &pr("abc", false, "CONFLICTING"), None);
        assert!(
            red.entries["pr.owner/repo#2"].contains("health=conflict"),
            "{red:?}"
        );
        let mut pushed = Snapshot::default();
        pushed.add_pr("owner/repo", &pr("def", false, "CONFLICTING"), None);
        assert!(pushed.diff(&red).is_empty(), "a new head is no news");
        let mut draft = Snapshot::default();
        draft.add_pr("owner/repo", &pr("abc", true, "CONFLICTING"), None);
        assert!(draft.entries.is_empty(), "a red draft is work in progress");
    }

    #[test]
    fn a_pr_whose_mergeability_is_unknown_keeps_its_previous_value() {
        let mut before = Snapshot::default();
        before.add_pr("owner/repo", &pr("abc", false, "CONFLICTING"), None);
        let mut after = Snapshot::default();
        after.add_pr("owner/repo", &pr("abc", false, "UNKNOWN"), Some(&before));
        assert!(
            after.diff(&before).is_empty(),
            "{}",
            render_changes(&after.diff(&before))
        );
        let mut first = Snapshot::default();
        first.add_pr("owner/repo", &pr("abc", false, "UNKNOWN"), None);
        assert!(first.entries.is_empty(), "{first:?}");
    }

    #[test]
    fn a_pr_collection_failure_keeps_prs_and_marks_the_repo_unavailable() {
        let mut before = Snapshot::default();
        before.add_pr("owner/repo", &pr("abc", false, "CONFLICTING"), None);
        let mut after = Snapshot::default();
        after.prs_unavailable("owner/repo", &before);
        assert_eq!(
            after.entries["pr.owner/repo#2"],
            before.entries["pr.owner/repo#2"]
        );
        assert_eq!(after.entries["prs.owner/repo"], "unavailable");
    }

    #[test]
    fn snapshots_round_trip_through_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tick.json");
        let s = snap(&base_state());
        assert!(read_snapshot(&path).unwrap().is_none());
        write_snapshot(&path, &s).unwrap();
        assert_eq!(read_snapshot(&path).unwrap(), Some(s));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn probe_output_is_trimmed_and_a_failure_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("probe");
        crate::write_script(&script, "#!/bin/sh\nprintf ' answer \\n'\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let got = rt
            .block_on(run_probe(&format!("{}", script.display())))
            .unwrap();
        assert_eq!(got, Some("answer".into()));
        assert_eq!(rt.block_on(run_probe("exit 7")).unwrap(), None);
    }

    #[test]
    fn a_probe_failure_keeps_its_value_and_marks_it_unavailable() {
        let mut before = Snapshot::default();
        before.add_probe("store", "open=2".into());
        let mut after = Snapshot::default();
        after.probe_unavailable("store", &before);
        assert_eq!(after.entries["probe.store"], "open=2");
        assert_eq!(after.entries["probes.store"], "unavailable");
    }

    #[test]
    fn the_prompt_names_changes_and_changed_probe_output_without_noise() {
        let mut entries = BTreeMap::new();
        entries.insert("probe.store".into(), "in review".into());
        entries.insert("host.h".into(), "pressure=-".into());
        let before = Snapshot { entries };
        let mut after = before.clone();
        after
            .entries
            .insert("probe.store".into(), "approved".into());
        let diff = after.diff(&before);
        let prompt = wake_prompt(&diff, &after);
        assert!(prompt.contains("probe.store"), "{prompt}");
        assert!(prompt.contains("approved"), "{prompt}");
        assert!(prompt.contains("agent-fleet ps"), "{prompt}");
        assert!(!prompt.contains("pressure=-"), "{prompt}");
    }

    #[test]
    fn a_second_tick_lock_reports_busy() {
        let dir = tempfile::tempdir().unwrap();
        let one = try_lock(dir.path()).unwrap();
        assert!(one.is_some());
        assert!(try_lock(dir.path()).unwrap().is_none());
        drop(one);
        assert!(try_lock(dir.path()).unwrap().is_some());
    }

    #[test]
    fn open_prs_are_limited_shell_commands_with_json_output() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        crate::write_script(
            &gh,
            "#!/bin/sh
printf '%s' '[{\"number\":2,\"title\":\"t\",\"headRefName\":\"b\",\"headRefOid\":\"abc\",\"isDraft\":false,\"url\":\"u\",\"mergeable\":\"MERGEABLE\"}]'
",
        );
        let rt = tokio::runtime::Runtime::new().unwrap();
        let prs = rt
            .block_on(open_prs(&format!("{}", gh.display()), "o/r"))
            .unwrap();
        assert_eq!(prs.len(), 1);
        assert_eq!(prs[0].number, 2);
    }

    #[test]
    fn rendered_keys_strip_terminal_control_characters() {
        let changes = vec![Change::Added {
            key: "agent.bad\x1b[2J".into(),
            new: "state=working".into(),
        }];
        let text = render_changes(&changes);
        assert!(!text.chars().any(char::is_control), "{text:?}");
    }

    #[test]
    fn snapshot_lines_strip_terminal_control_characters() {
        let clean = one_line("before\x1b[2J\x07 after\nnext");
        assert_eq!(clean, "before[2J after next");
        assert!(!clean.chars().any(char::is_control), "{clean:?}");
    }

    #[test]
    fn the_prompt_truncates_on_a_character_boundary() {
        let mut entries = BTreeMap::new();
        for i in 0..10 {
            entries.insert(format!("probe.unicode{i}"), "é".repeat(2_000));
        }
        let snap = Snapshot { entries };
        let diff = snap.diff(&Snapshot::default());
        let prompt = wake_prompt(&diff, &snap);
        assert!(
            prompt.ends_with("[truncated]"),
            "valid unicode, bounded: {}",
            prompt.len()
        );
    }
}
