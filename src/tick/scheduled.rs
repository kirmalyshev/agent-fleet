//! #2233: the host runs `coordinator tick` itself, as a program of its own: which machine does,
//! when, and what a second machine's tick leaves unsaid.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::{Change, Snapshot, TICK_REF, completed_path, read_completed, render_changes};
use crate::state::State;

/// How often the host ticks, and how long one tick may take.
const EVERY: Duration = Duration::from_secs(5 * 60);
const LIMIT: Duration = Duration::from_secs(4 * 60);
/// How often the host asks whether a tick is due.
const LOOK: Duration = Duration::from_secs(60);

/// The interval for `repos` connected repositories.
pub fn every(repos: usize) -> Duration {
    // GitHub gives 5000 REST and 5000 GraphQL requests an hour. Measured, a tick asks 3 GraphQL
    // and 3 to 9 REST per repository, so 8 repositories 12 times an hour stay at a tenth.
    const PER_INTERVAL: usize = 8;
    EVERY * repos.div_ceil(PER_INTERVAL).max(1) as u32
}

/// The one place that says which machine ticks: the coordinator's, and with none up the hub's,
/// so that `pr.state` stays fresh.
pub fn ticks_here(coordinator: Option<&str>, here: &str, hub_here: bool) -> bool {
    coordinator.map_or(hub_here, |host| host == here)
}

/// Whether a tick is due: none completed lately, of the host or of a cron job, and the host's own
/// last try, which may have failed, is that old too.
pub fn due(
    completed: Option<DateTime<Utc>>,
    tried: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    every: Duration,
) -> bool {
    let old = |at: Option<DateTime<Utc>>| {
        at.is_none_or(|at| (now - at).to_std().is_ok_and(|age| age >= every))
    };
    old(completed) && old(tried)
}

/// Splits `changes` into what to tell and what another machine's tick told within `window`, in
/// the very same line. A line cut short proves nothing, so it is told; but a PR's line that still
/// shows where each title starts has its branch and health whole, and only titles cut.
pub fn told_elsewhere(
    s: &State,
    changes: Vec<Change>,
    me: &str,
    now: DateTime<Utc>,
    window: Duration,
) -> (Vec<Change>, Vec<Change>) {
    let lines: std::collections::HashSet<&str> = s
        .mail
        .values()
        .map(|m| &m.msg)
        .filter(|m| m.reference == TICK_REF && m.from.starts_with("host:") && m.from != me)
        .filter(|m| (now - m.since).to_std().is_ok_and(|age| age <= window))
        .flat_map(|m| m.text.lines())
        .collect();
    changes.into_iter().partition(|c| {
        let line = render_changes(std::slice::from_ref(c));
        let values = if matches!(c, Change::Changed { .. }) {
            2
        } else {
            1
        };
        let whole = !line.contains('…')
            || (c.key().starts_with("pr.") && line.matches(" title=").count() >= values);
        !whole || !lines.contains(line.as_str())
    })
}

/// `before` with `told` taken in: what another machine told is this one's baseline too, or it
/// would be told here once the window has passed.
pub fn absorbed(before: &Snapshot, told: &[Change]) -> Snapshot {
    let mut out = before.clone();
    for c in told {
        match c {
            Change::Added { key, new } | Change::Changed { key, new, .. } => {
                out.entries.insert(key.clone(), new.clone());
            }
            Change::Removed { key, .. } => {
                out.entries.remove(key);
            }
        }
    }
    out
}

