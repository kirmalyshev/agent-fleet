//! What `setup` says when it stops (#2165): what failed, what is on the computer now, and what to
//! do next. The middle part is looked at then, never read from the run's record.

use std::fmt::Write as _;
use std::path::Path;

use super::made::{Made, Proven, Role};
use super::run::Journal;
use super::{Fleet, Hub, look_at_fleet, named};
use crate::cli::ctx::Ctx;
use crate::fleet_config::host_runs;

/// What a stop says to do after `next`.
#[derive(Debug)]
enum Then {
    /// A plain `setup`.
    Setup,
    /// This command, where a plain `setup` would not do.
    Run(String),
    /// Nothing: `next` names its own command.
    Nothing,
}

/// Why a run cannot go on, carried up as its error.
#[derive(Debug)]
pub(super) struct Halt {
    /// Only a person can do what comes next: a sign-in, a question, an install.
    person: bool,
    what: String,
    next: String,
    then: Then,
    /// The whole of what is said, when it is not the three parts.
    whole: Option<String>,
}

impl Halt {
    /// A failure said as it stands: `said` names what to do, and nothing is added to it.
    pub(super) fn told(what: &str, said: String) -> anyhow::Error {
        anyhow::Error::new(Halt {
            person: true,
            what: what.into(),
            next: String::new(),
            then: Then::Nothing,
            whole: Some(said),
        })
    }

    /// The one stop before a new fleet: what needs the person, said as it stands.
    pub(super) fn asks(said: String) -> anyhow::Error {
        Self::told("setup waits for the person", said)
    }

    pub(super) fn failed(what: impl Into<String>, next: impl Into<String>) -> anyhow::Error {
        Self::of(false, what, next)
    }

    pub(super) fn person(what: impl Into<String>, next: impl Into<String>) -> anyhow::Error {
        Self::of(true, what, next)
    }

    /// A failure whose `next` names its own command: a plain `setup` is not added after it.
    pub(super) fn failed_alone(what: impl Into<String>, next: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Halt {
            person: false,
            what: what.into(),
            next: next.into(),
            then: Then::Nothing,
            whole: None,
        })
    }

    /// A failure after which this very command is to be run again.
    pub(super) fn failed_then(
        what: impl Into<String>,
        next: impl Into<String>,
        again: &str,
    ) -> anyhow::Error {
        anyhow::Error::new(Halt {
            person: false,
            what: what.into(),
            next: next.into(),
            then: Then::Run(again.to_string()),
            whole: None,
        })
    }

    /// A stop before anything of the call is written down: only the same call keeps its choices.
    pub(super) fn before_anything(
        what: impl Into<String>,
        next: impl Into<String>,
        again: String,
    ) -> anyhow::Error {
        anyhow::Error::new(Halt {
            person: true,
            what: what.into(),
            next: next.into(),
            then: Then::Run(again),
            whole: None,
        })
    }

    fn of(person: bool, what: impl Into<String>, next: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Halt {
            person,
            what: what.into(),
            next: next.into(),
            then: Then::Setup,
            whole: None,
        })
    }
}

impl std::fmt::Display for Halt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.what)
    }
}

impl std::error::Error for Halt {}

/// Which of the programs `setup` started have ended since.
#[derive(Default)]
struct Ended {
    host: bool,
    coordinator: bool,
    /// herdr's server, which `setup` started, still runs.
    server: bool,
}

impl Ended {
    fn look(data_dir: &Path) -> Self {
        let made = Made::load(data_dir).unwrap_or_default();
        let ended = |role| {
            let program = made.pane(role).and_then(|p| p.program);
            program.is_some_and(|p| !p.alive())
        };
        Ended {
            // A host that moved into a service left its pane, and runs: its lock says so.
            host: ended(Role::Host) && !host_runs(data_dir).unwrap_or(false),
            coordinator: ended(Role::Coordinator),
            server: made.server.is_some_and(Proven::alive),
        }
    }
}

