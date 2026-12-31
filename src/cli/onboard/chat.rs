//! The coordinator as a chat in T3 Code (#2227), as `setup` offers it to a new fleet: whether it
//! is offered, the one stop that asks for everything only the person can give, and the move of
//! the coordinator once the fleet is up. The words are those the operator read.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::Result;

use super::run;
use super::stop::Halt;
use crate::cli::coordinator_move::{EarlierRuns, NoCoordinator, Refused};
use crate::cli::ctx::Ctx;
use crate::fleet_config::MuxKind;
use crate::seat::{At, Read, Seat};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Offer {
    /// The coordinator may be a chat.
    Chat,
    /// T3 Code is installed and not open.
    Closed,
    No,
}

/// Whether a fleet of `program` with its agents in `kind` can have the coordinator in a chat on
/// this computer, now.
pub(super) fn offer(kind: MuxKind, program: &str) -> Offer {
    if kind != MuxKind::Herdr
        || !crate::program::start::claude_setup(program)
        || crate::mux::find_t3().is_none()
    {
        return Offer::No;
    }
    if !crate::seat::app_open() {
        return Offer::Closed;
    }
    // An app started from a terminal pane marks its chats as that pane's: no offer.
    match crate::seat::server() {
        Ok(_) => Offer::Chat,
        Err(_) => Offer::No,
    }
}

pub(super) const OPEN_T3: &str =
    "  Want to talk to the coordinator in T3 Code? Open T3 Code, then run this again.";

pub(super) const QUESTION: &str = "\
The coordinator can be a chat in T3 Code. It asks you there before it changes
a file or runs a command that does more than read (what your Claude settings
allow runs unasked), and waits also while you are away.
While T3 Code is closed nobody hands out work, and nothing opens it after a
restart of this computer.
Otherwise it runs in herdr, a program in a terminal window, and asks you there.
Shall the coordinator be a chat in T3 Code (yes/no)";

/// What a person at a terminal is asked. Nothing while T3 Code is closed: this run goes on to
/// make the fleet, so it could not be run again for the offer.
pub(super) fn question(offer: Offer) -> Option<&'static str> {
    (offer == Offer::Chat).then_some(QUESTION)
}

/// Whether a good run ends by saying how to move the coordinator into a chat: it sits in herdr
/// (`home`), is Claude, and T3 Code is installed, open or not. Not after a move that just said
/// why it failed, with the same command.
fn later(kind: MuxKind, claude: bool, home: bool, t3: bool, said_why: bool) -> bool {
    kind == MuxKind::Herdr && claude && home && t3 && !said_why
}

/// Says [`MOVE_LATER`] where [`later`] holds. `program` is the coordinator's.
pub(super) fn say_later(data: &Path, kind: MuxKind, program: Option<&str>, said_why: bool) {
    let claude = program.is_some_and(crate::program::start::claude_setup);
    let t3 = crate::mux::find_t3().is_some();
    if later(kind, claude, home(data), t3, said_why) {
        println!("{}", super::named(MOVE_LATER));
    }
}

/// What the fleet removes and stops by itself, and how a person keeps one of each (#2957). A
/// `setup` that connects a repository says it before anything starts, and `setup --guide` in the
/// same words. Short: a person reads it. All of it stands in docs/GUIDE.md, where the last line
/// leads, and in `setup --guide` for the agent. The rules:
/// `worktree::idle_tree`, `sweep::sweep_orphans`, `scan::unheld_strays`.
pub(super) const CLEANS: &str = "\
The fleet cleans up your project by itself. What was here before the fleet,
or in a project before you connect it, stays until you say yes. What comes
later:
  - Worktrees with no commit or checkout for 3 days are deleted, ignored files
    (.env) too, once the rest is pushed. Temporary ones and those of ended
    agents go sooner; an agent's uncommitted changes are saved first.
      To keep one:  git -C <its folder> worktree lock .
  - Programs left in the background in herdr's and the fleet's worktrees are
    stopped once no agent uses them.
Your main project folder is never deleted.
All the rules: https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#what-the-fleet-cleans-up-by-itself";

