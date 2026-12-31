//! `wait --of <agent>` (#2576): a lead says that an agent of its own rests on purpose.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};

use super::due::{ahead, shown};
use crate::agent_id::short;
use crate::client::Refused;
use crate::*;

/// The longest rest one word may name: a forgotten one must not hide an idle agent for ever.
const LONGEST: Duration = Duration::days(7);

/// The time `--until` names, refused with what is wrong with it.
fn until(text: Option<&str>, now: DateTime<Utc>) -> Result<DateTime<Utc>> {
    let text =
        text.context("say until when: --until 2026-03-02T03:00Z, at most 7 days from now")?;
    let at = ahead(text, now, "the rest ends at a time to come")?;
    if at - now > LONGEST {
        bail!(
            "{text} is more than 7 days from now: name {} at the latest, and say it again then",
            shown(now + LONGEST)
        );
    }
    Ok(at)
}

/// Refuses who may not keep `agent` at rest; the fold would pass the word by in silence.
fn may(s: &State, me: &Actor, agent: &str) -> Result<()> {
    let name = short(agent);
    if me.id == agent {
        bail!("{name} is you: your own wait is `agent-fleet wait \"<why>\"`, without --of");
    }
    if !s.agents.contains_key(agent) {
        bail!("{name} is not up: nobody is rung about it");
    }
    if !s.may_rest(me, agent) {
        bail!("only a lead above {name} or the coordinator says that it rests on purpose");
    }
    Ok(())
}

/// Whether the hub refused the word because it is from before it was read.
fn older(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Refused>()
        .is_some_and(|r| r.message.contains("unknown field `agent`"))
}

/// `wait --of <of>`: `why` until a time, or with neither the end of the word that stands. Sent to
/// the hub or not at all: a word from the spool could come after what ended it, and stand.
pub(crate) async fn wait_of(
    ctx: &Ctx,
    of: &str,
    why: Option<&str>,
    to: Option<&str>,
    now: DateTime<Utc>,
) -> Result<()> {
    // Refused before the hub is asked.
    let word = match why {
        Some(why) if why.trim().is_empty() => bail!("say why it rests"),
        Some(why) => Some((why, until(to, now)?)),
        None => None,
    };
    let s = ctx
        .client()?
        .state()
        .await
        .context("the hub did not answer: nothing written")?;
    let me = ctx.me().await?;
    let s = Ok(s);
    let agent = super::ctx::resolve_in(&s, of)?;
    let s = s?;
    may(&s, &me, &agent)?;
    let name = short(&agent);
    let seen: Vec<_> = (s.blockers.iter())
        .filter(|(_, b)| b.agent.as_deref() == Some(agent.as_str()))
        .map(|(id, _)| id)
        .collect();
    let write = async |body: Known, re: Option<&str>| {
        let mut e = Envelope::new(me.clone(), &ctx.cli.project, body);
        e.re = re.map(str::to_string);
        ctx.client()?.write_unspooled(&e).await
    };
    let resolved = || Known::BlockerResolved(BlockerResolved { note: None });
    let Some((why, at)) = word else {
        for id in &seen {
            write(resolved(), Some(id)).await?;
        }
        match seen.is_empty() {
            true => println!("nobody keeps {name} at rest"),
            false => println!("{name} is kept at rest no longer: you hear of it as of any other"),
        }
        return Ok(());
    };
    let body = BlockerRaised {
        agent: Some(agent.clone()),
        what: why.to_string(),
        owner: None,
        // For a reader that knows no `wake_at` of such a word.
        unblocks_when: Some(shown(at).to_string()),
        wake_at: Some(at),
        pid: None,
        started: None,
    };
    match write(Known::BlockerRaised(body), None).await {
        Err(err) if older(&err) => bail!("this hub is older than the command: nothing written"),
        other => other?,
    }
    // The new word took the place of these in the fold; an older reader needs them ended.
    for id in seen {
        if let Err(err) = write(resolved(), Some(id)).await {
            eprintln!(
                "the new word stands; the earlier one was not ended for older hosts ({err:#}): \
                 agent-fleet unblock {id}"
            );
        }
    }
    println!("{}", answer(name, at));
    Ok(())
}

