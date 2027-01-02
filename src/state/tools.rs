//! What each up agent was started with and without (`agent.tools`, #3377): names only.

use super::*;

/// The state's own type, not the event's: an older binary loads a newer snapshot, so this one
/// takes fields it does not know. `None`: the host could not tell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Tools {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub servers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folders: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<LeftOut>,
    pub at: DateTime<Utc>,
}

/// One tool the agent does not have, and the setting that took it away.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LeftOut {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setting: Option<String>,
}

impl Tools {
    fn of(d: &crate::event::AgentTools, at: DateTime<Utc>) -> Self {
        let left = |w: &crate::event::Without| LeftOut {
            name: w.name.clone(),
            setting: w.setting.clone(),
        };
        Self {
            profile: d.profile.clone(),
            model: d.model.clone(),
            permissions: d.permissions.clone(),
            browser: d.browser.clone(),
            servers: d.servers.clone(),
            folders: d.folders.clone(),
            without: d.without.iter().map(left).collect(),
            at,
        }
    }
}

impl State {
    /// Only the host the agent runs on says it, and only of the session that is up: what an
    /// earlier start had changes nothing.
    // A `match`, as the test that compares a fold's arms with its dispatch reads arms.
    #[allow(clippy::single_match)]
    pub(super) fn fold_tools(&mut self, e: &Event, k: &Known) {
        match k {
            Known::AgentTools(d) => {
                let now = self.agents.get(&d.agent);
                if e.actor.id != format!("host:{}", d.host)
                    || now.is_none_or(|a| a.host != d.host || a.session != d.session)
                {
                    return;
                }
                self.tools.insert(d.agent.clone(), Tools::of(d, e.ts));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, Envelope};

    const A: &str = "agent:h/s/a";

    fn by(host: &str, body: serde_json::Value) -> Event {
        let actor = Actor {
            kind: ActorKind::Host,
            id: format!("host:{host}"),
        };
        Envelope::new(actor, "p", serde_json::from_value(body).unwrap()).into_event()
    }

    fn up(s: &mut State, pane: &str) -> String {
        let e = by(
            "h",
            serde_json::json!({ "type": "agent.up", "data": { "agent": A, "host": "h",
                "kind": "claude", "state": "idle", "pane": pane } }),
        );
        s.apply(&e);
        e.id
    }

    fn tools(host: &str, session: &str, server: &str) -> Event {
        by(
            host,
            serde_json::json!({ "type": "agent.tools", "data": { "agent": A, "host": host,
                "session": session, "profile": "p", "browser": [], "servers": [server],
                "without": [{ "name": "web", "setting": "profiles.p.browser" }] } }),
        )
    }

    #[test]
    fn what_an_agent_was_started_with_is_its_hosts_word_about_the_session_that_is_up() {
        let mut s = State::default();
        let first = up(&mut s, "w:1");
        s.apply(&tools("h", &first, "db"));
        let got = s.tools[A].clone();
        assert_eq!(got.servers, Some(vec!["db".to_string()]));
        assert_eq!(got.browser, Some(Vec::new()));
        assert_eq!(got.model, None);
        assert_eq!(
            got.without[0].setting.as_deref(),
            Some("profiles.p.browser")
        );
        // Another host, and a session that is not up.
        s.apply(&tools("other", &first, "x"));
        s.apply(&tools("h", "01ARZ3NDEKTSV4RRFFQ69G5FAV", "x"));
        assert_eq!(s.tools[A], got);
        // A new life begins with nothing known, and a late word about the old one stays out.
        let second = up(&mut s, "w:2");
        assert!(s.tools.is_empty());
        s.apply(&tools("h", &first, "db"));
        assert!(s.tools.is_empty());
        s.apply(&tools("h", &second, "logs"));
        assert_eq!(s.tools[A].servers, Some(vec!["logs".to_string()]));
    }

    /// A saved state from before the field loads, and one without tools is written as before.
    #[test]
    fn a_state_without_tools_reads_and_is_written_as_before() {
        let old = serde_json::to_value(State::default()).unwrap();
        assert!(old.get("tools").is_none());
        let read: State = serde_json::from_value(old).unwrap();
        assert!(read.tools.is_empty());
    }
}
