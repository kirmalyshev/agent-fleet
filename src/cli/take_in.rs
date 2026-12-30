//! `agent-fleet take-in` (#3075): gives an agent somebody started by hand the record a spawn would
//! have left (`agent.adopted`), so that it can hand itself over. Its lead, the coordinator or a
//! person says so, as a later handover closes the pane somebody opened by hand (#1382). That rule
//! is this command's alone: the hub takes the event from the agent itself too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::cli::ctx::resolve_in;
use crate::event::{AgentAdopted, Level};
use crate::program::Program;
use crate::*;

pub(crate) async fn run(ctx: &Ctx) -> Result<()> {
    let Cmd::TakeIn {
        agent,
        profile,
        lead,
    } = &ctx.cli.cmd
    else {
        unreachable!()
    };
    let state = ctx.state().await;
    let id = resolve_in(&state, agent)?;
    let lead = lead.as_ref().map(|l| resolve_in(&state, l)).transpose()?;
    let state = state?;
    let name = short(&id);
    let up = state
        .agents
        .get(&id)
        .with_context(|| format!("{id} is not up"))?;
    let me = crate::cli::teardown::asker(ctx).await?;
    let person = kill::person_here();
    may_take_in(&state, &me, &id, lead.as_deref(), &person)?;
    if up.host != ctx.host_name() {
        bail!("{name} runs on {}: run this there", up.host);
    }
    if up.pane.as_deref().is_some_and(mux::taken_pane) {
        bail!("{name} is a chat of T3 Code: `agent-fleet found` takes those in");
    }
    let folder = state
        .first_cwd
        .get(&id)
        .with_context(|| format!("where {name} started is not known yet: ask again in a minute"))?;
    let machine = fleet_config::machine_dir(&ctx.cli.instance);
    let checkouts = fleet_config::served(&ctx.paths.dir, machine.as_deref())?;
    let Some(place) = place(Path::new(folder), &checkouts).await else {
        bail!(
            "{name} started in {folder}, which is neither the connected checkout of a repository nor a worktree of one (`agent-fleet repo ls`)"
        );
    };
    let event = Envelope::new(
        me,
        &ctx.cli.project,
        Known::AgentAdopted(AgentAdopted {
            agent: id.clone(),
            repo: place.repo.clone(),
            profile: profile.clone(),
            worktree: place.worktree.clone(),
            branch: place.branch.clone(),
            lead,
        }),
    );
    if let Some(why) = state.refuses_adoption(&event.clone().into_event()) {
        bail!(why);
    }

    let (cfg, _) = fleet_config::load_in(&place.checkout, machine.as_deref())?;
    let kind = up
        .kind
        .as_deref()
        .with_context(|| format!("which program {name} runs is not known"))?;
    let own = profile_of(&cfg, profile, name, kind)?;
    let runs = running_args(ctx, &id, up.pane.as_deref(), kind).await;
    let asking = Program::of(kind).map_or(program::Asking::NONE, |p| p.asking);
    let less = runs
        .as_ref()
        .is_none_or(|now| asking.asks_less(now, &own.args));

    println!(
        "{name}: {}, in {}.",
        place.repo,
        place.worktree.as_deref().unwrap_or("the main checkout")
    );
    println!("A later handover closes this pane and starts its successor in a new one.");
    match &runs {
        Some(args) => println!("  as started:  {}", shown(kind, args)),
        None => println!("  as started:  {kind}, with arguments that could not be read"),
    }
    println!(
        "  successor:   {} (profile {profile})",
        shown(kind, &own.args)
    );
    let is_lead = state
        .roles
        .get(&id)
        .is_some_and(|r| r.level == Level::DomainLead);
    // What a handover with no `--to` really takes, where that is another one.
    if let Some(next) = handoff::handoff_to(&cfg, profile, None, is_lead).filter(|n| n != profile)
        && let Some(p) = cfg.profiles.get(&next)
    {
        println!(
            "  without --to: {} (profile {next}, the fallback)",
            shown(&p.kind, &p.args)
        );
    }
    if less {
        println!("The successor may ask a person less than {name} does.");
        if let Err(why) = &person {
            bail!(
                "nothing was written: only a person takes {name} in with this profile ({why}); or name a profile that asks as much"
            );
        }
    }
    ctx.write(event).await?;
    println!("{name} is taken in.");
    Ok(())
}

