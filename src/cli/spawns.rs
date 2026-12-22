//! Starting agents: `spawn` (an agent on an issue or a titled task), `unqueue` (take a queued
//! spawn out) and `handoff` (hand an agent's work to a new agent).

use crate::*;

/// The shells `agent`'s pane runs besides the agent (#743): read from herdr and the process
/// table, so only on the agent's own host from inside its herdr session. ponytail: herdr only;
/// an orca or tmux pane reads as unknown until the CLI asks the host's own mux.
async fn handoff_shells(state: &State, agent: &str, me: &str) -> Result<Vec<String>, String> {
    let a = state.agents.get(agent).ok_or("it is not up")?;
    if a.host != me {
        return Err(format!("it runs on {}, not here", a.host));
    }
    let pane = a.pane.as_deref().ok_or("its pane is unknown")?;
    let session = agent.split('/').nth(1).unwrap_or_default();
    let sock = std::env::var_os("HERDR_SOCKET_PATH")
        .map(mux::Mux::herdr)
        .ok_or("this is no herdr pane: HERDR_SOCKET_PATH is unset")?;
    // Without HERDR_SESSION the caller is in herdr's default session, as `kill` reads it (#762).
    let here = std::env::var("HERDR_SESSION").unwrap_or_else(|_| "default".into());
    if here != session {
        return Err(format!("it runs in herdr session {session}, not {here}"));
    }
    let info = host::herdr_call(&sock, "pane.process_info", json!({ "pane_id": pane }))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let shell = info["process_info"]["shell_pid"]
        .as_u64()
        .ok_or("herdr named no shell pid")?;
    Ok(spawn::background_shells(&scan::Procs::read(), shell as u32))
}

/// The tree `handoff --worktree`/`--fresh` asks for (#779); clap refuses both together.
fn handoff_tree_of(worktree: Option<&str>, fresh: bool) -> spawn::Tree {
    match (worktree, fresh) {
        (Some(p), _) => spawn::Tree::At(p.to_string()),
        (None, true) => spawn::Tree::Fresh,
        (None, false) => spawn::Tree::Recorded,
    }
}

/// Whether `state` shows `agent` as the owner of `task`.
fn holds(state: Option<&State>, task: &str, agent: &str) -> bool {
    state
        .and_then(|s| s.tasks.get(task))
        .is_some_and(|t| t.owner() == Some(agent))
}

/// Whether the waiting spawn CLI may still assign `task` for a host older than #376. A finished
/// task is not unowned work: assigning it would be an unintended reclaim.
fn spawn_fallback_may_assign(state: Option<&State>, task: &str) -> bool {
    state.is_some_and(|s| {
        s.tasks
            .get(task)
            .is_none_or(|t| !t.state().is_terminal() && t.owner().is_none())
    })
}

/// The `spawn.requested` of a spawn; `queued` is the entry it retries, its `re`.
fn spawn_request(
    me: Actor,
    project: &str,
    req: SpawnRequested,
    queued: Option<&str>,
) -> Envelope<Known> {
    let request = Envelope::new(me, project, Known::SpawnRequested(Box::new(req)));
    match queued {
        Some(q) => request.re(q),
        None => request,
    }
}

/// What `unqueue` says once its drop is written, by what the entry did.
fn unqueue_report(s: &State, id: &str, target: &str) -> Result<String> {
    match s.queued.get(id).map(|q| &q.phase) {
        Some(crate::queued::Phase::Left {
            outcome: Unqueued::Dropped,
            ..
        }) => Ok(format!("dropped queued spawn of {target}")),
        Some(crate::queued::Phase::Left { outcome, .. }) => {
            bail!("not dropped: {id} already left the queue: {outcome:?}")
        }
        _ => bail!("the drop of {id} is written but not confirmed yet: see `agent-fleet ps`"),
    }
}

