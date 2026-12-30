//! `setup` and a host that runs on another hub (#2780). A host takes its hub as it starts and
//! keeps it, and the log that says it reports is shared by every hub of the fleet. So `setup`
//! compares the hubs before it starts or writes anything, and stops where they differ.
//!
//! A hub is told from another one by its port: two addresses of one port may be one hub under
//! two names, or through a tunnel.

use anyhow::Result;

use super::super::{ASK_LIMIT, local, named};
use super::Halt;
use crate::cli::ctx::{Ctx, read_token};
use crate::client::{Client, HubSays};
use crate::fleet_config::{host_hub, host_runs};

/// What is known of the host of this computer, each hub as one URL or a list.
#[derive(Debug, Clone, PartialEq)]
enum Host {
    /// None runs.
    None,
    /// Its own word: what it wrote as it started.
    Says(String),
    /// A host from before it said so: what this instance's hub file holds.
    Filed(String),
    Unknown,
}

#[derive(Debug, PartialEq)]
enum Stop {
    /// The host is on `hub`, which is `up` or not; a hub of this instance runs at `second`, on
    /// another port.
    Elsewhere {
        hub: String,
        up: bool,
        second: Option<String>,
    },
    /// A hub runs, and this call would start another one on its log.
    Second { runs: String },
    /// A host runs, and nothing says on which hub.
    Unknown,
}

fn urls(list: &str) -> impl Iterator<Item = &str> {
    list.split(',').map(str::trim).filter(|u| !u.is_empty())
}

fn port(url: &str) -> Option<u16> {
    reqwest::Url::parse(url).ok()?.port_or_known_default()
}

fn has_port(list: &str, of: &str) -> bool {
    port(of).is_some_and(|p| urls(list).any(|u| port(u) == Some(p)))
}

/// `port_given`: this call says `--port`. `target`: the hub it would use. `answering`: those of
/// the host's and the hub file's addresses where a hub of this instance answers.
fn judge(port_given: bool, target: &str, host: &Host, answering: &[String]) -> Option<Stop> {
    let hub = match host {
        Host::Says(h) | Host::Filed(h) => Some(h.as_str()),
        Host::None | Host::Unknown => None,
    };
    let another = hub.filter(|h| !urls(target).any(|t| has_port(h, t)));
    let elsewhere = |hub: &str| Stop::Elsewhere {
        hub: hub.to_string(),
        up: urls(hub).any(|u| answering.iter().any(|a| a == u)),
        second: answering.iter().find(|u| !has_port(hub, u)).cloned(),
    };
    if !port_given {
        // Only on the host's own word, and only when its hub is gone: a plain `setup` after a
        // run that moved the hub file away from it.
        let said = matches!(host, Host::Says(_));
        let stop = another.filter(|_| said).map(elsewhere);
        return stop.filter(|s| !matches!(s, Stop::Elsewhere { up: true, .. }));
    }
    if let Some(hub) = another {
        return Some(elsewhere(hub));
    }
    if let Some(runs) = answering.iter().find(|u| !has_port(target, u)) {
        // The way on is the host's hub, where that is known: never to the other one.
        return Some(match hub {
            Some(hub) => elsewhere(hub),
            None => Stop::Second { runs: runs.clone() },
        });
    }
    (*host == Host::Unknown).then_some(Stop::Unknown)
}

/// The address a person can give `setup` to use the hub at `list`.
fn command(list: &str) -> String {
    let first = urls(list).next().unwrap_or(list);
    let one = urls(list).find(|u| local(u)).and_then(port);
    match one {
        Some(port) => named(&format!("agent-fleet setup --port {port}")),
        None => named(&format!("agent-fleet --hub {first} setup")),
    }
}

