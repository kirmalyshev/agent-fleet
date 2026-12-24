//! Agent ids, `agent:<host>/<session>/<name>`: the short name, the host part, and the prefix of
//! one session's ids. A leaf: pure fns that use no crate module, so the reducer may call them.

pub(crate) fn short(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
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
}
