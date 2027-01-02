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
    cfg: Option<&crate::fleet_config::FleetConfig>,
) -> Option<String> {
    let profile = open.ready.as_ref()?.profile.as_deref()?;
    let cfg = cfg?;
    let configured = cfg.profiles.get(profile)?.review.join("\", \"");
    match configured.as_str() {
        "" => Some(format!(
            "the lifecycle names none: no `review` profile is set for {profile}"
        )),
        review => Some(format!(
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
    cfg: Option<&crate::fleet_config::FleetConfig>,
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
    cfg: Option<&crate::fleet_config::FleetConfig>,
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

/// What a reviewer is told that wrote `word` at `sha` once `<repo>#<pr>` had ended (#2830); `None`
/// while the PR is open. `Err`: it counts for nothing, and why.
fn after_the_end(
    s: &State,
    (repo, pr): (&str, u64),
    me: &str,
    sha: &str,
    word: Option<crate::pr_lifecycle::LateWord>,
) -> Option<std::result::Result<String, String>> {
    use crate::pr_lifecycle::LateWord;
    let end = s.ended_pr(repo, pr)?;
    let at = end.at.format("%Y-%m-%d %H:%M UTC");
    let name = s.pr_reference(repo, pr);
    if end.closed {
        return Some(Err(format!(
            "{name} was closed at {at} without a merge; what is said of it counts again after it is reopened and its author tells READY"
        )));
    }
    let Some(word) = word else {
        return Some(Err(format!(
            "{name} was merged at {at}: a READY changes nothing any more"
        )));
    };
    let mine = |p: &crate::pr_lifecycle::LatePost| {
        p.by == me && p.word == word && p.sha.eq_ignore_ascii_case(sha)
    };
    if !end.late.iter().any(mine) {
        return Some(Err(format!(
            "{name} was merged at {at}, and the hub kept no word of this; tell a lead yourself"
        )));
    }
    let kept = format!("recorded; {name} was merged at {at}, before this, and the merge stands");
    let hears = s.hears_late(end, me);
    Some(Ok(match (word, hears.is_empty()) {
        (LateWord::Review { findings: 0 }, _) => {
            format!("{kept}. With no findings nobody is told")
        }
        (_, true) => {
            format!("{kept}. The fleet knows nobody else to tell: tell a lead yourself")
        }
        (_, false) => format!(
            "{kept}. The coordinator's next tick tells {}",
            hears.join(" and ")
        ),
    }))
}

/// What `review-posted` reports once its post is written: `Ok(None)` the lifecycle counts it,
/// `Ok(Some(note))` it keeps it pending (the reviewer's spawn result has not landed yet; the fold
/// promotes it then, so the reviewer has nothing to fix), `Err` it does not count.
fn review_post_outcome(
    open: Option<&crate::pr_lifecycle::OpenPr>,
    me: &str,
    sha: &str,
    findings: u64,
    cfg: impl FnOnce() -> Option<crate::fleet_config::FleetConfig>,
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
    // Another's review already settled this sha: an independent agent's post still counts for
    // `[review] readers` (#2823).
    let extra = open.is_some_and(|o| {
        let mine = |p: &crate::pr_lifecycle::ReviewPost| {
            p.by == me && p.findings == findings && same_sha(&p.sha, sha)
        };
        let settled = matches!(&o.review, ReviewState::Reviewed { sha: at, by, .. }
                if by != me && same_sha(at, sha))
            || o.recorded_reviews
                .iter()
                .any(|p| p.by != me && same_sha(&p.sha, sha));
        let worker = o.ready.as_ref().map_or("", |r| r.worker.as_str());
        settled
            && o.review_posts.iter().any(mine)
            && crate::pr_lifecycle::independent_reviewer(o, me, worker)
            && !crate::pr_lifecycle::lead_author(o, me)
    });
    if extra {
        return Ok(Some(
            "recorded; this sha already has its review, so yours counts only where [review] \
             readers or one_more_for asks for more"
                .into(),
        ));
    }
    let cfg = cfg();
    Err(format!(
        "the review does not count at {}: {}; the lead or the root may give the verdict",
        short_sha(sha),
        review_refusal_cause(open, sha, cfg.as_ref())
    ))
}

/// A reason is one line of a tell that every lead may get.
const REASON_MAX: usize = 300;

/// `dismiss-red`: what the fold would drop in silence is refused here, and GitHub is asked that
/// the run is a failed one of that workflow, since a number typed too high would keep the
/// workflow quiet for good.
pub(crate) async fn dismiss_red(ctx: &Ctx) -> Result<()> {
    let Cmd::DismissRed {
        repo,
        workflow,
        run,
        reason,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let me = ctx.me().await?;
    let state = ctx.client()?.state().await.map_err(|e| {
        anyhow::anyhow!("hub unreachable ({e}); a dismissal is refused, not spooled")
    })?;
    if !state.may_dismiss(&me.id, repo) {
        bail!(
            "{} may not dismiss a red of {repo}: ask its lead or the coordinator",
            me.id
        );
    }
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > REASON_MAX || reason.contains(char::is_control)
    {
        bail!("--reason takes one line of 1 to {REASON_MAX} characters");
    }
    let gh = forge::program();
    let branch = forge::default_branch(&gh, repo).await?;
    let found = forge::run_of(&gh, repo, *run).await?;
    dismissable(&found, workflow, &branch, *run)?;
    let body = Known::RedDismissed(event::RedDismissed {
        repo: repo.clone(),
        workflow: workflow.clone(),
        run: *run,
        reason: reason.to_string(),
    });
    let id = ctx
        .write_unspooled(&Envelope::new(me, &ctx.cli.project, body))
        .await?;
    println!(
        "red.dismissed {id}: the next tick drops the notice of {workflow} up to run {run}; a newer failure is told again"
    );
    Ok(())
}

/// Whether `found`, GitHub's answer for `run`, is a failed run the watch reads of `workflow`.
fn dismissable(found: &serde_json::Value, workflow: &str, branch: &str, run: u64) -> Result<()> {
    let word = |key: &str| found[key].as_str().unwrap_or_default();
    if word("workflowName") != workflow {
        bail!(
            "run {run} is of the workflow {:?}, not {workflow:?}",
            word("workflowName")
        );
    }
    // A side branch's run has a higher number than the red it would silence.
    if word("headBranch") != branch {
        bail!(
            "run {run} is of the branch {:?}: the watch reads {branch:?}",
            word("headBranch")
        );
    }
    // A cancelled run can hold a failed job, and a row of them is a workflow that does not start.
    if !red_main::failed(found) && word("conclusion") != "cancelled" {
        bail!("run {run} has not failed ({:?})", word("conclusion"));
    }
    if !matches!(word("event"), "push" | "schedule") {
        bail!(
            "run {run} was started by {:?}: the watch reads pushes and scheduled runs",
            word("event")
        );
    }
    Ok(())
}

/// The batch's rebuild of a PR left behind. A hub that does not answer is said and no more: what
/// has merged stays a merge that went through.
async fn rebuild(
    setup: &merge::stack::Setup<'_>,
    next: &[merge::stack::Candidate],
    say: &(dyn Fn(String) + Sync),
) {
    // The hub's own answer, never the local replica: a READY taken back or a STOP since must be
    // seen.
    match (setup.hub_now)().await {
        Some(state) => merge::stack::rebuild_next(setup, &state, next, say).await,
        None => say("nothing rebuilt: the hub did not answer".into()),
    }
}

/// The state a merge checks its caller's unread tells against. With none it is refused: a brake
/// told to the caller would go unseen.
pub(crate) async fn brake_state(ctx: &Ctx) -> Result<State> {
    ctx.state().await.context(
        "merge refused: no state of the fleet, so nothing shows whether you have unread tells; run it again when the hub answers",
    )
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
    let (repo, Some(pr)) = spawn::parse_pr_target(target)? else {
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
    crate::forge::require_pulls(&repo)?;
    // On a server of the settings a verdict binds to the head it has now: a head a force push
    // threw away is named by nothing else there.
    if crate::forge::remote_of(&repo).is_some() {
        let gh = crate::forge::program();
        let head = merge::live_head(&gh, &repo, pr)
            .await
            .map_err(anyhow::Error::msg)?;
        if !head.eq_ignore_ascii_case(sha) {
            bail!("{sha} is not the head of {repo}#pr{pr} now: it is {head}. Read that one");
        }
    }
    let me = ctx.pane_pinned_me().await?;
    ctx.write_unspooled(&Envelope::new(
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
    // Written unspooled (#871): the fold has it before the read below. The fold judges the
    // writer, so a verdict is only a verdict when the fold keeps
    // it — a refused one's comment is never posted, and a kept refused record names
    // its reason.
    let key = state::State::verdict_key(&repo, pr);
    let s = ctx.state().await.with_context(|| {
        format!("wrote the verdict but cannot confirm the fold keeps it: {key}; run it again")
    })?;
    let refusal_cfg = || {
        let config_repo = s
            .open_pr(&repo, pr)
            .and_then(|open| open.ready.as_ref())
            .and_then(|ready| ready.repo.as_deref())
            .unwrap_or(&repo);
        crate::fleet_config::config_for_repo_checkout(&ctx.cli.instance, config_repo)
            .ok()
            .flatten()
    };
    use crate::pr_lifecycle::VerdictState;
    let is_mine = |at: &str, by: &str, kept: event::Verdict| {
        by == me.id && kept == v && at.eq_ignore_ascii_case(sha)
    };
    let word = (v == event::Verdict::Changes).then_some(crate::pr_lifecycle::LateWord::Changes);
    let late = match after_the_end(&s, (&repo, pr), &me.id, sha, word) {
        Some(Err(why)) => bail!("the verdict does not count: {why}"),
        Some(Ok(said)) => Some(said),
        None => None,
    };
    match s.verdict_of(&repo, pr) {
        _ if late.is_some() => {}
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
            "the kept verdict for {key} is still CHANGES at {} by {by}; this one does not clear it",
            &at[..8.min(at.len())]
        ),
        Some(VerdictState::Refused { by, why, .. }) => {
            let cfg = refusal_cfg();
            let why = verdict_refusal_with_config(s.open_pr(&repo, pr), why, cfg.as_ref());
            bail!(
                "the kept verdict for {key} is a refused one by {by} ({why}); this one counts for nothing"
            )
        }
        Some(VerdictState::None) | None => {
            let d = event::ReviewVerdict {
                repo: repo.clone(),
                pr,
                sha: sha.clone(),
                verdict: v,
                at_head: None,
            };
            match s.verdict_refused(&me.id, &d, chrono::Utc::now()) {
                Some(why) => {
                    let why = verdict_refusal_with_config(
                        s.open_pr(&repo, pr),
                        &why,
                        refusal_cfg().as_ref(),
                    );
                    bail!("the verdict is refused: {why}")
                }
                // Nothing speaks against it: the state that was read is older than the event.
                None => bail!(
                    "the verdict is logged, and the state read back does not show it yet: run it again"
                ),
            }
        }
    }
    let gh = crate::forge::program();
    // The trail names only the agent's short name: the full id carries a hostname
    // this public repository must not get.
    let by = verdict_by(
        &me.id,
        s.open_pr(&repo, pr)
            .and_then(|o| crate::pr_lifecycle::carried_review(o, sha, &me.id)),
    );
    if let Some(said) = late {
        eprintln!("{said}");
    }
    merge::post_verdict(&gh, &repo, pr, v, sha, &by).await?;
    if v == event::Verdict::Ready && crate::forge::remote_of(&repo).is_some() {
        println!(
            "approved: `agent-fleet merge {} {sha}` merges it; where the branch wants a review on the server, a person merges it at {}",
            crate::forge::pr_name(&repo, pr),
            crate::forge::pr_url(&repo, pr)
        );
    }
    Ok(())
}

/// Who a verdict's comment says gave it and, when it rests on another agent's logged review,
/// whose (#1268).
fn verdict_by(writer: &str, review: Option<(&str, u64)>) -> String {
    let short = |id: &str| id.rsplit('/').next().unwrap_or(id).to_string();
    match review {
        Some((by, n)) => format!(
            "{}, on the review by {} ({n} finding{})",
            short(writer),
            short(by),
            if n == 1 { "" } else { "s" }
        ),
        None => short(writer),
    }
}

pub(crate) async fn name_reviewer(ctx: &Ctx) -> Result<()> {
    let Cmd::Reviewer { target, agent } = &ctx.cli.cmd else {
        unreachable!()
    };
    let (repo, Some(pr)) = spawn::parse_pr_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    crate::forge::require_pulls(&repo)?;
    let reviewer = ctx.role_agent(agent).await?;
    let me = ctx.pane_pinned_me().await?;
    write_naming(ctx, me, &repo, pr, reviewer).await
}

/// Names `reviewer`, whose spawn is asked for and not up, where nobody is named yet: until then
/// the host would start its own beside it (#2830). An earlier naming stays, as this spawn may
/// fail. The naming is written again once the agent is up, so a fault here is only said.
pub(crate) async fn name_the_starting(ctx: &Ctx, me: Actor, repo: &str, pr: u64, reviewer: &str) {
    let write = async {
        let s = ctx.state().await?;
        if (s.open_pr(repo, pr)).is_some_and(|o| o.named_reviewer.is_some()) {
            return Ok(());
        }
        let naming = Known::ReviewerNamed(event::ReviewerNamed {
            repo: repo.to_string(),
            pr,
            reviewer: reviewer.to_string(),
        });
        ctx.write_unspooled(&Envelope::new(me, &ctx.cli.project, naming))
            .await
            .map(|_| ())
    };
    let done: Result<()> = write.await;
    if let Err(e) = done {
        eprintln!(
            "warning: {repo}#{pr}: {reviewer} is named only once it is up, and the host may start its own reviewer before: {e:#}"
        );
    }
}

/// Write `me` naming `reviewer` and confirm that the fold keeps it.
pub(crate) async fn write_naming(
    ctx: &Ctx,
    me: Actor,
    repo: &str,
    pr: u64,
    reviewer: String,
) -> Result<()> {
    ctx.write_unspooled(&Envelope::new(
        me.clone(),
        &ctx.cli.project,
        Known::ReviewerNamed(event::ReviewerNamed {
            repo: repo.to_string(),
            pr,
            reviewer: reviewer.clone(),
        }),
    ))
    .await?;
    let s = ctx.state().await.with_context(|| {
        format!("wrote the naming but cannot confirm the fold keeps it: {repo}#{pr}")
    })?;
    if naming_counts(&s, repo, pr, &reviewer, &me.id) {
        eprintln!("{repo}#{pr}: {reviewer} reviews it, at this head and every later one");
        return Ok(());
    }
    bail!(
        "{repo}#{pr}: the naming does not count: {}",
        naming_refusal(&s, repo, pr, &reviewer, &me.id)
    )
}

/// Whether `by` naming `reviewer` stands now. An earlier naming of the same two stays kept after
/// the reviewer became the author or `by` lost its rank, so both are checked again (#1292).
fn naming_counts(s: &State, repo: &str, pr: u64, reviewer: &str, by: &str) -> bool {
    s.lead_or_root(by)
        && s.open_pr(repo, pr).is_some_and(|o| {
            o.named_reviewer
                .as_ref()
                .is_some_and(|n| n.reviewer == reviewer && n.by == by)
                && crate::pr_lifecycle::naming_refused(o, reviewer, by).is_none()
        })
}

/// Why the fold did not keep `by` naming `reviewer`, and what to do instead (#1268).
fn naming_refusal(s: &State, repo: &str, pr: u64, reviewer: &str, by: &str) -> String {
    let command = format!("`agent-fleet reviewer {repo}#{pr} {reviewer}`");
    if reviewer == by {
        return format!(
            "{by} cannot name itself the reviewer; another lead or the root runs {command}"
        );
    }
    if s.pr_ended(&State::verdict_key(repo, pr)) {
        return "the PR is merged or closed; a closed one takes a reviewer again after a new READY"
            .into();
    }
    let open = s.open_pr(repo, pr);
    if let Some(why) = open.and_then(|o| crate::pr_lifecycle::naming_refused(o, reviewer, by)) {
        return format!("{why}; name an agent that wrote none of it");
    }
    if !s.lead_or_root(by) {
        return format!("{by} is no lead or root; ask your lead or the root to run {command}");
    }
    match open.and_then(|o| o.named_reviewer.as_ref()) {
        Some(n) => format!(
            "a newer naming by {} stands: {}; run {command} again to replace it",
            n.by, n.reviewer
        ),
        None => format!("the hub's fold does not hold it yet; run {command} again"),
    }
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
    let (repo, Some(pr)) = spawn::parse_pr_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{sha:?} is not the head's full sha (40 hex digits)");
    }
    crate::forge::require_pulls(&repo)?;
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
    let word = crate::pr_lifecycle::LateWord::Review {
        findings: *findings,
    };
    match after_the_end(&s, (&repo, pr), &me.id, sha, Some(word)) {
        Some(Ok(said)) => {
            eprintln!("{said}");
            return Ok(());
        }
        Some(Err(why)) => bail!("the review does not count: {why}"),
        None => {}
    }
    let open = s.open_pr(&repo, pr);
    match review_post_outcome(open, &me.id, sha, *findings, || {
        let config_repo = open
            .and_then(|open| open.ready.as_ref())
            .and_then(|ready| ready.repo.as_deref())
            .unwrap_or(&repo);
        crate::fleet_config::config_for_repo_checkout(&ctx.cli.instance, config_repo)
            .ok()
            .flatten()
    }) {
        Ok(None) => {}
        Ok(Some(note)) => eprintln!("{repo}#{pr}: {note}"),
        Err(why) => bail!(
            "{repo}#{pr}: {why}{}",
            crate::pr_lifecycle::naming_hint(open, &repo, pr, sha, &me.id)
        ),
    }
    Ok(())
}

const HUB_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);

/// `merge::Ask::hub_now` of a merge or batch run here: the hub's own state, waited for while it
/// restarts, as it does when an update is installed beside the gate (#2374).
fn hub_now(
    client: Option<client::Client>,
) -> impl Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<State>> + Send>> + Send + Sync
{
    move || {
        let client = client.clone();
        Box::pin(async move {
            let client = client?;
            let say = |l: String| eprintln!("{l}");
            let read = || client.state();
            merge::stack::when_up(merge::stack::HUB_WAIT, HUB_PAUSE, &say, read)
                .await
                .ok()
        })
    }
}

/// The hub as a batch's runner reads and writes it.
struct BatchHub<'a>(&'a Ctx);

impl merge::stack::Hub for BatchHub<'_> {
    /// The hub's own state, never the replica's: waited for while it restarts.
    async fn state(&self) -> Result<State> {
        let client = self.0.client()?;
        let say = |l: String| eprintln!("{l}");
        let read = || client.state();
        merge::stack::when_up(merge::stack::HUB_WAIT, HUB_PAUSE, &say, read).await
    }

    async fn write(&self, re: Option<&str>, body: Known) -> Result<String> {
        let mut e = Envelope::new(self.0.me().await?, &self.0.cli.project, body);
        if let Some(re) = re {
            e = e.re(re);
        }
        self.0.write(e).await
    }
}

async fn merge_batch(ctx: &Ctx, repo: &str, only: &[u64], max: usize, dry_run: bool) -> Result<()> {
    if let Some(n) = (1..only.len()).find(|&i| only[..i].contains(&only[i])) {
        bail!("--only names #{} twice", only[n]);
    }
    let gh = crate::forge::program();
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let machine_cfg = merge::machine_config(machine.as_deref(), repo)?;
    if let Some(there) = machine_cfg.host.as_ref().filter(|h| **h != ctx.host_name()) {
        bail!("a batch runs on the merge host: run it on {there}");
    }
    // A checkout the host serves, never the current directory: the host that ends a dead batch
    // finds its lock there. Asked before any PR is looked at, so a dry run refuses as a run does.
    let mut served = crate::fleet_config::served(&ctx.paths.dir, machine.as_deref())?;
    let checkout = crate::retire::checkout_for(repo, served.remove(repo), None)?;
    let co = || Ok(checkout.clone());
    let caller = ctx.me().await?.id;
    let hub_now = hub_now(ctx.client().ok());
    let setup = merge::stack::Setup {
        gh: &gh,
        repo,
        caller: &caller,
        project: &ctx.cli.project,
        machine: &machine_cfg,
        ci: Default::default(),
        checkout: &co,
        hub_now: &hub_now,
        tick: std::time::Duration::from_secs(1),
        place: merge::Place::now(),
    };
    let say = |l: String| eprintln!("{l}");
    let state = brake_state(ctx).await?;
    let merge::stack::Gathered {
        members,
        next,
        after,
    } = merge::stack::gather(&setup, &state, only, max, &say).await?;
    let listed: Vec<String> = members
        .iter()
        .map(|m| format!("#{} {}", m.pr, m.sha))
        .collect();
    println!("batch of {}: {}", members.len(), listed.join(", "));
    if dry_run {
        return Ok(());
    }
    if after.is_none() && !next.is_empty() {
        rebuild(&setup, &next, &say).await;
    }
    match members.as_slice() {
        [] => Ok(()),
        // One approved PR is the plain merge, at the same cost.
        [one] => {
            merge_one(ctx, repo, one.pr, &one.sha, None, None).await?;
            if after == Some(one.pr) && !next.is_empty() {
                rebuild(&setup, &next, &say).await;
            }
            Ok(())
        }
        _ => {
            let ran = merge::stack::run(&setup, &BatchHub(ctx), &members, &say).await?;
            println!(
                "batch done: {} checks, merged {:?}, broke {:?}",
                ran.checks, ran.merged, ran.broke
            );
            for flake in &ran.flakes {
                println!("flake: the stack of {flake:?} was red once and green on the same tree");
            }
            if let Some(first) = after
                && ran.merged.contains(&first)
            {
                rebuild(&setup, &next, &say).await;
            }
            if !ran.broke.is_empty() {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}

pub(crate) async fn merge(ctx: &Ctx) -> Result<()> {
    let Cmd::Merge {
        target,
        sha,
        batch,
        max,
        only,
        dry_run,
        allow_pin_rewind,
        skip_review,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    if !*batch {
        batch_only(target, *max, only, *dry_run)?;
    }
    if *batch {
        let (repo, None) = spawn::parse_target(target)? else {
            bail!("--batch takes <owner/repo>, not one PR: {target}");
        };
        if let Some(server) = crate::forge::remote_of(&repo) {
            bail!(
                "no batch on {}: merge {repo}'s pull requests one at a time, {}",
                server.forge(),
                server.pulls_url()
            );
        }
        return merge_batch(ctx, &repo, only, max.unwrap_or(4), *dry_run).await;
    }
    let (repo, Some(pr)) = spawn::parse_pr_target(target)? else {
        bail!("not <owner/repo>#<pr>: {target}");
    };
    let sha = sha.as_deref().context("the approved head sha")?;
    let skip_review = skip_review.as_deref();
    merge_one(
        ctx,
        &repo,
        pr,
        sha,
        allow_pin_rewind.as_deref(),
        skip_review,
    )
    .await
}

/// Refuses a merge of one pull request that carries a flag of a batch: it would be read by nobody,
/// and the pull request merged (#2906). Here, not in clap's attributes, which drop it.
fn batch_only(target: &str, max: Option<usize>, only: &[u64], dry_run: bool) -> Result<()> {
    let (repo, pr) = target.split_once('#').unwrap_or((target, "<n>"));
    let pr = pr.strip_prefix("pr").unwrap_or(pr);
    let (flag, instead) = if dry_run {
        (
            "--dry-run",
            format!(
                "To look and merge nothing: agent-fleet merge {repo} --batch --only {pr} --dry-run"
            ),
        )
    } else if max.is_some() {
        (
            "--max",
            format!(
                "Run it again without --max, or take several: agent-fleet merge {repo} --batch"
            ),
        )
    } else if !only.is_empty() {
        (
            "--only",
            format!(
                "Run it again without --only, or name them: agent-fleet merge {repo} --batch --only {pr}"
            ),
        )
    } else {
        return Ok(());
    };
    bail!("{flag} goes with --batch only: nothing was started. {instead}");
}

async fn merge_one(
    ctx: &Ctx,
    repo: &str,
    pr: u64,
    sha: &str,
    allow_pin_rewind: Option<&str>,
    skip_review: Option<&str>,
) -> Result<()> {
    let repo = repo.to_string();
    let gh = crate::forge::program();
    let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
    let machine_cfg = merge::machine_config(machine.as_deref(), &repo)?;
    let cfg = match crate::forge::remote_of(&repo) {
        Some(server) => {
            merge::server::required(&repo, pr)?;
            let here = git_toplevel().ok().map(PathBuf::from);
            let co = merge::checkout(&repo, machine.as_deref(), here)?;
            merge::server::plan(&server, &repo, pr, &co, &machine_cfg).await?
        }
        None => merge::plan(&gh, &repo, pr, &machine_cfg).await?,
    };
    let host = ctx.host_name();
    if let Some(there) = cfg.host.filter(|h| *h != host) {
        let body = Known::MergeRequested(event::MergeRequested {
            repo: repo.clone(),
            pr,
            sha: sha.to_string(),
            host: there.clone(),
            allow_pin_rewind: allow_pin_rewind.map(str::to_string),
            skip_review: skip_review.map(str::to_string),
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
    let here = git_toplevel().ok().map(PathBuf::from);
    let co = || merge::checkout(&repo, machine.as_deref(), here.clone());
    let mut hub = brake_state(ctx).await?;
    let caller = ctx.me().await?.id;
    let hub_now = hub_now(ctx.client().ok());
    let place = merge::Place::now();
    let merged = loop {
        let ask = merge::Ask {
            gh: &gh,
            repo: &repo,
            pr,
            sha,
            allow_pin_rewind,
            skip_review,
            caller: Some(&caller),
            hub: Some(&hub),
            hub_now: Some(&hub_now),
            machine: &machine_cfg,
            checkout: &co,
            tick: merge::tick(),
            gh_limit: crate::forge::LIMIT,
            place: place.clone(),
        };
        let out = merge::run(&ask, &|l| eprintln!("{l}")).await;
        match out {
            Err(e) => match e.downcast::<merge::UpdateFirst>() {
                Ok(first) => {
                    eprintln!("{repo}#{pr}: {first}");
                    first.wait().await;
                }
                Err(e) => match e.downcast::<merge::StillRead>() {
                    Ok(read) if read.waits() => {
                        let tell = |l| eprintln!("{repo}#{pr}: {l}");
                        if let Some(fresh) = read.wait(&ask, &tell).await {
                            hub = fresh;
                        }
                    }
                    Ok(read) => break Err(read.into()),
                    Err(e) => break Err(e),
                },
            },
            out => break out,
        }
    };
    match merged {
        Ok(m) => {
            println!("{}", merge::merged_line(&repo, pr, &m));
            let seen = m.seen(&repo, pr);
            if let Some(done) = merge::terminal_done(&repo, pr, m, skip_review) {
                let body = Known::MergeDone(done);
                if let Err(e) = async {
                    ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                        .await
                }
                .await
                {
                    eprintln!("merged, but merge.done was not logged: {e:#}");
                }
                write_seen(ctx, seen).await;
            } else {
                eprintln!("{}", merge::queued_note(&repo, pr, sha));
            }
        }
        Err(e) => {
            // A closed PR's merge lifecycle is over: spend its kept verdict and
            // implementer binding, as a merge does.
            if let Some(gone) = e.downcast_ref::<merge::NotOpen>() {
                let body = Known::MergeDone(gone.done(&repo, sha));
                if let Err(e) = async {
                    ctx.write(Envelope::new(ctx.me().await?, &ctx.cli.project, body))
                        .await
                }
                .await
                {
                    eprintln!("merge.done was not logged: {e:#}");
                }
                write_seen(ctx, gone.seen(&repo)).await;
            }
            eprintln!("{e:#}");
            std::process::exit(1);
        }
    }
    Ok(())
}

/// The `pr.state` of a merge, one try: refused, the PR is merged all the same.
async fn write_seen(ctx: &Ctx, seen: Option<event::PrState>) {
    let Some(seen) = seen else { return };
    let write = async {
        let e = Envelope::new(ctx.me().await?, &ctx.cli.project, Known::PrState(seen));
        ctx.write(e).await
    };
    if let Err(e) = write.await {
        eprintln!("merged, but its title was not logged: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    /// #2374: an install restarts the hub while a gate runs, and the look right before the merge
    /// must not fail over that.
    #[tokio::test]
    async fn the_state_before_a_merge_is_waited_for_while_the_hub_restarts() {
        // The test keeps the port from the start: another could take one it let go of.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let client = crate::client::Client::new(
            &format!("http://{at}"),
            "t".into(),
            dir.path().join("spool.jsonl"),
        );
        let back = async {
            // Not up yet: who calls is hung up on, the first one and all for 300 ms.
            drop(listener.accept().await.unwrap());
            let up = tokio::time::Instant::now() + std::time::Duration::from_millis(300);
            while let Ok(call) = tokio::time::timeout_at(up, listener.accept()).await {
                drop(call.unwrap());
            }
            let state = || async { axum::Json(crate::state::State::default()) };
            let app = axum::Router::new().route("/state", axum::routing::get(state));
            axum::serve(listener, app).await.unwrap();
        };
        let now = super::hub_now(Some(client));
        tokio::select! {
            () = back => panic!("the hub ended"),
            got = now() => assert!(got.is_some()),
        }
    }

    use super::*;

    #[test]
    fn a_flag_of_a_batch_is_refused_by_the_command_itself() {
        for (max, only, dry_run, flag) in [
            (None, &[][..], true, "--dry-run"),
            (Some(4), &[], false, "--max"),
            (None, &[2], false, "--only"),
        ] {
            let said = batch_only("o/r#pr2", max, only, dry_run).unwrap_err();
            let said = said.to_string();
            assert!(
                said.starts_with(&format!("{flag} goes with --batch only")),
                "{said}"
            );
            assert!(said.contains("agent-fleet merge o/r --batch"), "{said}");
        }
        assert!(batch_only("o/r#2", None, &[], false).is_ok());
    }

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

    /// #1292: naming again an agent that has since become the author is no success, though the
    /// earlier naming is still kept.
    #[test]
    fn a_repeated_naming_of_the_new_author_does_not_count() {
        use crate::pr_lifecycle::{NamedReviewer, OpenPr, PrLifecycle};
        let (nm, lead) = ("agent:h/s/nm", "agent:h/s/lead");
        let mut s = State::default();
        s.apply(
            &Envelope::new(
                event::Actor {
                    kind: event::ActorKind::Agent,
                    id: lead.into(),
                },
                "p",
                Known::AgentRole(event::AgentRole {
                    agent: lead.into(),
                    level: Some(event::Level::DomainLead),
                    lead: None,
                    domain: None,
                }),
            )
            .into_event(),
        );
        let mut open = OpenPr {
            named_reviewer: Some(NamedReviewer {
                reviewer: nm.into(),
                by: lead.into(),
                at: chrono::Utc::now(),
            }),
            ..Default::default()
        };
        let key = State::verdict_key("o/r", 7);
        s.prs
            .insert(key.clone(), PrLifecycle::Open(Box::new(open.clone())));
        assert!(naming_counts(&s, "o/r", 7, nm, lead));
        assert!(!naming_counts(&s, "o/r", 7, nm, "agent:h/s/x"));
        open.implementer = Some(nm.into());
        s.prs.insert(key, PrLifecycle::Open(Box::new(open)));
        assert!(!naming_counts(&s, "o/r", 7, nm, lead));
        assert!(naming_refusal(&s, "o/r", 7, nm, lead).contains("is the PR's author"));
    }

    /// #1268: a naming that does not count says why and what to do instead.
    #[test]
    fn a_refused_naming_names_the_fix() {
        use crate::pr_lifecycle::{OpenPr, PrEnded, PrLifecycle};
        let (dv, nm, lead) = ("agent:h/s/dv", "agent:h/s/nm", "agent:h/s/lead");
        let mut s = State::default();
        s.prs.insert(
            State::verdict_key("o/r", 7),
            PrLifecycle::Open(Box::new(OpenPr {
                implementer: Some(dv.into()),
                ..Default::default()
            })),
        );
        let why = |s: &State, reviewer: &str, by: &str| naming_refusal(s, "o/r", 7, reviewer, by);
        let own = why(&s, lead, lead);
        assert!(own.contains("cannot name itself"), "{own}");
        assert!(own.contains("another lead or the root runs"), "{own}");
        let author = why(&s, dv, lead);
        assert!(
            author.contains("is the PR's author; name an agent"),
            "{author}"
        );
        let rank = why(&s, nm, dv);
        assert!(rank.contains("is no lead or root; ask your lead"), "{rank}");
        assert!(
            rank.contains("`agent-fleet reviewer o/r#7 agent:h/s/nm`"),
            "{rank}"
        );
        s.prs.insert(
            State::verdict_key("o/r", 7),
            PrLifecycle::Ended(PrEnded {
                sha: String::new(),
                commit: None,
                skip_review: None,
                recorded_reviews: Vec::new(),
                closed: true,
                at: chrono::Utc::now(),
                ready_by: None,
                lead: None,
                merged_by: None,
                late: Vec::new(),
            }),
        );
        let ended = why(&s, nm, lead);
        assert!(ended.contains("merged or closed"), "{ended}");
    }

    /// #1268: a verdict on another agent's review says whose, by short names only.
    #[test]
    fn a_verdicts_comment_names_the_review_it_rests_on() {
        assert_eq!(verdict_by("agent:h/s/lead", None), "lead");
        assert_eq!(
            verdict_by("agent:h/s/lead", Some(("agent:h/s/rv", 1))),
            "lead, on the review by rv (1 finding)"
        );
        assert_eq!(
            verdict_by("agent:h/s/lead", Some(("agent:h/s/rv", 0))),
            "lead, on the review by rv (0 findings)"
        );
    }

    /// #2823: an extra reader of a sha already reviewed is recorded, not refused; the PR's
    /// implementer and a lead who authored it are no extra readers.
    #[test]
    fn an_extra_readers_post_is_recorded_and_an_authors_is_refused() {
        use crate::pr_lifecycle::{OpenPr, ReviewPost, ReviewState};
        let sha = "01234567".repeat(5);
        let now = chrono::Utc::now();
        let (first, extra) = ("agent:h/s/rv-a", "agent:h/s/rv-b");
        let (author, lead) = ("agent:h/s/dv-7", "agent:h/s/lead");
        let post = |by: &str| ReviewPost {
            sha: sha.clone(),
            findings: 1,
            by: by.into(),
            at: now,
        };
        let open = OpenPr {
            review: ReviewState::Reviewed {
                sha: sha.clone(),
                findings: 0,
                by: first.into(),
                at: now,
            },
            implementer_predecessors: vec![author.into()],
            lead_authors: vec![lead.into()],
            review_posts: [extra, author, lead].map(post).into(),
            ..Default::default()
        };
        let said = |by: &str| review_post_outcome(Some(&open), by, &sha, 1, || None);
        let note = said(extra).unwrap().unwrap();
        assert!(note.starts_with("recorded;"), "{note}");
        for by in [author, lead] {
            let e = said(by).unwrap_err();
            assert!(e.contains("does not count"), "{by}: {e}");
        }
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
                told: None,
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
        let cfg = crate::fleet_config::FleetConfig::parse(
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

        let cfg = crate::fleet_config::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let open = OpenPr {
            ready: Some(Ready {
                told: None,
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
                told: None,
                sha,
                worker: "agent:h/s/dv-7".into(),
                profile: Some("devin".into()),
                repo: Some("o/r".into()),
                lead: None,
                at: chrono::Utc::now(),
            }),
            ..Default::default()
        };
        let cfg = crate::fleet_config::FleetConfig::parse(
            "session = \"s\"\nbrief = \"b.md\"\n[profiles.devin]\nkind = \"devin\"\n[[rules]]\nprofile = \"devin\"\n",
        )
        .unwrap();
        let why = "agent:h/s/rv-7 is no reviewer, lead or root for o/r#7 at 01234567: the lifecycle names no reviewer at this sha; the lead or the root may give the verdict";
        let explained = verdict_refusal_with_config(Some(&open), why, Some(&cfg));
        assert!(
            explained.contains("the lifecycle names none: no `review` profile is set for devin"),
            "{explained}"
        );
        let cfg = crate::fleet_config::FleetConfig::parse(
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
                told: None,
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
        let cfg = crate::fleet_config::FleetConfig::parse(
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
mod dismiss_tests {
    use super::dismissable;
    use serde_json::json;

    #[test]
    fn only_a_failed_run_of_that_workflow_from_a_push_or_a_schedule_is_dismissed() {
        let run = |workflow: &str, conclusion: &str, event: &str| json!({"workflowName": workflow, "conclusion": conclusion, "event": event, "headBranch": "main"});
        let mut side = run("ci", "failure", "push");
        side["headBranch"] = "topic".into();
        for event in ["push", "schedule"] {
            dismissable(&run("ci", "failure", event), "ci", "main", 3).unwrap();
            dismissable(&run("ci", "cancelled", event), "ci", "main", 3).unwrap();
        }
        for (found, says) in [
            (run("docs", "failure", "push"), "of the workflow \"docs\""),
            (run("ci", "success", "push"), "has not failed"),
            (run("ci", "", "push"), "has not failed"),
            (run("ci", "failure", "pull_request"), "started by"),
            (side, "of the branch \"topic\""),
        ] {
            let e = dismissable(&found, "ci", "main", 3)
                .unwrap_err()
                .to_string();
            assert!(e.contains(says), "{e}");
        }
    }
}
