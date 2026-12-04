//! The coordinator's idle tick as a cheap probe: snapshot the state, wake only on change.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The `ref` and kind of the tell a tick injects. A later tick ignores only the exact ref, so it
/// cannot rewake itself forever, while every other doorbell still counts as state the coordinator
/// has not read.
pub const TICK_REF: &str = "coordinator.tick";
pub const TICK_KIND: &str = "TICK";

/// The machine-local snapshot file, under the machine agent-fleet directory.
pub fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join("coordinator-tick.json")
}

/// A stable semantic snapshot of the state the coordinator's idle turn would inspect. Wall-clock
/// ages and report timestamps are deliberately absent: they move every minute without giving the
/// coordinator anything new to decide.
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

fn json_word<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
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
    /// What the coordinator would see in fleet state, under the machine pressure limits spawns
    /// actually use. Values are semantic facts; volatile measurements are bucketed or omitted so
    /// the diff means "there is a decision to make", not merely "time passed".
    pub fn fleet_with_limits(s: &crate::state::State, limits: &crate::state::Limits) -> Self {
        let mut entries = BTreeMap::new();
        for (id, a) in &s.agents {
            let role = s.roles.get(id);
            let stuck = s
                .stuck
                .get(id)
                .map(|x| x.cause.name().to_string())
                .unwrap_or_else(|| "-".into());
            let tasks = s
                .tasks
                .iter()
                .filter(|(_, t)| t.owner.as_deref() == Some(id))
                .map(|(tid, t)| format!("{tid}:{}", json_word(&t.state)))
                .collect::<Vec<_>>()
                .join(",");
            // The observer's own idle/working oscillation is the wake mechanism at work, not a
            // fact for the observer to act on. Other agents keep their exact state.
            let state = if s.coordinator() == Some(id.as_str()) {
                "-".into()
            } else {
                json_word(&a.state)
            };
            entries.insert(
                format!("agent.{id}"),
                format!(
                    "state={} kind={} level={} lead={} stuck={} tasks={}",
                    state,
                    a.kind.as_deref().unwrap_or("-"),
                    role.map(|r| json_word(&r.level))
                        .unwrap_or_else(|| "-".into()),
                    role.and_then(|r| r.lead.as_deref()).unwrap_or("-"),
                    stuck,
                    tasks,
                ),
            );
        }
        for (id, t) in &s.tasks {
            entries.insert(
                format!("task.{id}"),
                format!(
                    "state={} owner={} lead={} blocked_by={} title={}",
                    json_word(&t.state),
                    t.owner.as_deref().unwrap_or("-"),
                    t.lead.as_deref().unwrap_or("-"),
                    t.blocked_by.iter().cloned().collect::<Vec<_>>().join(","),
                    one_line(&t.title),
                ),
            );
        }
        for (id, b) in &s.blockers {
            entries.insert(
                format!("blocker.{id}"),
                format!(
                    "task={} owner={} pid={} what={} unblocks={}",
                    b.task.as_deref().unwrap_or("-"),
                    b.owner.as_deref().unwrap_or("-"),
                    b.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".into()),
                    one_line(&b.what),
                    one_line(b.unblocks_when.as_deref().unwrap_or("-")),
                ),
            );
        }
        for (id, q) in &s.asks {
            entries.insert(
                format!("decision.open.{id}"),
                format!(
                    "project={} task={} by={} question={}",
                    q.project,
                    q.task.as_deref().unwrap_or("-"),
                    q.by,
                    one_line(&q.question),
                ),
            );
        }
        if let Some(root) = s.coordinator() {
            for (id, m) in &s.msgs {
                if s.recipient(&m.to) == Some(root) && m.reference != TICK_REF {
                    entries.insert(format!("mail.undelivered.{id}"), mail_value(m));
                }
            }
            for (id, u) in &s.unread {
                if s.recipient(&u.msg.to) == Some(root) && u.msg.reference != TICK_REF {
                    entries.insert(format!("mail.unread.{id}"), mail_value(&u.msg));
                }
            }
        }
        for (host, h) in &s.hosts {
            // Disk noise is quantized to whole GB. The coordinator needs a capacity step, not a
            // wake because a compiler wrote twenty megabytes since the previous tick.
            let free_gib = h.disk_free.div_ceil(1_000_000_000);
            let pressure = h.pressure(limits);
            entries.insert(
                format!("host.{host}"),
                format!(
                    "free_gib={} total_gib={} pressure={} commit={} behind={}",
                    free_gib,
                    h.disk_total / 1_000_000_000,
                    if pressure.is_empty() {
                        "-".into()
                    } else {
                        pressure
                            .iter()
                            .map(|p| p.split_whitespace().next().unwrap_or("pressure"))
                            .collect::<Vec<_>>()
                            .join(",")
                    },
                    h.commit.as_deref().unwrap_or("-"),
                    h.behind_since.is_some(),
                ),
            );
        }
        for (program, q) in &s.quotas {
            let windows = q
                .windows
                .iter()
                .map(|w| format!("{}:{:.0}", w.name, (w.used_pct / 10.0).floor() * 10.0))
                .collect::<Vec<_>>()
                .join(",");
            entries.insert(
                format!("quota.{program}"),
                format!("exhausted={} windows={}", q.exhausted, windows),
            );
        }
        for (id, q) in &s.queued {
            entries.insert(
                format!("spawn.queued.{id}"),
                format!(
                    "target={} host={} reason={}",
                    q.request.target,
                    q.request.host,
                    one_line(&q.request.reason)
                ),
            );
        }
        for (key, r) in &s.resources {
            entries.insert(
                format!("resource.{key}"),
                format!(
                    "holder={} waiting={}",
                    r.holder
                        .as_ref()
                        .map(|h| h.pid.to_string())
                        .unwrap_or_else(|| "-".into()),
                    r.waiting.len(),
                ),
            );
        }
        for (key, u) in &s.unmanaged {
            entries.insert(
                format!("finding.unmanaged.{key}"),
                format!("program={}", u.program),
            );
        }
        for (key, o) in &s.orphans {
            entries.insert(
                format!("finding.orphan.{key}"),
                format!("why={}", one_line(&o.why)),
            );
        }
        for (key, h) in &s.hung {
            entries.insert(
                format!("finding.hung.{key}"),
                format!(
                    "agent={} pids={}",
                    h.agent.as_deref().unwrap_or("-"),
                    h.pids.len()
                ),
            );
        }
        Self { entries }
    }

    /// Add one open PR. PR health is outside hub state because GitHub is authoritative, but it is
    /// exactly the sort of externally changing fact the idle prompt used to poll.
    pub fn add_pr(&mut self, slug: &str, pr: &crate::prs::OpenPr) {
        let health = format!("{:?}", crate::prs::health(pr)).to_lowercase();
        let mergeable = pr.mergeable.to_lowercase();
        self.entries.insert(
            format!("pr.{slug}#{}", pr.number),
            format!(
                "branch={} head={} draft={} mergeable={} health={} title={}",
                pr.branch,
                pr.head,
                pr.draft,
                mergeable,
                health,
                one_line(&pr.title),
            ),
        );
    }

    /// A probe's complete output is semantic state. It changes when the external decision store or
    /// product surface changes, not when the tick's own runtime or timings do.
    pub fn add_probe(&mut self, name: &str, output: String) {
        self.entries.insert(format!("probe.{name}"), output);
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
            // A mail removal is normally the coordinator reading the wake it already has. The
            // replacement case (dead letter, digest) adds its own entry, so the removal alone is
            // never new information worth another model turn.
            if !self.entries.contains_key(key) && !key.starts_with("mail.") {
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

fn mail_value(m: &crate::state::Msg) -> String {
    format!(
        "from={} kind={} ref={} text={}",
        m.from,
        m.kind,
        m.reference,
        one_line(&short(&m.text, 160)),
    )
}

/// Any already-queued tick wake. If one exists, writing another only duplicates work.
pub fn has_pending_tick(s: &crate::state::State) -> bool {
    let Some(root) = s.coordinator() else {
        return false;
    };
    s.msgs
        .values()
        .any(|m| m.reference == TICK_REF && s.recipient(&m.to) == Some(root))
        || s.unread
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
        "number,title,headRefName,headRefOid,isDraft,url,mergeable,statusCheckRollup",
    ]);
    let out = crate::kill::limited(cmd, std::time::Duration::from_secs(15)).await?;
    if !out.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Run one configured shell probe to completion, with the same process-group timeout discipline
/// as every other external command in the binary. Output is trimmed and bounded; failures are
/// stable text too, so a probe going red wakes once rather than vanishing silently.
pub async fn run_probe(command: &str) -> Result<String> {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command);
    let out = crate::kill::limited(cmd, std::time::Duration::from_secs(15)).await?;
    let stdout = one_line(&String::from_utf8_lossy(&out.stdout));
    let stderr = one_line(&String::from_utf8_lossy(&out.stderr));
    let text = if out.status.success() {
        stdout
    } else {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "signal".into());
        if stderr.is_empty() {
            format!("exit {code}: {stdout}")
        } else {
            format!("exit {code}: {stderr}")
        }
    };
    Ok(short(&text, 4096))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentState, Level, TaskState};
    use crate::state::{Agent, Ask, Host, Msg, Task, Unread};
    use chrono::{DateTime, Utc};
    use std::collections::BTreeMap;

    fn at() -> DateTime<Utc> {
        "2026-12-04T12:00:00Z".parse().unwrap()
    }

    fn agent(id: &str, state: AgentState) -> (String, Agent) {
        (
            id.into(),
            Agent {
                host: "h".into(),
                kind: Some("claude".into()),
                pane: None,
                state,
                since: at(),
                worked: None,
                finished: None,
                usage: None,
            },
        )
    }

    fn base_state() -> crate::state::State {
        let mut s = crate::state::State::default();
        let (id, a) = agent("agent:h/s/root", AgentState::Idle);
        s.agents.insert(id, a);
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
                commit: Some("abc".into()),
                behind_since: None,
                ts: at(),
                started: None,
            },
        );
        s
    }

    #[test]
    fn the_same_semantic_state_has_no_changes() {
        let s = base_state();
        let a = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        let b = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        assert!(a.diff(&b).is_empty());
    }

    #[test]
    fn an_agent_state_change_is_a_change() {
        let mut s = base_state();
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        let (id, a) = agent("agent:h/s/worker", AgentState::Working);
        s.agents.insert(id, a);
        let after = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        let diff = after.diff(&before);
        assert_eq!(diff.len(), 1);
        assert!(render_changes(&diff).contains("agent.agent:h/s/worker"));
    }

    #[test]
    fn tiny_disk_noise_does_not_wake_but_a_gigabyte_step_does() {
        let mut s = base_state();
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        s.hosts.get_mut("h").unwrap().disk_free -= 20_000_000;
        assert!(
            Snapshot::fleet_with_limits(&s, &crate::state::Limits::default())
                .diff(&before)
                .is_empty()
        );
        s.hosts.get_mut("h").unwrap().disk_free -= 1_000_000_000;
        assert!(
            !Snapshot::fleet_with_limits(&s, &crate::state::Limits::default())
                .diff(&before)
                .is_empty()
        );
    }

    #[test]
    fn open_decisions_and_coordinator_mail_are_snapshot_state() {
        let mut s = base_state();
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        s.asks.insert(
            "ask1".into(),
            Ask {
                project: "p".into(),
                task: None,
                by: "agent:h/s/root".into(),
                question: "ship?".into(),
                options: vec!["yes".into()],
                recommendation: None,
                context: None,
                since: at(),
            },
        );
        s.unread.insert(
            "m1".into(),
            Unread {
                msg: Msg {
                    from: "agent:h/s/worker".into(),
                    to: "coordinator".into(),
                    kind: "READY".into(),
                    reference: "owner/repo#1".into(),
                    text: "ready".into(),
                    since: at(),
                },
                delivered: at(),
                rings: 1,
            },
        );
        let text = render_changes(
            &Snapshot::fleet_with_limits(&s, &crate::state::Limits::default()).diff(&before),
        );
        assert!(text.contains("decision.open.ask1"), "{text}");
        assert!(text.contains("mail.unread.m1"), "{text}");
    }

    #[test]
    fn tick_tells_do_not_rewake_themselves() {
        let mut s = base_state();
        for (id, reference) in [("m1", TICK_REF), ("m2", "other")] {
            s.msgs.insert(
                id.into(),
                Msg {
                    from: "host:h".into(),
                    to: "coordinator".into(),
                    kind: TICK_KIND.into(),
                    reference: reference.into(),
                    text: "wake".into(),
                    since: at(),
                },
            );
        }
        let snap = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        assert!(!snap.entries.keys().any(|k| k.contains("m1")));
        assert!(snap.entries.keys().any(|k| k.contains("m2")));
        assert!(has_pending_tick(&s));
    }

    #[test]
    fn a_pending_tick_is_no_snapshot_change_at_all() {
        let mut s = base_state();
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        s.msgs.insert(
            "tick1".into(),
            Msg {
                from: "host:h".into(),
                to: "coordinator".into(),
                kind: TICK_KIND.into(),
                reference: TICK_REF.into(),
                text: "wake".into(),
                since: at(),
            },
        );
        let (id, a) = agent("agent:h/s/root", AgentState::Working);
        s.agents.insert(id, a);
        let after = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        assert!(
            after.diff(&before).is_empty(),
            "{}",
            render_changes(&after.diff(&before))
        );
    }

    #[test]
    fn a_dead_lettered_tick_is_still_a_pending_tick_wake() {
        let mut s = base_state();
        s.msgs.insert(
            "dead1".into(),
            Msg {
                from: "host:h".into(),
                to: "coordinator".into(),
                kind: crate::state::DEADLETTER.into(),
                reference: TICK_REF.into(),
                text: "expired tick".into(),
                since: at(),
            },
        );
        assert!(has_pending_tick(&s));
    }

    #[test]
    fn reading_coordinator_mail_does_not_rewake_it() {
        let mut s = base_state();
        s.unread.insert(
            "m1".into(),
            Unread {
                msg: Msg {
                    from: "agent:h/s/worker".into(),
                    to: "coordinator".into(),
                    kind: "READY".into(),
                    reference: "owner/repo#1".into(),
                    text: "ready".into(),
                    since: at(),
                },
                delivered: at(),
                rings: 1,
            },
        );
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        s.unread.remove("m1");
        let after = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        assert!(after.diff(&before).is_empty());
    }

    #[test]
    fn mail_for_another_agent_is_not_the_coordinators_read_probe() {
        let mut s = base_state();
        s.msgs.insert(
            "m1".into(),
            Msg {
                from: "agent:h/s/a".into(),
                to: "agent:h/s/b".into(),
                kind: "INFO".into(),
                reference: "x".into(),
                text: "not root mail".into(),
                since: at(),
            },
        );
        assert!(
            Snapshot::fleet_with_limits(&s, &crate::state::Limits::default())
                .entries
                .keys()
                .all(|k| !k.starts_with("mail."))
        );
    }

    #[test]
    fn task_changes_include_owner_state_and_dependencies() {
        let mut s = base_state();
        let before = Snapshot::fleet_with_limits(&s, &crate::state::Limits::default());
        s.tasks.insert(
            "task:p/1".into(),
            Task {
                project: "p".into(),
                title: "one".into(),
                url: None,
                state: TaskState::Working,
                since: at(),
                owner: Some("agent:h/s/worker".into()),
                lead: Some("agent:h/s/root".into()),
                assigned_at: None,
                expect: None,
                blocked_by: ["task:p/0".into()].into_iter().collect(),
                handoffs: Vec::new(),
            },
        );
        let text = render_changes(
            &Snapshot::fleet_with_limits(&s, &crate::state::Limits::default()).diff(&before),
        );
        assert!(text.contains("task.task:p/1"), "{text}");
        assert!(text.contains("working"), "{text}");
    }

    #[test]
    fn a_pr_head_change_is_a_change() {
        let pr = |head: &str| {
            serde_json::from_str::<crate::prs::OpenPr>(&format!(
                r#"{{"number":2,"title":"t","headRefName":"b","headRefOid":"{head}","isDraft":false,"url":"u","mergeable":"MERGEABLE","statusCheckRollup":[]}}"#
            ))
            .unwrap()
        };
        let mut before = Snapshot::default();
        before.add_pr(
            "owner/repo",
            &pr("1111111111111111111111111111111111111111"),
        );
        let mut after = Snapshot::default();
        after.add_pr(
            "owner/repo",
            &pr("2222222222222222222222222222222222222222"),
        );
        let diff = after.diff(&before);
        assert!(
            render_changes(&diff).contains("head=222222"),
            "{}",
            render_changes(&diff)
        );
    }

    #[test]
    fn a_pr_becoming_ready_for_review_is_a_change() {
        let pr = |draft: bool| {
            serde_json::from_str::<crate::prs::OpenPr>(&format!(
                r#"{{"number":2,"title":"t","headRefName":"b","headRefOid":"abc","isDraft":{draft},"url":"u","mergeable":"MERGEABLE","statusCheckRollup":[]}}"#
            ))
            .unwrap()
        };
        let mut before = Snapshot::default();
        before.add_pr("owner/repo", &pr(true));
        let mut after = Snapshot::default();
        after.add_pr("owner/repo", &pr(false));
        let diff = after.diff(&before);
        assert!(
            render_changes(&diff).contains("draft=false"),
            "{}",
            render_changes(&diff)
        );
    }

    #[test]
    fn snapshots_round_trip_through_the_state_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tick.json");
        let s = Snapshot::fleet_with_limits(&base_state(), &crate::state::Limits::default());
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
    fn probe_output_is_trimmed_and_a_probe_failure_is_stable_state() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("probe");
        crate::write_script(&script, "#!/bin/sh\nprintf ' answer \\n'\n");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let got = rt
            .block_on(run_probe(&format!("{}", script.display())))
            .unwrap();
        assert_eq!(got, "answer");
        let err = rt.block_on(run_probe("exit 7")).unwrap();
        assert!(err.contains("exit"), "{err}");
    }

    #[test]
    fn the_prompt_names_changes_and_changed_probe_output_without_noise() {
        let mut entries = BTreeMap::new();
        entries.insert("probe.store".into(), "in review".into());
        entries.insert("fleet.ok".into(), "1".into());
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
        assert!(!prompt.contains("fleet.ok"), "{prompt}");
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
