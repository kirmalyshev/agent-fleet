//! `agent-fleet kill`: stop processes by pid, only where the fleet can prove it may.

use crate::*;

pub(crate) async fn run(ctx: &Ctx, now: DateTime<Utc>) -> Result<()> {
    let Cmd::Kill { pids, grace } = &ctx.cli.cmd else {
        unreachable!()
    };
    // Pin each pid's process attempt before any check reads the process table: every
    // judgement below reads a later table, so a pid reused after this read fails the
    // same-attempt check before TERM instead of being judged as the process it replaced.
    let pinned = scan::Procs::read();
    let mut t = kill::table()?;
    // The registered instances, under the platform base: it ignores
    // AGENT_FLEET_HOME but on Linux follows the caller's XDG_DATA_HOME, so absence
    // from this list is no proof of anything — only the location evidence is.
    let registered = Paths::instance_dirs();
    let me = std::process::id();
    let host = ctx.host_name();
    let state = ctx
        .state_to_show()
        .await
        .inspect_err(|e| eprintln!("agent-fleet kill: no state, so no orphan or hung proof: {e:#}"))
        .ok();
    let orphans = state
        .as_ref()
        .map_or_else(Default::default, |s| doctor::killable(s, now, &host));
    // The scan is minutes old: the pid must still be the process the proof recorded (its
    // start time, every platform), and a cwd-backed proof's directory must still contain it.
    let live = scan::Procs::read();
    // Both signals bind the attempt `pinned` read, never whatever later reuses its pid:
    // the checks and the hung confirmation can take seconds.
    let first_started: std::collections::HashMap<u32, Option<chrono::DateTime<Utc>>> = pids
        .iter()
        .map(|&pid| (pid, pinned.0.get(&pid).and_then(|p| p.started)))
        .collect();
    // The whole-table read's cwds first; the per-pid `lsof` is only the fallback.
    let cwd_of_live = |pid: u32| {
        live.0
            .get(&pid)
            .and_then(|p| p.cwd.clone())
            .or_else(|| scan::cwd_of(pid))
    };
    // The proof roots a descendant may sit under: the log is a claim (#547), the live table is
    // the check that the process is still part of an orphan tree.
    let proof_roots: std::collections::HashSet<u32> = orphans.keys().copied().collect();
    let still_orphaned = |pid: u32| {
        let started = live.0.get(&pid).and_then(|p| p.started);
        orphans.get(&pid).is_some_and(|proof| {
            let keep_covered = state
                .as_ref()
                .is_some_and(|s| crate::scan::keep_covers(s, &live, &host, pid, now));
            let cwd = cwd_of_live(pid).map(|c| c.trim_end_matches(" (deleted)").to_string());
            let here = doctor::proof_cwd_matches(proof, cwd.as_deref());
            let permitted = state
                .as_ref()
                .is_none_or(|s| doctor::legacy_proof_permits(s, &host, pid, started, now));
            !keep_covered
                && permitted
                && doctor::proof_attempt(proof, started)
                && here
                && scan::in_live_orphan_tree(&live, &proof_roots, pid)
        })
    };
    // A hung report is only a claim: any process that can read the host's token file can
    // post one. It counts when kill's own sample of the live process agrees with it, the
    // process that hung (not a later one with its pid) and idle by the watch's rules.
    // pid → why the sample disagrees, `None` when it agrees.
    let hung = state
        .as_ref()
        .map_or_else(Default::default, |s| doctor::hung_pids(s, &host, now));
    let claimed: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|p| hung.contains_key(p))
        .collect();
    let checked: std::collections::HashMap<u32, Option<String>> = if claimed.is_empty() {
        Default::default()
    } else {
        let waiting = state
            .iter()
            .flat_map(|s| s.resources.values())
            .filter(|r| r.host == host)
            .flat_map(|r| {
                r.waiting
                    .iter()
                    .map(|w| (w.pid, (r.resource.clone(), w.since)))
            })
            .collect();
        // The `ios` preset as the host reads it, from this machine's connected repos.
        let machine = crate::fleet_config::machine_dir(&ctx.cli.instance);
        let ios = machine.as_deref().is_some_and(|m| {
            crate::fleet_config::registered(m)
                .is_ok_and(|r| crate::fleet_config::ios_on(&r, Some(m)))
        });
        let sample = watch::Sample::take(&claimed, waiting, ios).await;
        claimed
            .iter()
            .map(|&p| {
                let why = sample.contradicts(p, hung[&p], kill::command_of(&t, p));
                (p, why)
            })
            .collect()
    };
    // The caller's worktree is the one the fleet assigned at spawn (`spawn.result`), or, for
    // a hand-started agent, where its host first saw it; never its pane's live cwd, which
    // follows a `cd`; and never a main checkout. No record fails closed.
    let (mut homes, led) = match (&state, ctx.me().await) {
        (Some(s), Ok(a)) => {
            let here: Vec<_> = s
                .worktrees
                .values()
                .filter(|w| w.state.host == host)
                .collect();
            let trees: Vec<_> = here
                .iter()
                .map(|w| (w.state.path.clone(), w.state.repo.clone()))
                .collect();
            let assigned: Vec<_> = s
                .assigned_worktree_details(&host)
                .into_iter()
                // A borrowing reviewer's own processes are its marked ones; the tree stays its author's (#582).
                .filter(|a| !a.borrowed)
                .map(|a| (a.agent, a.worktree, a.in_place))
                .collect();
            // Held trees and process cwds are resolved paths: the trees, mains and
            // assigned cwds go in resolved too, or a symlinked stored path would
            // never meet the cwd that spells the same place as the OS reports it.
            let mut h = kill::homes_real(&a.id, &assigned, &trees);
            h.level = s.roles.get(&a.id).map(|r| r.level);
            // The caller's env-marked and `run --detach`-recorded processes (#224)
            // and everything under them — leftovers of a tree it killed too (#143):
            // attribution walks the ancestors, so a marked root owns its whole
            // subtree. Signalling stays narrow (#449): only a fleet-issued mark
            // makes a kill of the agent's own — a pane mark alone never signals a
            // daemon or a login shell's. kill's `t` has no pgid or start times;
            // the scan's table does.
            {
                let sp = scan::Procs::read();
                let attrib = scan::Attrib::of(s, &host, &sp, Vec::new(), scan::env_mark);
                // Whose each is by its marks, by the name that agent has now (#3083).
                h.claims = pids
                    .iter()
                    .map(|&p| (p, kill::Claim::of(s, &a.id, attrib.whose(&sp, p))))
                    .collect();
                h.marked = scan::attributed(&sp, &attrib, &a.id, &std::collections::HashSet::new())
                    .into_iter()
                    .map(|l| l.pid)
                    .collect();
                // A named pid whose own environment carries the caller's job mark is
                // its job, also once it left the recorded group (a server that set
                // its own process group).
                h.marked.extend(
                    pids.iter()
                        .copied()
                        .filter(|&p| scan::own_job(&sp, p, &a.id, scan::env_mark)),
                );
                // A leftover of a tree the caller itself killed, by the record the kill wrote
                // (#143): the same process attempt, whatever its cwd or environment.
                h.marked.extend(pids.iter().copied().filter(|&p| {
                    let started = sp.0.get(&p).and_then(|x| x.started);
                    kill::killed_by(&s.killed, &host, &a.id, p, started)
                }));
                // Started from the caller's own pane, after its agent (#1241): a server it
                // backgrounded from its scratch folder, a test it ran in a clone elsewhere.
                // The daemon and login-session refusals still come first in `judge_in`.
                if let Some(agent) = kill::agent_of(&t, me) {
                    let started = |p: u32| sp.0.get(&p).and_then(|x| x.started);
                    h.marked.extend(
                        pids.iter()
                            .copied()
                            .filter(|&p| kill::from_own_pane(p, agent, &scan::env_mark, &started)),
                    );
                }
                // One that hides its environment (`PR_SET_DUMPABLE=0`) is its job by
                // the session it started in (#470). No login-shell list: none is.
                if let Ok(logins) = kill::login_shells() {
                    h.marked.extend(pids.iter().copied().filter(|&p| {
                        scan::own_session_job(&sp, p, &a.id, &host, &s.job_sessions, &logins)
                    }));
                }
            }
            // A tree the caller holds here by record, marker or name: its job started
            // over ssh has sshd for an ancestor, yet it is the caller's (#325).
            let linked: Vec<String> = here
                .iter()
                .filter(|w| w.state.path != w.state.repo)
                .map(|w| scan::real(&w.state.path))
                .collect();
            let recorded = |t: &str| {
                s.spawns
                    .values()
                    .filter(|sp| sp.request.host == host)
                    .filter(|sp| {
                        sp.result().is_some_and(|r| {
                            r.ok && r.worktree.as_deref().is_some_and(|w| scan::real(w) == t)
                        })
                    })
                    .max_by_key(|sp| sp.since)
                    .map(|sp| sp.request.agent.clone())
                    .or_else(|| scan::marked_agent(t))
            };
            let root = scan::herdr_worktrees().map(|r| scan::real(&r.to_string_lossy()));
            let live: Vec<&str> = s.agents.keys().map(String::as_str).collect();
            h.held = kill::held_trees(&a.id, &linked, &recorded, root.as_deref(), &live);
            // A gate tree its agent's job over ssh left here, named for it (#362).
            let named = |t: &str| {
                std::path::Path::new(t)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|d| cache::tree_owner(s, d))
            };
            let leads =
                |x: &str| s.roles.get(x).and_then(|r| r.lead.as_deref()) == Some(a.id.as_str());
            for t in kill::named_trees(&a.id, &linked, &recorded, &named, &leads) {
                if !h.held.contains(&t) {
                    h.held.push(t);
                }
            }
            // The caller's own fleet scratch is as much its ground as a tree (#1440).
            if let Some(base) = tmpdir::base() {
                h.held.extend(own_scratch(s, &host, &a.id, &base));
            }
            // No list of logins: no held ground at all, rather than a person's shell.
            match kill::login_shells() {
                Ok(l) => h.sessions = l,
                Err(e) => {
                    eprintln!("agent-fleet kill: no login-shell list, so no held trees: {e:#}");
                    h.held.clear();
                }
            }
            // The caller and the agents it leads: their fleet scratch is a test daemon's
            // throwaway ground too (#891), a retired one's included.
            let led: Vec<String> = s
                .roles
                .iter()
                .filter(|(_, r)| r.lead.as_deref() == Some(a.id.as_str()))
                .map(|(x, _)| x.clone())
                .chain([a.id.clone()])
                .collect();
            (h, led)
        }
        _ => Default::default(),
    };
    // A keep may be newer than the report, so it is read here, against the live table. Its
    // owner keeps every way to stop its process that it had; anyone else loses the hung one.
    let caller = ctx.me().await.ok().map(|a| a.id);
    let kept_by_another = |pid: u32| {
        state
            .as_ref()
            .and_then(|s| keep_of_another(s, &live, &host, pid, now, caller.as_deref()))
    };
    let hung_ok =
        |pid: u32| matches!(checked.get(&pid), Some(None)) && kept_by_another(pid).is_none();
    // A test stand-in proven the caller's own is no agent (`standin`, #1801). The tree it is
    // in is the caller's, and each signal to one of its processes reads the proof again.
    let base = tmpdir::base();
    let owner = state
        .as_ref()
        .zip(caller.as_deref())
        .map(|(s, a)| standin::Owner::of(s, &host, a, base.as_deref()));
    // A real agent program on a trial server of the caller's own is proven here alone (#2571).
    let owner = match kill::agent_of(&t, me) {
        Some(agent) => owner.map(|o| {
            o.trial(standin::Trial {
                caller: agent,
                data: ctx.paths.dir.clone(),
                session_of: transcripts::session_held,
            })
        }),
        None => owner,
    };
    let agent_named: std::collections::HashSet<u32> = t
        .keys()
        .copied()
        .filter(|&p| kill::is_agent_program(&t, p))
        .collect();
    let named = |p: u32| agent_named.contains(&p);
    let mut standins: std::collections::HashMap<
        u32,
        (std::sync::Arc<standin::Tree>, standin::Member),
    > = Default::default();
    let mut trial_servers: std::collections::HashSet<u32> = Default::default();
    if let Some(owner) = &owner {
        for &pid in pids {
            if standins.contains_key(&pid) {
                continue;
            }
            if let Some(tree) = standin::holding(&live, pid, owner, &named) {
                // In a trial only its agent programs take the new way, and its server when
                // nothing but they and what they started would end with it.
                let tree = std::sync::Arc::new(tree);
                let server = tree.server;
                let programs = || tree.members.iter().filter(|m| named(m.pid));
                let only_programs = tree.members.iter().all(|m| {
                    let under = |a: &standin::Member| live.tree(a.pid).contains(&m.pid);
                    m.pid == server || programs().any(under)
                });
                let new_way = |p: u32| named(p) || (p == server && only_programs);
                if tree.trial && only_programs {
                    trial_servers.insert(server);
                }
                standins.extend(
                    tree.members
                        .iter()
                        .filter(|m| !tree.trial || new_way(m.pid))
                        .map(|&m| (m.pid, (tree.clone(), m))),
                );
            }
        }
    }
    for &pid in standins.keys() {
        homes.marked.insert(pid);
        homes.proven.insert(pid);
        // A server the proof covers loses the multiplexer's refusal with its programs.
        if let Some(p) = t.get_mut(&pid)
            && (named(pid) || trial_servers.contains(&pid))
        {
            p.name = "stand-in".into();
        }
    }
    // A provable test daemon — an `agent-fleet hub`/`host` whose instance and data
    // dir no registered instance owns, AND whose data dir sits under a temp root or
    // a tree the caller holds — loses the daemon refusal; the judge's worktree and
    // orphan rules still decide whose it is. Only the caller's own tree and a led
    // agent's scratch are per-agent grounds, where a default-named daemon may count
    // (#891). Read once, before the process can be gone: the `killed` line is printed
    // after TERM.
    let mut grounds = kill::temp_roots();
    grounds.extend(homes.held.iter().cloned());
    let mut own: Vec<String> = homes.mine.iter().cloned().collect();
    own.extend(kill::scratch_grounds(
        tmpdir::cache_base().as_deref(),
        led.iter().map(String::as_str),
    ));
    // A scratch host that hides its environment, by the database it holds open on the caller's own
    // ground (#1589): that proves it a throwaway and the caller's in one.
    // The scratch dirs go first: they are small, and the search for the database has a limit.
    let mut db_grounds: Vec<String> = tmpdir::cache_base().map_or_else(Vec::new, |base| {
        led.iter()
            .filter_map(|a| kill::scratch_ground(&base, a))
            .collect()
    });
    db_grounds.extend(homes.mine.iter().cloned());
    let hidden: std::collections::HashSet<u32> = pids
        .iter()
        .copied()
        .filter(|pid| {
            registered.as_deref().is_some_and(|reg| {
                t.get(pid).is_some_and(|p| {
                    kill::own_hidden_host(*pid, p, reg, &db_grounds, &homes.others)
                })
            })
        })
        .collect();
    homes.marked.extend(&hidden);
    // A hub on the caller's session scratchpad (#2033): the session is the one the caller's
    // agent process runs, by its own record.
    // With no list of instances nothing is proven, so no scratchpad counts either.
    let pads: Vec<String> = kill::agent_of(&t, me)
        .filter(|_| registered.is_some())
        .map_or_else(Vec::new, |agent| {
            let configs = transcripts::config_dirs_here(Ok(Vec::new()), None).unwrap_or_default();
            transcripts::scratchpads_of(&configs, agent)
                .iter()
                .map(|p| scan::real(&p.to_string_lossy()))
                .collect()
        });
    let clients: Vec<String> = t
        .keys()
        .copied()
        .filter(|&p| kill::is_agent_program(&t, p))
        .filter_map(|p| scan::env_value(p, "AGENT_FLEET_HUB"))
        .collect();
    let mut is_test: std::collections::HashMap<u32, bool> = pids
        .iter()
        .map(|&pid| {
            (
                pid,
                registered.as_deref().is_some_and(|reg| {
                    t.get(&pid).is_some_and(|p| {
                        kill::test_daemon(
                            &p.name,
                            p.args.as_deref(),
                            reg,
                            &|k| scan::env_value(pid, k),
                            &grounds,
                            &own,
                        )
                    })
                }),
            )
        })
        .collect();
    let in_pad = kill::admit_scratchpad_hubs(
        &t,
        pids,
        &pads,
        registered.as_deref().unwrap_or_default(),
        &clients,
        &mut homes.marked,
        &mut is_test,
    );
    // An `agent-fleet` command (no `hub` or `host`) the caller's own job or pane started is
    // no daemon either: a test's `dev clean` child (#1241).
    let test_daemon = |pid: u32| {
        is_test.get(&pid).copied().unwrap_or(false)
            || hidden.contains(&pid)
            || (homes.marked.contains(&pid) && t.get(&pid).is_some_and(kill::fleet_cli))
    };
    // Why a held-tree kill was allowed, read before the process (and its cwd) can be
    // gone; the whole-table cwd answer avoids a per-pid `lsof` where there is one.
    let held: std::collections::HashMap<u32, String> = if homes.held.is_empty() {
        Default::default()
    } else {
        pids.iter()
            .filter_map(|&pid| {
                let tree = kill::held_in(&homes, cwd_of_live(pid).as_deref())?;
                Some((pid, format!("; cwd in your worktree or scratch {tree}")))
            })
            .collect()
    };
    let same_attempt = |table: &scan::Procs, pid: u32| {
        scan::same_attempt(table, pid, first_started.get(&pid).copied().flatten())
    };
    let mut refused: Vec<(u32, String)> = pids
        .iter()
        .filter_map(|&pid| {
            if let Some(why) = kill::ssh_master_refusal(&t, pid, &scan::args_of) {
                return Some((pid, why));
            }
            kill::judge_in(
                &t,
                me,
                pid,
                |foreign| hung_ok(pid) || (!foreign && still_orphaned(pid)),
                &homes,
                &cwd_of_live,
                &test_daemon,
            )
            .err()
            .map(|mut why| {
                if let Some(Some(no)) = checked.get(&pid) {
                    why = format!("{why}; the hung report is not confirmed: {no}");
                }
                if let Some(k) = kept_by_another(pid) {
                    why = format!(
                        "{why}; {} keeps it (pid {}: {}), so no hung report counts",
                        k.agent, k.pid, k.why
                    );
                }
                if let Some(hint) = kill::hidden_hint(&t, pid).filter(|_| kill::hides(pid)) {
                    why = format!("{why}; {hint}");
                }
                if let Some(hint) = kill::daemon_hint(&t, pid) {
                    why = format!("{why}; {hint}");
                }
                if let Some(owner) = &owner
                    && (named(pid) || t.get(&pid).is_some_and(|p| scan::mux_of(&p.name).is_some()))
                    && let Some(no) = standin::why_not(&live, pid, owner, &named)
                {
                    let what = if named(pid) { "trial" } else { "test server" };
                    let ask = if no.ends_with("ask your lead") {
                        ""
                    } else {
                        "; ask your lead"
                    };
                    why = format!("{why}; not a {what} of yours: {no}{ask}");
                }
                if let Some(Err(no)) = in_pad.get(&pid) {
                    why = format!("{why}; not a throwaway of your session: {no}");
                }
                (pid, why)
            })
        })
        .collect();
    // The judgement above can read argv and cwds for seconds on a slow machine. After
    // it, and before any signal, prove every pid is still the attempt the first table
    // read; a refusal here goes through the same logged all-or-nothing path.
    let confirmed = scan::Procs::read();
    for &pid in pids {
        if refused.iter().any(|(p, _)| *p == pid) {
            continue;
        }
        if !same_attempt(&confirmed, pid) {
            refused.push((
                pid,
                format!("pid {pid}: no longer the process attempt the kill checks read"),
            ));
        }
    }
    refused.sort_unstable_by_key(|(pid, _)| *pid);
    if !refused.is_empty() {
        let actor = ctx.me().await;
        for (pid, why) in &refused {
            eprintln!("agent-fleet kill: REFUSED {why}");
            let body = Known::KillRefused(KillRefused {
                host: host.clone(),
                pid: *pid,
                name: t.get(pid).map_or("?".into(), |p| p.name.clone()),
                reason: why.clone(),
            });
            let logged = match &actor {
                Ok(a) => ctx
                    .write(Envelope::new(a.clone(), &ctx.cli.project, body))
                    .await
                    .map(|_| ()),
                Err(err) => Err(anyhow::anyhow!("{err:#}")),
            };
            if let Err(err) = logged {
                eprintln!("agent-fleet kill: refusal not logged: {err:#}");
            }
        }
        bail!(
            "killed nothing: {} of {} refused",
            refused.len(),
            pids.len()
        );
    }
    let mut failed: std::collections::BTreeMap<u32, String> = Default::default();
    let mut signal = |pid: u32, sig| {
        let unproven = owner
            .as_ref()
            .zip(standins.get(&pid))
            .is_some_and(|(owner, (tree, member))| !standin::still(tree, *member, owner, &named));
        // Gone with its server, which a signal before this one ended: nothing is left to do.
        if unproven && !scan::alive(pid) {
            return Sent::Gone;
        }
        let sent = if unproven {
            Sent::Failed("no longer proven a test stand-in; not signalled".into())
        } else {
            send(pid, sig)
        };
        if let Sent::Failed(err) = &sent {
            failed.insert(pid, err.clone());
        }
        sent
    };
    let gone: std::collections::HashSet<u32> = pids
        .iter()
        .copied()
        .filter(|&pid| signal(pid, libc::SIGTERM) == Sent::Gone)
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(*grace);
    let mut left: Vec<u32> = pids.clone();
    while !left.is_empty() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        left.retain(|&pid| scan::alive(pid));
    }
    let running = scan::Procs::read();
    let mut killed = std::collections::HashSet::new();
    for &pid in &left {
        if same_attempt(&running, pid) && signal(pid, libc::SIGKILL) == Sent::Yes {
            killed.insert(pid);
        }
    }
    for &pid in pids {
        if let Some(err) = failed.get(&pid) {
            eprintln!(
                "agent-fleet kill: {pid} ({}): {err}",
                t.get(&pid).map_or("?", |p| &p.name)
            );
            continue;
        }
        if gone.contains(&pid) {
            println!(
                "{pid} ({}): already gone, no signal sent",
                t.get(&pid).map_or("?", |p| &p.name)
            );
            continue;
        }
        let how = if killed.contains(&pid) {
            format!("KILL after {grace}s")
        } else {
            "TERM".into()
        };
        let held = held.get(&pid).map_or("", String::as_str);
        let stray = if kill::stray_host(&t, pid) {
            "; a stray agent-fleet host in an agent's tree"
        } else if test_daemon(pid) {
            "; a test daemon no registered instance owns"
        } else {
            ""
        };
        let unconfirmed = if left.contains(&pid)
            && !killed.contains(&pid)
            && running.0.get(&pid).is_some_and(|p| p.zombie)
        {
            "; died on TERM, a zombie until its parent reaps it"
        } else if left.contains(&pid) && !killed.contains(&pid) {
            "; KILL skipped: the pid no longer proves to be the same process"
        } else {
            ""
        };
        println!(
            "killed {pid} ({}): {how}{held}{stray}{unconfirmed}",
            t.get(&pid).map_or("?", |p| &p.name)
        );
    }
    // The record of this kill (#143): the pids signalled, and what ran under them in the table
    // read before the signal, each with the start that table showed — what they leave behind
    // when they reparent is this agent's own. Written after the signal; losing it only loses
    // the later permission, so a failed write is said and the kill stands.
    let roots: std::collections::HashSet<u32> = pids
        .iter()
        .copied()
        .filter(|p| !failed.contains_key(p))
        .collect();
    let tree = kill::killed_tree(&confirmed, &roots);
    if !tree.is_empty()
        && let Ok(a) = ctx.me().await
    {
        let body = Known::ProcessKilled(ProcessKilled {
            host: host.clone(),
            pids: tree,
        });
        if let Err(err) = ctx.write(Envelope::new(a, &ctx.cli.project, body)).await {
            eprintln!("agent-fleet kill: kill not recorded: {err:#}");
        }
    }
    if !failed.is_empty() {
        bail!("{} of {} pids not signalled", failed.len(), pids.len());
    }
    Ok(())
}

