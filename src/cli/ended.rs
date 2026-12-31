//! `task done` (#3172): a task ends, and what its open issue still needs is said with it:
//! nothing (`--all`), a rest that becomes a task (`--rest`), or that it will not be done
//! (`--given-up`). The same words can follow a task that has ended.

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};

use super::due::{due_at, shown};
use crate::cmdline::sh_quote;
use crate::event::{Dep, RecordState, TaskDue, TaskGoalSet};
use crate::state::{Record, Task};
use crate::*;

/// What `task done` was asked to say.
enum Said {
    Nothing { failed: bool },
    All { no_code: Option<String> },
    Rest(Rest),
    GivenUp { why: String },
}

struct Rest {
    what: String,
    due: Option<DateTime<Utc>>,
    after: Vec<String>,
}

impl Said {
    fn of(ctx: &Ctx, now: DateTime<Utc>) -> Result<(String, Self)> {
        let Cmd::Task {
            cmd:
                TaskCmd::Done {
                    task,
                    failed,
                    all,
                    no_code,
                    rest,
                    due,
                    after,
                    given_up,
                },
        } = &ctx.cli.cmd
        else {
            unreachable!()
        };
        let words = [no_code, rest, given_up];
        if words
            .iter()
            .any(|w| w.as_ref().is_some_and(|w| w.trim().is_empty()))
        {
            bail!("the words are empty: nothing written");
        }
        let said = if let Some(what) = rest {
            if due.is_none() && after.is_empty() {
                bail!("say when the rest comes: --due <time> or --after <task>. Nothing written");
            }
            Self::Rest(Rest {
                what: what.trim().into(),
                due: due.as_deref().map(|d| due_at(d, now)).transpose()?,
                after: after.iter().map(|t| ctx.task_id(t)).collect(),
            })
        } else if let Some(why) = given_up {
            Self::GivenUp {
                why: why.trim().into(),
            }
        } else if *all {
            Self::All {
                no_code: no_code.clone(),
            }
        } else {
            Self::Nothing { failed: *failed }
        };
        Ok((ctx.task_id(task), said))
    }

    /// The `reason` of the end.
    fn reason(&self) -> Option<String> {
        Some(match self {
            Self::Nothing { .. } => return None,
            Self::All { no_code: None } => "all".into(),
            Self::All { no_code: Some(why) } => format!("all, no code: {why}"),
            Self::GivenUp { why } => format!("given up: {why}"),
            Self::Rest(r) => {
                let due = r.due.map(|at| format!("; due {}", shown(at)));
                let after = r.after.iter().map(|t| format!("; after {t}"));
                let when: String = due.into_iter().chain(after).collect();
                format!("rest: {}{when}", r.what)
            }
        })
    }
}

/// `gh` is the program that asks GitHub.
pub(crate) async fn done(ctx: &Ctx, gh: &str, now: DateTime<Utc>) -> Result<()> {
    let (task, said) = Said::of(ctx, now)?;
    if let Said::Nothing { failed } = said {
        let state = match failed {
            true => TaskState::Failed,
            false => TaskState::Completed,
        };
        let body = TaskStateChanged {
            state,
            reason: None,
        };
        ctx.task_event(&task, Known::TaskState(body)).await?;
        return say_what_is_left(ctx, gh, &task).await;
    }
    let state = (ctx.client()?.state().await).context("the hub did not answer: nothing written")?;
    let task = state.renamed_to(&task).cloned().unwrap_or(task);
    let Some(t) = state.tasks.get(&task) else {
        bail!("no task {task}");
    };
    let me = ctx.me().await?;
    if matches!(said, Said::GivenUp { .. }) && !state.leads_task(&me.id, t) {
        bail!(
            "ask your lead: only {task}'s lead or the coordinator says that it will not be done. \
             Nothing written"
        );
    }
    let end = end_of(ctx, &me, &task, t, &said);
    if let Some(why) = state.refuses_task_event(&end.clone().into_event()) {
        bail!("{why}. Nothing written");
    }
    let issue = state.issue_tracked(&task);
    let other = issue.as_ref().and_then(|i| state.open_task_of(i, &task));
    let ended = t.state().is_terminal();
    match said {
        Said::Rest(rest) => {
            if let (Some(i), Some(other)) = (&issue, other) {
                bail!(
                    "nothing written: {other} is open for {}#{}, so the rest belongs there. Tell \
                     who holds it, then: agent-fleet task done {task}",
                    i.repo,
                    i.n
                );
            }
            let rest = Planned::of(&state, &me, &task, t, issue.as_ref(), rest)?;
            let unsure = match &issue {
                Some(i) if forge::remote_of(&i.repo).is_none() => rest.issue_open(gh, i).await?,
                _ => None,
            };
            write_end(ctx, &task, end, ended).await?;
            rest.write(ctx, me).await?;
            if let Some(unsure) = unsure {
                println!("{unsure}");
            }
            Ok(())
        }
        Said::All { .. } | Said::GivenUp { .. } => {
            let planned = matches!(said, Said::All { .. });
            let closed = close(gh, issue.as_ref(), other, planned).await?;
            println!("{closed}");
            write_end(ctx, &task, end, ended).await
        }
        Said::Nothing { .. } => unreachable!("answered above"),
    }
}

