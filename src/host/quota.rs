//! The host's quota: each agent program's usage read on the quota tick (agy's `/usage` probe
//! among them, `Account::quota`) and published when it changed, and the coordinator's rotation
//! nudge that runs on the same tick.

use super::*;
use crate::program::account::{Quota, QuotaProbe, own_account};
use crate::program::{self, Program};
use crate::provider::Provider;

/// How often a key's balance is asked for.
const BALANCE_EVERY: Duration = Duration::from_secs(300);
/// How often the host reads each agent program's usage quota.
pub(super) const QUOTA_EVERY: Duration = Duration::from_secs(60);

/// What the quota sampler remembers between reads.
#[derive(Default)]
pub(super) struct Quotas {
    /// The last published read per program, for change detection (`read_at` aside).
    published: HashMap<String, AgentQuota>,
    /// Sources already reported missing this run.
    missing: HashSet<String>,
    /// When each program was last run to write its file anew.
    refreshed: HashMap<&'static str, Instant>,
    /// The probe of each program, asynchronous: joining one never blocks the scan loop.
    probes: HashMap<&'static str, Job<Option<AgentQuota>>>,
    balances: Job<Vec<(String, Result<AgentQuota, String>)>>,
}

struct ProbeOutput {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Collect a child process's output, keeping what it already wrote when `stop` (the probe's
/// timer; a test's own signal, so no wall clock decides it) resolves first and it is killed.
/// `Command::output` would drop the partial output with the future; a logged-out agy prints its
/// authentication failure and then stays alive waiting for a code.
async fn command_output_partial(
    mut command: tokio::process::Command,
    stop: impl std::future::Future<Output = ()>,
) -> Option<ProbeOutput> {
    async fn read_pipe<R>(mut pipe: R, into: Arc<Mutex<Vec<u8>>>)
    where
        R: AsyncRead + Unpin,
    {
        let mut chunk = [0; 8192];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => into.lock().unwrap().extend_from_slice(&chunk[..n]),
            }
        }
    }

    command.process_group(0);
    let mut child = command.spawn().ok()?;
    // Now, not after: tokio's `Child::id` is `None` once the child is reaped, and both the
    // wait and the kill below reap it (#342).
    let pgid = child.id();
    let stdout_pipe = child.stdout.take()?;
    let stderr_pipe = child.stderr.take()?;
    let stdout_bytes = Arc::new(Mutex::new(Vec::new()));
    let stderr_bytes = Arc::new(Mutex::new(Vec::new()));
    let mut stdout = tokio::spawn(read_pipe(stdout_pipe, stdout_bytes.clone()));
    let mut stderr = tokio::spawn(read_pipe(stderr_pipe, stderr_bytes.clone()));
    let killed = tokio::select! {
        _ = child.wait() => false,
        () = stop => true,
    };
    if killed {
        let _ = child.kill().await;
    }
    // A killed shell can leave a child behind holding the pipes open. Give the readers a short
    // grace to drain what is already there, but never let that descendant outwait the probe:
    // the child's own process group catches what the shell left running. A group that died
    // cleanly (child out, every pipe at EOF) is not signalled — its pgid may already be
    // another family's.
    let collect = futures_util::future::join(&mut stdout, &mut stderr);
    let drained = tokio::time::timeout(Duration::from_millis(200), collect)
        .await
        .is_ok();
    stdout.abort();
    stderr.abort();
    if (killed || !drained)
        && let Some(pgid) = pgid
    {
        // SAFETY: kill only sends a signal; the negative pid is the child's own group.
        unsafe { libc::kill(-(pgid as i32), libc::SIGKILL) };
    }
    Some(ProbeOutput {
        stdout: std::mem::take(&mut *stdout_bytes.lock().unwrap()),
        stderr: std::mem::take(&mut *stderr_bytes.lock().unwrap()),
    })
}

/// Reads each key's file as a spawn does and asks its provider what it may still spend.
async fn balances(host: String, keys: Keys, home: PathBuf) -> Vec<(String, Balance)> {
    let mut out = Vec::new();
    for (kind, (provider, var, path)) in keys {
        let read = match crate::fleet_config::read_env_file(&var, &path, &home) {
            Ok(key) => provider.balance_of(&host, &kind, &key).await,
            Err(e) => Err(format!("{e:#}")),
        };
        out.push((kind, read));
    }
    out
}