/// The fleet scratch folders of `me` on `host` (#1440): the one a spawn on this host gave it,
/// under its name of then too (#711), unless another agent is up under that one. None for a
/// hand-started agent, which was given none, or a caller of another host.
fn own_scratch(s: &state::State, host: &str, me: &str, base: &std::path::Path) -> Vec<String> {
    if !me.starts_with(&format!("agent:{host}/")) {
        return Vec::new();
    }
    let spawned = s
        .spawns
        .values()
        .any(|sp| sp.request.host == host && sp.request.agent == me);
    let olds = s
        .renamed
        .iter()
        .filter(|(old, new)| *new == me && !s.agents.contains_key(old))
        .map(|(old, _)| old.as_str());
    spawned
        .then_some(me)
        .into_iter()
        .chain(olds)
        .filter_map(|n| kill::scratch_ground(base, n))
        .collect()
}

/// The live keep covering `pid` whose owner is not `caller`: no hung report counts against it.
fn keep_of_another<'a>(
    state: &'a state::State,
    live: &scan::Procs,
    host: &str,
    pid: u32,
    now: DateTime<Utc>,
    caller: Option<&str>,
) -> Option<&'a state::Kept> {
    scan::covering_keep(state, live, host, pid, now).filter(|k| Some(k.agent.as_str()) != caller)
}