/// The end `said` asks for; of a task that has ended, the words about that end.
fn end_of(ctx: &Ctx, me: &Actor, task: &str, t: &Task, said: &Said) -> Envelope<Known> {
    let reason = said.reason();
    let (body, re) = if t.state().is_terminal() {
        let words = reason.unwrap_or_default();
        (TaskStateChanged::later(t.state(), &words), t.terminal())
    } else {
        let state = match said {
            Said::GivenUp { .. } => TaskState::Canceled,
            _ => TaskState::Completed,
        };
        (TaskStateChanged { state, reason }, t.attempt())
    };
    let e = Envelope::new(me.clone(), ctx.project_of(task), Known::TaskState(body)).task(task);
    match re {
        Some(re) => e.re(re),
        None => e,
    }
}

async fn write_end(ctx: &Ctx, task: &str, end: Envelope<Known>, ended: bool) -> Result<()> {
    if let Err(err) = ctx.client()?.write_unspooled(&end).await {
        // The host ends the task of a closed issue too, and may have been first.
        let now = ctx.client()?.state().await.ok();
        let first = now.is_some_and(|s| {
            let t = s.tasks.get(task);
            !ended && t.is_some_and(|t| t.state().is_terminal())
        });
        return Err(match first {
            true => err.context(format!(
                "{task} ended meanwhile, without these words: run the command again"
            )),
            false => err.context(format!("{task} is not ended: run the command again")),
        });
    }
    match ended {
        true => println!("said of {task}, which had ended"),
        false => println!("{task} ended"),
    }
    Ok(())
}

/// Closes the issue unless something open still names it, and says which.
async fn close(
    gh: &str,
    issue: Option<&Record>,
    other: Option<&str>,
    planned: bool,
) -> Result<String> {
    let Some(i) = issue else {
        return Ok("the task has no issue to close".into());
    };
    let name = format!("{}#{}", i.repo, i.n);
    if forge::remote_of(&i.repo).is_some() {
        return Ok(format!("{name} is not on GitHub: close it there"));
    }
    if let Some(other) = other {
        return Ok(format!("{name} stays open: {other} is open for it"));
    }
    let unread = || format!("GitHub did not say how {name} stands: nothing written");
    let (open, prs) = ask(gh, i).await.with_context(unread)?;
    if !open {
        return Ok(format!("{name} was closed already"));
    }
    if let Some(pr) = prs.first() {
        let repo = &i.repo;
        return Ok(format!(
            "{name} stays open: {repo}#{pr} is open and names it, so its merge has to close it"
        ));
    }
    (forge::close_issue(gh, &i.repo, i.n, planned).await)
        .with_context(|| format!("{name} was not closed, and the task is as it was"))?;
    Ok(match planned {
        true => format!("{name} is closed"),
        false => format!("{name} is closed as not planned"),
    })
}

/// Whether the issue is open, and the open pull requests that name it.
async fn ask(gh: &str, i: &Record) -> Result<(bool, Vec<u64>)> {
    let recs = [i.n];
    let (told, prs) = tokio::try_join!(
        forge::record_states(gh, &i.repo, &recs),
        forge::open_prs_naming(gh, &i.repo, i.n),
    )?;
    let told = told.get(&i.n).context("GitHub knows no such issue")?;
    Ok((told.state == RecordState::Open, prs))
}