/// `CLEANS` for this machine: a fleet from before there was a line does not know what was there
/// before it, so it promises nothing.
pub(super) fn cleans() -> String {
    cleans_of(&crate::since::here())
}

fn cleans_of(line: &crate::since::Line) -> String {
    let promise = ". What was here before the fleet,\nor in a project before you connect it, \
                   stays until you say yes. What comes\nlater:";
    match line {
        crate::since::Line::Existing => CLEANS.replace(promise, ":"),
        _ => CLEANS.to_string(),
    }
}

fn choice(herdr: &str) -> String {
    format!(
        "  Your choice: where you talk to the coordinator, who takes your wishes.
    In T3 Code, as a chat.                    yes: --agreed coordinator-in-t3code
      Without asking you: reading (agent-fleet's commands that only look are
        among it), and what your own Claude settings allow. For other commands
        and every change of a file it waits for your yes in the chat, also
        while you are away.
      To be asked less, your own later choice, either:
        allow agent-fleet in your Claude settings (every Claude of yours may
          then start agents, and those ask nothing), or
        pick Full access in the chat (it then runs anything without asking).
      Right after the start you open the chat `coordinator` and approve what it
        asks: it is agent-fleet taking its place.
      Open: T3 Code. While it is closed nobody hands out work.
      After a restart of this computer: you open T3 Code and run
        `agent-fleet setup`.
    In herdr, a program in a terminal window.   yes: --agreed coordinator-in-herdr
      Without asking you: what your own Claude settings allow. For the rest
        it asks in its herdr window.
      Open: nothing has to stay open. To talk to it you type `{herdr}`.
      After a restart of this computer: you run `agent-fleet setup`."
    )
}

fn services(names: &str) -> String {
    format!(
        "  If you want it: {names} become services that start with the
    computer (and so do your other services). After a restart they come back
    by themselves; for the coordinator you still run `agent-fleet setup`.
    They run under your user's service manager. If it ends (memory running out
    can end it), they all stay down until you run
    `sudo systemctl start user@$(id -u)` or restart the computer.
                                              yes: --agreed services"
    )
}

fn test_task(chat: bool) -> &'static str {
    match chat {
        true => {
            "  If you want it: at the end one small task on your own subscription to the AI
    program, to see that the fleet works. With the coordinator in a chat,
    it waits for your yes there at the steps
    that act.                                 yes: --agreed test-task"
        }
        false => {
            "  If you want it: at the end one small task on your own subscription to the AI
    program, to see that the fleet works.     yes: --agreed test-task"
        }
    }
}