/// What is on this computer, one fact a line.
fn here(dir: &Path, f: &Fleet, ended: &Ended) -> Vec<String> {
    let url = &f.url;
    let up = f.hub == Hub::Up;
    let unknown = "not known while the hub does not answer";
    let settings = match dir.join("fleet.toml").is_file() {
        true => format!("in {}", dir.display()),
        false => "none yet".into(),
    };
    let hub = match &f.hub {
        Hub::Up => format!("running at {url}"),
        Hub::Down => "not running".into(),
        Hub::Foreign => format!("not running: another program answers at {url}"),
        Hub::Error(_) => format!("answers at {url} with an error"),
    };
    let reported = match f.reported {
        Some(ago) if ago.num_minutes() < 1 => "last reported less than a minute ago".into(),
        Some(ago) => format!("last reported {} min ago", ago.num_minutes()),
        None => "has never reported".into(),
    };
    let host = match (ended.host, up) {
        (true, _) => "what setup started for it has ended".into(),
        (false, true) if f.host_ended => "not running".into(),
        (false, true) => reported,
        (false, false) => unknown.into(),
    };
    let coordinator = match (ended.coordinator, up, &f.coordinator) {
        (true, ..) => "what setup started for it has ended".into(),
        (false, false, _) => unknown.into(),
        (false, true, Some(id)) => format!("up ({id})"),
        (false, true, None) => "not up".into(),
    };
    let repos: Vec<&str> = f.repos.iter().map(|(slug, _)| slug.as_str()).collect();
    let repos = match repos.is_empty() {
        true => "none connected".into(),
        false => format!("{} connected", repos.join(", ")),
    };
    let mut out = vec![
        format!("settings: {settings}"),
        format!("the hub, which keeps the fleet's log: {hub}"),
        format!("this computer's host, which starts the agents: {host}"),
        format!("repository: {repos}"),
        format!("the coordinator, the agent you talk to: {coordinator}"),
    ];
    if ended.server {
        out.push("herdr's server, which setup started: running".into());
    }
    out
}

/// The words go through `named`; a command of `Then::Run` is as it was given.
fn render(halt: &Halt, here: &[String], named: impl Fn(&str) -> String) -> String {
    let mut now = String::from("On this computer now:\n");
    for line in here {
        let _ = writeln!(now, "  {line}");
    }
    // Stopped before anything: what the person has to do comes first and whole.
    if let Then::Run(command) = &halt.then
        && halt.person
    {
        let mut out = named(
            "\nsetup stopped. It has started nothing yet, and needs one thing from you first.\n\n\
             What needs you:\n",
        );
        for line in halt.next.lines() {
            let _ = writeln!(out, "  {}", named(line));
        }
        let _ = writeln!(out, "  Then run the same command again:\n    {command}\n");
        return out + &named(&now);
    }
    let title = match halt.person {
        true => "What needs you",
        false => "What failed",
    };
    let mut out = format!(
        "\nsetup stopped.\n\n{title}:\n  {}\n\n{now}\nWhat to do next:\n",
        halt.what
    );
    for line in halt.next.lines() {
        let _ = writeln!(out, "  {line}");
    }
    if matches!(halt.then, Then::Setup) {
        out.push_str("  Then run `agent-fleet setup` again: what is done stays.\n");
    }
    let mut out = named(&out);
    if let Then::Run(command) = &halt.then {
        let _ = writeln!(out, "  Then run the same command again:\n    {command}");
    }
    out
}

/// Writes down that the run stopped, and says the three parts. The token is in none of them.
pub(super) async fn report(ctx: &Ctx, dir: &Path, journal: Option<&Journal>, e: anyhow::Error) {
    let halt = e.downcast::<Halt>().unwrap_or_else(|e| Halt {
        person: false,
        what: format!("{e:#}"),
        next: "fix what is named above; if it is not clear, show all of this to someone who \
               can help"
            .into(),
        then: Then::Setup,
        whole: None,
    });
    let token_file = ctx.cli.token_file.clone();
    let token = std::fs::read_to_string(token_file.unwrap_or_else(|| ctx.paths.token()));
    let token = token.unwrap_or_default();
    let clean = |text: String| match token.trim() {
        "" => text,
        token => text.replace(token, "<token>"),
    };
    if let Some(Err(e)) = journal.map(|j| j.stopped(halt.person, &clean(halt.what.clone()))) {
        eprintln!("setup could not write down that it stopped: {e:#}");
    }
    if let Some(said) = &halt.whole {
        print!("{}", named(&clean(said.clone())));
        return;
    }
    let here = match look_at_fleet(ctx, dir).await {
        Ok(fleet) => here(dir, &fleet, &Ended::look(&ctx.paths.dir)),
        Err(e) => vec![format!("could not be looked at: {e:#}")],
    };
    print!("{}", clean(render(&halt, &here, named)));
}

#[cfg(test)]
mod tests {
    use super::super::made::MadePane;
    use super::*;
    use crate::cli::remote_board::in_fleet;

    fn fleet(hub: Hub) -> Fleet {
        Fleet {
            url: "http://127.0.0.1:7710".into(),
            hub,
            hub_is_ours: true,
            hub_service: None,
            host_service: None,
            host: "h".into(),
            reported: Some(chrono::Duration::minutes(2)),
            host_ended: false,
            repos: vec![("o/r".into(), std::env::temp_dir())],
            served: Vec::new(),
            coordinator: Some("agent:h/s/coordinator".into()),
            seat: super::super::Sits::Panes,
            app_open: true,
            findings: Vec::new(),
        }
    }

    #[test]
    fn a_failure_with_its_own_command_is_not_said_to_have_started_nothing() {
        let halt = Halt::failed_then("w", "n", "agent-fleet setup --port 1");
        let halt = halt.downcast::<Halt>().unwrap();
        let said = render(&halt, &[], str::to_string);
        assert!(
            said.starts_with("\nsetup stopped.\n\nWhat failed:\n  w"),
            "{said}"
        );
        assert!(
            said.ends_with(
                "  n\n  Then run the same command again:\n    agent-fleet setup --port 1\n"
            ),
            "{said}"
        );
    }