/// After an end with no word: the three words, while the issue is open and nothing open names it.
async fn say_what_is_left(ctx: &Ctx, gh: &str, task: &str) -> Result<()> {
    // The task has ended: what cannot be read now is no failure of that.
    let Ok(state) = ctx.client()?.state().await else {
        return Ok(());
    };
    let task = state.renamed_to(task).map_or(task, String::as_str);
    let Some(i) = state.issue_tracked(task) else {
        return Ok(());
    };
    let over = (state.tasks.get(task))
        .and_then(|t| t.record.as_ref())
        .is_some_and(|r| r.state != RecordState::Open);
    if over || state.open_task_of(&i, task).is_some() || forge::remote_of(&i.repo).is_some() {
        return Ok(());
    }
    let stands = match ask(gh, &i).await {
        Ok((true, prs)) if prs.is_empty() => "is still open",
        Ok(_) => return Ok(()),
        Err(_) => "may still be open (GitHub did not answer)",
    };
    println!("{}", left(task, &i, stands));
    Ok(())
}

fn left(task: &str, i: &Record, stands: &str) -> String {
    format!(
        "{task} has ended, and {}#{} {stands}. Say which it is, also now:\n\
         nothing is left:      agent-fleet task done {task} --all\n\
         a part is left:       agent-fleet task done {task} --rest \"<what>\" --due <time>\n\
         it will not be done:  agent-fleet task done {task} --given-up \"<why>\" (its lead)",
        i.repo, i.n
    )
}

/// The task of a rest, decided before anything is written.
struct Planned {
    id: String,
    project: String,
    url: Option<String>,
    goal: Option<String>,
    rest: Rest,
}

impl Planned {
    fn of(
        state: &State,
        me: &Actor,
        task: &str,
        t: &Task,
        issue: Option<&Record>,
        rest: Rest,
    ) -> Result<Self> {
        for on in &rest.after {
            match state.tasks.get(on) {
                None => bail!("no task {on}: nothing written"),
                Some(o) if on == task || o.state().is_terminal() => {
                    bail!("{on} ends or has ended, so the rest cannot wait on it: nothing written")
                }
                Some(_) => {}
            }
        }
        let on_github = issue.filter(|i| forge::remote_of(&i.repo).is_none());
        let url = rest_url(on_github, t);
        let id = rest_id(state, task);
        let mut after = state.clone();
        let created = Known::TaskCreated(TaskCreated {
            title: rest.what.clone(),
            url: url.clone(),
        });
        let created = Envelope::new(me.clone(), &t.project, created).task(&id);
        after.apply(&created.into_event());
        let may = after
            .tasks
            .get(&id)
            .is_some_and(|new| after.may_set_goal(me, new));
        if rest.due.is_some() && !may {
            bail!(
                "an agent says when a task is due, a person at a shell cannot yet: nothing written"
            );
        }
        let goal = state
            .goal_of(t)
            .filter(|g| may && cli::goals::open_goal(state, g).is_ok());
        Ok(Self {
            id,
            project: t.project.clone(),
            url,
            goal: goal.map(str::to_string),
            rest,
        })
    }

    /// Refuses a rest of a closed issue: each host's record pass ends such a task, with nobody
    /// told. `Some`: GitHub gave no answer, and what follows from that.
    async fn issue_open(&self, gh: &str, i: &Record) -> Result<Option<String>> {
        let name = format!("{}#{}", i.repo, i.n);
        let told = forge::record_states(gh, &i.repo, &[i.n]).await;
        match told.ok().and_then(|told| told.get(&i.n).copied()) {
            Some(told) if told.state == RecordState::Open => Ok(None),
            Some(_) => bail!(
                "nothing written: {name} is closed, and the fleet ends each open task of a \
                 closed issue. Reopen it and run this again: gh issue reopen {} -R {}\nOr open \
                 a new issue for the rest, then: {}",
                i.n,
                i.repo,
                self.add("<its number>", Some("<its link>"))
            ),
            None => Ok(Some(format!(
                "GitHub did not say whether {name} is open. If it is closed, the fleet ends the \
                 rest at its next look: check it, and reopen it if so"
            ))),
        }
    }