/// By quota account: whose key it is, and the variable and file that hold it.
type Keys = BTreeMap<String, (&'static Provider, String, String)>;
type Balance = Result<AgentQuota, String>;

/// One probe of `program`. stdin is /dev/null because a logged-out CLI (agy) otherwise waits for
/// an authentication code; `stop` kills the process rather than letting it hold the host's quota
/// loop.
async fn probe_once(
    program: &Path,
    probe: &QuotaProbe,
    host: String,
    stop: impl std::future::Future<Output = ()>,
) -> Option<AgentQuota> {
    // Stamp the read when the probe starts, not when the process exits: a cap line written while
    // the probe was in flight is newer evidence than the answer that probe had already received.
    let read_at = Utc::now();
    let mut command = tokio::process::Command::new(program);
    command
        .args(probe.run.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = command_output_partial(command, stop).await?;
    let read = |bytes: &[u8]| (probe.read)(&host, &String::from_utf8_lossy(bytes), read_at);
    read(&out.stdout).or_else(|| read(&out.stderr))
}

impl Host {
    /// Publish one program's quota when it changed (or always, for a probe whose `read_at` is
    /// itself the freshness signal), and track sources missing once per host run.
    async fn publish_quota(
        &self,
        q: &mut Quotas,
        kind: &str,
        quota: Option<AgentQuota>,
        always: bool,
    ) {
        match quota {
            Some(quota) => {
                q.missing.remove(kind);
                let new = always
                    || q.published
                        .get(kind)
                        .is_none_or(|was| crate::quota::changed(was, &quota));
                if new
                    && self
                        .publish(self.presence(Known::AgentQuota(quota.clone())))
                        .await
                {
                    q.published.insert(kind.to_string(), quota);
                }
            }
            None => {
                if q.missing.insert(kind.to_string()) {
                    eprintln!("agent-fleet host: no {kind} quota source on this machine");
                }
            }
        }
    }

    /// A `Failed` file whose attempt the fleet record still holds as `Rotating` lost its
    /// `rotate.failed` (refused, lost, or a crash before the report). Until it folds, `doctor`
    /// never shows the failure, so the host says it again; a repeat folds to nothing. The
    /// record's `Rotating` names the agent, so a role move never misattributes it.
    async fn republish_unheard_failure(&self, local: &crate::rotate::Rotation) {
        let (attempt, session, reason, at_shell) = match local {
            crate::rotate::Rotation::Failed {
                attempt,
                session,
                reason,
                at_shell,
                ..
            } => (attempt, session, reason, at_shell),
            crate::rotate::Rotation::Vacant {
                attempt,
                session,
                vacancy,
            } => (attempt, session, &vacancy.reason, &true),
            _ => return,
        };
        let Ok(view) = self.view() else {
            return;
        };
        let Some(agent) = view.state.rotations.iter().find_map(|(agent, r)| {
            matches!(r, crate::state::Rotation::Rotating { session: s, attempt: a, .. }
                if s == session && a <= attempt)
            .then(|| agent.clone())
        }) else {
            return;
        };
        let fact = self.presence(Known::RotateFailed(crate::event::RotateFailed {
            agent: agent.clone(),
            reason: reason.clone(),
            session: Some(session.clone()),
            attempt: Some(*attempt),
            at_shell: Some(*at_shell),
        }));
        if !self.publish(fact).await {
            eprintln!("agent-fleet host: publish the unheard rotate.failed again failed");
            return;
        }
        // Its tells may have been lost with it: a duplicate tell is better than none.
        let text = format!(
            "coordinator rotation of {agent} attempt {attempt} failed: {reason}; the failure was not on the fleet record until now"
        );
        for to in crate::rotate::failure_recipients(&view.state, *at_shell) {
            if !self
                .tell_ref(to, "BLOCKED", "coordinator-rotate", text.clone())
                .await
            {
                eprintln!("agent-fleet host: the unheard rotation failure was not told");
            }
        }
    }

    /// Every `QUOTA_EVERY`: nudge the root coordinator on this host to rotate when it is due
    /// (`rotate::due`): its claude context snapshot reached the machine fleet.toml's
    /// `[coordinator] rotate_at_tokens`, or it was compacted 3 times this incarnation and its turn
    /// is over (#458). Never while a rotation is in flight.
    /// And, before that, the look at a rotation that left no coordinator, and its card.
    pub(super) async fn rotate_once(self: &Arc<Self>, cfg_warned: &mut bool) {
        let Some(dir) = self.cfg.config_dir.as_deref() else {
            return;
        };
        self.rotate_look(dir, cfg_warned).await;
        self.vacancy_card(dir).await;
    }

    async fn rotate_look(self: &Arc<Self>, dir: &Path, cfg_warned: &mut bool) {
        let threshold = match crate::fleet_config::coordinator_rotate_at_tokens(dir) {
            Ok(t) => t,
            Err(err) => {
                if !*cfg_warned {
                    eprintln!("agent-fleet host: [coordinator] rotate_at_tokens: {err:#}");
                    *cfg_warned = true;
                }
                None
            }
        };
        let mut local = match crate::rotate::read_rotation(dir).await {
            Ok(local) => local,
            Err(err) => {
                eprintln!("agent-fleet host: read the coordinator rotation: {err:#}");
                return;
            }
        };
        self.republish_unheard_failure(&local).await;
        let vacant = match &local {
            crate::rotate::Rotation::Vacant { .. }
            | crate::rotate::Rotation::Rotating { again: Some(_), .. } => true,
            // Of a program from before `Vacant`; with a coordinator up here it is over.
            crate::rotate::Rotation::Failed { at_shell: true, .. } => self
                .view()
                .is_ok_and(|v| self.local_coordinator_session(&v).is_none()),
            _ => false,
        };
        if vacant {
            return self.vacancy_look(dir, local).await;
        }
        if let crate::rotate::Rotation::Rotating {
            attempt,
            pid,
            pid_started,
            started,
            pane,
            session,
            step,
            ..
        } = &local
        {
            if let Ok(view) = self.view()
                && let Some(current) = self.local_coordinator_session(&view)
                && crate::rotate::is_replacement_incarnation(&local, &current)
            {
                let event = crate::rotate::RotationEvent::NewIncarnation { session: current };
                match crate::rotate::update_rotation(dir, &event).await {
                    Ok(_) => crate::rotate::mark_handover_used(dir),
                    Err(err) => {
                        eprintln!("agent-fleet host: record the rotated coordinator: {err:#}")
                    }
                }
                return;
            }
            if crate::rotate::rotation_holder_alive(*pid, *pid_started, *started) {
                return;
            }
            // `OldGone` is durable before the replacement may start. Once it is recorded, an
            // agent in that pane is the replacement even when its `agent.up` has not folded yet.
            if matches!(
                step,
                crate::rotate::Step::OldGone | crate::rotate::Step::Starting { .. }
            ) && matches!(
                crate::rotate::holds_agent(&self.cfg.mux, pane).await,
                Ok(true)
            ) {
                let event = crate::rotate::RotationEvent::Finish {
                    attempt: *attempt,
                    session: session.clone(),
                    new_session: None,
                };
                match crate::rotate::update_rotation(dir, &event).await {
                    Ok(_) => crate::rotate::mark_handover_used(dir),
                    Err(err) => eprintln!(
                        "agent-fleet host: record the finished coordinator rotation: {err:#}"
                    ),
                }
                return;
            }
            let at_shell = crate::rotate::pane_at_shell(&self.cfg.mux, pane).await;
            // Past the old session's exit with the pane unreadable, the dead child's work
            // may already be the new session starting in it: the NewIncarnation observation
            // completes the rotation, and a failure declared now would punish a success.
            // That wait is bounded by the file's last step write; after it, a pane that
            // never proved itself the coordinator is a dead rotation, not a silent wedge.
            let last_step = std::fs::metadata(crate::rotate::rotation_path(dir))
                .and_then(|m| m.modified())
                .ok();
            let grace_over = last_step.is_some_and(|at| {
                at.elapsed().unwrap_or_default() > crate::rotate::INCARNATION_GRACE
            });
            if matches!(
                step,
                crate::rotate::Step::OldGone | crate::rotate::Step::Starting { .. }
            ) && !at_shell
                && !grace_over
            {
                let mut logged = self.rotation_wait_logged.lock().unwrap();
                if *logged != Some(*attempt) {
                    eprintln!(
                        "agent-fleet host: coordinator rotation attempt {attempt} waits for its new incarnation: finish process {pid} is gone and {pane} cannot be read"
                    );
                    *logged = Some(*attempt);
                }
                return;
            }
            match crate::rotate::recover_dead_rotation(dir, at_shell).await {
                Ok(Some(recovered)) => {
                    let reason = recovered.reason.clone();
                    eprintln!("agent-fleet host: coordinator rotation recovery: {reason}");
                    // Files written before the attempt carried its agent id fall back to the
                    // current holder; new files never misattribute a role that moved meanwhile.
                    let agent = match recovered.agent.as_str() {
                        "" => self
                            .view()
                            .ok()
                            .and_then(|v| v.state.root_coordinator_holder().map(str::to_string)),
                        _ => Some(recovered.agent.clone()),
                    };
                    if let Some(agent) = agent {
                        let fact = self.presence(Known::RotateFailed(crate::event::RotateFailed {
                            agent: agent.clone(),
                            reason: reason.clone(),
                            session: Some(recovered.session.clone()),
                            attempt: Some(recovered.attempt),
                            at_shell: Some(recovered.at_shell),
                        }));
                        if !self.publish(fact).await {
                            eprintln!("agent-fleet host: write rotate.failed failed");
                        }
                        let how = crate::rotate::after_recovery(&recovered);
                        let text = format!(
                            "coordinator rotation of {agent} attempt {} failed: {reason}; {how}",
                            recovered.attempt
                        );
                        let leads = self
                            .view()
                            .map(|v| {
                                crate::rotate::failure_recipients(&v.state, recovered.at_shell)
                            })
                            .unwrap_or_else(|_| vec![COORDINATOR.into()]);
                        for to in leads {
                            if !self
                                .tell_ref(to, "BLOCKED", "coordinator-rotate", text.clone())
                                .await
                            {
                                eprintln!("agent-fleet host: the rotation failure was not told");
                            }
                        }
                    } else {
                        eprintln!(
                            "agent-fleet host: coordinator rotation attempt {} failed, but no agent is known to report it as: {reason}",
                            recovered.attempt
                        );
                    }
                    return;
                }
                Ok(None) => return,
                Err(err) => {
                    eprintln!("agent-fleet host: recover the coordinator rotation: {err:#}");
                    return;
                }
            }
        }
        let stale_incarnation = match &local {
            crate::rotate::Rotation::Nudged { session, .. }
            | crate::rotate::Rotation::Failed { session, .. }
            | crate::rotate::Rotation::Done {
                session,
                new_session: None,
                ..
            } => Some(session.clone()),
            _ => None,
        };
        if let Some(rotated) = stale_incarnation
            && let Ok(view) = self.view()
            && let Some(current) = self.local_coordinator_session(&view)
            && current != *rotated
        {
            let event = crate::rotate::RotationEvent::NewIncarnation { session: current };
            match crate::rotate::update_rotation(dir, &event).await {
                Ok(new) => local = new,
                Err(err) => {
                    eprintln!("agent-fleet host: reset the stale coordinator rotation: {err:#}");
                    return;
                }
            }
        }
        let Ok(view) = self.view() else { return };
        // The coordinator waits while a lead's handover is open (#2506).
        if crate::rotate::lead_handover_open(&view.state) {
            return;
        }
        let Some(due) = crate::rotate::due(
            &view.state,
            &self.cfg.host,
            &self.cfg.data_dir,
            &local,
            threshold,
            Utc::now(),
        ) else {
            return;
        };
        if let Some(session) = view.state.session_of(&due.agent) {
            // The file is the gate against a duplicate nudge, so it moves first. A crash after
            // it delays the nudge until RENUDGE; the inverse order can ring the next session.
            let event = crate::rotate::RotationEvent::Nudge {
                session: session.clone(),
                at: Utc::now(),
                why: due.why.clone(),
            };
            if let Err(err) = crate::rotate::update_rotation(dir, &event).await {
                eprintln!("agent-fleet host: record the rotation nudge: {err:#}");
                return;
            }
            let fact = self.presence(Known::RotateNudged(crate::event::RotateNudged {
                agent: due.agent.clone(),
                session,
                why: due.why.clone(),
            }));
            if !self.publish(fact).await {
                eprintln!("agent-fleet host: write rotate.nudged failed");
            }
            if self
                .publish(self.presence(Known::MsgSent(crate::rotate::nudge_tell(&due))))
                .await
            {
                eprintln!(
                    "agent-fleet host: coordinator nudged to rotate: {}",
                    due.why
                );
            }
        }
    }

    /// Every profile of this host's checkouts. The flag is false when one's could not be read.
    fn every_profile(&self) -> (Vec<crate::fleet_config::Profile>, bool) {
        let mut out = Vec::new();
        let mut complete = true;
        let Ok(checkouts) = self.cfg.checkouts_now() else {
            return (out, false);
        };
        for checkout in checkouts.values() {
            match crate::fleet_config::load_in(checkout, self.cfg.config_dir.as_deref()) {
                Ok((cfg, _)) => out.extend(cfg.profiles.into_values()),
                Err(e) => {
                    eprintln!("quota: the profiles of a checkout are unknown: {e:#}");
                    complete = false;
                }
            }
        }
        (out, complete)
    }

    /// Each key this host's profiles name that a known provider can be asked about (#1694).
    fn provider_keys(&self) -> Keys {
        let mut out = BTreeMap::new();
        for profile in self.every_profile().0 {
            if let Some((provider, var)) = crate::provider::of(&profile) {
                let path = profile.env_file[&var].clone();
                let account = crate::fleet_config::quota_kind(&profile);
                out.insert(account, (provider, var, path));
            }
        }
        out
    }

    /// The claude accounts this host's profiles can start beyond the stock one: quota key and
    /// locally expanded config dir. The key uses the profile's raw configured value, matching
    /// what the routing CLI can compute without knowing this host's home directory.
    /// The flag is false when a checkout's profiles could not be read, so which files are claimed is
    /// unknown.
    fn claude_account_sources(&self) -> (Vec<(String, PathBuf)>, bool) {
        let Some(home) = crate::tmpdir::home() else {
            return (Vec::new(), false);
        };
        let mut out = BTreeSet::new();
        let (profiles, complete) = self.every_profile();
        for profile in profiles {
            // Any claude profile with a config dir of its own writes its own file, whatever
            // account it is counted under.
            let Some(raw) = own_account(&profile.kind, &profile.env) else {
                continue;
            };
            let program = Program::of(&profile.kind);
            if !program.is_some_and(|p| matches!(p.account.quota, Quota::StatusLine)) {
                continue;
            }
            out.insert((
                crate::fleet_config::quota_kind(&profile),
                PathBuf::from(crate::fleet_config::expand_tilde(raw, &home)),
            ));
        }
        (out.into_iter().collect(), complete)
    }

    /// Every `QUOTA_EVERY`: each agent program's usage quota on this machine, sent when
    /// anything but `read_at` changed — and once at start. A source that is not there is
    /// skipped; each is logged as missing at most once per host start.
    pub(super) async fn quota_once(&self, q: &mut Quotas) {
        let host = &self.cfg.host;
        for p in program::all() {
            let Quota::File(file) = &p.account.quota else {
                continue;
            };
            if let Some(run) = &file.refresh
                && q.refreshed
                    .get(p.kind)
                    .is_none_or(|t| t.elapsed() >= run.every)
                && on_path(p.process)
            {
                q.refreshed.insert(p.kind, Instant::now());
                tokio::spawn(async {
                    let mut c = tokio::process::Command::new(p.process);
                    c.args(run.args);
                    let _ = crate::kill::limited(c, run.limit).await;
                });
            }
            let read = (file.dir)().and_then(|d| crate::quota::from_file(host, &d, file));
            self.publish_quota(q, p.kind, read, false).await;
        }
        let home = crate::tmpdir::home();
        let (sources, complete) = self.claude_account_sources();
        let accounts: Vec<(String, PathBuf)> = sources
            .into_iter()
            .filter_map(|(kind, dir)| {
                Some((kind, crate::quota::claude_file_for(&dir, home.as_deref()?)?))
            })
            .collect();
        let claimed: Vec<PathBuf> = accounts.iter().map(|(_, f)| f.clone()).collect();
        let stock = crate::client::Paths::base().ok().and_then(|d| {
            crate::quota::newest_unclaimed_claude(&d, complete.then_some(&claimed[..]))
        });
        let mut claude = vec![(
            "claude".to_string(),
            stock.map(|f| crate::quota::claude(host, &f)),
        )];
        for (kind, file) in accounts {
            let read = crate::quota::claude_account(host, &kind, &file);
            claude.push((kind, Some(read)));
        }
        for (kind, read) in claude {
            // An API key has no rate limits to write: nothing is missing when it wrote none.
            let read = read.flatten();
            if read.is_some() || !kind.starts_with(crate::fleet_config::KEY_ACCOUNT) {
                self.publish_quota(q, &kind, read, false).await;
            }
        }
        if !q.balances.running()
            && q.balances
                .last()
                .is_none_or(|t| t.elapsed() >= BALANCE_EVERY)
        {
            let keys = self.provider_keys();
            if let (false, Some(home)) = (keys.is_empty(), home) {
                q.balances.start(balances(host.clone(), keys, home));
            }
        }
        if let Some(res) = q.balances.take_finished().await {
            for (kind, read) in res.unwrap_or_default() {
                if let Err(e) = &read
                    && !q.missing.contains(&kind)
                {
                    eprintln!("agent-fleet host: balance of {kind}: {e}");
                }
                // As agy: an empty account stays believed only while its read is fresh.
                self.publish_quota(q, &kind, read.ok(), true).await;
            }
        }
        for p in program::all() {
            let Quota::Probe(probe) = &p.account.quota else {
                continue;
            };
            let job = q.probes.entry(p.kind).or_default();
            if !job.running()
                && job.last().is_none_or(|t| t.elapsed() >= probe.run.every)
                && on_path(p.process)
            {
                let stop = tokio::time::sleep(probe.run.limit);
                job.start(probe_once(Path::new(p.process), probe, host.clone(), stop));
            }
            if let Some(res) = job.take_finished().await {
                let read = res.ok().flatten();
                // Unlike the file/cache readers, this probe's `read_at` is the only freshness fact
                // the fleet has. Publish it even when the buckets are unchanged; a suppressed
                // heartbeat would look exactly like a dead probe ten minutes later.
                self.publish_quota(q, p.kind, read, true).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::*;

    /// Above every platform's pid_max (macOS 99999, Linux 4194304), so never a live process.
    const DEAD_PID: u32 = 999_999_999;

    fn agy() -> &'static QuotaProbe {
        match &Program::of("agy").unwrap().account.quota {
            Quota::Probe(probe) => probe,
            _ => panic!("agy's quota is its own answer"),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_agy_probe_keeps_output_when_the_login_wait_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agy");
        let printed = dir.path().join("printed");
        // It prints, says so through `printed`, then waits for a code that never comes. The
        // probe is stopped only once it has printed: no wall-clock budget to lose under load
        // (#289, #323).
        crate::write_script(
            &program,
            &format!(
                "#!/bin/sh\nprintf '%s' '{{\"status\":\"ERROR\",\"response\":\"\",\"error\":\"authentication failed or timed out\"}}'\n: > '{}'\nexec sleep 30\n",
                printed.display()
            ),
        );
        let stop = async {
            while !printed.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let q = probe_once(&program, agy(), "h".into(), stop).await.unwrap();
        assert!(
            q.exhausted && q.windows.is_empty(),
            "the partial output still proves the host is logged out"
        );
    }

    #[tokio::test]
    async fn a_killed_probe_takes_its_process_group_with_it() {
        // #342: a helper the probed program started, holding its stdout open, dies with it.
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("agy");
        let helper = dir.path().join("helper");
        let printed = dir.path().join("printed");
        crate::write_script(
            &program,
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nprintf '%s' '{{\"status\":\"ERROR\",\"response\":\"\",\"error\":\"authentication failed or timed out\"}}'\n: > '{}'\nexec sleep 30\n",
                helper.display(),
                printed.display()
            ),
        );
        let stop = async {
            while !printed.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        assert!(
            probe_once(&program, agy(), "h".into(), stop)
                .await
                .is_some()
        );
        let pid: i32 = std::fs::read_to_string(&helper)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SIGKILL is sent before the probe returns; init reaps the helper soon after. The
        // ceiling only bounds a failure: the helper's own sleep is 30 s.
        let gone = |pid: i32| {
            // SAFETY: signal 0 only checks that the pid exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            let zombie = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .is_ok_and(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim_start()
                        .starts_with('Z')
                });
            !alive || zombie
        };
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !gone(pid) && std::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone(pid), "helper {pid} outlived the probe");
    }

    /// The nudges one host wrote, as `rotate_once` writes them.
    fn rotate_nudges(host: &Host) -> Vec<MsgSent> {
        host.replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == crate::rotate::NUDGE_KIND => Some(m),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn a_coordinator_over_the_threshold_is_nudged_once_per_session() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": 149000 } }
            }),
        );
        let mut warned = false;
        host.rotate_once(&mut warned).await;
        assert!(rotate_nudges(&host).is_empty(), "under the threshold");
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": 151000 } }
            }),
        );
        host.rotate_once(&mut warned).await;
        let nudges = rotate_nudges(&host);
        assert_eq!(nudges.len(), 1, "{nudges:?}");
        assert_eq!(nudges[0].to, root);
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the same session is not nudged twice"
        );
        // The rotation: the old session leaves the pane, the fresh one comes up under the name.
        let by_host = |body| {
            Envelope::new(
                Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                },
                "p",
                body,
            )
            .into_event()
        };
        for e in [
            by_host(Known::AgentDown(crate::event::AgentDown {
                agent: root.into(),
                reason: Some("agent left the pane".into()),
                session: None,
            })),
            by_host(Known::AgentUp(crate::event::AgentUp {
                agent: root.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: AgentState::Working,
                pane: Some("w:1".into()),
            })),
            coordinator_role(root).into_event(),
        ] {
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": "sess-2",
                "context_window": { "current_usage": { "cache_read_input_tokens": 152000 } }
            }),
        );
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            2,
            "the rotated session may trigger anew"
        );
    }

    /// #414: a session that rotated on its own, never nudged, leaves its snapshot over the
    /// threshold behind; the host must not nudge the fresh session from it.
    #[tokio::test]
    async fn a_rotated_session_is_never_nudged_from_its_leftover_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let at = |session: &str, pct: f64| {
            crate::rotate::store_context(
                dir.path(),
                root,
                &json!({
                    "session_id": session,
                    "context_window": { "current_usage": { "cache_read_input_tokens": (pct * 2000.0) as u64 } }
                }),
            )
        };
        at("sess-old", 85.0);
        crate::rotate::retire_session(dir.path(), root);
        let mut warned = false;
        host.rotate_once(&mut warned).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the rotated session's snapshot"
        );
        at("sess-new", 76.0);
        host.rotate_once(&mut warned).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the fresh session may trigger"
        );
    }

    /// A nudge belongs to the incarnation it named. When a fresh coordinator is already up,
    /// the host moves the stale local nudge through `NewIncarnation` before it ever acts on it.
    #[tokio::test]
    async fn a_new_incarnation_resets_a_stale_rotation_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Nudge {
                session: "the-old-incarnation".into(),
                at: Utc::now(),
                why: "context".into(),
            },
        )
        .await
        .unwrap();
        host.rotate_once(&mut false).await;
        assert_eq!(
            crate::rotate::read_rotation(&cfgdir).await.unwrap(),
            crate::rotate::Rotation::Idle { last_attempt: 0 }
        );
    }

    /// The rotation file is machine-local. A coordinator now up on another host is not the new
    /// incarnation of this machine's nudge or swap, however new its fleet session is.
    #[tokio::test]
    async fn a_remote_coordinator_never_completes_this_machines_rotation_file() {
        for rotating in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let cfgdir = dir.path().join("cfg");
            std::fs::create_dir_all(&cfgdir).unwrap();
            std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
            let (host, _fake, _) = fake_host_cfg(
                dir.path(),
                "working",
                "claude",
                ("> ", true),
                Some(cfgdir.clone()),
            )
            .await;
            let remote = "agent:remote/s/coordinator";
            host.replica
                .lock()
                .unwrap()
                .append(
                    &Envelope::new(
                        Actor {
                            kind: ActorKind::Host,
                            id: "host:remote".into(),
                        },
                        "p",
                        Known::AgentUp(crate::event::AgentUp {
                            agent: remote.into(),
                            host: "remote".into(),
                            kind: Some("claude".into()),
                            state: crate::event::AgentState::Idle,
                            pane: Some("w:1".into()),
                        }),
                    )
                    .into_event(),
                )
                .unwrap();
            host.replica
                .lock()
                .unwrap()
                .append(&coordinator_role(remote).into_event())
                .unwrap();
            let old = "the-old-local-incarnation";
            if rotating {
                let pid = std::process::id();
                crate::rotate::update_rotation(
                    &cfgdir,
                    &crate::rotate::RotationEvent::Start {
                        session: old.into(),
                        attempt: 1,
                        agent: "agent:h/s/a".into(),
                        pid,
                        pid_started: crate::rotate::process_started(pid),
                        started: Utc::now(),
                        handover: "handover".into(),
                        pane: "w:1".into(),
                    },
                )
                .await
                .unwrap();
                for step in [
                    crate::rotate::Step::ExitSent {
                        dialog_answered: false,
                    },
                    crate::rotate::Step::OldGone,
                ] {
                    crate::rotate::update_rotation(
                        &cfgdir,
                        &crate::rotate::RotationEvent::Step {
                            attempt: 1,
                            session: old.into(),
                            step,
                        },
                    )
                    .await
                    .unwrap();
                }
            } else {
                crate::rotate::update_rotation(
                    &cfgdir,
                    &crate::rotate::RotationEvent::Nudge {
                        session: old.into(),
                        at: Utc::now(),
                        why: "context".into(),
                    },
                )
                .await
                .unwrap();
            }
            host.rotate_once(&mut false).await;
            let file = crate::rotate::read_rotation(&cfgdir).await.unwrap();
            assert!(
                matches!(
                    file,
                    crate::rotate::Rotation::Nudged { .. } if !rotating
                ) || matches!(
                    file,
                    crate::rotate::Rotation::Rotating { .. } if rotating
                ),
                "the remote incarnation changed the local file: {file:?}"
            );
        }
    }

    /// The host's `agent.down` of `agent`'s session `session`: the old incarnation left.
    fn down_of(agent: &str, session: &str) -> Envelope<Known> {
        Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentDown(crate::event::AgentDown {
                agent: agent.into(),
                reason: Some("agent left the pane".into()),
                session: Some(session.into()),
            }),
        )
    }

    /// #3163 as it happened: the old session left its pane, another session wrote under the
    /// pane's name, the rotation gave up, and that session was gone within the minute.
    #[tokio::test]
    async fn a_coordinator_is_started_once_what_stood_in_its_way_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let records = dir.path().join("claude");
        std::fs::create_dir_all(records.join("sessions")).unwrap();
        let mut other = std::process::Command::new("sh")
            .args(["-c", "read _"])
            .env("CLAUDE_CONFIG_DIR", &records)
            .env("AGENT_FLEET_AGENT", "test-coordinator")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // macOS may hide the environment of a system program: then no name can be read.
        if crate::platform::environ(other.id()).is_none() {
            other.kill().unwrap();
            other.wait().unwrap();
            return;
        }
        std::fs::write(
            records.join(format!("sessions/{}.json", other.id())),
            json!({ "pid": other.id(), "sessionId": "other",
                "startedAt": Utc::now().timestamp_millis() })
            .to_string(),
        )
        .unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "idle",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        host.pretend_hub(true);
        fake.shell_pids
            .lock()
            .unwrap()
            .insert("w:1".into(), DEAD_PID.into());
        let root = "agent:h/s/a";
        let add = |e: Envelope<Known>| host.replica.lock().unwrap().append(&e.into_event());
        add(coordinator_role(root)).unwrap();
        let session = host.view().unwrap().state.session_of(root).unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: std::process::id(),
                pid_started: crate::rotate::process_started(std::process::id()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        let old = crate::ended::Held {
            kind: "claude".into(),
            pid: DEAD_PID,
            started: Utc::now(),
            session: "old".into(),
            folder: records.clone(),
            folder_set: Some(records.display().to_string()),
            program: dir.path().join("claude-program"),
            sees_shells: true,
            marks: [(
                "AGENT_FLEET_AGENT".to_string(),
                "test-coordinator".to_string(),
            )]
            .into(),
        };
        crate::ended::unproved::add(dir.path(), &old).unwrap();
        crate::rotate::fail_rotation(&cfgdir, 1, &session, "may still run".into(), true)
            .await
            .unwrap();
        *fake.left.lock().unwrap() = true;
        add(down_of(root, &session)).unwrap();
        let cards = || {
            let s = host.view().unwrap().state.clone();
            s.asks.values().filter(|a| a.open().is_some()).count()
        };
        let attempt = || async {
            let now = crate::rotate::read_rotation(&cfgdir).await.unwrap();
            now.last_attempt()
        };

        for _ in 0..3 {
            host.rotate_once(&mut false).await;
        }
        assert_eq!(attempt().await, 1, "never a second one beside it");
        let carded = cards();

        drop(other.stdin.take());
        other.wait().unwrap();
        assert_eq!(
            crate::seat::may_start_coordinator(dir.path()),
            crate::seat::MayStart::Yes,
            "nothing stands in the way any more"
        );
        host.rotate_once(&mut false).await;
        assert_eq!((carded, attempt().await), (1, 2), "(cards, attempts)");
    }

    /// The recovery that proves a dead finish child did its work: a fresh local incarnation
    /// after `OldGone` completes the attempt instead of publishing a false failure.
    #[tokio::test]
    async fn a_local_new_incarnation_completes_a_dead_childs_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let old_session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: old_session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: old_session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let up = Envelope::new(
            Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            },
            "p",
            Known::AgentUp(crate::event::AgentUp {
                agent: root.into(),
                host: "h".into(),
                kind: Some("claude".into()),
                state: crate::event::AgentState::Idle,
                pane: Some("w:1".into()),
            }),
        )
        .into_event();
        let new_session = up.id.clone();
        // No `agent.down` of the old session first: a lost down must not wedge the rotation.
        host.replica.lock().unwrap().append(&up).unwrap();
        std::fs::write(crate::rotate::rotating_path(&cfgdir), "handover").unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Done {
                    attempt: 1,
                    new_session: Some(got),
                    ..
                } if got == new_session
            ),
            "the local incarnation completes the rotation"
        );
        assert!(
            !crate::rotate::rotating_path(&cfgdir).exists()
                && cfgdir.join("coordinator-handover.md.used").exists(),
            "the dead child's handover is marked used"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no false rotate.failed"
        );
    }

    /// `OldGone` is proof the agent now in the pane is not the session being rotated away. A
    /// dead child whose replacement herdr already sees is a success even before that agent's
    /// `agent.up` has folded into the fleet replica.
    #[tokio::test]
    async fn a_dead_childs_agent_in_the_pane_completes_without_waiting_for_fleet_up() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let old_session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: old_session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: old_session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        std::fs::write(crate::rotate::rotating_path(&cfgdir), "handover").unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Done {
                    attempt: 1,
                    new_session: None,
                    ..
                }
            ),
            "herdr's agent in the pane is the success proof"
        );
        assert!(
            !crate::rotate::rotating_path(&cfgdir).exists()
                && cfgdir.join("coordinator-handover.md.used").exists(),
            "the dead child's handover is marked used"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no false rotate.failed"
        );
    }

    /// A dead finish child is not a silent lock: the host fails the attempt through the file,
    /// puts the session-and-attempt failure on the fleet record, and tells the coordinator.
    #[tokio::test]
    async fn a_dead_finish_child_is_recovered_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.rotate_once(&mut false).await;
        assert!(matches!(
            crate::rotate::read_rotation(&cfgdir).await.unwrap(),
            crate::rotate::Rotation::Failed { attempt: 1, .. }
        ));
        let events = host.replica.lock().unwrap().all().unwrap();
        let failed = events.iter().find_map(|e| match &e.body {
            Body::Known(Known::RotateFailed(f)) => Some(f),
            _ => None,
        });
        let failed = failed.expect("rotate.failed is on the record");
        assert_eq!(failed.agent, root);
        assert_eq!(failed.session.as_deref(), Some(session.as_str()));
        assert_eq!(failed.attempt, Some(1));
        assert_eq!(failed.at_shell, Some(false));
        assert!(
            events.iter().any(|e| matches!(
                &e.body,
                Body::Known(Known::MsgSent(m))
                    if m.kind == "BLOCKED" && m.text.contains("attempt 1") && m.to == COORDINATOR
            )),
            "the coordinator is told"
        );
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the host-written failure folds"
        );
    }

    /// The file failed an attempt whose `rotate.failed` never reached the record (refused,
    /// lost, or a crash between the write and the report): the record still says `Rotating`
    /// and would drop every later rotation fact. The host says the failure again, once.
    #[tokio::test]
    async fn a_failure_the_record_never_heard_is_published_again_once() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: std::process::id(),
                pid_started: crate::rotate::process_started(std::process::id()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        crate::rotate::fail_rotation(
            &cfgdir,
            1,
            &session,
            "the prompt did not write".into(),
            false,
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        let failures = |host: &Host| {
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_))))
                .count()
        };
        host.rotate_once(&mut false).await;
        assert_eq!(failures(&host), 1, "the lost failure is published again");
        let events = host.replica.lock().unwrap().all().unwrap();
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the record now knows the failure"
        );
        host.rotate_once(&mut false).await;
        assert_eq!(
            failures(&host),
            1,
            "once the record knows, it is not said again"
        );
        let tells = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter(|e| {
                matches!(&e.body, Body::Known(Known::MsgSent(m))
                if m.kind == "BLOCKED" && m.reference == "coordinator-rotate")
            })
            .count();
        assert_eq!(
            tells, 1,
            "the coordinator is told once with the republished failure"
        );
    }

    /// The swap's step is the witness of how far a dead finish child got. Past the old
    /// session's exit with the pane unreadable, the new session may be starting in it:
    /// the host waits for the new incarnation instead of punishing a success. At a proved
    /// shell the seat is empty and the failure is real.
    #[tokio::test]
    async fn a_dead_finish_past_the_exit_is_failed_only_at_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        *fake.blind.lock().unwrap() = true;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
            crate::rotate::Step::Starting { tries: 1 },
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Rotating { attempt: 1, .. }
            ),
            "the pane is busy past the exit: the new session may be starting, no failure yet"
        );
        assert!(
            !host
                .replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "no rotate.failed for a rotation that may have succeeded"
        );
        *fake.left.lock().unwrap() = true;
        *fake.blind.lock().unwrap() = false;
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Vacant { attempt: 1, .. }
            ),
            "at a proved shell the seat is empty: the failure is real"
        );
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(
                    &e.body,
                    Body::Known(Known::MsgSent(m))
                        if m.kind == "BLOCKED"
                            && m.to == COORDINATOR
                            && m.text.contains(crate::rotate::LOOKS_AGAIN)
                )),
            "the coordinator copy says who starts one and waits for the next holder"
        );
    }

    #[tokio::test]
    async fn a_dead_finish_before_the_old_one_is_proved_gone_gives_no_start_command() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        *fake.blind.lock().unwrap() = true;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Step {
                attempt: 1,
                session,
                step: crate::rotate::Step::ExitSent {
                    dialog_answered: false,
                },
            },
        )
        .await
        .unwrap();
        *fake.left.lock().unwrap() = true;
        *fake.blind.lock().unwrap() = false;
        host.rotate_once(&mut false).await;
        let said: Vec<String> = host
            .replica
            .lock()
            .unwrap()
            .all()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.body {
                Body::Known(Known::MsgSent(m)) if m.kind == "BLOCKED" => Some(m.text.clone()),
                _ => None,
            })
            .collect();
        assert!(!said.is_empty(), "the failure is told");
        for text in said {
            assert!(
                text.contains(crate::rotate::LOOKS_AGAIN) && !text.contains("coordinator claude"),
                "{text}"
            );
        }
    }

    /// A dead finish child past the exit with an unreadable pane gets a bounded grace for
    /// the new incarnation to appear. Past it the silence is a failed rotation recovery,
    /// not a wedge.
    #[tokio::test]
    async fn a_dead_finish_unreadable_past_the_exit_is_failed_after_the_incarnation_grace() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        *fake.blind.lock().unwrap() = true;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
            crate::rotate::Step::Starting { tries: 1 },
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(crate::rotate::rotation_path(&cfgdir))
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(
            std::time::SystemTime::now()
                - crate::rotate::INCARNATION_GRACE
                - Duration::from_secs(1),
        ))
        .unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            matches!(
                crate::rotate::read_rotation(&cfgdir).await.unwrap(),
                crate::rotate::Rotation::Vacant { attempt: 1, .. }
            ),
            "past the grace a dead child is recovered even though the pane is unreadable"
        );
        assert!(
            host.replica
                .lock()
                .unwrap()
                .all()
                .unwrap()
                .iter()
                .any(|e| matches!(&e.body, Body::Known(Known::RotateFailed(_)))),
            "the recovery is on the fleet record"
        );
    }

    /// Recovery reports the agent whose attempt died, not whoever holds the coordinator role
    /// when the host notices. Even a role move in between does not lose the failure's fold:
    /// the already accepted start is the proof that attempt was the coordinator's.
    #[tokio::test]
    async fn a_dead_finish_is_reported_for_the_rotating_agent_after_a_role_move() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        let other = "agent:h/s/other";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: DEAD_PID,
                pid_started: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::RotateStarted(crate::event::RotateStarted {
                        agent: root.into(),
                        session: session.clone(),
                        attempt: 1,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(other).into_event())
            .unwrap();
        host.rotate_once(&mut false).await;
        let events = host.replica.lock().unwrap().all().unwrap();
        let failed = events.iter().find_map(|e| match &e.body {
            Body::Known(Known::RotateFailed(f)) => Some(f),
            _ => None,
        });
        let failed = failed.expect("rotate.failed is on the record");
        assert_eq!(
            failed.agent, root,
            "the attempt's agent, not the new holder"
        );
        assert!(
            matches!(
                crate::state::State::fold(&events).rotations[root],
                crate::state::Rotation::Failed { attempt: 1, .. }
            ),
            "the correct attribution also folds after the role move"
        );
    }

    /// The rotation file is the nudge authority: a nudge already recorded there holds even
    /// before its fleet event has folded, and a failure recorded there holds the retry until a
    /// compaction even when the fleet projection has not seen the failure.
    #[tokio::test]
    async fn the_rotation_file_not_its_fleet_projection_gates_a_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": session.clone(),
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Nudge {
                session: session.clone(),
                at: Utc::now(),
                why: "context".into(),
            },
        )
        .await
        .unwrap();
        host.rotate_once(&mut false).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the file's nudged state holds even without a folded rotate.nudged"
        );

        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Start {
                session: session.clone(),
                attempt: 1,
                agent: root.into(),
                pid: 1,
                pid_started: None,
                started: Utc::now(),
                handover: "handover".into(),
                pane: "w:1".into(),
            },
        )
        .await
        .unwrap();
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Fail {
                attempt: 1,
                session: session.clone(),
                reason: "the old session stayed".into(),
                at_shell: false,
                at: Utc::now() - chrono::Duration::minutes(1),
            },
        )
        .await
        .unwrap();
        crate::rotate::retire_session(dir.path(), root);
        host.rotate_once(&mut false).await;
        assert!(
            rotate_nudges(&host).is_empty(),
            "the file's failed state holds the same session back until a compaction or 6 h"
        );
        host.replica
            .lock()
            .unwrap()
            .append(
                &Envelope::new(
                    Actor {
                        kind: ActorKind::Agent,
                        id: root.into(),
                    },
                    "p",
                    Known::AgentSignal(AgentSignal {
                        agent: root.into(),
                        program: "claude".into(),
                        signal: "compacting".into(),
                        detail: None,
                    }),
                )
                .into_event(),
            )
            .unwrap();
        host.rotate_once(&mut false).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "a compaction after the failure re-arms the same session even without a folded rotate.failed"
        );
    }

    /// #458: a rotation in flight is never nudged again.
    #[tokio::test]
    async fn no_rotation_nudge_while_a_rotation_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(
            cfgdir.join("fleet.toml"),
            "[coordinator]\nrotate_at_tokens = 150000\n",
        )
        .unwrap();
        let (host, _fake, _) = fake_host_cfg(
            dir.path(),
            "working",
            "claude",
            ("> ", true),
            Some(cfgdir.clone()),
        )
        .await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let session = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": session,
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        let pid = std::process::id();
        let start = crate::rotate::RotationEvent::Start {
            session: session.clone(),
            attempt: 1,
            agent: root.into(),
            pid,
            pid_started: crate::rotate::process_started(pid),
            started: Utc::now(),
            handover: "handover".into(),
            pane: "w:1".into(),
        };
        crate::rotate::update_rotation(&cfgdir, &start)
            .await
            .unwrap();
        host.rotate_once(&mut false).await;
        assert!(rotate_nudges(&host).is_empty(), "a rotation is in flight");
        for step in [
            crate::rotate::Step::ExitSent {
                dialog_answered: false,
            },
            crate::rotate::Step::OldGone,
        ] {
            crate::rotate::update_rotation(
                &cfgdir,
                &crate::rotate::RotationEvent::Step {
                    attempt: 1,
                    session: session.clone(),
                    step,
                },
            )
            .await
            .unwrap();
        }
        crate::rotate::update_rotation(
            &cfgdir,
            &crate::rotate::RotationEvent::Finish {
                attempt: 1,
                session: session.clone(),
                new_session: Some("sess-2".into()),
            },
        )
        .await
        .unwrap();
        host.replica
            .lock()
            .unwrap()
            .append(&down_of(root, &session).into_event())
            .unwrap();
        host.agent_up(
            "w:1",
            &json!({ "name": "a", "agent": "claude", "agent_status": "working" }),
        )
        .await;
        let fresh = host
            .view()
            .unwrap()
            .state
            .session_of(root)
            .unwrap()
            .to_string();
        crate::rotate::store_context(
            dir.path(),
            root,
            &json!({
                "session_id": fresh,
                "context_window": { "current_usage": { "cache_read_input_tokens": 190000 } }
            }),
        );
        host.rotate_once(&mut false).await;
        assert_eq!(
            rotate_nudges(&host).len(),
            1,
            "the fresh session may be due on its own context"
        );
    }

    #[tokio::test]
    async fn the_default_cap_nudges_over_150k_and_not_under() {
        let dir = tempfile::tempdir().unwrap();
        let cfgdir = dir.path().join("cfg");
        std::fs::create_dir_all(&cfgdir).unwrap();
        std::fs::write(cfgdir.join("fleet.toml"), "").unwrap();
        let (host, _fake, _) =
            fake_host_cfg(dir.path(), "working", "claude", ("> ", true), Some(cfgdir)).await;
        let root = "agent:h/s/a";
        host.replica
            .lock()
            .unwrap()
            .append(&coordinator_role(root).into_event())
            .unwrap();
        let under = |tokens: u64| {
            json!({
                "session_id": "sess-1",
                "context_window": { "current_usage": { "cache_read_input_tokens": tokens } }
            })
        };
        crate::rotate::store_context(dir.path(), root, &under(140_000));
        host.rotate_once(&mut false).await;
        assert!(rotate_nudges(&host).is_empty(), "under the default 150k");
        crate::rotate::store_context(dir.path(), root, &under(160_000));
        host.rotate_once(&mut false).await;
        assert_eq!(rotate_nudges(&host).len(), 1, "over the default cap");
        host.rotate_once(&mut false).await;
        assert_eq!(rotate_nudges(&host).len(), 1, "exactly one");
    }

    #[test]
    fn the_host_reads_each_profiles_claude_account() {
        let dir = tempfile::tempdir().unwrap();
        let machine = dir.path().join("machine");
        std::fs::create_dir(&machine).unwrap();
        std::fs::write(
            machine.join("fleet.toml"),
            r#"session = "s"
brief = "b.md"
[profiles.work]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-work" }
[profiles.elsewhere]
kind = "claude"
env = { CLAUDE_CONFIG_DIR = "~/.claude-elsewhere" }
host = "other"
[[rules]]
profile = "work"
"#,
        )
        .unwrap();
        let checkout = dir.path().join("co");
        std::fs::create_dir(&checkout).unwrap();
        let cfg = Config {
            host: "h".into(),
            session: "s".into(),
            mux: crate::mux::Mux::herdr(dir.path().join("none.sock")),
            replica: dir.path().join("replica.db"),
            data_dir: dir.path().to_path_buf(),
            repos: Vec::new(),
            checkouts: [("o/r".to_string(), checkout)].into_iter().collect(),
            config_dir: Some(machine),
            locks: Vec::new(),
            heavy_root: None,
            lower: false,
            stall_min: 15,
            waiting_min: 10,
            stuck_act: false,
            scratch: None,
        };
        let host = Host::new(
            cfg,
            Client::new(
                "http://127.0.0.1:1",
                "t".into(),
                dir.path().join("spool.jsonl"),
            ),
            Store::open(&dir.path().join("replica.db")).unwrap(),
        );
        let (accounts, complete) = host.claude_account_sources();
        assert!(complete);
        assert_eq!(
            accounts
                .iter()
                .map(|(kind, _)| kind.as_str())
                .collect::<Vec<_>>(),
            ["claude@~/.claude-elsewhere", "claude@~/.claude-work"],
            "an explicit --host can start even a pinned profile here"
        );
        assert!(
            accounts
                .iter()
                .all(|(_, dir)| dir.starts_with(crate::tmpdir::home().unwrap())),
            "{accounts:?}"
        );
    }
}
