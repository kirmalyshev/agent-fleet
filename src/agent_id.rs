//! Agent ids, `agent:<host>/<session>/<name>`: the short name, the host part, and the prefix of
//! one session's ids. A leaf: pure fns that use no crate module, so the reducer may call them.

use std::path::Path;

pub(crate) fn short(id: &str) -> &str {
    // An address on another hub (#2570) is never shortened to a name a local agent may hold.
    if peer_of(id).is_some() {
        return id;
    }
    id.rsplit('/').next().unwrap_or(id)
}

/// The peer's name in `peer:<peer>` or `peer:<peer>/<name>`: another hub, or an agent on one
/// (#2570).
pub(crate) fn peer_of(id: &str) -> Option<&str> {
    let peer = id.strip_prefix("peer:")?.split('/').next()?;
    (!peer.is_empty()).then_some(peer)
}

/// The host part of `agent:<host>/<session>/<name>`.
pub(crate) fn agent_host(id: &str) -> Option<&str> {
    id.strip_prefix("agent:")?.split('/').next()
}

/// The host and session of `agent:<host>/<session>/<name>`, neither empty.
pub(crate) fn agent_place(id: &str) -> Option<(&str, &str)> {
    let mut parts = id.strip_prefix("agent:")?.split('/');
    let (host, session) = (parts.next()?, parts.next()?);
    (!host.is_empty() && !session.is_empty()).then_some((host, session))
}

/// The id prefix for this host agent's agents: `agent:<host>/<session>/`. Two `agent-fleet
/// host` processes on one machine serve different sessions; only mine are mine.
pub(crate) fn agent_prefix(host: &str, session: &str) -> String {
    format!("agent:{host}/{session}/")
}

/// Whether two ids name the same session and name, whatever their host part: the id a host's
/// `spawn.result` names for the agent it ran may spell the host otherwise than the request (#883).
pub(crate) fn same_slot(a: &str, b: &str) -> bool {
    let rest = |id: &str| {
        id.strip_prefix("agent:")?
            .split_once('/')
            .map(|(_, r)| r.to_string())
    };
    a == b || rest(a).is_some_and(|r| rest(b).is_some_and(|q| q == r))
}

/// The herdr session the environment `var` puts us in; `None` outside herdr, where nothing is
/// guessed. herdr sets no `HERDR_SESSION` in its default session (#146), so inside it (a socket
/// or a pane variable) a missing name is read from the socket, which for a named session sits at
/// `…/sessions/<name>/herdr.sock`, and is `default` otherwise (#1726).
pub(crate) fn session_here(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |k| var(k).filter(|v| !v.is_empty());
    if let Some(name) = set("HERDR_SESSION") {
        return Some(name);
    }
    let Some(sock) = set("HERDR_SOCKET_PATH") else {
        return set("HERDR_PANE_ID").map(|_| "default".into());
    };
    let mut up = Path::new(&sock).ancestors().skip(1);
    let dir = up.next().and_then(Path::file_name);
    let named = up.next().and_then(Path::file_name) == Some("sessions".as_ref());
    Some(match dir.and_then(|d| d.to_str()) {
        Some(name) if named => name.into(),
        _ => "default".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_slot_ignores_only_the_host_part() {
        assert!(same_slot("agent:h/s/n", "agent:h2/s/n"));
        assert!(!same_slot("agent:h/s/n", "agent:h/s2/n"));
        assert!(!same_slot("agent:h/s/n", "agent:h/s/m"));
    }

    #[test]
    fn short_is_the_last_path_part_of_every_id_shape() {
        assert_eq!(short("agent:h/s/n"), "n");
        assert_eq!(short("s/n"), "n", "no host prefix");
        assert_eq!(short("n"), "n", "no slash: the id itself");
        assert_eq!(short("agent:h"), "agent:h", "no slash: the id itself");
        assert_eq!(short(""), "");
        assert_eq!(short("agent:h/s/"), "", "a trailing slash leaves no name");
    }

    #[test]
    fn an_address_on_another_hub_names_its_peer_and_stays_whole() {
        assert_eq!(peer_of("peer:b/lead"), Some("b"));
        assert_eq!(peer_of("peer:b"), Some("b"), "the hub itself");
        for id in ["peer:", "peer:/lead", "agent:h/s/n", "lead"] {
            assert_eq!(peer_of(id), None, "{id}");
        }
        assert_eq!(short("peer:b/lead"), "peer:b/lead");
    }

    #[test]
    fn agent_host_is_the_part_before_the_first_slash_of_an_agent_id() {
        assert_eq!(agent_host("agent:h/s/n"), Some("h"));
        assert_eq!(agent_host("agent:h"), Some("h"), "no slash");
        assert_eq!(agent_host("agent:"), Some(""));
        assert_eq!(agent_host("agent:/s/n"), Some(""));
        assert_eq!(agent_host("h/s/n"), None, "no agent: prefix");
        assert_eq!(agent_host("coordinator"), None);
        assert_eq!(agent_host(""), None);
    }

    #[test]
    fn agent_place_needs_a_host_and_a_session() {
        assert_eq!(agent_place("agent:h/s/n"), Some(("h", "s")));
        assert_eq!(agent_place("agent:h/s"), Some(("h", "s")), "no name");
        for id in [
            "agent:h",
            "agent:/s/n",
            "agent:h//n",
            "h/s/n",
            "coordinator",
            "",
        ] {
            assert_eq!(agent_place(id), None, "{id}");
        }
    }

    #[test]
    fn an_id_under_agent_prefix_gives_back_its_name_and_host() {
        let p = agent_prefix("h", "s");
        assert_eq!(p, "agent:h/s/");
        let id = format!("{p}n");
        assert_eq!(short(&id), "n");
        assert_eq!(agent_host(&id), Some("h"));
        assert!(id.starts_with(&agent_prefix("h", "s")));
        assert!(!id.starts_with(&agent_prefix("h", "s2")));
    }

    #[test]
    fn a_missing_session_name_is_read_only_inside_herdr() {
        let here = |vars: &[(&str, &str)]| {
            session_here(|k| {
                let v = vars.iter().find(|(n, _)| *n == k)?;
                Some(v.1.to_string())
            })
        };
        let default = Some("default".to_string());
        assert_eq!(here(&[]), None, "outside herdr");
        assert_eq!(here(&[("HERDR_ENV", "1")]), None, "no socket or pane");
        assert_eq!(here(&[("HERDR_PANE_ID", "w:1")]), default);
        assert_eq!(
            here(&[("HERDR_SOCKET_PATH", "/c/herdr/herdr.sock")]),
            default
        );
        let named = ("HERDR_SOCKET_PATH", "/c/herdr/sessions/web/herdr.sock");
        assert_eq!(here(&[named]).as_deref(), Some("web"), "never default");
        assert_eq!(here(&[named, ("HERDR_SESSION", "s")]).as_deref(), Some("s"));
        assert_eq!(here(&[("HERDR_SESSION", "")]), None);
    }
}
