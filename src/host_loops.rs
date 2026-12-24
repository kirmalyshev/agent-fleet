//! What `agent-fleet host` runs: the host with its own loops (`host::run`), and beside them the
//! loops of the modules built on it. The host names none of those modules.

use std::sync::Arc;

use anyhow::{Result, bail};

use crate::client::Client;
use crate::host::{Config, Host};

pub async fn run(cfg: Config, client: Client) -> Result<()> {
    crate::host::run(cfg, client, loops).await
}

/// Ends when one of them stops, which none is meant to do.
async fn loops(host: Arc<Host>) -> Result<()> {
    tokio::select! {
        r = tokio::spawn(crate::watch::watch_loop(host.clone())) => bail!("the watch tick stopped: {r:?}"),
        r = tokio::spawn(crate::spawn::spawn_loop(host.clone())) => bail!("spawning stopped: {r:?}"),
        r = tokio::spawn(crate::update::update_loop(host.clone())) => bail!("self-update stopped: {r:?}"),
        r = tokio::spawn(crate::tick::pr_end_loop(host.clone())) => bail!("PR watching stopped: {r:?}"),
    }
}
