//! A PR's review and merge: `review-posted` and `verdict` (`READY` or `CHANGES`) write the
//! evidence that `merge` reads.

use crate::*;

/// The top of the git checkout holding the current directory.
fn git_toplevel() -> Result<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("run git rev-parse --show-toplevel")?;
    if !out.status.success() {
        bail!(
            "not in a git checkout, and the agent's repository is not connected (`agent-fleet repo add`)"
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// What fleet.toml proves about independent review for the READY writer's profile: either no
/// reviewer is owed because the profile has no `review`, or one is owed but not yet spawned.
fn configured_review_cause(
    open: &crate::pr_lifecycle::OpenPr,
    cfg: Option<&spawn::FleetConfig>,
) -> Option<String> {
    let profile = open.ready.as_ref()?.profile.as_deref()?;
    let cfg = cfg?;
    let configured = cfg.profiles.get(profile)?.review.as_deref();
    match configured {
        None => Some(format!(
            "the lifecycle names none: no `review` profile is set for {profile}"
        )),
        Some(review) => Some(format!(
            "the lifecycle names no reviewer at this sha yet: {profile} has review = \"{review}\""
        )),
    }
}

/// Why neither this review nor verdict counts at `sha`, as precisely as the lifecycle and the
/// fleet.toml available to the CLI can say it. The reducer cannot read fleet.toml; the command
/// can, so the no-reviewer case names the missing `review` setting when the file proves it.
fn review_refusal_cause(
    open: Option<&crate::pr_lifecycle::OpenPr>,
    sha: &str,
    cfg: Option<&spawn::FleetConfig>,
) -> String {
    use crate::pr_lifecycle::same_sha;
    use crate::pr_lifecycle::short_sha;
    let Some(open) = open else {
        return "the lifecycle names no reviewer at this sha".into();
    };
    if let Some(reviewer) = open.review.reviewer_named_at(sha) {
        return format!("the lifecycle names {reviewer} as reviewer at this sha");
    }
    if open.review.has_reviewer()
        && let Some(current) = open.review.sha().filter(|at| !same_sha(at, sha))
    {
        return format!(
            "the sha moved: the lifecycle reviews {}, not {}",
            short_sha(current),
            short_sha(sha)
        );
    }
    if let Some(cause) = configured_review_cause(open, cfg) {
        return cause;
    }
    "the lifecycle names no reviewer at this sha".into()
}

/// Add the fleet.toml cause to the reducer's generic no-reviewer verdict refusal. A refusal
/// that already names a reviewer or a sha move is exact and stays unchanged.
fn verdict_refusal_with_config(
    open: Option<&crate::pr_lifecycle::OpenPr>,
    why: &str,
    cfg: Option<&spawn::FleetConfig>,
) -> String {
    const GENERIC: &str = "the lifecycle names no reviewer at this sha";
    if !why.contains(GENERIC) {
        return why.into();
    }
    let Some(cause) = open.and_then(|open| configured_review_cause(open, cfg)) else {
        return why.into();
    };
    why.replacen(GENERIC, &cause, 1)
}

/// What `review-posted` reports once its post is written: `Ok(None)` the lifecycle counts it,
/// `Ok(Some(note))` it keeps it pending (the reviewer's spawn result has not landed yet; the fold
/// promotes it then, so the reviewer has nothing to fix), `Err` it does not count.
fn review_post_outcome(
    open: Option<&crate::pr_lifecycle::OpenPr>,
    me: &str,
    sha: &str,
    findings: u64,
    cfg: impl FnOnce() -> Option<spawn::FleetConfig>,
) -> std::result::Result<Option<String>, String> {
    use crate::pr_lifecycle::{ReviewState, same_sha, short_sha};
    let review = open.map(|o| &o.review);
    match review {
        Some(ReviewState::Reviewed {
            sha: at,
            findings: n,
            by,
            ..
        }) if by == me && *n == findings && at.eq_ignore_ascii_case(sha) => return Ok(None),
        Some(ReviewState::Requested {
            sha: at, reviewer, ..
        }) if reviewer == me
            && same_sha(at, sha)
            && open.is_some_and(|o| {
                o.review_posts
                    .iter()
                    .any(|p| p.by == me && p.findings == findings && same_sha(&p.sha, sha))
            }) =>
        {
            return Ok(Some(format!(
                "the review at {} is kept pending until its spawn result lands; it counts then, nothing to fix",
                short_sha(sha)
            )));
        }
        _ => {}
    }
    let cfg = cfg();
    Err(format!(
        "the review does not count at {}: {}; the lead or the root may give the verdict",
        short_sha(sha),
        review_refusal_cause(open, sha, cfg.as_ref())
    ))
}

const VERDICT_LOOKS: usize = 5;
const VERDICT_LOOK_EVERY: std::time::Duration = std::time::Duration::from_millis(400);

/// Reads until `done` holds or `looks` reads are spent, and returns the last read.
async fn settle<S, Fut: std::future::Future<Output = Result<S>>>(
    mut read: impl FnMut() -> Fut,
    done: impl Fn(&S) -> bool,
    looks: usize,
    every: std::time::Duration,
) -> Result<S> {
    let mut s = read().await?;
    for _ in 1..looks {
        if done(&s) {
            break;
        }
        tokio::time::sleep(every).await;
        s = read().await?;
    }
    Ok(s)
}

pub(crate) async fn verdict(ctx: &Ctx) -> Result<()> {
    let Cmd::Verdict {
        target,
        verdict,
        sha,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let (repo, Some(pr)) = spawn::parse_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    let v = match verdict.to_ascii_lowercase().as_str() {
        "ready" => event::Verdict::Ready,
        "changes" => event::Verdict::Changes,
        _ => bail!("the verdict is READY or CHANGES, not {verdict:?}"),
    };
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{sha:?} is not the head's full sha (40 hex digits)");
    }
    let me = ctx.pane_pinned_me().await?;
    ctx.write(Envelope::new(
        me.clone(),
        &ctx.cli.project,
        Known::ReviewVerdict(event::ReviewVerdict {
            repo: repo.clone(),
            pr,
            sha: sha.clone(),
            verdict: v,
            at_head: None,
        }),
    ))
    .await?;
    // The fold judges the writer, so a verdict is only a verdict when the fold keeps
    // it — a refused one's comment is never posted, and a kept refused record names
    // its reason.
    let key = state::State::verdict_key(&repo, pr);
    // The fold may not have the event yet (a spooled write, a replica behind the hub): look
    // again a few times before judging a different kept verdict, or none, to be the answer (#871).
    let kept_mine = |s: &state::State| {
        use crate::pr_lifecycle::VerdictState;
        matches!(s.verdict_of(&repo, pr), Some(VerdictState::Ready { sha: at, by, .. })
            if v == event::Verdict::Ready && by == &me.id && at.eq_ignore_ascii_case(sha))
            || matches!(s.verdict_of(&repo, pr), Some(VerdictState::Changes { sha: at, by, .. })
                if v == event::Verdict::Changes && by == &me.id && at.eq_ignore_ascii_case(sha))
    };
    let s = settle(
        || async {
            ctx.state().await.with_context(|| {
                format!("wrote the verdict but cannot confirm the fold keeps it: {key}")
            })
        },
        kept_mine,
        VERDICT_LOOKS,
        VERDICT_LOOK_EVERY,
    )
    .await?;
    let refusal_cfg = || {
        let config_repo = s
            .open_pr(&repo, pr)
            .and_then(|open| open.ready.as_ref())
            .and_then(|ready| ready.repo.as_deref())
            .unwrap_or(&repo);
        spawn::config_for_repo_checkout(&ctx.cli.instance, config_repo)
            .ok()
            .flatten()
    };
    use crate::pr_lifecycle::VerdictState;
    let is_mine = |at: &str, by: &str, kept: event::Verdict| {
        by == me.id && kept == v && at.eq_ignore_ascii_case(sha)
    };
    match s.verdict_of(&repo, pr) {
        Some(VerdictState::Ready { sha: at, by, .. }) if is_mine(at, by, event::Verdict::Ready) => {
        }
        Some(VerdictState::Changes { sha: at, by, .. })
            if is_mine(at, by, event::Verdict::Changes) => {}
        Some(VerdictState::Refused { by, why, .. }) if by == &me.id => {
            let cfg = refusal_cfg();
            let why = verdict_refusal_with_config(s.open_pr(&repo, pr), why, cfg.as_ref());
            bail!("the verdict is refused: {why}")
        }
        Some(VerdictState::Ready { sha: at, by, .. }) => bail!(
            "the kept verdict for {key} is READY at {} by {by}; this one counts for nothing",
            &at[..8.min(at.len())]
        ),
        Some(VerdictState::Changes { sha: at, by, .. }) => bail!(
            "the kept verdict for {key} is CHANGES at {} by {by}; this one counts for nothing",
            &at[..8.min(at.len())]
        ),
        Some(VerdictState::Refused { by, why, .. }) => {
            let cfg = refusal_cfg();
            let why = verdict_refusal_with_config(s.open_pr(&repo, pr), why, cfg.as_ref());
            bail!(
                "the kept verdict for {key} is a refused one by {by} ({why}); this one counts for nothing"
            )
        }
        Some(VerdictState::None) | None => bail!(
            "the verdict is not in the hub's fold yet; the event is logged — retry to confirm it lands"
        ),
    }
    let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
    // The trail names only the agent's short name: the full id carries a hostname
    // this public repository must not get.
    let short = me.id.rsplit('/').next().unwrap_or(&me.id);
    merge::post_verdict(&gh, &repo, pr, v, sha, short).await?;
    Ok(())
}

pub(crate) async fn review_posted(ctx: &Ctx) -> Result<()> {
    let Cmd::ReviewPosted {
        target,
        sha,
        findings,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let (repo, Some(pr)) = spawn::parse_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{sha:?} is not the head's full sha (40 hex digits)");
    }
    let me = ctx.pane_pinned_me().await?;
    ctx.write(Envelope::new(
        me.clone(),
        &ctx.cli.project,
        Known::ReviewPosted(event::ReviewPosted {
            repo: repo.clone(),
            pr,
            sha: sha.clone(),
            findings: *findings,
        }),
    ))
    .await?;
    let s = ctx.state().await.with_context(|| {
        format!("wrote the review but cannot confirm the fold keeps it: {repo}#{pr}")
    })?;
    let open = s.open_pr(&repo, pr);
    match review_post_outcome(open, &me.id, sha, *findings, || {
        let config_repo = open
            .and_then(|open| open.ready.as_ref())
            .and_then(|ready| ready.repo.as_deref())
            .unwrap_or(&repo);
        spawn::config_for_repo_checkout(&ctx.cli.instance, config_repo)
            .ok()
            .flatten()
    }) {
        Ok(None) => {}
        Ok(Some(note)) => eprintln!("{repo}#{pr}: {note}"),
        Err(why) => bail!("{repo}#{pr}: {why}"),
    }
    Ok(())
}

pub(crate) async fn merge(ctx: &Ctx) -> Result<()> {
    let Cmd::Merge {
        target,
        sha,
        allow_pin_rewind,
        skip_review,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let (repo, Some(pr)) = spawn::parse_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    let gh = std::env::var("AGENT_FLEET_GH").unwrap_or_else(|_| "gh".into());
    let cfg = merge::plan(&gh, &repo, pr).await?;
    let host = ctx.host_name();
    if let Some(there) = cfg.host.filter(|h| *h != host) {
        let body = Known::MergeRequested(event::MergeRequested {
            repo: repo.clone(),
            pr,
            sha: sha.clone(),
            host: there.clone(),
            allow_pin_rewind: allow_pin_rewind.clone(),
            skip_review: skip_review.clone(),
        });
        let id = ctx
            .write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
            .await?;
        eprintln!("{repo}#{pr} merges on {there} ([merge] host): asked it");
        let done = merge::wait_result(&ctx.client()?, &id).await?;
        if done.ok {
            println!("{}", done.text);
        } else {
            eprintln!("{}", done.text);
            std::process::exit(1);
        }
        return Ok(());
    }
    let machine = spawn::machine_dir(&ctx.cli.instance);
    let here = git_toplevel().ok().map(PathBuf::from);
    let co = || merge::checkout(&repo, machine.as_deref(), here.clone());
    let hub = ctx.state().await.ok();
    let hub_now = {
        let client = ctx.client().ok();
        move || {
            let client = client.clone();
            Box::pin(async move {
                match client {
                    Some(c) => c.state().await.ok(),
                    None => None,
                }
            })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Option<State>> + Send>>
        }
    };
    let ask = merge::Ask {
        gh: &gh,
        host: &host,
        repo: &repo,
        pr,
        sha,
        allow_pin_rewind: allow_pin_rewind.as_deref(),
        skip_review: skip_review.as_deref(),
        hub: hub.as_ref(),
        hub_now: Some(&hub_now),
        checkout: &co,
        tick: std::time::Duration::from_secs(1),
    };
    match merge::run(&ask, &|l| eprintln!("{l}")).await {
        Ok(m) => {
            println!("{}", merge::merged_line(&repo, pr, &m));
            if let Some(done) = merge::terminal_done(&repo, pr, m, skip_review.as_deref()) {
                let body = Known::MergeDone(done);
                if let Err(e) = async {
                    ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                        .await
                }
                .await
                {
                    eprintln!("merged, but merge.done was not logged: {e:#}");
                }
            } else {
                eprintln!("{}", merge::queued_note(&repo, pr, sha));
            }
        }
        Err(e) => {
            // A closed PR's merge lifecycle is over: spend its kept verdict and
            // implementer binding, as a merge does.
            if e.downcast_ref::<merge::NotOpen>().is_some() {
                let body = Known::MergeDone(event::MergeDone {
                    repo: repo.clone(),
                    pr,
                    sha: sha.clone(),
                    commit: None,
                    skip_review: None,
                });
                if let Err(e) = async {
                    ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                        .await
                }
                .await
                {
                    eprintln!("merge.done was not logged: {e:#}");
                }
            }
            eprintln!("{e:#}");
            std::process::exit(1);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #509: a post kept pending because the reviewer's spawn result has not landed is not a
    /// refusal the reviewer must fix; another agent's post is.
    #[test]
    fn a_review_post_kept_pending_for_its_spawn_result_is_said_not_refused() {
        use crate::pr_lifecycle::{OpenPr, ReviewPost, ReviewState};
        let (me, sha) = ("agent:h/s/s-rv7-01234567", "01234567".repeat(5));
        let now = chrono::Utc::now();
        let open = OpenPr {
            review: ReviewState::Requested {
                sha: sha.clone(),
                worker: "agent:h/s/dv-7".into(),
                spawn: "sp".into(),
                task: "task:r/s-rv7-01234567".into(),
                reviewer: me.into(),
                since: now,
                down_since: None,
            },
            review_posts: vec![ReviewPost {
                sha: sha.clone(),
                findings: 2,
                by: me.into(),
                at: now,
            }],
            ..Default::default()
        };
        let note = review_post_outcome(Some(&open), me, &sha, 2, || {
            panic!("fleet.toml is read only for a refusal")
        })
        .expect("pending is not a refusal")
        .expect("pending is said");
        assert!(
            note.contains("pending until its spawn result lands"),
            "{note}"
        );
        let e = review_post_outcome(Some(&open), "agent:h/s/other", &sha, 2, || None).unwrap_err();
        assert!(
            e.contains(&format!("the lifecycle names {me} as reviewer at this sha")),
            "{e}"
        );
    }

    /// #704: a refusal says which reviewer the lifecycle names — or that none is owed because
    /// the READY writer's profile has no `review` — and what still counts. It never offers a
    /// sha move and a wrong reviewer as one ambiguous cause.
    #[test]
    fn a_review_post_refusal_names_the_reviewer_or_why_none_is_owed() {
        use crate::pr_lifecycle::{OpenPr, Ready, ReviewState};
        let sha = "01234567".repeat(5);
        let now = chrono::Utc::now();
        let reviewer = "agent:h/s/s-rv7-01234567";
        let open = OpenPr {
            ready: Some(Ready {
                sha: sha.clone(),
                worker: "agent:h/s/dv-7".into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: None,
                at: now,
            }),
            review: ReviewState::Requested {
                sha: sha.clone(),
                worker: "agent:h/s/dv-7".into(),
                spawn: "sp".into(),
                task: "task:r/s-rv7-01234567".into(),
                reviewer: reviewer.into(),
                since: now,
                down_since: None,
            },
            ..Default::default()
        };
        let cfg = spawn::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let e = review_post_outcome(Some(&open), "agent:h/s/rv-7", &sha, 2, || Some(cfg.clone()))
            .unwrap_err();
        assert!(
            e.contains(&format!(
                "the lifecycle names {reviewer} as reviewer at this sha"
            )),
            "{e}"
        );
        assert!(!e.contains("sha moved"), "{e}");
        assert!(
            e.contains("the lead or the root may give the verdict"),
            "{e}"
        );

        let cfg = spawn::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let open = OpenPr {
            ready: Some(Ready {
                sha: sha.clone(),
                worker: "agent:h/s/dv-7".into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: None,
                at: now,
            }),
            ..Default::default()
        };
        let e = review_post_outcome(Some(&open), "agent:h/s/rv-7", &sha, 2, || Some(cfg.clone()))
            .unwrap_err();
        assert!(
            e.contains("the lifecycle names none: no `review` profile is set for devin"),
            "{e}"
        );
    }

    /// #704: the verdict command keeps the reducer's exact reviewer or sha-moved cause, and
    /// explains only the generic no-reviewer case with the fleet.toml it can read.
    #[test]
    fn a_verdict_refusal_names_the_missing_review_profile_when_config_proves_it() {
        use crate::pr_lifecycle::{OpenPr, Ready};
        let sha = "01234567".repeat(5);
        let open = OpenPr {
            ready: Some(Ready {
                sha,
                worker: "agent:h/s/dv-7".into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: None,
                at: chrono::Utc::now(),
            }),
            ..Default::default()
        };
        let cfg = spawn::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let why = "agent:h/s/rv-7 is no reviewer, lead or root for o/r#7 at 01234567: the lifecycle names no reviewer at this sha; the lead or the root may give the verdict";
        let explained = verdict_refusal_with_config(Some(&open), why, Some(&cfg));
        assert!(
            explained.contains("the lifecycle names none: no `review` profile is set for devin"),
            "{explained}"
        );
        let cfg = spawn::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\nreview = \"sonnet\"\n[profiles.sonnet]\nkind = \"claude\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let explained = verdict_refusal_with_config(Some(&open), why, Some(&cfg));
        assert!(
            explained.contains(
                "the lifecycle names no reviewer at this sha yet: devin has review = \"sonnet\""
            ),
            "{explained}"
        );
        let exact = "agent:h/s/rv-7 is no reviewer, lead or root for o/r#7 at 01234567: the lifecycle names agent:h/s/s-rv7-01234567 as reviewer at this sha; the lead or the root may give the verdict";
        assert_eq!(
            verdict_refusal_with_config(Some(&open), exact, Some(&cfg)),
            exact
        );
    }

    /// #860: a Due review has no reviewer whose sha could move. When fleet.toml proves the
    /// READY writer's profile has no `review`, that missing setting is the cause even when the
    /// verdict or post names another sha.
    #[test]
    fn a_due_review_at_another_sha_with_no_review_profile_says_none_is_owed() {
        use crate::pr_lifecycle::{OpenPr, Ready, ReviewState};
        let ready_sha = "01234567".repeat(5);
        let head_sha = "ffffffffffffffffffffffffffffffffffffffff";
        let now = chrono::Utc::now();
        let open = OpenPr {
            ready: Some(Ready {
                sha: ready_sha.clone(),
                worker: "agent:h/s/dv-7".into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: None,
                at: now,
            }),
            review: ReviewState::Due {
                sha: ready_sha,
                worker: "agent:h/s/dv-7".into(),
                since: now,
            },
            ..Default::default()
        };
        let cfg = spawn::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let e = review_post_outcome(Some(&open), "agent:h/s/rv-7", head_sha, 2, || {
            Some(cfg.clone())
        })
        .unwrap_err();
        assert!(
            e.contains("the lifecycle names none: no `review` profile is set for devin"),
            "{e}"
        );
        assert!(!e.contains("sha moved"), "{e}");
    }

    /// #704: when the reviewer is right but the sha is not, the refusal says the sha moved —
    /// and names the sha the lifecycle is reviewing.
    #[test]
    fn a_review_post_refusal_at_another_sha_says_the_sha_moved() {
        use crate::pr_lifecycle::{OpenPr, ReviewState};
        let me = "agent:h/s/s-rv7-01234567";
        let current = "01234567".repeat(5);
        let moved = "ffffffffffffffffffffffffffffffffffffffff";
        let now = chrono::Utc::now();
        let open = OpenPr {
            review: ReviewState::Running {
                sha: current.clone(),
                worker: "agent:h/s/dv-7".into(),
                spawn: "sp".into(),
                task: "task:r/s-rv7-01234567".into(),
                reviewer: me.into(),
                since: now,
                down_since: None,
            },
            ..Default::default()
        };
        let e = review_post_outcome(Some(&open), me, moved, 2, || None).unwrap_err();
        assert!(e.contains("the sha moved"), "{e}");
        assert!(e.contains(&current[..8]), "{e}");
        assert!(!e.contains("not the reviewer"), "{e}");
    }
}

#[cfg(test)]
mod settle_tests {
    use super::settle;

    #[tokio::test]
    async fn settle_looks_again_until_the_read_is_done() {
        let n = std::cell::Cell::new(0);
        let got = settle(
            || async {
                n.set(n.get() + 1);
                Ok(n.get())
            },
            |n| *n == 3,
            5,
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(got, 3);
        // Never done: it stops after the looks it has.
        let m = std::cell::Cell::new(0);
        let last = settle(
            || async {
                m.set(m.get() + 1);
                Ok(m.get())
            },
            |_| false,
            4,
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(last, 4);
    }
}