    #[test]
    fn a_stop_before_anything_says_what_is_needed_first_and_whole() {
        let again = "cd ~/app && agent-fleet setup".to_string();
        let halt = Halt::before_anything("w", "Type:  x\n  Leave: /exit", again);
        let halt = halt.downcast::<Halt>().unwrap();
        assert_eq!(
            render(&halt, &["h".into()], str::to_string),
            "\nsetup stopped. It has started nothing yet, and needs one thing from you first.\n\n\
             What needs you:\n  Type:  x\n    Leave: /exit\n  Then run the same command again:\n    \
             cd ~/app && agent-fleet setup\n\nOn this computer now:\n  h\n"
        );
    }

    #[test]
    fn what_is_here_says_nothing_it_did_not_see() {
        let d = tempfile::tempdir().unwrap();
        let down = here(d.path(), &fleet(Hub::Down), &Ended::default()).join("\n");
        assert!(down.contains("settings: none yet"), "{down}");
        assert!(down.contains("log: not running"), "{down}");
        // The log's host and coordinator are old once the hub is gone.
        assert!(
            !down.contains("reported 2 min") && !down.contains("up ("),
            "{down}"
        );
        let ended = Ended {
            host: true,
            coordinator: true,
            server: false,
        };
        let up = here(d.path(), &fleet(Hub::Up), &ended).join("\n");
        assert_eq!(up.matches("has ended").count(), 2, "{up}");
        assert!(up.contains("o/r connected"), "{up}");
    }

    #[test]
    fn a_host_that_left_setups_pane_and_runs_is_not_said_to_have_ended() {
        let d = tempfile::tempdir().unwrap();
        let ran = Proven {
            pid: std::process::id(),
            started: chrono::DateTime::UNIX_EPOCH,
        };
        let mut made = Made::default();
        made.panes.push(MadePane {
            role: Role::Host,
            pane: "w1:p1".into(),
            workspace: "w1".into(),
            shell: None,
            program: Some(ran),
            typed: true,
        });
        made.save(d.path()).unwrap();
        assert!(Ended::look(d.path()).host, "nothing holds the host's lock");
        let lock = d.path().join("served-repos.lock");
        let _held = crate::lock::try_lock(&lock).unwrap().unwrap();
        assert!(!Ended::look(d.path()).host);
    }

    #[test]
    fn every_command_of_a_stop_names_a_named_fleet_and_no_other() {
        let halt = Halt {
            person: false,
            what: "w".into(),
            next: "run `agent-fleet setup --remove` first".into(),
            then: Then::Setup,
            whole: None,
        };
        let said = render(&halt, &[], str::to_string);
        let tea = in_fleet(&said, "tea");
        // #1901: a `next` that names the fleet already, as a refused `--no-service`'s does.
        let back = "say yes with `agent-fleet setup --no-service --agreed services`";
        let named = Halt {
            person: true,
            what: "w".into(),
            next: in_fleet(back, "tea"),
            then: Then::Setup,
            whole: None,
        };
        let twice = render(&named, &[], |t| in_fleet(t, "tea"));
        assert!(
            twice.contains("`agent-fleet --instance tea setup --no-service"),
            "{twice}"
        );
        assert!(!twice.contains("--instance tea --instance"), "{twice}");
        assert!(
            tea.contains("run `agent-fleet --instance tea setup --remove` first"),
            "{tea}"
        );
        assert!(
            tea.contains("Then run `agent-fleet --instance tea setup` again"),
            "{tea}"
        );
        assert_eq!(tea.matches("`agent-fleet ").count(), 2, "{tea}");
        assert_eq!(tea.matches("--instance tea").count(), 2, "{tea}");
        assert_eq!(in_fleet(&said, crate::client::DEFAULT_INSTANCE), said);
    }

    #[test]
    fn a_stop_has_three_parts_and_says_who_is_next() {
        let halt = |person| Halt {
            then: Then::Setup,
            whole: None,
            person,
            what: "w".into(),
            next: "n1\nn2".into(),
        };
        let said = render(&halt(false), &["h".into()], str::to_string);
        assert_eq!(
            said,
            "\nsetup stopped.\n\nWhat failed:\n  w\n\nOn this computer now:\n  h\n\n\
             What to do next:\n  n1\n  n2\n  Then run `agent-fleet setup` again: what is done stays.\n"
        );
        assert!(render(&halt(true), &[], str::to_string).contains("What needs you:\n  w"));
        let alone = Halt {
            then: Then::Nothing,
            ..halt(false)
        };
        assert!(render(&alone, &[], str::to_string).ends_with("  n1\n  n2\n"));
    }
}