/// Its lead, one above it, the root coordinator, or a person; with no lead known, the lead that
/// takes it. Never the agent itself, which would then alone decide on its pane.
fn may_take_in(
    s: &State,
    me: &Actor,
    id: &str,
    lead: Option<&str>,
    person: &std::result::Result<(), String>,
) -> Result<()> {
    let Err(why) = person else { return Ok(()) };
    let (by, name) = (me.id.as_str(), short(id));
    if by == id {
        bail!("{name} cannot take itself in: its lead, the coordinator or a person does");
    }
    let known = s.roles.get(id).is_some_and(|r| r.lead.is_some());
    let leads = s.chain(id).contains(&by) || (!known && lead == Some(by));
    if me.kind == ActorKind::Agent && (s.is_root(by) || leads) {
        return Ok(());
    }
    bail!("{by} may not take {name} in: its lead, the coordinator or a person does ({why})")
}

/// Where an agent works, as `agent.adopted` says it.
#[derive(Debug, PartialEq)]
struct Place {
    repo: String,
    checkout: PathBuf,
    /// Its linked worktree; `None` in the main checkout.
    worktree: Option<String>,
    branch: Option<String>,
}

/// The connected repository `folder` is in, by git's own word.
async fn place(folder: &Path, checkouts: &BTreeMap<String, PathBuf>) -> Option<Place> {
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let top = git::answer(folder, &["rev-parse", "--show-toplevel"]);
    let top = scan::real(&top.await.ok()?);
    let of = scan::real(&git::answer(folder, &common).await.ok()?);
    for (repo, checkout) in checkouts {
        let Ok(its) = git::answer(checkout, &common).await else {
            continue;
        };
        if scan::real(&its) != of {
            continue;
        }
        let main = scan::real(&checkout.to_string_lossy()) == top;
        // A checkout that is itself a linked worktree: the main one is not where the host works.
        if !main && Path::new(&top).join(".git").is_dir() {
            return None;
        }
        let branch = git::answer(folder, &["symbolic-ref", "--short", "HEAD"]);
        return Some(Place {
            repo: repo.clone(),
            checkout: checkout.clone(),
            branch: branch.await.ok().filter(|_| !main),
            worktree: (!main).then_some(top),
        });
    }
    None
}

/// The profile `profile`, if it runs `kind`; else the refusal names those that do.
fn profile_of<'a>(
    cfg: &'a fleet_config::FleetConfig,
    profile: &str,
    name: &str,
    kind: &str,
) -> Result<&'a fleet_config::Profile> {
    let runs = match cfg.profiles.get(profile) {
        Some(p) if p.kind == kind => return Ok(p),
        Some(p) => format!("profile {profile:?} runs {}", p.kind),
        None => format!("no profile {profile:?} in fleet.toml"),
    };
    let fit = cfg.profiles.iter().filter(|(_, p)| p.kind == kind);
    let fit: Vec<_> = fit.map(|(n, _)| n.as_str()).collect();
    let fit = match fit.is_empty() {
        true => "none".to_string(),
        false => fit.join(", "),
    };
    bail!("{runs}, and {name} is {kind}; profiles that fit: {fit}")
}

/// What the program in `pane` was started with; `None` when that cannot be read.
async fn running_args(ctx: &Ctx, id: &str, pane: Option<&str>, kind: &str) -> Option<Vec<String>> {
    let session = id.split('/').nth(1)?;
    let sock = crate::cli::peek::mux_of(ctx, session).ok()?;
    let target = json!({ "pane_id": pane? });
    let got = mux::herdr_call(&sock, "pane.process_info", target).await;
    let info = got.ok()?;
    let procs = info["process_info"]["foreground_processes"].as_array()?;
    procs.iter().find_map(|p| {
        let argv: Vec<String> = serde_json::from_value(p["argv"].clone()).ok()?;
        Some(restart::program_args(kind, &argv)?.to_vec())
    })
}