/// The baseline of a machine that has none: all that `now` shows, so that a new fleet is not
/// told every open PR. A PR that fails or conflicts stays news, and so does a list or a probe
/// that could not be read. `unheld` has the PRs that `now` leaves out while an agent's branch is
/// not yet known: they would all be news the moment it is. `now` takes them in too, or they
/// would be news as gone until it is.
pub fn first_baseline(now: &mut Snapshot, unheld: Snapshot) -> Snapshot {
    let broken = |value: &str| {
        // The health before the title: a title may say anything.
        value.split_once(" title=").is_some_and(|(head, _)| {
            head.ends_with(" health=failing") || head.ends_with(" health=conflict")
        })
    };
    let mut out = unheld;
    out.entries.extend(now.entries.clone());
    out.entries.retain(|key, value| {
        let unread = key.starts_with("prs.") || key.starts_with("probes.");
        !unread && !(key.starts_with("pr.") && broken(value))
    });
    for (key, value) in &out.entries {
        now.entries
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
    out
}

/// Starts `<this program> <args>` whenever a tick is due on this machine. One at a time: each is
/// awaited, and killed with what it started when it takes longer than `LIMIT`. `args` name the
/// hub as the host was given it, and end in `coordinator tick`.
pub async fn loop_on(host: Arc<crate::host::Host>, hub_db: std::path::PathBuf, args: Vec<String>) {
    // A scratch host asks no outside service (#1559).
    if host.cfg.scratch.is_some() {
        return std::future::pending().await;
    }
    let Some(dir) = host.cfg.config_dir.clone() else {
        return std::future::pending().await;
    };
    let mut tried = None;
    let mut said = String::new();
    loop {
        tokio::time::sleep(LOOK).await;
        let Ok(view) = host.view() else { continue };
        let coordinator = view
            .state
            .coordinator()
            .and_then(|id| view.state.agents.get(id))
            .map(|a| a.host.clone());
        drop(view);
        if !ticks_here(coordinator.as_deref(), &host.cfg.host, hub_db.is_file()) {
            continue;
        }
        let run = match crate::cmdline::this_exe() {
            Ok(exe) => one(&exe, &host.cfg.data_dir, &dir, &args, &mut tried).await,
            Err(e) => Err(e),
        };
        if let Err(e) = run {
            // Said once until it changes: a loop of a minute must not fill the log.
            let e = format!("{e:#}");
            if e != said {
                eprintln!("agent-fleet host: coordinator tick: {e}");
                said = e;
            }
        } else {
            said.clear();
        }
    }
}

/// Runs `exe args` when a tick is due.
async fn one(
    exe: &Path,
    data_dir: &Path,
    dir: &Path,
    args: &[String],
    tried: &mut Option<DateTime<Utc>>,
) -> anyhow::Result<()> {
    if !crate::fleet_config::host_tick(dir)? {
        return Ok(());
    }
    // Those CI is read of count too: the reads of each are what the interval keeps in hand.
    let repos = crate::fleet_config::served(data_dir, Some(dir))?.len();
    let completed = read_completed(&completed_path(dir))?;
    let now = Utc::now();
    if !due(completed, *tried, now, every(repos)) {
        return Ok(());
    }
    *tried = Some(now);
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(args);
    let out = crate::kill::limited(cmd, LIMIT).await?;
    anyhow::ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::state::Msg;
    use crate::tell::Mail;

    #[test]
    fn the_coordinators_machine_ticks_and_with_none_the_hubs() {
        assert!(ticks_here(Some("a"), "a", false));
        assert!(!ticks_here(Some("a"), "b", true));
        assert!(ticks_here(None, "b", true));
        assert!(!ticks_here(None, "b", false));
    }

    #[test]
    fn a_tick_is_due_five_minutes_after_the_last_one_and_the_last_try() {
        let now = Utc::now();
        let ago = |min| Some(now - TimeDelta::minutes(min));
        assert!(due(None, None, now, EVERY));
        assert!(!due(ago(4), None, now, EVERY));
        assert!(due(ago(5), ago(6), now, EVERY));
        // A tick that failed wrote no completion: it is not run again each minute.
        assert!(!due(ago(60), ago(1), now, EVERY));
    }

    #[tokio::test]
    async fn the_host_starts_one_tick_in_an_interval_and_none_after_a_cron_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let args: Vec<String> = [
            "-c".into(),
            "echo x >>\"$0\"".into(),
            ran.display().to_string(),
        ]
        .into();
        let runs = || std::fs::read_to_string(&ran).map_or(0, |t| t.lines().count());
        let sh = Path::new("/bin/sh");
        let mut tried = None;
        one(sh, dir.path(), dir.path(), &args, &mut tried)
            .await
            .unwrap();
        // The stand-in wrote no completion, as a tick that fails writes none.
        one(sh, dir.path(), dir.path(), &args, &mut tried)
            .await
            .unwrap();
        assert_eq!(runs(), 1);
        // A cron job's tick completed lately; this host has tried none.
        let stamp = completed_path(dir.path());
        super::super::write_completed(&stamp, Utc::now()).unwrap();
        one(sh, dir.path(), dir.path(), &args, &mut None)
            .await
            .unwrap();
        assert_eq!(runs(), 1);
        super::super::write_completed(&stamp, Utc::now() - TimeDelta::minutes(6)).unwrap();
        std::fs::write(
            dir.path().join("fleet.toml"),
            "[vars]\nhost_tick = \"off\"\n",
        )
        .unwrap();
        one(sh, dir.path(), dir.path(), &args, &mut None)
            .await
            .unwrap();
        assert_eq!(runs(), 1);
        std::fs::remove_file(dir.path().join("fleet.toml")).unwrap();
        one(sh, dir.path(), dir.path(), &args, &mut None)
            .await
            .unwrap();
        assert_eq!(runs(), 2);
        let bad: Vec<String> = ["-c".into(), "echo no hub >&2; exit 1".into()].into();
        let err = one(sh, dir.path(), dir.path(), &bad, &mut None)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "no hub");
    }

    #[test]
    fn the_interval_grows_with_the_repositories() {
        assert_eq!(every(0), EVERY);
        assert_eq!(every(1), EVERY);
        assert_eq!(every(8), EVERY);
        assert_eq!(every(9), EVERY * 2);
        assert_eq!(every(20), EVERY * 3);
    }

    #[test]
    fn a_first_run_tells_only_what_is_broken() {
        let mut now = Snapshot::default();
        for n in 0..30 {
            let health = match n {
                3 => "failing",
                4 => "conflict",
                _ => "unowned",
            };
            let value = format!("branch=b{n} health={health} title= health=failing");
            now.entries.insert(format!("pr.o/r#{n:02}"), value);
        }
        now.entries.insert("host.a".into(), "pressure=-".into());
        now.entries.insert("prs.o/x".into(), "unavailable".into());
        let base = first_baseline(&mut now, Snapshot::default());
        let told = now.diff(&base);
        let keys: Vec<&str> = told.iter().map(Change::key).collect();
        assert_eq!(keys, ["pr.o/r#03", "pr.o/r#04", "prs.o/x"]);
    }

    /// A green and a failing PR as a tick sees them, and the baseline of its first run: with
    /// `unsure`, an agent's branch is not known yet.
    fn first_run(unsure: bool) -> (Snapshot, Snapshot, Vec<crate::prs::OpenPr>) {
        let pr = |n: u32, conclusion: &str| {
            serde_json::json!({
                "number": n, "title": "t", "headRefName": format!("b{n}"), "isDraft": false,
                "url": "u",
                "statusCheckRollup": [{"status": "COMPLETED", "conclusion": conclusion}],
            })
        };
        let prs: Vec<crate::prs::OpenPr> =
            serde_json::from_value(serde_json::json!([pr(1, "SUCCESS"), pr(2, "FAILURE")]))
                .unwrap();
        let none = Default::default();
        let listed = |unsure| {
            let mut s = Snapshot::default();
            s.add_listed("o/r", &prs, &Snapshot::default(), &none, unsure);
            s
        };
        let mut now = listed(unsure);
        let base = first_baseline(&mut now, listed(false));
        (now, base, prs)
    }

    fn keys(changes: &[Change]) -> Vec<&str> {
        changes.iter().map(Change::key).collect()
    }

    #[test]
    fn a_green_pr_is_no_news_once_the_unknown_branch_is_known() {
        let (_, base, prs) = first_run(true);
        let mut later = Snapshot::default();
        later.add_listed("o/r", &prs, &base, &Default::default(), false);
        assert_eq!(keys(&later.diff(&base)), ["pr.o/r#2"]);
    }

    #[test]
    fn a_green_pr_is_not_told_as_gone_while_a_branch_is_unknown() {
        let (now, base, _) = first_run(true);
        assert_eq!(keys(&now.diff(&base)), ["pr.o/r#2"]);
    }

    #[test]
    fn what_another_machine_told_lately_is_not_told_again() {
        let now = Utc::now();
        let change = Change::Added {
            key: "pr.o/r#1".into(),
            new: "red".into(),
        };
        let mail = |from: &str, min| {
            let mut s = State::default();
            let msg = Msg {
                from: from.into(),
                to: "root-coordinator".into(),
                kind: "TICK".into(),
                reference: TICK_REF.into(),
                text: format!(
                    "Changed entries:\n{}",
                    render_changes(std::slice::from_ref(&change))
                ),
                since: now - TimeDelta::minutes(min),
            };
            s.mail.insert("1".into(), Mail::sent(msg));
            s
        };
        let told = |s: &State| {
            let window = 2 * EVERY;
            told_elsewhere(s, vec![change.clone()], "host:b", now, window)
                .0
                .is_empty()
        };
        assert!(told(&mail("host:a", 4)));
        // Read by the coordinator or not: the line was told.
        let mut read = mail("host:a", 4);
        let by = "agent:a/s/c";
        read.mail
            .get_mut("1")
            .unwrap()
            .apply(crate::tell::MailEvent::Read { by, at: now });
        assert!(told(&read));
        // An hour later the same change is news; this machine's own tick is as before.
        assert!(!told(&mail("host:a", 60)));
        assert!(!told(&mail("host:b", 4)));
        let other = Change::Added {
            key: "pr.o/r#1".into(),
            new: "green".into(),
        };
        let (tell, _) = told_elsewhere(&mail("host:a", 4), vec![other], "host:b", now, 2 * EVERY);
        assert_eq!(tell.len(), 1);
        // A PR's long title is cut in the line, and it is still the same news; a probe's cut
        // output may differ past the cut.
        let long = |key: &str, value: &str| Change::Changed {
            key: key.into(),
            old: format!("{value}green title={}", "t".repeat(200)),
            new: format!("{value}failing title={}", "t".repeat(200)),
        };
        let repeat = |c: Change| {
            let mut s = mail("host:a", 4);
            s.mail.get_mut("1").unwrap().msg.text = render_changes(std::slice::from_ref(&c));
            told_elsewhere(&s, vec![c], "host:b", now, 2 * EVERY)
                .1
                .len()
        };
        assert_eq!(repeat(long("pr.o/r#1", "branch=b health=")), 1);
        assert_eq!(repeat(long("probe.x", "branch=b health=")), 0);

        let base = absorbed(&Snapshot::default(), std::slice::from_ref(&change));
        assert_eq!(base.entries["pr.o/r#1"], "red");
    }
}
