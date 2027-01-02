//! The host's word about a claude here whose guard cannot be found (`crate::guards`): such an
//! agent may not be able to run a command, so it cannot say it itself.

use super::*;
use crate::guards::look;
use crate::lean::guard::Found;

/// The agents somebody was told of, and whether by the card; kept over a restart of the host.
const TOLD: &str = "guards-told.json";

impl Host {
    /// One message per lead, and one card where nobody would hear it, for each guard gone at two
    /// scans in a row: an install takes the file away for a moment. Said again only after it
    /// was found in between.
    pub(super) async fn watch_guards(&self, procs: &scan::Procs) {
        let Ok(view) = self.view() else { return };
        let state = &view.state;
        let data = &self.cfg.data_dir;
        let ours = self.agent_id("");
        let mut seen = look(state, &self.cfg.host, data, procs);
        seen.retain(|id, _| id.starts_with(&ours));
        let mut told: BTreeMap<String, bool> = std::fs::read(data.join(TOLD))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let before = told.clone();
        // One whose PATH cannot be read is neither gone nor back.
        told.retain(|a, _| {
            (seen.get(a)).is_some_and(|s| matches!(s.found, None | Some(Found::Nowhere)))
        });
        let gone: BTreeSet<String> = seen
            .iter()
            .filter(|(_, s)| s.found == Some(Found::Nowhere))
            .map(|(id, _)| id.clone())
            .collect();
        let twice: Vec<String> = {
            let mut last = self.guards_gone.lock().unwrap();
            let twice = gone.intersection(&last).cloned().collect();
            *last = gone;
            twice
        };
        let now = Utc::now();
        // Who hears it (`None`: a card), and the agents by what is wrong with them.
        let mut by: BTreeMap<Option<String>, BTreeMap<String, Vec<String>>> = BTreeMap::new();
        for id in twice.into_iter().filter(|id| !told.contains_key(id)) {
            let Some(why) = seen[&id].words(&id) else {
                continue;
            };
            let mut to = Vec::new();
            if !crate::stuck::nobody_above(state, &id, now) {
                to.extend(self.at_shell_leads(&id).into_iter().map(Some));
            }
            if to.is_empty() {
                to.push(None);
            }
            for to in to {
                let agents = by.entry(to).or_default().entry(why.clone()).or_default();
                agents.push(id.clone());
            }
        }
        let cause = format!("guard:{}", ours);
        let open = state
            .asks
            .iter()
            .find(|(_, a)| (a.open()).is_some_and(|a| a.cause.as_deref() == Some(&cause)))
            .map(|(id, _)| id.clone());
        for (to, whys) in by {
            let card = to.is_none();
            let text = whys
                .iter()
                .map(|(why, agents)| {
                    let names: Vec<&str> = agents.iter().map(|a| short(a)).collect();
                    format!("{}: {why}", names.join(", "))
                })
                .collect::<Vec<_>>()
                .join("\n");
            let body = match to {
                Some(to) => Known::MsgSent(MsgSent {
                    to,
                    kind: "BLOCKED".into(),
                    reference: "guard".into(),
                    text: format!(
                        "the fleet's guard cannot be found on {}:\n{text}",
                        self.cfg.host
                    ),
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }),
                // The one that stands speaks for this computer.
                None if open.is_some() => {
                    told.extend(whys.into_values().flatten().map(|id| (id, true)));
                    continue;
                }
                None => guard_card(&self.cfg.host, text, cause.clone()),
            };
            if self.publish(self.presence(body)).await {
                told.extend(whys.into_values().flatten().map(|id| (id, card)));
            }
        }
        if let Some(card) = open
            && !told.values().any(|by_card| *by_card)
        {
            let body = Known::AskWithdrawn(crate::event::AskWithdrawn {
                answer: None,
                reason: "the fleet's guard is found again, or its agent is gone".into(),
                standing: None,
                quoted: None,
            });
            self.publish(self.presence(body).re(card)).await;
        }
        if told != before
            && let Err(e) = serde_json::to_vec(&told)
                .map_err(std::io::Error::from)
                .and_then(|b| crate::files::write_private(data, TOLD, &b))
        {
            eprintln!("agent-fleet host: {}: {e}", data.join(TOLD).display());
        }
    }
}