    async fn write(self, ctx: &Ctx, me: Actor) -> Result<()> {
        self.write_all(ctx, me).await.map_err(|err| {
            anyhow!(
                "THE REST IS NOT RECORDED, or not whole: {err:#}\nRun this, it writes what is \
                 missing: {}",
                self.again()
            )
        })?;
        let due = self.rest.due.map(|at| format!(", due {}", shown(at)));
        let after = match self.rest.after.is_empty() {
            true => String::new(),
            false => format!(", after {}", self.rest.after.join(", ")),
        };
        println!(
            "the rest is {}: {}{}{after}, no owner yet",
            self.id,
            self.rest.what,
            due.unwrap_or_default()
        );
        Ok(())
    }

    async fn write_all(&self, ctx: &Ctx, me: Actor) -> Result<()> {
        let client = ctx.client()?;
        let new = |body| Envelope::new(me.clone(), &self.project, body).task(&self.id);
        let title = self.rest.what.clone();
        let url = self.url.clone();
        let created = Known::TaskCreated(TaskCreated { title, url });
        client.write_exclusive(&new(created)).await?;
        if let Some(due) = self.rest.due {
            let due = Known::TaskDue(TaskDue { due: Some(due) });
            client.write_unspooled(&new(due)).await?;
        }
        for on in &self.rest.after {
            let on = Known::DepAdded(Dep { on: on.clone() });
            client.write_unspooled(&new(on)).await?;
        }
        if let Some(goal) = &self.goal {
            let goal = Some(goal.clone());
            let goal = Known::TaskGoalSet(TaskGoalSet { goal });
            client.write_exclusive(&new(goal)).await?;
        }
        Ok(())
    }

    /// `task add` with all of it: what is there already it leaves as it is.
    fn again(&self) -> String {
        self.add(
            &sh_quote(&self.id),
            self.url.as_deref().map(sh_quote).as_deref(),
        )
    }

    /// `task add` of the rest under `id`, both words as the shell reads them.
    fn add(&self, id: &str, url: Option<&str>) -> String {
        let mut words = vec![format!("agent-fleet task add {id} --queued")];
        let mut say = |flag: &str, value: &str| words.push(format!("{flag} {}", sh_quote(value)));
        say("--title", &self.rest.what);
        if let Some(due) = self.rest.due {
            say("--due", &shown(due).to_string());
        }
        for on in &self.rest.after {
            say("--after", on);
        }
        if let Some(goal) = &self.goal {
            say("--goal", goal);
        }
        words.extend(url.map(|url| format!("--url {url}")));
        if self.goal.is_none() {
            words.push("--no-goal".into());
        }
        words.join(" ")
    }
}

/// The link of a rest: the issue on GitHub, else the task's own.
fn rest_url(on_github: Option<&Record>, t: &Task) -> Option<String> {
    match on_github {
        Some(i) => Some(format!("https://github.com/{}/issues/{}", i.repo, i.n)),
        None => t.url.clone(),
    }
}