/// What became of one signal.
#[derive(Debug, PartialEq)]
enum Sent {
    Yes,
    /// The process ended before it: no failure, and no signal reached it.
    Gone,
    Failed(String),
}

/// `kill(2)` with its result checked.
fn send(pid: u32, sig: i32) -> Sent {
    // SAFETY: kill only sends a signal.
    if unsafe { libc::kill(pid as i32, sig) } == 0 {
        return Sent::Yes;
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        Sent::Gone
    } else {
        Sent::Failed(format!("signal {sig} failed: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_reports_a_failed_signal_but_not_a_gone_process() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert_eq!(send(pid, libc::SIGTERM), Sent::Gone, "ESRCH");
        assert!(matches!(send(std::process::id(), 9999), Sent::Failed(e) if e.contains("failed")));
        assert_eq!(send(std::process::id(), 0), Sent::Yes);
    }

    #[test]
    fn a_keep_stands_against_everyone_but_its_owner() {
        let now = Utc::now();
        let started = now - chrono::Duration::minutes(5);
        let proc = |ppid| scan::Proc {
            start: None,
            ppid,
            cpu_ms: 0,
            rss_kb: 1,
            name: "server".into(),
            cwd: None,
            deleted: false,
            args: None,
            started: Some(started),
            pgid: None,
            sid: None,
            zombie: false,
            service: None,
        };
        let live = scan::Procs([(60, proc(1)), (61, proc(60)), (70, proc(1))].into());
        let mut s = state::State::default();
        s.insert_test_keep(state::Kept {
            start: None,
            host: "h".into(),
            pid: 60,
            agent: "agent:h/s/owner".into(),
            by: "agent:h/s/owner".into(),
            why: "review server".into(),
            until: Some(now + chrono::Duration::hours(1)),
            started,
            cwd: None,
            since: started,
        });
        let by = |pid, caller, at| {
            keep_of_another(&s, &live, "h", pid, at, caller).map(|k| k.agent.as_str())
        };
        for pid in [60, 61] {
            assert_eq!(
                by(pid, Some("agent:h/s/other"), now),
                Some("agent:h/s/owner"),
                "{pid}"
            );
            assert_eq!(by(pid, None, now), Some("agent:h/s/owner"), "{pid}");
            assert_eq!(by(pid, Some("agent:h/s/owner"), now), None, "{pid}");
        }
        assert_eq!(by(70, None, now), None, "not covered");
        assert_eq!(by(60, None, now + chrono::Duration::hours(2)), None, "over");
    }

    /// #1440: the folder is the one the fleet gave this very agent on this host.
    #[test]
    fn a_callers_own_scratch_is_a_spawned_agents_only() {
        let mut s = state::State::default();
        s.renamed
            .insert("agent:h/s/old".into(), "agent:h/s/new".into());
        let base = std::path::Path::new("/nonexistent-scratch");
        let own = |me: &str, host: &str| own_scratch(&s, host, me, base);
        assert_eq!(own("agent:h/s/new", "h"), ["/nonexistent-scratch/s/old"]);
        assert!(own("agent:h/s/new", "other").is_empty(), "another host's");
        assert!(own("agent:h/s/hand", "h").is_empty(), "never given one");
    }
}
