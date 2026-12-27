//! `agent-fleet gate`: a release gate script reports its run to the hub (#1167).

use anyhow::{Result, bail};

use super::ctx::Ctx;
use crate::cli::{Cmd, GateCmd};
use crate::event::{
    Envelope, GateFinished, GateLane, GateStarted, GateVerdict, Known, LaneResult, TaskCreated,
};
use crate::state::{GateRun, State};

/// The run `run` names, if it is one this actor started in this project and still running.
/// An unknown, foreign or finished run is refused here with the reason, since the fold would
/// silently ignore it.
fn running<'a>(s: &'a State, run: &str, project: &str, me: &str) -> Result<&'a GateRun> {
    let Some(g) = s.gates.get(run) else {
        bail!("no gate run {run}: `agent-fleet gate started` prints its run id");
    };
    match g {
        GateRun::Running { project: p, by, .. } if p == project && by == me => Ok(g),
        GateRun::Running { .. } => bail!("gate run {run} was started by another agent or project"),
        GateRun::Finished { .. } => {
            bail!("gate run {run} already finished; a finished run is final")
        }
    }
}

/// The root-cause task a red run opens: one per run, never owned (the coordinator routes it).
pub(crate) fn red_task(run: &str) -> String {
    format!("gate-red-{}", run.to_lowercase())
}

fn red_title(sha: &str, lanes: &[String]) -> String {
    let short = &sha[..sha.len().min(10)];
    if lanes.is_empty() {
        format!("release gate red at {short}: find the root cause")
    } else {
        format!(
            "release gate red at {short} ({}): find the root cause",
            lanes.join(", ")
        )
    }
}

pub(crate) async fn gate(ctx: &Ctx) -> Result<()> {
    let Cmd::Gate { cmd } = &ctx.cli.cmd else {
        unreachable!()
    };
    let me = ctx.me().await?;
    let project = ctx.cli.project.clone();
    if let GateCmd::Started { gate } = cmd {
        if gate.trim().is_empty() {
            bail!("the gate needs a name, e.g. `release`");
        }
        ctx.write(Envelope::new(
            me,
            &project,
            Known::GateStarted(GateStarted { gate: gate.clone() }),
        ))
        .await?;
        return Ok(());
    }
    // A lane or a finish is judged against the hub's present, never spooled into a future.
    let client = ctx.client()?;
    let s = client.state().await.map_err(|err| {
        anyhow::anyhow!("hub unreachable ({err}); a gate report is refused, not spooled")
    })?;
    match cmd {
        GateCmd::Started { .. } => unreachable!(),
        GateCmd::Lane {
            run,
            name,
            result,
            secs,
        } => {
            running(&s, run, &project, &me.id)?;
            let result = match result.as_str() {
                "green" => LaneResult::Green,
                "red" => LaneResult::Red,
                _ => LaneResult::Waived,
            };
            ctx.write(
                Envelope::new(
                    me,
                    &project,
                    Known::GateLane(GateLane {
                        name: name.clone(),
                        result,
                        secs: *secs,
                    }),
                )
                .re(run),
            )
            .await?;
        }
        GateCmd::Finished { run, sha, verdict } => {
            let GateRun::Running { lanes, .. } = running(&s, run, &project, &me.id)? else {
                unreachable!()
            };
            let red: Vec<String> = lanes
                .iter()
                .filter(|(_, l)| l.result == LaneResult::Red)
                .map(|(n, _)| n.clone())
                .collect();
            let verdict = if verdict == "green" {
                GateVerdict::Green
            } else {
                GateVerdict::Red
            };
            ctx.write(
                Envelope::new(
                    me.clone(),
                    &project,
                    Known::GateFinished(GateFinished {
                        sha: sha.clone(),
                        verdict,
                    }),
                )
                .re(run),
            )
            .await?;
            if verdict == GateVerdict::Red {
                // The run was running a moment ago, so this is its first finish: one task per run.
                let task = ctx.task_id(&red_task(run));
                if !s.tasks.contains_key(&task) {
                    let created = Envelope::new(
                        me,
                        &project,
                        Known::TaskCreated(TaskCreated {
                            title: red_title(sha, &red),
                            url: None,
                        }),
                    );
                    client.write_exclusive(&created.task(&task)).await?;
                    println!("{task} opened: the root cause of the red gate");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_red_run_names_one_task_and_its_red_lanes() {
        assert_eq!(red_task("01ABC"), "gate-red-01abc");
        assert_eq!(
            red_title("abcdef0123456789", &["ui".into(), "unit".into()]),
            "release gate red at abcdef0123 (ui, unit): find the root cause"
        );
        assert_eq!(
            red_title("abc1234", &[]),
            "release gate red at abc1234: find the root cause"
        );
    }

    #[test]
    fn only_the_starter_may_move_a_running_run() {
        use crate::event::*;
        let mut s = State::default();
        let mk = |actor: &str, id: &str, body| {
            let mut e = Envelope::new(
                Actor {
                    kind: ActorKind::Agent,
                    id: actor.into(),
                },
                "p",
                body,
            )
            .into_event();
            e.id = id.into();
            e
        };
        s.apply(&mk(
            "agent:h/s/a",
            "01RUN",
            Known::GateStarted(GateStarted {
                gate: "release".into(),
            }),
        ));
        assert!(running(&s, "01RUN", "p", "agent:h/s/a").is_ok());
        assert!(running(&s, "01RUN", "p", "agent:h/s/b").is_err());
        assert!(running(&s, "01RUN", "q", "agent:h/s/a").is_err());
        assert!(running(&s, "01NO", "p", "agent:h/s/a").is_err());
        let mut fin = mk(
            "agent:h/s/a",
            "01FIN",
            Known::GateFinished(GateFinished {
                sha: "abc1234".into(),
                verdict: GateVerdict::Green,
            }),
        );
        fin.re = Some("01RUN".into());
        s.apply(&fin);
        assert!(running(&s, "01RUN", "p", "agent:h/s/a").is_err());
    }
}