/// The port the fleet may be moved to from the host's `hub`: only where both hubs are of this
/// computer and nothing is a service. A host of a hub elsewhere would be told to start a fleet
/// of its own here. `log_here`: this instance's log is here, so a local address is no tunnel.
fn movable(hub: &str, target: &str, a_service: bool, log_here: bool) -> Option<u16> {
    let here = |list: &str| urls(list).all(local);
    let may = !a_service && log_here && here(hub) && here(target);
    urls(target).find_map(port).filter(|_| may)
}

/// How the person ends `role`'s program.
fn end(ctx: &Ctx, role: &str) -> String {
    match super::service(role, &ctx.cli.instance) {
        // systemd's command, and launchd's.
        Some(start) => {
            let stop = start.replacen(" start ", " stop ", 1);
            format!("`{}`", stop.replacen(" load ", " unload ", 1))
        }
        None => {
            format!("press ctrl-c where it runs (if setup started it, in the pane `fleet {role}`)")
        }
    }
}

fn words(ctx: &Ctx, stop: &Stop, target: &str) -> String {
    const HOST: &str = "The host, the program that starts the agents, runs on this computer";
    let (what, todo) = match stop {
        Stop::Elsewhere { hub, up, second } => {
            let run = command(hub);
            let todo = match second {
                Some(second) => format!(
                    "Another hub of this fleet runs at {second}. End it first: {}. Then run:\n  {run}",
                    end(ctx, "hub")
                ),
                None if *up => format!("That hub runs. Go on with it:\n  {run}"),
                None => {
                    let service = |role| super::service(role, &ctx.cli.instance).is_some();
                    let a_service = service("host") || service("hub");
                    let log_here = ctx.paths.hub_db().exists();
                    let or = movable(hub, target, a_service, log_here).map(|port| {
                        format!(
                            "\n\nOr move the fleet to port {port}. End the host first: {}. Then \
                             run:\n  {}",
                            end(ctx, "host"),
                            command(target)
                        )
                    });
                    format!("Start that hub again:\n  {run}{}", or.unwrap_or_default())
                }
            };
            let keeps = "It keeps that hub until it is started again.";
            (format!("{HOST} and uses the hub at {hub}. {keeps}"), todo)
        }
        Stop::Second { runs } => (
            format!(
                "The fleet's hub already runs at {runs}. This run would start a second one beside \
                 it."
            ),
            format!("Go on with the one that runs:\n  {}", command(runs)),
        ),
        Stop::Unknown => (
            format!("{HOST}, and setup cannot tell which hub it uses."),
            format!(
                "End it: {}. Then run:\n  {}",
                end(ctx, "host"),
                command(target)
            ),
        ),
    };
    format!("setup stopped and changed nothing.\n\n{what}\n\n{todo}")
}

/// A hub of this instance answers at `url`.
async fn answers(ctx: &Ctx, url: &str) -> bool {
    let Ok(token) = read_token(ctx) else {
        return false;
    };
    let client = Client::new(url, token, ctx.paths.spool());
    matches!(client.hub_says(ASK_LIMIT).await, HubSays::State(_))
}