fn answer(name: &str, at: DateTime<Utc>) -> String {
    format!(
        "{name} rests until {at}: no IDLE about it until then, and the cleanup leaves it.\n\
         Still told: an unread tell, CHANGES, a question, a lost login, a spent limit, an error, a hang.\n\
         A task given to it ends this, and so does: agent-fleet wait --of {name} --clear\n\
         At {at} its lead is told once, and from then on it may be retired.",
        at = shown(at)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    const ROOT: &str = "agent:h/s/root";
    const LEAD: &str = "agent:h/s/lead";
    const W: &str = "agent:h/s/w";
    const OTHER: &str = "agent:h/s/other";

    #[test]
    fn a_rest_ends_at_a_time_to_come_within_seven_days() {
        let now: DateTime<Utc> = "2026-03-01T00:00:00Z".parse().unwrap();
        let latest = until(Some("2026-03-08T00:00Z"), now).unwrap();
        assert_eq!(latest, now + LONGEST);
        for (said, names) in [
            (None, "until when"),
            (Some("the release"), "zone"),
            (Some("2026-03-02T03:00"), "zone"),
            (Some("2026-02-28T03:00Z"), "to come"),
            (Some("2026-03-08T00:01Z"), "2026-03-08T00:00Z at the latest"),
        ] {
            let why = until(said, now).unwrap_err().to_string();
            assert!(why.contains(names), "{said:?}: {why}");
        }
    }

    struct Fleet {
        dir: tempfile::TempDir,
        base: String,
        seed: Client,
    }

    impl Fleet {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let hub = hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap();
            let app = hub::router(hub, "tok".into());
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            std::fs::write(dir.path().join("token"), "tok").unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            let seed = Client::new(&base, "tok".into(), dir.path().join("spool"));
            let f = Self { dir, base, seed };
            for (id, level, lead) in [
                (ROOT, "root-coordinator", None),
                (LEAD, "domain-lead", Some(ROOT)),
                (OTHER, "domain-lead", Some(ROOT)),
                (W, "implementer", Some(LEAD)),
            ] {
                let up = serde_json::json!({"agent": id, "host": "h", "state": "idle"});
                f.put("host:h", "agent.up", up).await;
                let role = serde_json::json!({"agent": id, "level": level, "lead": lead});
                f.put(ROOT, "agent.role", role).await;
            }
            f
        }

        async fn put(&self, by: &str, kind: &str, data: serde_json::Value) {
            let kind_of = match by.starts_with("host:") {
                true => ActorKind::Host,
                false => ActorKind::Agent,
            };
            let actor = Actor {
                kind: kind_of,
                id: by.into(),
            };
            let body = serde_json::json!({"type": kind, "data": data});
            let e = Envelope::new(actor, "p", serde_json::from_value(body).unwrap());
            self.seed.write_unspooled(&e).await.unwrap();
        }

        async fn run(&self, by: &str, words: &[&str]) -> Result<()> {
            let token = self.dir.path().join("token");
            let token = token.to_string_lossy();
            let to = ["agent-fleet", "--hub", &self.base, "--token-file", &token];
            let me = ["--as", by, "--project", "p", "wait"];
            let cli = Cli::try_parse_from(to.iter().chain(&me).chain(words))?;
            let paths = Paths {
                dir: self.dir.path().join("data"),
            };
            super::super::tasks::wait(&Ctx { cli, paths }).await
        }

        async fn words(&self) -> Vec<(String, String)> {
            let s = self.seed.state().await.unwrap();
            let all = s.blockers.values();
            all.map(|b| (b.agent.clone().unwrap_or_default(), b.what.clone()))
                .collect()
        }
    }

    #[tokio::test]
    async fn a_lead_keeps_its_agent_at_rest_and_ends_it() {
        let f = Fleet::new().await;
        let soon = shown(Utc::now() + Duration::hours(3)).to_string();
        let later = shown(Utc::now() + Duration::hours(9)).to_string();
        let keep = async |by, why, to| f.run(by, &["--of", "w", why, "--until", to]).await;
        keep(LEAD, "a trial", &later).await.unwrap();
        keep(ROOT, "another", &soon).await.unwrap();
        assert_eq!(f.words().await, [(W.to_string(), "another".to_string())]);
        let s = f.seed.state().await.unwrap();
        let (_, b) = s.kept(W, Utc::now()).unwrap();
        assert_eq!(b.rests_until().to_string(), soon);
        assert_eq!(b.unblocks_when.as_deref(), Some(soon.as_str()));

        // A wait of the lead's own is another thing: neither ends the other.
        f.run(LEAD, &["the release"]).await.unwrap();
        assert_eq!(f.words().await.len(), 2);
        f.run(LEAD, &["--clear"]).await.unwrap();
        assert_eq!(f.words().await, [(W.to_string(), "another".to_string())]);
        f.run(LEAD, &["--of", "w", "--clear"]).await.unwrap();
        assert!(f.words().await.is_empty());
        f.run(LEAD, &["--of", "w", "--clear"]).await.unwrap();
    }

    #[tokio::test]
    async fn each_refusal_says_why_and_writes_nothing() {
        let f = Fleet::new().await;
        let soon = shown(Utc::now() + Duration::hours(3)).to_string();
        let far = shown(Utc::now() + Duration::days(8)).to_string();
        for (by, words, names) in [
            (
                OTHER,
                vec!["--of", "w", "x", "--until", &soon],
                "only a lead above w",
            ),
            (
                W,
                vec!["--of", "lead", "x", "--until", &soon],
                "only a lead above lead",
            ),
            (W, vec!["--of", "w", "x", "--until", &soon], "is you"),
            (LEAD, vec!["--of", "gone", "x", "--until", &soon], "gone"),
            (
                LEAD,
                vec!["--of", "agent:h/s/gone", "x", "--until", &soon],
                "not up",
            ),
            (LEAD, vec!["--of", "w", "x"], "until when"),
            (LEAD, vec!["--of", "w", " ", "--until", &soon], "say why"),
            (LEAD, vec!["--of", "w", "x", "--until", "tomorrow"], "zone"),
            (LEAD, vec!["--of", "w", "x", "--until", &far], "7 days"),
            (LEAD, vec!["--of", "w"], "give a reason"),
            (OTHER, vec!["--of", "w", "--clear"], "only a lead above w"),
        ] {
            let why = f.run(by, &words).await.unwrap_err().to_string();
            assert!(why.contains(names), "{words:?}: {why}");
        }
        assert!(f.words().await.is_empty());
    }

    #[test]
    fn the_answer_says_what_the_word_does_and_how_it_ends() {
        let said = answer("w", "2026-03-02T03:00:00Z".parse().unwrap());
        for part in [
            "until 2026-03-02T03:00Z",
            "CHANGES",
            "--of w --clear",
            "retired",
        ] {
            assert!(said.contains(part), "{said}");
        }
    }
}