/// What the one stop is about. Each part that is empty or `false` is not said.
#[derive(Default)]
pub(super) struct Stop {
    /// The programs whose agents will work unasked, when that yes is still to be given.
    pub unasked: Vec<&'static str>,
    /// The command that opens herdr, when where the coordinator sits is still to be chosen.
    pub choice: Option<String>,
    pub closed: bool,
    /// Who says yes to a merge is not chosen. It alone stops nothing.
    pub merges: bool,
    /// What would become services, when that may be said yes to.
    pub services: Option<&'static str>,
    pub test: bool,
    pub gh: bool,
    /// The question of where a project that is not on GitHub is kept.
    pub kept: Option<String>,
    /// Each folder to be trusted: what it is, and the command that asks.
    pub trust: Vec<(&'static str, String)>,
    /// Claude is to be started once, where no folder is left to trust.
    pub start: Option<String>,
    /// The `setup` to run next, with the yes already given.
    pub command: String,
}

impl Stop {
    pub(super) fn said(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.unasked.is_empty() {
            parts.push(format!(
                "  Your yes: agents that the fleet starts with {} run commands\n    and change \
                 files without asking first.",
                self.unasked.join(" or ")
            ));
        }
        parts.extend(self.kept.clone());
        parts.extend(self.choice.as_deref().map(choice));
        if self.closed {
            parts.push(OPEN_T3.into());
        }
        if self.merges {
            parts.push(super::merge_mode::CHOICE.into());
        }
        parts.extend(self.services.map(services));
        if self.test {
            parts.push(test_task(self.choice.is_some()).into());
        }
        let terminal = self.gh || !self.trust.is_empty() || self.start.is_some();
        if terminal {
            let mut once = String::from("  Once, in a terminal:");
            if self.gh {
                once.push_str("\n    Sign in to GitHub:  gh auth login");
            }
            const ASKS: &str = "\n      If it asks you to sign in, or about colours, or shows a \
                                notice: answer.";
            for (n, (name, command)) in self.trust.iter().enumerate() {
                let _ = write!(once, "\n    Trust {name}:  {command}");
                if n == 0 {
                    once.push_str(ASKS);
                }
                once.push_str("\n      Choose \"Yes, I trust this folder\", then leave with /exit");
            }
            if let Some(command) = &self.start {
                let _ = write!(once, "\n    Start Claude once:  {command}");
                once.push_str(ASKS);
                once.push_str("\n      Then leave with /exit");
            }
            parts.push(once);
        }
        let words = match self.merges {
            true => "yes and choice",
            false => "yes",
        };
        let next = match terminal {
            true => format!(
                "What to do next:\n  after the terminal step, run this, with the words of each \
                 {words} added to it:"
            ),
            false => {
                format!("What to do next, after their yes, with the words of each {words} added:")
            }
        };
        format!(
            "\nShow this to the person and ask. Do not answer for them.\nsetup has started \
             nothing yet.\n\n{}\n\nWhat needs you:\n{}\n\n{next}\n    {}\n",
            cleans(),
            parts.join("\n\n"),
            self.command
        )
    }
}

/// The end of a good run whose coordinator sits in the chat.
pub(super) const IN_CHAT: &str = "\
Talk to it there from now on. What it asks you in the chat, a question or a
yes to run or change something, you answer in the chat.
Pin the chat in T3 Code, so that you find it again.
Keep T3 Code open: while it is closed, the coordinator hears nothing.
After a restart of this computer, open T3 Code and run `agent-fleet setup`.";

/// What a `setup` says where the coordinator is in herdr and may be moved.
pub(super) const MOVE_LATER: &str = "The coordinator is in herdr. For a chat in T3 Code, run \
                                     `agent-fleet coordinator move --to t3code`.";

pub(super) const SEATED: &str = "  ✓ your coordinator is the chat \"coordinator\" in T3 Code";

fn not_moved(why: &str) -> String {
    format!(
        "  ! the coordinator did not move into T3 Code: {why}\n\nYour fleet runs all the same, \
         with the coordinator in herdr.\nTo try again, in a terminal:  agent-fleet coordinator \
         move --to t3code"
    )
}

/// [`not_moved`] where an earlier coordinator may still run: `what` of it, and how to end it.
fn earlier_runs(what: &str) -> String {
    format!(
        "  ! the coordinator did not move into T3 Code: {what}.\n\nYour fleet runs all the same, \
         with the coordinator in herdr. Start no other coordinator.\nOnce the earlier one has \
         ended, try again, in a terminal:  agent-fleet coordinator move --to t3code\n{}",
        crate::seat_move::take_off()
    )
}

/// Whether the coordinator sits where the host started it: in no chat, and on its way to none.
pub(super) fn home(data: &Path) -> bool {
    matches!(
        crate::seat::read(data),
        Read::Missing | Read::Seat(Seat { at: At::Home, .. })
    )
}

const NONE_NOW: &str = "the coordinator did not move into T3 Code, and the fleet has none now";

fn none_runs(why: &str) -> String {
    format!("  ! {NONE_NOW}: {why}")
}

/// A move that has not ended either way: the person may still be asked for their yes.
fn still_moving(why: &str) -> String {
    format!(
        "  ! the coordinator is still on its way into T3 Code: {why}\n\n\
         If the chat `coordinator` in T3 Code asks for your yes, give it there.\n\
         `agent-fleet doctor` says where the coordinator is."
    )
}

/// Moves the coordinator into the chat, where the person said yes to it and no run has tried
/// yet. A move that fails leaves a fleet that works: it is said, and the run goes on.
/// Answers whether it said that the move did not work.
pub(super) async fn move_in(ctx: &Ctx) -> Result<bool> {
    let data = &ctx.paths.dir;
    if !home(data) || !run::chat_to_do(data)? {
        return Ok(false);
    }
    // Before it is noted as tried: once the earlier one has ended, the next `setup` moves it.
    if let Some(what) = crate::cli::coordinator_move::refused_for_setup(ctx).await {
        println!("\n{}", super::named(&earlier_runs(&what)));
        return Ok(true);
    }
    run::note_chat_tried(data)?;
    println!();
    match crate::cli::coordinator_move::into_chat_for_setup(ctx).await {
        Ok(()) => Ok(false),
        // The host gave it up where no coordinator may be left: the run fails.
        Err(e) if e.is::<NoCoordinator>() => {
            let why = e.downcast::<NoCoordinator>()?.0;
            Err(Halt::told(NONE_NOW, none_runs(&why)))
        }
        Err(e) if e.is::<Refused>() => Err(refused()),
        Err(e) if e.is::<EarlierRuns>() => {
            let what = e.downcast::<EarlierRuns>()?.0;
            println!("{}", super::named(&earlier_runs(&what)));
            Ok(true)
        }
        Err(e) if home(data) => {
            println!("{}", super::named(&not_moved(&format!("{e:#}"))));
            Ok(true)
        }
        // Still on its way, or a seat nobody can read: where it is, is not said here.
        Err(e) => {
            println!("{}", super::named(&still_moving(&format!("{e:#}"))));
            Ok(true)
        }
    }
}

/// The end of a `setup` whose new chat refused its first request: no second coordinator is
/// started, and the run says the same each time.
pub(super) fn refused() -> anyhow::Error {
    let words = crate::state::AWAY_NEW_REFUSED;
    Halt::told(words, format!("  ! {words}"))
}

/// Whether the coordinator sits in its chat.
pub(super) fn seated(data: &Path) -> bool {
    matches!(
        crate::seat::read(data),
        Read::Seat(Seat {
            at: At::Seated { .. },
            ..
        })
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_move_that_left_no_coordinator_does_not_say_one_stayed() {
        let said = super::none_runs("look first with: claude agents");
        assert_eq!(
            said,
            "  ! the coordinator did not move into T3 Code, and the fleet has none now: \
             look first with: claude agents"
        );
        assert!(!said.contains("runs all the same"));
    }

    use super::*;

    fn command() -> String {
        "agent-fleet setup --program claude --agreed work-without-asking".into()
    }

    /// #2828: the move is refused before anything is written, and the next `setup` tries it.
    #[tokio::test]
    async fn a_setup_whose_earlier_coordinator_may_still_run_changes_nothing() {
        use crate::event::{Actor, ActorKind, AgentState, AgentUp, Envelope, Known};
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let store = crate::store::Store::open(&data.join("hub.db")).unwrap();
        let up = Known::AgentUp(AgentUp {
            agent: "agent:h/no-such-session/coordinator".into(),
            host: "h".into(),
            kind: Some("claude".into()),
            state: AgentState::Idle,
            pane: Some("w:1".into()),
        });
        let host = Actor {
            kind: ActorKind::Host,
            id: "host:h".into(),
        };
        let me = "agent:h/no-such-session/coordinator";
        let role = Known::AgentRole(crate::event::AgentRole {
            agent: me.into(),
            level: Some(crate::event::Level::RootCoordinator),
            lead: None,
            domain: None,
        });
        let agent = Actor {
            kind: ActorKind::Agent,
            id: me.into(),
        };
        for (by, body) in [(host, up), (agent, role)] {
            store
                .append(&Envelope::new(by, "p", body).into_event())
                .unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(crate::hub::Hub::new(store).unwrap(), "tok".into());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        std::fs::write(data.join("token"), "tok").unwrap();
        let token = data.join("token").to_string_lossy().into_owned();
        let args = ["agent-fleet", "--hub", &hub, "--token-file", &token];
        let ctx = Ctx {
            cli: crate::cli::Cli::try_parse_from(args.into_iter().chain([
                "--host-name",
                "h",
                "ps",
            ]))
            .unwrap(),
            paths: crate::client::Paths { dir: data.into() },
        };
        let yes = super::super::Agreed::CoordinatorInT3Code.word();
        run::note_yes(data, &[yes]).unwrap();
        assert!(run::chat_to_do(data).unwrap());
        // A program that keeps no records cannot be asked: its end stays not known.
        let held = crate::ended::Held {
            kind: "nothing".into(),
            pid: 1,
            started: chrono::Utc::now(),
            session: "s".into(),
            folder: data.into(),
            folder_set: None,
            program: data.join("x"),
            sees_shells: true,
            marks: Default::default(),
        };
        crate::ended::unproved::add(data, &held).unwrap();

        assert!(move_in(&ctx).await.unwrap(), "it says that it did not move");

        assert!(run::chat_to_do(data).unwrap(), "still to be done");
        assert_eq!(crate::seat::read(data), Read::Missing);
        assert_eq!(crate::seat_move::noted(data), None);
        server.abort();
    }

    #[test]
    fn the_shortest_stop_asks_for_the_yes_and_the_test() {
        let _line = crate::since::tests::pretend(crate::since::Line::NoFile);
        let said = Stop {
            unasked: vec!["Claude Code"],
            test: true,
            command: command(),
            ..Stop::default()
        }
        .said();
        let said = said.replace(&format!("{CLEANS}\n\n"), "");
        assert_eq!(
            said,
            "\nShow this to the person and ask. Do not answer for them.\n\
             setup has started nothing yet.\n\nWhat needs you:\n\
             \x20 Your yes: agents that the fleet starts with Claude Code run commands\n\
             \x20   and change files without asking first.\n\n\
             \x20 If you want it: at the end one small task on your own subscription to the AI\n\
             \x20   program, to see that the fleet works.     yes: --agreed test-task\n\n\
             What to do next, after their yes, with the words of each yes added:\n\
             \x20   agent-fleet setup --program claude --agreed work-without-asking\n"
        );
    }

    /// #2957: the person reads what goes by itself before what they are asked for.
    #[test]
    fn the_stop_says_what_the_fleet_cleans_up_before_it_asks() {
        let _line = crate::since::tests::pretend(crate::since::Line::NoFile);
        let said = Stop {
            command: command(),
            ..Stop::default()
        }
        .said();
        let at = |part: &str| said.find(part).unwrap_or_else(|| panic!("{part}: {said}"));
        assert!(at("setup has started nothing yet.") < at(CLEANS));
        assert!(at(CLEANS) < at("What needs you:"));
    }

    /// The agent shows it as the program prints it.
    #[test]
    fn the_setup_guide_says_what_the_fleet_cleans_up_in_the_same_words() {
        assert!(super::super::GUIDE.contains(&format!("```text\n{CLEANS}\n```")));
    }

    #[test]
    fn the_guide_has_the_section_the_cleanup_lines_lead_to() {
        let (_, anchor) = CLEANS.split_once('#').unwrap();
        assert_eq!(anchor, "what-the-fleet-cleans-up-by-itself");
        assert!(!all_the_rules().is_empty());
    }

    #[test]
    fn only_a_fleet_that_knows_what_was_there_promises_to_leave_it() {
        use crate::since::Line;
        assert_eq!(cleans_of(&Line::NoFile), CLEANS);
        let old = cleans_of(&Line::Existing);
        assert!(old.starts_with("The fleet cleans up your project by itself:\n  - Worktrees"));
        let rules = |said: &str| said[said.find("\n  - ").unwrap()..].to_owned();
        assert_eq!(rules(&old), rules(CLEANS));
    }

    /// The list in the section of docs/GUIDE.md that [`CLEANS`] leads to.
    fn all_the_rules() -> &'static str {
        let guide = include_str!("../../../docs/GUIDE.md");
        let (_, section) = guide
            .split_once("\n### What the fleet cleans up by itself\n")
            .unwrap();
        let (section, _) = section.split_once("\n### ").unwrap();
        let from = section.find("\n- ").unwrap() + 1;
        let end = section[from..].find("\n\n").unwrap();
        &section[from..from + end]
    }

    /// The agent answers questions from the same rules, and does not read them out.
    #[test]
    fn the_setup_guide_gives_the_agent_all_the_rules_after_the_lines_it_shows() {
        let guide = super::super::GUIDE;
        let at = |part: &str| guide.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at(CLEANS) < at("For you, not to read out"));
        assert!(at("For you, not to read out") < at(all_the_rules()));
    }

    /// The times it names are those the rules go by.
    #[test]
    fn the_cleanup_lines_name_the_rules_own_times() {
        let hours = |n: u64| std::time::Duration::from_secs(n * 3600);
        assert_eq!(crate::worktree::IDLE, hours(3 * 24));
        assert_eq!(crate::sweep::TREE_IDLE, hours(6));
        assert_eq!(crate::scan::UNHELD_MIN, chrono::Duration::minutes(10));
        assert!(CLEANS.contains("for 3 days"));
        for said in ["after\n  3 days", "after 6 hours", "after 10 minutes"] {
            assert!(all_the_rules().contains(said), "{said}");
        }
    }

    #[test]
    fn the_longest_stop_has_each_part_once_and_the_terminal_step_last() {
        let said = Stop {
            unasked: vec!["Claude Code", "Codex"],
            choice: Some("herdr".into()),
            services: Some("the hub and the host"),
            test: true,
            gh: true,
            trust: vec![("your folder", "cd ~/proj && claude".into())],
            command: command(),
            ..Stop::default()
        }
        .said();
        let order = [
            "with Claude Code or Codex run",
            "yes: --agreed coordinator-in-t3code",
            "yes: --agreed coordinator-in-herdr",
            "yes: --agreed services",
            "that act.                                 yes: --agreed test-task",
            "gh auth login",
            "Trust your folder:  cd ~/proj && claude",
            "after the terminal step",
        ];
        let at: Vec<usize> = order
            .iter()
            .map(|part| {
                assert_eq!(said.matches(part).count(), 1, "{part}: {said}");
                said.find(part).unwrap()
            })
            .collect();
        assert!(at.is_sorted(), "{said}");
    }

    /// #2823: the plan's place for it, after the coordinator's and before the services.
    #[test]
    fn the_stop_asks_who_says_yes_to_a_merge_and_speaks_of_a_choice() {
        let stop = Stop {
            choice: Some("herdr".into()),
            merges: true,
            services: Some("the hub and the host"),
            command: command(),
            ..Stop::default()
        };
        let said = stop.said();
        let at = |part: &str| said.find(part).unwrap_or_else(|| panic!("{part}: {said}"));
        assert!(at("--agreed coordinator-in-herdr") < at("yes: --merges ask"));
        assert!(at("yes: --merges never") < at("yes: --agreed services"));
        at("What to do next, after their yes, with the words of each yes and choice added:");
        let off = Stop {
            merges: false,
            ..stop
        };
        assert!(!off.said().contains("merg"), "{}", off.said());
    }

    #[test]
    fn with_t3_code_closed_a_person_is_not_told_to_run_again_and_the_end_says_the_move() {
        assert_eq!(question(Offer::Closed), None);
        assert_eq!(question(Offer::Chat), Some(QUESTION));
        // Open or closed, installed is enough.
        assert!(later(MuxKind::Herdr, true, true, true, false));
        for (kind, claude, home, t3, said_why) in [
            (MuxKind::Tmux, true, true, true, false),
            (MuxKind::Herdr, false, true, true, false),
            (MuxKind::Herdr, true, false, true, false),
            (MuxKind::Herdr, true, true, false, false),
            (MuxKind::Herdr, true, true, true, true),
        ] {
            assert!(!later(kind, claude, home, t3, said_why));
        }
    }

    #[test]
    fn a_folder_already_trusted_still_gets_the_first_start() {
        let said = Stop {
            start: Some("cd ~/proj && claude".into()),
            command: command(),
            ..Stop::default()
        }
        .said();
        assert!(
            said.contains("Start Claude once:  cd ~/proj && claude"),
            "{said}"
        );
        assert!(!said.contains("trust this folder"), "{said}");
        assert!(said.contains("after the terminal step"), "{said}");
    }
}
