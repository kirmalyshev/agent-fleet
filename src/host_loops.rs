//! What `agent-fleet host` runs: the host with its own loops (`host::run`), and beside them the
//! loops of the modules built on it. The host names none of those modules.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::client::Client;
use crate::host::{Config, Host};

/// `hub_db` is where this machine's hub keeps its log, when it has one; `tick` are the arguments
/// that start `coordinator tick` against the hub this host was given.
pub async fn run(
    cfg: Config,
    settled: crate::since::Settled,
    client: Client,
    hub_db: PathBuf,
    tick: Vec<String>,
    instance: String,
) -> Result<()> {
    let above = |host| loops(host, hub_db, tick, instance);
    crate::host::run(cfg, settled, client, above).await
}

/// Ends when one of them stops, which none is meant to do.
async fn loops(
    host: Arc<Host>,
    hub_db: PathBuf,
    tick: Vec<String>,
    instance: String,
) -> Result<()> {
    tokio::spawn(crate::host::panes_loop(host.clone(), instance));
    tokio::select! {
        r = tokio::spawn(crate::watch::watch_loop(host.clone())) => bail!("the watch tick stopped: {r:?}"),
        r = tokio::spawn(requests_loop(host.clone())) => bail!("spawning stopped: {r:?}"),
        r = tokio::spawn(crate::load_watch::watch_loop(host.clone())) => bail!("the load watch stopped: {r:?}"),
        r = tokio::spawn(crate::machine_watch::watch_loop(host.clone())) => bail!("the machine watch stopped: {r:?}"),
        r = tokio::spawn(crate::battery::watch_loop(host.clone())) => bail!("the battery watch stopped: {r:?}"),
        r = tokio::spawn(crate::update::update_loop(host.clone())) => bail!("self-update stopped: {r:?}"),
        r = tokio::spawn(crate::tick::pr_end_loop(host.clone())) => bail!("PR watching stopped: {r:?}"),
        r = tokio::spawn(crate::tick::scheduled::loop_on(host.clone(), hub_db, tick)) => bail!("the coordinator tick stopped: {r:?}"),
    }
}

/// Every 5 s each context serves what the log asks of this host, one after the other: spawns
/// first. Polls the replica; `host.wake` stays for the doorbell loop alone.
async fn requests_loop(host: Arc<Host>) {
    let mut spawns_seen = crate::spawn::Seen::default();
    let mut warned: HashSet<String> = HashSet::new();
    let mut stuck_seen = crate::stuck::Seen::default();
    let mut agy_logs = crate::stuck::AgyLogs::default();
    let mut devin_logs = crate::stuck::DevinLogs::default();
    let mut retire_served = crate::retire::Served::load(&host.cfg.data_dir);
    let mut sweep_seen: HashSet<String> = HashSet::new();
    let mut adopt_seen: HashSet<String> = HashSet::new();
    let mut rename_failed = HashMap::new();
    let mut successions_failed = HashMap::new();
    let mut merge_seen: HashSet<String> = HashSet::new();
    let mut merge_terminal_seen: HashSet<String> = HashSet::new();
    let mut review_warned: HashSet<String> = HashSet::new();
    let mut review_open_checks = std::collections::BTreeMap::new();
    let mut chores_seen = crate::chores::Seen::default();
    let mut leads_seen = crate::standing::Seen::default();
    let mut queued_seen = crate::queued::Seen::default();
    let mut leftovers_seen = crate::leftovers::Seen::default();
    let mut old_seen = crate::leftovers::old::Seen::default();
    let mut giveups_taken = crate::leftovers::Taken::new();
    let mut advice_seen = crate::lead_watch::Seen::default();
    let mut rest_seen = crate::idle_watch::Seen::default();
    let mut orphans_seen = crate::host::orphans::Seen::default();
    let mut gates_seen = crate::host::gate_green::Seen::default();
    let mut unsure_seen = crate::host::unsure::Seen::default();
    let mut unblocked_told = crate::idle::UnblockedTold::default();
    let mut whose_told = HashSet::new();
    let mut profiles_told = HashSet::new();
    let mut windows_told = HashSet::new();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        // A self-update restart is waiting for the work in flight: start none.
        if host.is_draining() {
            continue;
        }
        let view = match host.view() {
            Ok(v) => v,
            Err(err) => {
                eprintln!("agent-fleet host: replica: {err}");
                continue;
            }
        };
        let (state, events) = (&view.state, &view.events);
        // Ahead of spawning: a spawn waits while the unit is on its way. It can hold this loop for
        // up to 25 s (10 to ask, 15 to start), three times at most.
        if let Some(line) = host.cfg.mux.start_skipped_unit().await {
            eprintln!("agent-fleet host: {line}");
        }
        crate::spawn::serve(&host, state, events, &mut spawns_seen).await;
        crate::retire::serve(&host, &mut retire_served).await;
        crate::leftovers::serve_giveups(&host, &mut giveups_taken).await;
        host.restarts_serve().await;
        host.seat_move_serve();
        crate::retire::serve_sweeps(&host, &mut sweep_seen).await;
        crate::adopt::serve(&host, events, &mut adopt_seen).await;
        host.handoffs_left(state).await;
        host.successions(state, &mut successions_failed).await;
        crate::spawn::close_kept(&host, state).await;
        host.renamed(state, &mut rename_failed).await;
        crate::merge::serve(&host, &mut merge_seen, &mut merge_terminal_seen);
        crate::stuck::agy_logs(&host, state, &mut agy_logs).await;
        crate::stuck::devin_logs(&host, state, &mut devin_logs).await;
        host.run_failures(state).await;
        host.program_screens(state).await;
        crate::idle::watch_keys(&host, state).await;
        host.background_jobs(state).await;
        crate::stuck::handoffs(&host, state, events, &mut warned).await;
        crate::stuck::tell_held_profiles(&host, state, &mut profiles_told).await;
        crate::stuck::tell_changed_windows(&host, state, &mut windows_told).await;
        crate::stuck::stuck(&host, state, events, &mut stuck_seen).await;
        crate::idle::still_waiting(&host, state).await;
        crate::idle::tell_unblocked(&host, state, &mut unblocked_told).await;
        crate::idle::tell_whose(&host, state, &mut whose_told).await;
        crate::idle::idle(&host, state).await;
        crate::slow::slow(&host, state, events).await;
        crate::slow::tell_trusted(&host, state).await;
        // A missing standing lead goes ahead of reviewers and the queue (#1265).
        crate::standing::serve(&host, state, &mut leads_seen).await;
        crate::review::serve(&host, state, &mut review_warned, &mut review_open_checks).await;
        crate::chores::serve(&host, state, &mut chores_seen).await;
        crate::queued::serve(&host, state, &mut queued_seen).await;
        crate::leftovers::serve(&host, state, &mut leftovers_seen).await;
        crate::leftovers::old::serve(&host, &mut old_seen);
        // Ahead of the rings about work nobody has, which leave out what it ended.
        crate::host::gate_green::serve(&host, state, &mut gates_seen).await;
        crate::lead_watch::serve(&host, state, &mut advice_seen).await;
        crate::idle_watch::serve(&host, &mut rest_seen, &gates_seen.found);
        crate::host::orphans::serve(&host, state, &mut orphans_seen).await;
        crate::host::unsure::serve(&host, state, &mut unsure_seen).await;
    }
}