fn guard_card(host: &str, text: String, cause: String) -> Known {
    Known::AskRaised(crate::event::AskRaised {
        goal_yes: None,
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
        note_options: vec![],
        not_urgent: false,
        rule: Some("only a person can clear it".into()),
        why: Some("No agent can be told of this one, and it cannot mend this by itself.".into()),
        lead: None,
        reference: None,
        question: format!("The fleet's guard cannot be found on {host}. Put it back?"),
        options: Vec::new(),
        recommendation: Some(
            "Do what the text below says. The card goes by itself once the guard is found.".into(),
        ),
        context: Some(text),
        cause: Some(cause),
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::host_on_fake;
    use super::*;
    use crate::guards::tests::{running, with_guard};

    const AGENT: &str = "agent:h/s/a";

    fn events(host: &Host) -> Vec<Event> {
        host.replica.lock().unwrap().all().unwrap()
    }

    fn told(host: &Host) -> Vec<(String, String)> {
        let of = |e: Event| match e.body {
            Body::Known(Known::MsgSent(m)) if m.reference == "guard" => Some((m.to, m.text)),
            _ => None,
        };
        events(host).into_iter().filter_map(of).collect()
    }

    fn cards(host: &Host) -> (usize, usize) {
        let all = events(host);
        let count = |f: fn(&Known) -> bool| {
            let known = all.iter().filter_map(|e| match &e.body {
                Body::Known(k) => Some(k),
                _ => None,
            });
            known.filter(|k| f(k)).count()
        };
        (
            count(|k| matches!(k, Known::AskRaised(_))),
            count(|k| matches!(k, Known::AskWithdrawn(_))),
        )
    }

    #[tokio::test]
    async fn a_lead_hears_once_of_a_guard_gone_at_two_scans() {
        let d = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(d.path(), "idle").await;
        let lead = Known::AgentUp(AgentUp {
            agent: "agent:h/s/lead".into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w:9".into()),
        });
        let lead = host.presence(lead).into_event();
        host.replica.lock().unwrap().append(&lead).unwrap();
        let guard = d.path().join("bin/agent-fleet");
        let (_program, procs) = running(d.path(), AGENT, &with_guard(&guard), "/none");
        host.watch_guards(&procs).await;
        assert!(
            told(&host).is_empty(),
            "an install takes it away for a moment"
        );
        for _ in 0..3 {
            host.watch_guards(&procs).await;
        }
        let said = told(&host);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].1.contains("a: it can run no command"), "{said:?}");
        assert_eq!(cards(&host), (0, 0));

        // Back, and gone once more: that is a new loss.
        std::fs::create_dir(d.path().join("bin")).unwrap();
        crate::write_script(&guard, "#!/bin/sh\n");
        host.watch_guards(&procs).await;
        std::fs::remove_file(&guard).unwrap();
        host.watch_guards(&procs).await;
        assert_eq!(told(&host).len(), 1);
        host.watch_guards(&procs).await;
        assert_eq!(told(&host).len(), 2);
    }

    #[tokio::test]
    async fn with_somebody_above_but_no_lead_to_tell_it_is_a_card_that_stays() {
        let d = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(d.path(), "idle").await;
        let other = "agent:h/s/b";
        let up = Known::AgentUp(AgentUp {
            agent: other.into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w:9".into()),
        });
        let root = super::super::tests::coordinator_role;
        for e in [host.presence(up), root(AGENT), root(other)] {
            let e = e.into_event();
            host.replica.lock().unwrap().append(&e).unwrap();
        }
        let view = host.view().unwrap();
        assert!(!crate::stuck::nobody_above(&view.state, AGENT, Utc::now()));
        assert!(host.at_shell_leads(AGENT).is_empty());
        let guard = d.path().join("bin/agent-fleet");
        let (_program, procs) = running(d.path(), AGENT, &with_guard(&guard), "/none");
        for _ in 0..4 {
            host.watch_guards(&procs).await;
        }
        assert_eq!(cards(&host), (1, 0));
    }

    #[tokio::test]
    async fn with_nobody_above_it_is_one_card_that_goes_when_the_guard_is_back() {
        let d = tempfile::tempdir().unwrap();
        let (host, _fake, _) = host_on_fake(d.path(), "idle").await;
        let role = super::super::tests::coordinator_role(AGENT).into_event();
        host.replica.lock().unwrap().append(&role).unwrap();
        let guard = d.path().join("bin/agent-fleet");
        let (_program, procs) = running(d.path(), AGENT, &with_guard(&guard), "/none");
        for _ in 0..4 {
            host.watch_guards(&procs).await;
        }
        assert_eq!(cards(&host), (1, 0));
        assert!(told(&host).is_empty());
        std::fs::create_dir(d.path().join("bin")).unwrap();
        crate::write_script(&guard, "#!/bin/sh\n");
        for _ in 0..2 {
            host.watch_guards(&procs).await;
        }
        assert_eq!(cards(&host), (1, 1));
    }
}