/// `kind` with its flags, secrets masked, for a person to read: without the opening prompt.
fn shown(kind: &str, args: &[String]) -> String {
    let flags = args.iter().take_while(|a| *a != "--");
    let flags = flags.skip_while(|a| !a.starts_with('-'));
    let words = flags.map(|a| match a.contains(char::is_whitespace) {
        true => "\"…\"",
        false => a.as_str(),
    });
    let line: Vec<&str> = std::iter::once(kind).chain(words).collect();
    mask::mask(&line.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: &str = "agent:h/s/hand";

    #[test]
    fn an_agent_cannot_take_itself_in_and_its_lead_can() {
        let mut s = State::default();
        for (agent, level, lead) in [
            ("agent:h/s/root", "root-coordinator", None),
            ("agent:h/s/top", "domain-lead", Some("agent:h/s/root")),
            ("agent:h/s/lead", "domain-lead", Some("agent:h/s/top")),
            ("agent:h/s/other", "domain-lead", Some("agent:h/s/root")),
            (AGENT, "domain-lead", Some("agent:h/s/lead")),
        ] {
            let role = json!({ "level": level, "lead": lead, "by": "x", "since": Utc::now() });
            s.roles
                .insert(agent.into(), serde_json::from_value(role).unwrap());
        }
        let no = Err("no terminal".to_string());
        let may = |s: &State, by: &str, lead, person: &std::result::Result<(), String>| {
            let kind = match by.starts_with("agent:") {
                true => ActorKind::Agent,
                false => ActorKind::Host,
            };
            let me = Actor {
                kind,
                id: by.into(),
            };
            may_take_in(s, &me, AGENT, lead, person).map_err(|e| e.to_string())
        };
        for by in ["agent:h/s/root", "agent:h/s/top", "agent:h/s/lead"] {
            assert_eq!(may(&s, by, None, &no), Ok(()), "{by}");
        }
        assert_eq!(may(&s, "host:h", None, &Ok(())), Ok(()), "a person");
        let itself = may(&s, AGENT, None, &no).unwrap_err();
        assert!(itself.contains("cannot take itself in"), "{itself}");
        // Another lead does not take it by naming itself, and a script is no person.
        for by in ["agent:h/s/other", "host:h"] {
            let why = may(&s, by, Some(by), &no).unwrap_err();
            assert!(why.contains("may not take hand in"), "{why}");
        }
        s.roles.remove(AGENT);
        let other = "agent:h/s/other";
        assert_eq!(may(&s, other, Some(other), &no), Ok(()));
        assert!(may(&s, other, None, &no).is_err());
        assert!(may(&s, AGENT, Some(AGENT), &no).is_err());
    }

    #[test]
    fn what_is_shown_holds_no_prompt() {
        let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let of = |a: &[&str]| shown("claude", &args(a));
        assert_eq!(of(&["do this", "--model", "opus"]), "claude --model opus");
        assert_eq!(
            of(&["--model", "opus", "do this"]),
            "claude --model opus \"…\""
        );
        assert_eq!(of(&["--model", "opus", "--", "go"]), "claude --model opus");
    }

    #[tokio::test]
    async fn a_place_is_the_main_checkout_or_a_linked_worktree_and_no_second_clone() {
        let dir = tempfile::tempdir().unwrap();
        let co = crate::spawn::tests::checkout(dir.path());
        let git = |at: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            assert!(c.arg("-C").arg(at).args(args).status().unwrap().success());
        };
        let (tree, clone) = (dir.path().join("tree"), dir.path().join("clone"));
        let (t, c) = (tree.to_str().unwrap(), clone.to_str().unwrap());
        git(&co, &["worktree", "add", "-q", "-b", "work", t]);
        git(dir.path(), &["clone", "-q", co.to_str().unwrap(), c]);
        std::fs::create_dir(co.join("sub")).unwrap();
        let all = BTreeMap::from([("o/r".to_string(), co.clone())]);

        for main in [co.clone(), co.join("sub")] {
            let got = place(&main, &all).await.unwrap();
            assert_eq!((got.repo.as_str(), got.worktree), ("o/r", None));
        }
        let got = place(&tree, &all).await.unwrap();
        assert_eq!(got.worktree, Some(scan::real(t)));
        assert_eq!(got.branch.as_deref(), Some("work"));
        for no in [&clone, &dir.path().to_path_buf(), &dir.path().join("gone")] {
            assert_eq!(place(no, &all).await, None, "{no:?}");
        }
    }
}