/// `<task>-rest`, or with the next number where that is taken.
fn rest_id(state: &State, task: &str) -> String {
    let whole = |n: &str| {
        n.is_empty()
            || n.strip_prefix('-')
                .is_some_and(|n| n.parse::<u32>().is_ok())
    };
    let base = match task.rsplit_once("-rest") {
        Some((base, n)) if whole(n) => base,
        _ => task,
    };
    let taken = |id: &String| state.tasks.contains_key(id) || state.renamed_to(id).is_some();
    let next = (2..).map(|n| format!("{base}-rest-{n}"));
    std::iter::once(format!("{base}-rest"))
        .chain(next)
        .find(|id| !taken(id))
        .expect("a free number")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use super::*;

    const LEAD: &str = "agent:h/s/lead";
    const MINE: &str = "agent:h/s/c-7";
    const ROOT: &str = "agent:h/s/root";
    const TASK: &str = "task:r/7";
    const URL: &str = "https://github.com/o/r/issues/7";
    const DUE: &str = "2099-12-28T21:00Z";

    /// What happens to the next writes: after `pass` of them each is a 503, or `then` is
    /// written first, by somebody else.
    #[derive(Default)]
    struct Next {
        pass: Option<usize>,
        then: Option<Envelope<Known>>,
    }

    struct Fleet {
        dir: tempfile::TempDir,
        base: String,
        seed: Client,
        next: Arc<Mutex<Next>>,
    }

    fn agent(id: &str) -> Actor {
        Actor {
            kind: ActorKind::Agent,
            id: id.into(),
        }
    }

    fn created(title: &str, url: Option<&str>) -> Known {
        Known::TaskCreated(TaskCreated {
            title: title.into(),
            url: url.map(str::to_string),
        })
    }

    impl Fleet {
        /// A coordinator, a lead, and an implementer that holds the task of issue 7.
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            std::fs::write(dir.path().join("token"), "tok").unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let hub = hub::Hub::new(Store::open(&dir.path().join("hub.db")).unwrap()).unwrap();
            let seed = Client::new(&base, "tok".into(), dir.path().join("seed"));
            let next = Arc::new(Mutex::new(Next::default()));
            let (of, other) = (
                next.clone(),
                Client::new(&base, "tok".into(), dir.path().join("o")),
            );
            let other = Arc::new(other);
            let gate = move |r: axum::extract::Request, on: axum::middleware::Next| {
                let (of, other) = (of.clone(), other.clone());
                async move {
                    let mut first = None;
                    if r.method() == "POST" {
                        let mut n = of.lock().unwrap();
                        match n.pass {
                            Some(0) if n.then.is_some() => {
                                first = n.then.take();
                                n.pass = None;
                            }
                            Some(0) => {
                                let down = axum::http::StatusCode::SERVICE_UNAVAILABLE;
                                return axum::response::IntoResponse::into_response(down);
                            }
                            Some(left) => n.pass = Some(left - 1),
                            None => {}
                        }
                    }
                    if let Some(e) = first {
                        other.write_exclusive(&e).await.unwrap();
                    }
                    on.run(r).await
                }
            };
            let app = hub::router(hub, "tok".into()).layer(axum::middleware::from_fn(gate));
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let s = Self {
                dir,
                base,
                seed,
                next,
            };
            for (id, level, lead) in [
                (ROOT, Level::RootCoordinator, None),
                (LEAD, Level::DomainLead, Some(ROOT)),
                (MINE, Level::Implementer, Some(LEAD)),
            ] {
                let up = Known::AgentUp(AgentUp {
                    agent: id.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Idle,
                    pane: None,
                });
                let host = Actor {
                    kind: ActorKind::Host,
                    id: "host:h".into(),
                };
                s.seed.write(&Envelope::new(host, "r", up)).await.unwrap();
                let role = Known::AgentRole(AgentRole {
                    agent: id.into(),
                    level: Some(level),
                    lead: lead.map(str::to_string),
                    domain: None,
                });
                s.put(ROOT, None, role).await;
            }
            s.put(LEAD, Some(TASK), created("both halves", Some(URL)))
                .await;
            let mine = Known::TaskAssigned(TaskAssigned {
                agent: MINE.into(),
                lead: Some(LEAD.into()),
                expect: None,
            });
            s.put(LEAD, Some(TASK), mine).await;
            s
        }

        async fn put(&self, by: &str, task: Option<&str>, body: Known) {
            let mut e = Envelope::new(agent(by), "r", body);
            e.task = task.map(str::to_string);
            self.seed.write_exclusive(&e).await.unwrap();
        }

        /// A `gh` for which issue 7 is open or not and `prs` are open; it notes what it closes.
        fn gh(&self, open: bool, prs: &str) -> String {
            let gh = self.dir.path().join("gh");
            let closed = self.closed();
            let stands = match open {
                true => r#"{"issueState":"OPEN","stateReason":null}"#,
                false => r#"{"issueState":"CLOSED","stateReason":"COMPLETED"}"#,
            };
            crate::write_script(
                &gh,
                &format!(
                    "#!/bin/sh\ncase \"$1 $2\" in\n\
                     'api graphql') echo '{{\"data\":{{\"repository\":{{\"r0\":{stands}}}}}}}' ;;\n\
                     'pr list') echo '{prs}' ;;\n\
                     'api -X') echo \"$*\" >> '{}' ;;\n\
                     *) exit 1 ;;\nesac\n",
                    closed.display()
                ),
            );
            gh.to_string_lossy().into_owned()
        }

        fn closed(&self) -> PathBuf {
            self.dir.path().join("closed")
        }

        fn ctx(&self, by: &str, words: &[&str]) -> Ctx {
            let token = self.dir.path().join("token");
            let token = token.to_string_lossy();
            let to = ["agent-fleet", "--hub", &self.base, "--token-file", &token];
            let me = ["--as", by, "--project", "r"];
            let cli = Cli::try_parse_from(to.iter().chain(&me).chain(words)).unwrap();
            Ctx {
                cli,
                paths: Paths {
                    dir: self.dir.path().join("data"),
                },
            }
        }

        async fn done(&self, by: &str, gh: &str, words: &[&str]) -> Result<()> {
            let words = [&["task", "done", TASK], words].concat();
            super::done(&self.ctx(by, &words), gh, Utc::now()).await
        }

        async fn state(&self) -> State {
            self.seed.state().await.unwrap()
        }
    }

    const REST: [&str; 4] = ["--rest", "the page", "--due", DUE];

    fn is_whole(s: &State) {
        let rest = &s.tasks["task:r/7-rest"];
        assert_eq!(rest.title, "the page");
        assert_eq!(rest.url.as_deref(), Some(URL));
        assert_eq!(rest.state(), TaskState::Submitted);
        assert_eq!(
            rest.due.as_ref().unwrap().at,
            due_at(DUE, Utc::now()).unwrap()
        );
    }

    /// The case of #3172: one half is done, the other waits with a time and no owner. At that
    /// time the lead hears that nobody has begun.
    #[tokio::test]
    async fn a_rest_becomes_a_task_that_rings_the_lead_at_its_time() {
        let f = Fleet::new().await;
        f.done(MINE, "no-gh", &REST).await.unwrap();
        let s = f.state().await;
        let t = &s.tasks[TASK];
        assert_eq!(t.state(), TaskState::Completed);
        assert_eq!(
            t.reason.as_deref(),
            Some("rest: the page; due 2099-12-28T21:00Z")
        );
        is_whole(&s);
        let at = due_at(DUE, Utc::now()).unwrap();
        assert!(s.due_rings(at - chrono::Duration::seconds(1)).is_empty());
        let rings = s.due_rings(at);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].to, LEAD);
        let text = &rings[0].text;
        // The rest links its issue, so the ring names it by its id.
        let begun = format!("{}: nobody has begun", rings[0].task);
        assert!(text.contains(&begun), "{text}");
    }

    /// The hub fails after the first write, and after the second: said loudly, the end keeps the
    /// words, and the printed command writes what is missing.
    #[tokio::test]
    async fn a_rest_that_could_not_be_written_is_said_with_the_command_that_writes_it() {
        for pass in [1, 2] {
            let f = Fleet::new().await;
            f.next.lock().unwrap().pass = Some(pass);
            let err = f.done(MINE, "no-gh", &REST).await.unwrap_err().to_string();
            f.next.lock().unwrap().pass = None;
            assert!(err.starts_with("THE REST IS NOT RECORDED"), "{err}");
            let s = f.state().await;
            assert_eq!(s.tasks[TASK].state(), TaskState::Completed);
            assert!(s.tasks[TASK].reason.as_ref().unwrap().contains("the page"));
            assert_eq!(s.tasks.contains_key("task:r/7-rest"), pass == 2);
            let again = err.split("missing: agent-fleet ").nth(1).unwrap();
            let again = again.replace("'the page'", "the_page");
            let words: Vec<&str> = again
                .split(' ')
                .map(|w| if w == "the_page" { "the page" } else { w })
                .collect();
            let ctx = f.ctx(MINE, &words);
            cli::tasks::task(&ctx, Utc::now()).await.unwrap();
            is_whole(&f.state().await);
        }
    }

    /// The first write itself fails: nothing is written and nothing is spooled.
    #[tokio::test]
    async fn with_no_hub_nothing_ends() {
        let f = Fleet::new().await;
        f.next.lock().unwrap().pass = Some(0);
        assert!(f.done(MINE, "no-gh", &REST).await.is_err());
        f.next.lock().unwrap().pass = None;
        let s = f.state().await;
        assert_eq!(s.tasks[TASK].state(), TaskState::Working);
        assert!(!s.tasks.contains_key("task:r/7-rest"));
    }

    /// One issue is one task: with another one open the rest is told to that one, before the
    /// end, and also when it was opened between the two writes.
    #[tokio::test]
    async fn a_rest_makes_no_second_task_for_an_issue_another_task_has() {
        let f = Fleet::new().await;
        let mut e = Envelope::new(agent(LEAD), "r", created("other", Some(URL)));
        e.task = Some("task:r/other".into());
        *f.next.lock().unwrap() = Next {
            pass: Some(1),
            then: Some(e),
        };
        let err = f.done(MINE, "no-gh", &REST).await.unwrap_err().to_string();
        assert!(err.contains("NOT RECORDED"), "{err}");
        assert!(err.contains("task:r/other already tracks o/r#7"), "{err}");
        let before = f.state().await;
        assert!(!before.tasks.contains_key("task:r/7-rest"));
        // Again, now that it is known: nothing is written.
        let err = f.done(MINE, "no-gh", &REST).await.unwrap_err().to_string();
        assert!(err.starts_with("nothing written: task:r/other"), "{err}");
        assert_eq!(f.state().await.tasks, before.tasks);
    }

    /// The fleet ends every open task of a closed issue, so a rest there would be lost: nothing
    /// is written, before the task's end and after it, and both ways out are named.
    #[tokio::test]
    async fn a_rest_of_a_closed_issue_is_refused_with_the_ways_out() {
        let f = Fleet::new().await;
        let gh = f.gh(false, "[]");
        for ended in [false, true] {
            if ended {
                f.done(MINE, &gh, &[]).await.unwrap();
            }
            let before = f.state().await.tasks;
            let err = f.done(MINE, &gh, &REST).await.unwrap_err().to_string();
            assert!(err.starts_with("nothing written: o/r#7 is closed"), "{err}");
            assert!(err.contains("gh issue reopen 7 -R o/r"), "{err}");
            let add = "agent-fleet task add <its number> --queued --title 'the page' \
                       --due 2099-12-28T21:00Z --url <its link> --no-goal";
            assert!(err.contains(add), "{err}");
            assert_eq!(f.state().await.tasks, before);
        }
    }

    /// With the issue open, or no answer of GitHub, it is written, also after the end.
    #[tokio::test]
    async fn a_rest_said_after_the_end_is_written() {
        for answers in [true, false] {
            let f = Fleet::new().await;
            let gh = match answers {
                true => f.gh(true, "[]"),
                false => "/no/gh".into(),
            };
            f.done(MINE, &gh, &[]).await.unwrap();
            f.done(MINE, &gh, &REST).await.unwrap();
            let s = f.state().await;
            is_whole(&s);
            let reason = s.tasks[TASK].reason.as_deref();
            assert_eq!(reason, Some("rest: the page; due 2099-12-28T21:00Z"));
        }
    }

    #[tokio::test]
    async fn whether_github_answered_is_said_with_a_rest() {
        let f = Fleet::new().await;
        let state = f.state().await;
        let rest = Rest {
            what: "the page".into(),
            due: None,
            after: Vec::new(),
        };
        let issue = state.issue_tracked(TASK).unwrap();
        let t = &state.tasks[TASK];
        let rest = Planned::of(&state, &agent(MINE), TASK, t, Some(&issue), rest).unwrap();
        let open = f.gh(true, "[]");
        assert_eq!(rest.issue_open(&open, &issue).await.unwrap(), None);
        let unsure = rest.issue_open("/no/gh", &issue).await.unwrap().unwrap();
        assert!(
            unsure.contains("did not say whether o/r#7 is open"),
            "{unsure}"
        );
    }

    /// The daily message offers it: who leads and planned work nobody holds gives it up. An
    /// implementer that planned some does not.
    #[tokio::test]
    async fn a_lead_gives_up_what_it_planned_itself() {
        let f = Fleet::new().await;
        let gh = f.gh(true, "[]");
        for (by, id) in [(MINE, "task:r/mine"), (LEAD, "task:r/planned")] {
            f.put(by, Some(id), created("later", None)).await;
            let ctx = f.ctx(by, &["task", "done", id, "--given-up", "no need"]);
            let said = super::done(&ctx, &gh, Utc::now()).await;
            let state = f.state().await.tasks[id].state();
            if by == LEAD {
                said.unwrap();
                assert_eq!(state, TaskState::Canceled);
            } else {
                assert!(said.unwrap_err().to_string().starts_with("ask your lead"));
                assert_eq!(state, TaskState::Submitted);
            }
        }
    }

    #[tokio::test]
    async fn all_closes_the_issue_unless_something_open_names_it() {
        let f = Fleet::new().await;
        let named = f.gh(
            true,
            r#"[{"number":9,"title":"a half (Refs #7)","body":""}]"#,
        );
        f.done(MINE, &named, &["--all"]).await.unwrap();
        assert!(!f.closed().exists());
        assert_eq!(f.state().await.tasks[TASK].reason.as_deref(), Some("all"));
        // Said again after the end, with no pull request left.
        let free = f.gh(
            true,
            r#"[{"number":9,"title":"x (Refs #70)","body":"see #7"}]"#,
        );
        let why = ["--all", "--no-code", "a trial"];
        f.done(MINE, &free, &why).await.unwrap();
        let closed = std::fs::read_to_string(f.closed()).unwrap();
        assert!(closed.contains("repos/o/r/issues/7"), "{closed}");
        assert!(closed.contains("state_reason=completed"), "{closed}");
        let t = f.state().await.tasks[TASK].clone();
        assert_eq!(t.reason.as_deref(), Some("all, no code: a trial"));
        assert_eq!(t.state(), TaskState::Completed);
    }

    #[tokio::test]
    async fn all_with_no_answer_of_github_writes_nothing() {
        let f = Fleet::new().await;
        assert!(f.done(MINE, "/no/gh", &["--all"]).await.is_err());
        assert_eq!(f.state().await.tasks[TASK].state(), TaskState::Working);
    }

    #[tokio::test]
    async fn only_the_lead_or_the_coordinator_gives_up() {
        for lead in [LEAD, ROOT] {
            let f = Fleet::new().await;
            let gh = f.gh(true, "[]");
            let words = ["--given-up", "nobody wants it"];
            let err = f.done(MINE, &gh, &words).await.unwrap_err().to_string();
            assert!(err.starts_with("ask your lead"), "{err}");
            assert!(!f.closed().exists());
            assert_eq!(f.state().await.tasks[TASK].state(), TaskState::Working);
            f.done(lead, &gh, &words).await.unwrap();
            let closed = std::fs::read_to_string(f.closed()).unwrap();
            assert!(closed.contains("state_reason=not_planned"), "{closed}");
            assert!(!closed.contains("nobody wants it"), "{closed}");
            let t = f.state().await.tasks[TASK].clone();
            assert_eq!(t.state(), TaskState::Canceled);
            assert_eq!(t.reason.as_deref(), Some("given up: nobody wants it"));
        }
    }

    #[tokio::test]
    async fn a_plain_end_ends_whatever_github_says() {
        for gh in ["/no/gh".to_string(), String::new()] {
            let f = Fleet::new().await;
            let gh = if gh.is_empty() { f.gh(true, "[]") } else { gh };
            f.done(MINE, &gh, &[]).await.unwrap();
            let t = f.state().await.tasks[TASK].clone();
            assert_eq!((t.state(), t.reason), (TaskState::Completed, None));
        }
    }

    #[test]
    fn a_rest_links_to_github_only_for_an_issue_there() {
        let mut s = State::default();
        let own = "https://git.example/o/r/-/issues/7";
        for (id, url) in [("task:r/7", Some(own)), ("task:r/8", None)] {
            let e = Envelope::new(agent(MINE), "r", created("x", url)).task(id);
            s.apply(&e.into_event());
        }
        let (linked, bare) = (&s.tasks["task:r/7"], &s.tasks["task:r/8"]);
        assert_eq!(rest_url(None, linked).as_deref(), Some(own));
        assert_eq!(rest_url(None, bare), None);
        let i = Record {
            repo: "o/r".into(),
            kind: crate::state::RecordKind::Issue,
            n: 8,
        };
        let on_github = rest_url(Some(&i), bare);
        assert_eq!(
            on_github.as_deref(),
            Some("https://github.com/o/r/issues/8")
        );
    }

    #[test]
    fn a_rest_of_a_rest_takes_the_next_number() {
        let mut s = State::default();
        for id in ["task:r/7-rest", "task:r/7-rest-2"] {
            let e = Envelope::new(agent(MINE), "r", created("x", None)).task(id);
            s.apply(&e.into_event());
        }
        assert_eq!(rest_id(&s, "task:r/7"), "task:r/7-rest-3");
        assert_eq!(rest_id(&s, "task:r/7-rest-2"), "task:r/7-rest-3");
        assert_eq!(rest_id(&s, "task:r/a-restart"), "task:r/a-restart-rest");
    }
}