pub(crate) async fn spawn(ctx: &Ctx) -> Result<()> {
    let Cmd::Spawn {
        target,
        title,
        scope,
        name,
        branch,
        in_place,
        brief: brief_file,
        profile,
        host,
        level,
        expect,
        set,
        dry_run,
        no_wait,
        mcp,
        no_queue,
        queued,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let (repo, issue_n) = spawn::parse_target(target)?;
    let issue = match (issue_n, title) {
        (Some(_), Some(_)) => bail!("--title is for a target with no issue"),
        (Some(n), None) => spawn::gh_issue(&repo, n).await?,
        (None, Some(t)) => spawn::Issue {
            repo: repo.clone(),
            title: t.clone(),
            labels: Vec::new(),
        },
        (None, None) => bail!("{repo} names no issue: say what the work is with --title"),
    };
    let (cfg, cfg_dir) = spawn::find_for(&ctx.cli.instance, &repo)?;
    // With no fleet state, caps and quotas are consulted as empty — say so.
    let (state, note) = ctx.snapshot_state().await.unwrap_or_else(|e| {
        (
            State::default(),
            Some(format!(
                "no fleet state ({e:#}); caps and quotas not consulted"
            )),
        )
    });
    if let Some(n) = note {
        eprintln!("agent-fleet: {n}");
    }
    let d = match spawn::decide(
        &cfg,
        &issue,
        &spawn::Overrides {
            profile: profile.as_deref(),
            host: host.as_deref(),
            level: *level,
        },
        &state,
        &ctx.host_name(),
    ) {
        Ok(d) => d,
        Err(e) if e.downcast_ref::<spawn::OverLimits>().is_some() && !*dry_run => {
            if *no_queue {
                eprintln!("agent-fleet: {e:#}");
                std::process::exit(queued::EXIT_OVER_LIMITS);
            }
            // Kept, not lost (#374): this host retries it until the limits allow.
            let me = ctx
                .me()
                .await
                .map_err(|m| anyhow::anyhow!("{e:#}; not queued: {m:#}"))?;
            let target_ref = match issue_n {
                Some(n) => format!("{repo}#{n}"),
                None => repo.clone(),
            };
            let args = queued::kept_args(
                std::env::args().skip(1),
                &ctx.cli.instance,
                &ctx.cli.project,
            );
            match queued::admit(
                &state,
                &ctx.host_name(),
                &target_ref,
                &args,
                issue_n.is_some(),
                Utc::now(),
            ) {
                Err(why) => bail!("{e:#}; not queued: {why}"),
                Ok(Some(id)) => {
                    println!(
                        "already queued {target_ref} ({id}): {e:#}; `agent-fleet unqueue {id}` drops it"
                    );
                    return Ok(());
                }
                Ok(None) => {}
            }
            let dir = std::env::current_dir()?.display().to_string();
            let reason = format!("{e:#}");
            let body = Known::SpawnQueued(SpawnQueued {
                target: target_ref.clone(),
                args,
                host: ctx.host_name(),
                dir,
                reason: reason.clone(),
            });
            let id = ctx
                .write(Envelope::new(me, spawn::task_project(&repo), body))
                .await?;
            let place = ctx
                .client()?
                .state()
                .await
                .ok()
                .and_then(|s| queued::place(&s, &id))
                .map_or_else(String::new, |p| format!(", place {p}"));
            println!(
                "queued {target_ref} ({id}{place}): {reason}; {} retries it for up to 2 h (`agent-fleet unqueue {id}` drops it)",
                ctx.host_name()
            );
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    let prof = &cfg.profiles[&d.profile];
    if !mcp.is_empty() && prof.kind != "claude" {
        bail!(
            "--mcp: profile {:?} runs {}; only a claude agent keeps MCP servers by name",
            d.profile,
            prof.kind
        );
    }
    // A lead writes no code — it reads, routes and merges — so it runs in the host's
    // own checkout of the repo: --in-place asks for that outright, and --branch (which
    // conflicts with it) is a lead's opt-out back to a worktree.
    let in_place_flag = *in_place;
    let in_place = spawn::in_place(in_place_flag, branch, d.level);
    let name = name.clone().unwrap_or_else(|| match issue_n {
        Some(n) => format!("{}{n}", prof.prefix),
        // herdr caps an agent name at 32 characters.
        None => format!(
            "{}{}",
            prof.prefix,
            spawn::title_slug(&issue.title, 32usize.saturating_sub(prof.prefix.len()))
        ),
    });
    if let Some(why) = spawn::name_problem(&name) {
        bail!("{why}");
    }
    let handmade_review = spawn::handmade_review_note(&cfg, &name, &issue.title, &d.profile);
    let branch_given = branch.is_some();
    let branch = branch.clone().unwrap_or_else(|| name.clone());
    let agent = format!("agent:{}/{}/{name}", d.host, cfg.session);
    if state.agents.contains_key(&agent) {
        bail!("{agent} is already up");
    }
    let now = Utc::now();
    if state
        .spawns
        .values()
        .any(|s| s.request.agent == agent && state.spawn_pending(s, now))
    {
        bail!("a spawn for {agent} is already pending");
    }
    let me = ctx.me().await;
    let lead = match &me {
        Ok(a) => a.id.clone(),
        Err(_) if *dry_run => "?".into(),
        Err(e) => return Err(anyhow::anyhow!("{e:#}")),
    };
    let task = match issue_n {
        Some(n) => spawn::task_id(&repo, n),
        None => spawn::title_task_id(&repo, &name),
    };
    let target_ref = match issue_n {
        Some(n) => format!("{repo}#{n}"),
        None => repo.clone(),
    };
    let mut vals = cfg.vars.clone();
    for (k, v) in set {
        vals.insert(k.clone(), v.clone());
    }
    for (k, v) in [
        ("NAME", name.as_str()),
        ("KIND", d.profile.as_str()),
        ("PROGRAM", prof.kind.as_str()),
        ("SLUG", repo.as_str()),
        ("ISSUE", &issue_n.map_or(String::new(), |n| n.to_string())),
        ("REF", target_ref.as_str()),
        ("TASK", task.as_str()),
        ("TITLE", issue.title.as_str()),
        ("BRANCH", branch.as_str()),
        ("SCOPE", scope.as_deref().unwrap_or("")),
        ("HOST", d.host.as_str()),
        ("LEVEL", &d.level.to_string()),
        ("LEAD", &spawn::lead_name(&state, &lead)),
        ("HANDOFF", ""),
    ] {
        vals.insert(k.into(), v.to_string());
    }
    let src = std::fs::read_to_string(cfg_dir.join(&cfg.brief))
        .with_context(|| format!("read {}", cfg_dir.join(&cfg.brief).display()))?;
    let brief = spawn::render(spawn::brief_body(&src), &vals)?;
    let machine = spawn::machine_dir(&ctx.cli.instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let brief = match brief_file {
        Some(f) => {
            std::fs::read_to_string(f).with_context(|| format!("read brief {}", f.display()))?
        }
        None => setup::brief_for(d.level, brief, &machine)?,
    };
    if brief.trim().is_empty() {
        bail!("the brief is empty");
    }
    if *dry_run {
        println!("spawn {target_ref} \"{}\"", issue.title);
        println!("rule      {}", d.why);
        println!("config    {}", cfg_dir.join("fleet.toml").display());
        println!("profile   {} (kind {})", d.profile, prof.kind);
        println!("host      {}", d.host);
        println!("session   {}", cfg.session);
        println!("name      {name}");
        let place = if in_place_flag {
            "the host's own checkout (--in-place)".to_string()
        } else if in_place {
            format!("the host's own checkout (a {} writes no code)", d.level)
        } else if branch_given {
            format!("a worktree on {branch} (--branch)")
        } else {
            format!("a worktree on {branch}")
        };
        println!("place     {place}");
        println!("level     {}", d.level);
        println!("lead      {lead}");
        println!("task      {task}");
        if let Some(note) = &handmade_review {
            println!("review    {note}");
        }
        println!("--- brief ---");
        print!("{brief}");
        return Ok(());
    }
    let events = match expect {
        Some(_) => Vec::new(),
        None => ctx.events().await?,
    };
    let expect = slow::resolve(
        &events,
        Utc::now(),
        &d.profile,
        expect.map(|s| s as u64),
        &cfg.slow,
    );
    println!(
        "spawn {target_ref} → {} ({}) on {} as {name} · {}",
        d.profile, prof.kind, d.host, d.why
    );
    let me = me.map_err(|e| anyhow::anyhow!("{e:#}"))?;
    // A queue retry that runs twice (its claim went stale with the hub unreachable)
    // repeats the task writes below; only the first request counts.
    if !state.tasks.contains_key(&task) {
        let created = Envelope::new(
            me.clone(),
            spawn::task_project(&repo),
            Known::TaskCreated(TaskCreated {
                title: issue.title.clone(),
                url: issue_n.map(|n| format!("https://github.com/{repo}/issues/{n}")),
            }),
        );
        ctx.client()?.write_exclusive(&created.task(&task)).await?;
    }
    // What the waiting CLI may still need to assign with (a host older than #376).
    let assign = Envelope::new(
        me.clone(),
        spawn::task_project(&repo),
        Known::TaskAssigned(TaskAssigned {
            expect: Some(expect),
            agent: agent.clone(),
            lead: Some(lead.clone()),
        }),
    )
    .task(&task);
    let agent_id = agent.clone();
    let req = SpawnRequested {
        name,
        agent,
        host: d.host.clone(),
        session: cfg.session.clone(),
        repo: repo.clone(),
        issue: issue_n,
        branch,
        profile: d.profile.clone(),
        brief,
        level: Some(d.level),
        lead: Some(lead),
        worktree: None,
        replaces: None,
        handoff: None,
        in_place,
        expect: Some(expect),
        mcp: mcp.clone(),
        why: d.why.clone(),
    };
    let request = spawn_request(me, &ctx.cli.project, req, queued.as_deref());
    let id = ctx.write(request).await?;
    if let Some(note) = &handmade_review {
        eprintln!("warning: {note}");
    }
    // The host assigns the task on an ok `spawn.result`, issue or not (#376).
    if !no_wait {
        spawn::wait_result(&ctx.client()?, &id).await?;
        // The host only logs a failed assignment: say it here, where someone reads it.
        // An unowned open task is assigned here, for a host older than #376; a 409 then
        // means the host did it after all.
        let state = match ctx.client()?.state().await {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!(
                    "warning: {task} is not confirmed assigned to {agent_id}: the hub's state could not be read: {e:#}"
                );
                None
            }
        };
        let owner = state.as_ref().and_then(|s| {
            s.tasks
                .get(&task)
                .and_then(|t| t.owner().map(str::to_string))
        });
        let may_assign = spawn_fallback_may_assign(state.as_ref(), &task);
        match owner.as_deref() {
            Some(o) if o == agent_id => {}
            None if may_assign => match ctx.client()?.write_exclusive(&assign).await {
                Ok(_) => println!("task.assigned {task}"),
                // A 409 is the host's own assignment landing first, a one-PR refusal, or a race
                // with a finish: the hub's reason says which.
                Err(e)
                    if e.downcast_ref::<client::Refused>()
                        .is_some_and(|r| r.status == reqwest::StatusCode::CONFLICT) =>
                {
                    // The host's own assignment landing first is not a refusal (#1030).
                    let fresh = ctx.client()?.state().await.ok();
                    if !holds(fresh.as_ref(), &task, &agent_id) {
                        eprintln!(
                            "warning: {task} is not assigned to {agent_id}: the hub refused (409): {e:#}"
                        )
                    }
                }
                Err(e) => eprintln!("warning: {task} is not assigned to {agent_id}: {e:#}"),
            },
            // A failed state read already warned above.
            None if state.is_none() => {}
            None => eprintln!(
                "warning: {task} is not assigned to {agent_id}: the hub did not prove it open and unowned"
            ),
            Some(o) => eprintln!(
                "warning: {task} is not assigned to {agent_id}: {o} holds it; the host's log says why"
            ),
        }
    }
    Ok(())
}

pub(crate) async fn unqueue(ctx: &Ctx) -> Result<()> {
    let Cmd::Unqueue { id } = &ctx.cli.cmd else {
        unreachable!()
    };
    let state = ctx.state().await?;
    let Some(q) = state.queued.get(id) else {
        bail!("no queued spawn {id} (`agent-fleet ps` lists them)");
    };
    let me = ctx.me().await?;
    if me.id != q.by {
        bail!("{id} was queued by {}; only it can drop it", q.by);
    }
    if let crate::queued::Phase::Left { outcome, .. } = &q.phase {
        bail!("{id} already left the queue: {outcome:?}");
    }
    let body = Known::SpawnUnqueued(SpawnUnqueued {
        outcome: Unqueued::Dropped,
        detail: format!("dropped by {}", me.id),
    });
    let project = q.project.clone();
    let target = q.request.target.clone();
    ctx.write(Envelope::new(me, project, body).re(id)).await?;
    // The write is not the drop: a start may have folded first, or it may be spooled.
    let after = ctx.state().await?;
    println!("{}", unqueue_report(&after, id, &target)?);
    Ok(())
}

pub(crate) async fn handoff(ctx: &Ctx) -> Result<()> {
    let Cmd::Handoff {
        agent,
        to,
        note,
        set,
        worktree,
        fresh,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let state = ctx.state().await?;
    let Some((_, sp)) =
        spawn::find_spawn_entry(&state, agent).map(|(id, sp)| (id.clone(), sp.clone()))
    else {
        bail!("{agent} has no spawn record; it was not spawned by the fleet");
    };
    if !crate::handoff::may_request(&sp.handoff, crate::handoff::Why::Manual) {
        bail!(
            "{} cannot be handed off now ({:?})",
            sp.request.name,
            sp.handoff
        );
    }
    let (mut cfg, cfg_dir) = spawn::find_for(&ctx.cli.instance, &sp.request.repo)?;
    cfg.vars.extend(set.iter().cloned());
    let to = match to {
        Some(t) => t.clone(),
        None => cfg
            .profiles
            .get(&sp.request.profile)
            .and_then(|p| p.fallback.clone())
            .with_context(|| {
                format!(
                    "profile {:?} has no fallback; pass --to",
                    sp.request.profile
                )
            })?,
    };
    // #743: what closing the old pane stops or leaves, said before the request goes.
    let mut note = note.clone().unwrap_or_default();
    let mut warnings = Vec::new();
    let subs = spawn::live_sub_agents(&state, &sp.request.agent);
    if !subs.is_empty() {
        warnings.push(format!(
            "{} leads {}: once the handoff lands and its work has moved, they report to its replacement; if the old agent stays up, its host tells the lead which still do not",
            sp.request.name,
            subs.join(", ")
        ));
    }
    match handoff_shells(&state, &sp.request.agent, &ctx.host_name()).await {
        Ok(shells) if shells.is_empty() => warnings.push(format!(
            "{}: no shells found under its {} in the pane",
            sp.request.name,
            state
                .agents
                .get(&sp.request.agent)
                .and_then(|a| a.kind.as_deref())
                .unwrap_or("program")
        )),
        Ok(shells) => {
            warnings.push(format!(
                "closing {}'s pane stops its shells:\n  {}",
                sp.request.name,
                shells.join("\n  ")
            ));
            let line = format!(
                "Its pane ran these shells, stopped when it closed; restart what the work still needs: {}",
                shells.join("; ")
            );
            note = if note.is_empty() {
                line
            } else {
                format!("{note}\n\n{line}")
            };
        }
        Err(why) => warnings.push(format!(
            "{}'s background shells are unknown ({why}); closing its pane stops them",
            sp.request.name
        )),
    }
    let title = spawn::task_title(&state, &sp).await;
    let mut req = spawn::handoff_request(
        &state,
        &cfg,
        &cfg_dir,
        &sp,
        &to,
        &note,
        &title,
        spawn::machine_dir(&ctx.cli.instance).as_deref(),
    )?;
    spawn::canonicalize_worktree_at_writer(&mut req, &ctx.host_name());
    let tree = handoff_tree_of(worktree.as_deref(), *fresh);
    // On the agent's host the disk answers for its tree; elsewhere the host's scan does.
    let local = req.host == ctx.host_name();
    spawn::handoff_tree(&state, &sp, &mut req, &tree, local)?;
    if state.agents.contains_key(&req.agent) {
        bail!("{} is already up", req.agent);
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    let id = ctx
        .write(Envelope::new(
            ctx.me().await?,
            &sp.project,
            Known::SpawnRequested(Box::new(req)),
        ))
        .await?;
    spawn::wait_result(&ctx.client()?, &id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_request_names_its_queue_entry_and_unqueue_says_what_happened() {
        let req: SpawnRequested = serde_json::from_value(serde_json::json!({
            "name": "a", "agent": "agent:h/s/a", "host": "h", "session": "s", "repo": "o/r",
            "branch": "a", "profile": "p", "brief": "", "why": ""
        }))
        .unwrap();
        let me = Actor {
            kind: crate::event::ActorKind::Agent,
            id: "agent:h/s/lead".into(),
        };
        let linked = spawn_request(me.clone(), "p", req.clone(), Some("Q1"));
        assert_eq!(linked.into_event().re.as_deref(), Some("Q1"));
        assert_eq!(spawn_request(me, "p", req, None).into_event().re, None);

        let mut s = State::default();
        let with = |outcome| crate::queued::Queued {
            request: serde_json::from_value(serde_json::json!({
                "target": "o/r#1", "args": [], "host": "h", "dir": "/w", "reason": "load"
            }))
            .unwrap(),
            by: "agent:h/s/lead".into(),
            project: "p".into(),
            since: chrono::Utc::now(),
            phase: crate::queued::Phase::Left {
                outcome,
                spawn: None,
                detail: String::new(),
                told: true,
                at: chrono::Utc::now(),
            },
            tell_sent: false,
        };
        s.queued.insert("d".into(), with(Unqueued::Dropped));
        s.queued.insert("s".into(), with(Unqueued::Started));
        assert!(
            unqueue_report(&s, "d", "o/r#1")
                .unwrap()
                .starts_with("dropped")
        );
        assert!(unqueue_report(&s, "s", "o/r#1").is_err());
        assert!(unqueue_report(&s, "gone", "o/r#1").is_err());
    }

    /// #779: `handoff`'s tree flags, and clap refuses both at once.
    #[test]
    fn handoff_worktree_and_fresh_pick_the_tree() {
        let f = |a: &[&str]| match Cli::try_parse_from(a).unwrap().cmd {
            Cmd::Handoff {
                worktree, fresh, ..
            } => handoff_tree_of(worktree.as_deref(), fresh),
            _ => panic!("not handoff"),
        };
        assert_eq!(f(&["agent-fleet", "handoff", "a"]), spawn::Tree::Recorded);
        assert_eq!(
            f(&["agent-fleet", "handoff", "a", "--fresh"]),
            spawn::Tree::Fresh
        );
        assert_eq!(
            f(&["agent-fleet", "handoff", "a", "--worktree", "/w/t"]),
            spawn::Tree::At("/w/t".into())
        );
        assert!(
            Cli::try_parse_from(["agent-fleet", "handoff", "a", "--fresh", "--worktree", "/w"])
                .is_err()
        );
    }

    #[test]
    fn holds_is_true_only_for_the_owner() {
        let mut s = State::default();
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Working,
                Some("agent:h/s/a".into()),
                Utc::now(),
            ),
        );
        assert!(holds(Some(&s), "task:p/1", "agent:h/s/a"));
        assert!(!holds(Some(&s), "task:p/1", "agent:h/s/b"));
        assert!(!holds(Some(&s), "task:p/2", "agent:h/s/a"));
        assert!(!holds(None, "task:p/1", "agent:h/s/a"));
    }

    #[test]
    fn a_finished_task_is_not_open_for_the_spawn_assignment_fallback() {
        let t0 = Utc::now();
        let mut s = State::default();
        s.tasks.insert(
            "task:p/1".into(),
            crate::state::task_for_test(
                "p",
                "t",
                TaskState::Completed,
                Some("agent:h/s/a".into()),
                t0,
            ),
        );
        s.tasks.insert(
            "task:p/2".into(),
            crate::state::task_for_test("p", "t", TaskState::Working, None, t0),
        );
        assert!(!spawn_fallback_may_assign(Some(&s), "task:p/1"));
        assert!(spawn_fallback_may_assign(Some(&s), "task:p/2"));
        assert!(spawn_fallback_may_assign(Some(&s), "task:p/never-created"));
        assert!(
            !spawn_fallback_may_assign(None, "task:p/1"),
            "an unreadable hub state is not proof the task is open"
        );
    }
}