/// Stops the run where [`judge`] says so. Reads only.
pub(super) async fn refuse(ctx: &Ctx, port_given: bool) -> Result<()> {
    let dir = &ctx.paths.dir;
    let says = host_hub(dir);
    if !port_given && says.is_none() {
        return Ok(());
    }
    let target = ctx.cli.hub.clone().unwrap_or_else(|| ctx.paths.hub_url());
    let file = std::fs::read_to_string(ctx.paths.hub_file()).ok();
    let file = file.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    let host = match (says, &file) {
        (Some(hub), _) => Host::Says(hub),
        // A free lock is taken for no host. One from before the lock, or between two starts, is
        // not seen; its hub, if it runs, is still caught.
        _ if !host_runs(dir)? => Host::None,
        (None, Some(file)) => Host::Filed(file.clone()),
        (None, None) => Host::Unknown,
    };
    let known = match &host {
        Host::Says(h) | Host::Filed(h) => h.as_str(),
        _ => "",
    };
    let mut ask: Vec<&str> = urls(known)
        .chain(file.iter().flat_map(|f| urls(f)))
        .collect();
    ask.sort_unstable();
    ask.dedup();
    let mut answering = Vec::new();
    for url in ask {
        if answers(ctx, url).await {
            answering.push(url.to_string());
        }
    }
    match judge(port_given, &target, &host, &answering) {
        Some(stop) => Err(Halt::told(
            "the host and this run are on two hubs",
            words(ctx, &stop, &target),
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(u: &str) -> Host {
        Host::Says(u.into())
    }

    fn at(port: u16) -> String {
        format!("http://127.0.0.1:{port}")
    }

    fn elsewhere(hub: &str, up: bool, second: Option<u16>) -> Option<Stop> {
        Some(Stop::Elsewhere {
            hub: hub.into(),
            up,
            second: second.map(at),
        })
    }

    #[test]
    fn a_move_is_offered_only_where_all_is_here() {
        let (old, new) = (at(1), at(2));
        assert_eq!(movable(&old, &new, false, true), Some(2));
        assert_eq!(movable("http://localhost:1", &new, false, true), Some(2));
        for hub in ["http://far:1", "http://127.0.0.1:1,http://far:1"] {
            assert_eq!(movable(hub, &new, false, true), None, "{hub}");
        }
        assert_eq!(movable(&old, "http://far:2", false, true), None);
        assert_eq!(movable(&old, &new, true, true), None);
        // A local address with no log here: a tunnel to a hub elsewhere.
        assert_eq!(movable(&old, &new, false, false), None);
    }

    #[test]
    fn with_port() {
        let old = at(1);
        let ask = |target: u16, host: &Host, answering: &[u16]| {
            let answering: Vec<String> = answering.iter().map(|p| at(*p)).collect();
            judge(true, &at(target), host, &answering)
        };
        // The same port again, under any name of it, or in a list.
        for host in [
            old.as_str(),
            "http://localhost:1",
            "http://[::1]:1",
            "http://this-box:1",
            "http://far:9,http://127.0.0.1:1",
        ] {
            assert_eq!(ask(1, &says(host), &[]), None, "{host}");
        }
        for host in [says(&old), Host::Filed(old.clone())] {
            assert_eq!(ask(2, &host, &[]), elsewhere(&old, false, None));
            // The hub that is there is the host's own.
            assert_eq!(ask(2, &host, &[1]), elsewhere(&old, true, None));
            // A second one runs beside it, whichever port is asked for.
            assert_eq!(ask(2, &host, &[2]), elsewhere(&old, false, Some(2)));
            assert_eq!(ask(1, &host, &[2]), elsewhere(&old, false, Some(2)));
            assert_eq!(ask(1, &host, &[1, 2]), elsewhere(&old, true, Some(2)));
        }
        assert_eq!(ask(2, &Host::None, &[]), None);
        assert_eq!(ask(2, &Host::None, &[1]), Some(Stop::Second { runs: old }));
        assert_eq!(ask(1, &Host::None, &[1]), None);
        assert_eq!(ask(2, &Host::Unknown, &[]), Some(Stop::Unknown));
    }

    #[test]
    fn without_port_only_the_hosts_own_word_with_its_hub_gone() {
        let old = at(1);
        let ask = |host: Host, answering: &[String]| judge(false, &at(2), &host, answering);
        assert_eq!(ask(says(&old), &[]), elsewhere(&old, false, None));
        assert_eq!(ask(says(&old), &[at(2)]), elsewhere(&old, false, Some(2)));
        assert_eq!(ask(says(&old), std::slice::from_ref(&old)), None);
        assert_eq!(ask(says("http://this-box:2"), &[]), None);
        assert_eq!(ask(Host::Filed(old.clone()), &[]), None);
        assert_eq!(ask(Host::Unknown, &[]), None);
        assert_eq!(ask(Host::None, &[]), None);
    }
}
