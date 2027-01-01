//! Who says yes to a merge, as `setup` asks it, takes it with `--merges` and says it at the end
//! of a run (#2823 part 10). The mode is `[merge] mode` of the machine's fleet.toml; what each
//! means is `src/merge/`'s. All of it is behind [`crate::writers::WRITERS_ON`]: an older hub or
//! host refuses a fleet.toml with the key.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::made::{Made, Role};
use super::stop::Halt;
use super::{Line, fyi, good, note};
use crate::cli::ctx::Ctx;
use crate::cli::remote_board;
use crate::fleet_config::MergeMode;
use crate::forge::{self, Forge};
use crate::kill::Table;
use crate::merge::rules::mode_of;
use crate::mux::{T3Ledger, taken};
use crate::state::State;
use crate::writers::WRITERS_ON;
use crate::{doctor, setup};

/// The words of `--merges` in the order the question numbers them, and what the end of a run
/// says of each.
const MODES: [(&str, MergeMode, &str); 4] = [
    ("ask", MergeMode::Ask, "the fleet asks you every time"),
    (
        "visible",
        MergeMode::Visible,
        "the fleet asks you about what a user sees, leads decide the rest",
    ),
    ("leads", MergeMode::Leads, "leads decide"),
    (
        "never",
        MergeMode::Never,
        "the fleet does not merge, people do it",
    ),
];

/// What a fleet gets whose person chose nothing.
const CAREFUL: &str = MODES[0].0;

/// Who says yes under each choice, as the operator approved it (#2823): the words are not ours
/// to change.
macro_rules! table {
    () => {
        r"Who says yes to merging a change (putting it into your project)?

The fleet merges nothing before another agent has read the change and the
checks that your repository requires have passed.

                                     what a user sees:       everything else
                                     screens, texts
                                     --------------------    ------------------
  1  Ask me every time               [ YOU ]                 [ YOU ]
  2  Ask me about what a user sees   [ YOU ]                 a lead
  3  Leads decide                    a lead                  a lead
  4  The fleet does not merge        people merge it         people merge it

  YOU: a question in your Inbox. The change waits for your answer.
  a lead: an agent that leads the work of other agents. You are not asked.
  With 4 the agents still make, read and check the change; a person merges
    it."
    };
}

pub(super) const QUESTION: &str = concat!(
    table!(),
    "\n\nIt counts for every repository of this fleet, and you can change it later.\nYour choice"
);

/// The part of the one stop.
pub(super) const CHOICE: &str = concat!(
    table!(),
    r"

  The words of each choice:
    1  yes: --merges ask       It is this one if you do not choose.
    2  yes: --merges visible
    3  yes: --merges leads
    4  yes: --merges never
  The reading by another agent is paid by your own subscription to the AI
  program too."
);

const REFUSED_AGENT: &str = "an agent of the fleet does not change who decides a merge. The \
                             person does it, on the board or in a terminal of their own: \
                             agent-fleet setup --merges";

/// The word an answer to [`QUESTION`] stands for; `None`: it is asked again.
pub(super) fn picked(answer: &str) -> Option<&'static str> {
    let n: usize = answer.trim().parse().ok()?;
    Some(MODES.get(n.checked_sub(1)?)?.0)
}

/// `--merges` as it was given, before anything is changed.
pub(super) fn given(word: Option<&str>) -> Result<Option<&'static str>> {
    given_with(word, WRITERS_ON)
}

fn given_with(word: Option<&str>, on: bool) -> Result<Option<&'static str>> {
    let Some(word) = word else { return Ok(None) };
    if !on {
        bail!("unexpected argument '--merges' found");
    }
    match MODES.iter().find(|(known, ..)| *known == word) {
        Some((known, ..)) => Ok(Some(known)),
        None => bail!(
            "--merges takes ask, visible, leads or never, not \"{word}\". Nothing was changed."
        ),
    }
}

/// Whether this run is an agent's of a fleet that is there, its coordinator's too.
pub(crate) async fn an_agents(ctx: &Ctx) -> Result<bool> {
    // This machine's own files first: they answer without a hub.
    Ok(no_persons_place(&ctx.paths.dir)
        || remote_board::fleet_agent_here(ctx).await?
        || is_coordinator(ctx).await?)
}

/// Refuses an agent of a fleet that is there, its coordinator too. The program cannot prove who
/// typed the flag; an agent of the fleet it knows.
pub(super) async fn persons_alone(ctx: &Ctx, word: &str) -> Result<()> {
    match an_agents(ctx).await? {
        true => Err(Halt::told(
            "an agent asked for another merge mode",
            super::named(&format!("{REFUSED_AGENT} {word}\n")),
        )),
        false => Ok(()),
    }
}

/// Whether this process sits in a chat of the fleet, or under the coordinator `setup` started.
/// What cannot be read proves no person.
fn no_persons_place(data: &Path) -> bool {
    // `main` took the thread id out of the environment: only `seat::var` still knows it.
    in_a_chat(data, crate::seat::var)
        || crate::kill::table()
            .and_then(|procs| under_coordinator(data, &procs, std::process::id()))
            .unwrap_or(true)
}

async fn is_coordinator(ctx: &Ctx) -> Result<bool> {
    if ctx.cli.me.is_none() && std::env::var_os("HERDR_ENV").is_none() {
        return Ok(false);
    }
    let me = ctx.me().await?.id;
    Ok(ctx.state().await?.coordinator() == Some(me.as_str()))
}

/// Whether `var` is the environment of a T3 Code chat that a file of the fleet names, whoever's
/// it is: the seat, the taken chats or the ledger. A person's own chat is in none of them.
fn in_a_chat(data: &Path, var: impl Fn(&str) -> Option<String>) -> bool {
    let Some(thread) = var("T3CODE_THREAD_ID").filter(|id| !id.is_empty()) else {
        return false;
    };
    !matches!(taken::chat_here(data, var), taken::Shell::Neither)
        || matches!(crate::seat::read(data), crate::seat::Read::Unreadable(_))
        || matches!(taken::read(data), taken::Read::Unreadable(_))
        || T3Ledger::load(&data.join("t3code-ledger.json"))
            .map_or(true, |ledger| ledger.agent_in(&thread).is_some())
}

/// Whether `pid` runs under the program `setup` started for the coordinator in a pane, tmux's
/// too: no name in its environment tells of it.
fn under_coordinator(data: &Path, procs: &Table, pid: u32) -> Result<bool> {
    let made = Made::load(data)?;
    let program = made.pane(Role::Coordinator).and_then(|p| p.program);
    let Some(program) = program.filter(|p| p.alive()) else {
        return Ok(false);
    };
    let mut at = pid;
    // Bounded, so a table that goes in a circle cannot hang it.
    for _ in 0..=procs.len() {
        if at == program.pid {
            return Ok(true);
        }
        let Some(parent) = procs.get(&at) else { break };
        at = parent.ppid;
    }
    Ok(false)
}

/// Refuses `--merges` in a run that moves the hub and the host, or finishes such a move: that
/// run does nothing else, and the choice would be lost without a word.
pub(super) fn not_with_a_move(word: Option<&str>) -> Result<()> {
    let Some(word) = word else { return Ok(()) };
    Err(Halt::told(
        "a merge mode was given with a move",
        super::named(&format!(
            "--merges does not go with a move of the hub and the host into or out of services. \
             Nothing was changed. Finish the move without it, then: agent-fleet setup --merges \
             {word}\n"
        )),
    ))
}

/// What a run did about the mode of the fleet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Done {
    /// Nothing: it stands as it stood.
    Kept,
    Chosen(&'static str),
    /// A new fleet whose person did not choose has the careful one.
    NobodyChose,
}

/// Writes the mode into the fleet.toml of `dir`: the one chosen, or in a `new` fleet that has
/// none the careful one.
pub(super) fn write(dir: &Path, chosen: Option<&str>, new: bool) -> Result<Done> {
    write_with(dir, chosen, new, WRITERS_ON)
}

fn write_with(dir: &Path, chosen: Option<&str>, new: bool, on: bool) -> Result<Done> {
    if !on {
        return Ok(Done::Kept);
    }
    let done = match given_with(chosen, on)? {
        Some(word) => Done::Chosen(word),
        None if new && crate::merge::machine_config(Some(dir), "")?.mode.is_none() => {
            Done::NobodyChose
        }
        None => return Ok(Done::Kept),
    };
    let word = match done {
        Done::Chosen(word) => word,
        _ => CAREFUL,
    };
    setup::edit_machine(dir, |src| set(src, word))?;
    Ok(done)
}

/// `src` with `mode = "<word>"` in its `[merge]` table, every other line kept. The result is
/// read again and must say exactly that, or nothing is changed.
fn set(src: &str, word: &str) -> Result<String> {
    let mut want: toml::Table = src.parse()?;
    let merge = want
        .entry("merge")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    let by_hand = "cannot set [merge] mode in place; write it by hand";
    let merge = merge.as_table_mut().context(by_hand)?;
    merge.insert("mode".into(), word.into());

    let entry = format!("mode = {}", toml::Value::String(word.into()));
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    match lines
        .iter()
        .position(|l| setup::is_header(l, Some("merge")))
    {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| setup::is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let old = (h + 1..end).find(|&i| setup::key_of(&lines[i]).as_deref() == Some("mode"));
            match old {
                Some(i) => lines[i] = entry,
                None => lines.insert(h + 1, entry),
            }
        }
        None => lines.extend([String::new(), "[merge]".into(), entry]),
    }
    let out = lines.join("\n") + "\n";
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// The repository a run is about, and what is known of the fleet around it.
pub(super) struct About<'a> {
    pub dir: &'a Path,
    pub repo: &'a str,
    pub checkout: &'a Path,
    pub state: Option<&'a State>,
    /// This machine's name.
    pub here: &'a str,
}

/// What the end of a good run says of merges: who says yes, where a repository has a mode of its
/// own, one that no program holds to it, and the hosts that may not hold a merge to it. Nothing
/// while the switch is off.
pub(super) fn said(done: Done, about: &About<'_>) -> Vec<Line> {
    if !WRITERS_ON {
        return Vec::new();
    }
    said_on(done, about)
}

fn said_on(done: Done, about: &About<'_>) -> Vec<Line> {
    let repo = about.repo;
    let now = mode_of(repo, about.checkout, about.dir);
    let word = match done {
        Done::Kept => {
            return now
                .map(|mode| mode_line(mode.as_deref()))
                .into_iter()
                .collect();
        }
        Done::Chosen(word) => word,
        Done::NobodyChose => CAREFUL,
    };
    let mut out = vec![match done {
        Done::NobodyChose => fyi(NOBODY_CHOSE),
        _ => mode_line(Some(word)),
    }];
    if let Some(Some(own)) = now.map(|m| m.map(|own| MergeMode::of(&own)))
        && own != MergeMode::of(word)
    {
        out.push(fyi(format!(
            "{repo} has a setting of its own, which counts there: {}",
            says(own)
        )));
    }
    if forge::to_ask(repo) != Forge::GitHub && forge::remote_of(repo).is_none() {
        out.push(not_held(repo));
    }
    if let (Done::Chosen(_), Some(state)) = (done, about.state) {
        let (mine, now) = (crate::cmdline::build(), chrono::Utc::now());
        out.extend(hosts(state, about.here, mine, now));
    }
    out
}

const NOBODY_CHOSE: &str = "merges: the fleet asks you every time, as nobody chose. To change it: \
                            agent-fleet setup --merges visible (or leads, or never)";

const NOT_SET: &str = "merges: not set, so only the agents' texts say who decides. To set it: \
                       agent-fleet setup --merges ask (or visible, leads, never)";

fn says(mode: MergeMode) -> &'static str {
    MODES
        .iter()
        .find(|(_, known, _)| *known == mode)
        .map_or("", |(.., says)| says)
}

/// The mode in force as one line; `None`: none is set.
fn mode_line(word: Option<&str>) -> Line {
    match word {
        Some(word) => good(format!("merges: {}", says(MergeMode::of(word)))),
        None => fyi(NOT_SET),
    }
}

/// What `setup --check` says where a connected repository has no mode.
pub(super) fn not_set<'a>(
    dir: &Path,
    repos: impl IntoIterator<Item = (&'a String, &'a PathBuf)>,
) -> Option<Line> {
    if !WRITERS_ON {
        return None;
    }
    let mut repos = repos.into_iter();
    repos
        .any(|(repo, checkout)| mode_of(repo, checkout, dir) == Some(None))
        .then(|| fyi(NOT_SET))
}

/// What `repo add` says of the mode the repository now has; `None` while the switch is off.
pub(crate) fn of_added(dir: &Path, repo: &str, checkout: &Path) -> Option<String> {
    if !WRITERS_ON {
        return None;
    }
    let mode = mode_of(repo, checkout, dir)?;
    Some(super::named(&mode_line(mode.as_deref()).text))
}

fn not_held(repo: &str) -> Line {
    fyi(format!(
        "{repo} is not on GitHub: its agents are told this choice, but no program holds them to it"
    ))
}

/// Each other machine that may not hold a merge to the mode: which of two builds is older is
/// not known, so only that it is another.
fn hosts(state: &State, here: &str, mine: &str, now: chrono::DateTime<chrono::Utc>) -> Vec<Line> {
    let others = state.hosts.iter().filter(|(name, _)| *name != here);
    others
        .filter_map(|(name, host)| {
            if !doctor::host_live(host.ts, now) {
                return Some(note(format!(
                    "the host `{name}` is away: update it before it comes back."
                )));
            }
            (host.commit.as_deref() != Some(mine)).then(|| {
                note(format!(
                    "the host `{name}` runs another build of agent-fleet than this machine: a \
                     merge run there may not be held to this. Update both to the same version."
                ))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use crate::client::Paths;

    /// #2823: the approved drawing, letter for letter, at a terminal of 80 columns.
    #[test]
    fn the_merge_question_is_the_approved_one() {
        const APPROVED: &str = r"Who says yes to merging a change (putting it into your project)?

The fleet merges nothing before another agent has read the change and the
checks that your repository requires have passed.

                                     what a user sees:       everything else
                                     screens, texts
                                     --------------------    ------------------
  1  Ask me every time               [ YOU ]                 [ YOU ]
  2  Ask me about what a user sees   [ YOU ]                 a lead
  3  Leads decide                    a lead                  a lead
  4  The fleet does not merge        people merge it         people merge it

  YOU: a question in your Inbox. The change waits for your answer.
  a lead: an agent that leads the work of other agents. You are not asked.
  With 4 the agents still make, read and check the change; a person merges
    it.";
        const AT_A_TERMINAL: &str = "It counts for every repository of this fleet, and you can change it later.\nYour choice";
        const FOR_AN_AGENT: &str = r"  The words of each choice:
    1  yes: --merges ask       It is this one if you do not choose.
    2  yes: --merges visible
    3  yes: --merges leads
    4  yes: --merges never
  The reading by another agent is paid by your own subscription to the AI
  program too.";
        assert_eq!(QUESTION, format!("{APPROVED}\n\n{AT_A_TERMINAL}"));
        assert_eq!(CHOICE, format!("{APPROVED}\n\n{FOR_AN_AGENT}"));
        let wide = |line: &&str| line.chars().count() > 80;
        assert_eq!(QUESTION.lines().chain(CHOICE.lines()).find(wide), None);
    }

    /// It has no name in its environment that says who it is.
    #[test]
    fn a_coordinator_in_a_pane_of_setups_is_known() {
        use super::super::made::{MadePane, Proven};
        let dir = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let proc = |ppid| crate::kill::Proc {
            ppid,
            name: "x".into(),
            args: None,
            service: None,
        };
        // 7 runs under this process, 9 beside it.
        let procs = Table::from([(7, proc(8)), (8, proc(me)), (me, proc(1)), (9, proc(1))]);
        let is = |pid| under_coordinator(dir.path(), &procs, pid).unwrap();
        assert!(!is(7), "no record of a coordinator");

        let mut made = Made::default();
        made.put(MadePane {
            role: Role::Coordinator,
            pane: "%1".into(),
            workspace: "w".into(),
            shell: None,
            program: Proven::of(me),
            typed: true,
        });
        made.save(dir.path()).unwrap();
        assert!(is(7) && is(me));
        assert!(!is(9), "a person's own terminal");
        // The pid was handed out again: that program is not the one setup started.
        let mut other = Proven::of(me).unwrap();
        other.started -= chrono::Duration::hours(1);
        made.panes[0].program = Some(other);
        made.save(dir.path()).unwrap();
        assert!(!is(7));
    }

    const CHILD: &str = "AGENT_FLEET_TEST_MERGES_FROM";

    /// The real way of `setup --merges`, after `main` took the thread id out of the environment.
    /// That is once for a whole process, so each case has a process of its own.
    #[tokio::test]
    async fn a_chat_of_the_fleet_is_refused_and_a_persons_own_is_not() {
        if let Some(data) = std::env::var_os(CHILD) {
            // SAFETY: this process runs one test, and its other thread only waits for it.
            unsafe { crate::seat::take_thread() };
            assert!(std::env::var_os("T3CODE_THREAD_ID").is_none());
            let cli = <Cli as clap::Parser>::try_parse_from(["agent-fleet", "setup"]).unwrap();
            let paths = Paths { dir: data.into() };
            match persons_alone(&Ctx { cli, paths }, "leads").await {
                Ok(()) => println!("ANSWER let through"),
                Err(e) if e.downcast_ref::<Halt>().is_some() => println!("ANSWER refused"),
                Err(e) => println!("ANSWER error {e:#}"),
            }
            return;
        }
        let seat = serde_json::json!({"version": 1, "attempt": "a", "state": "seated",
            "session": "s", "program": "claude", "url": "http://127.0.0.1:1",
            "token_file": "/none", "thread": "chat"})
        .to_string();
        let taken = serde_json::json!({"version": 1, "chats": [{"name": "worker",
            "session": "s", "program": "claude", "url": "http://127.0.0.1:1",
            "token_file": "/none", "thread": "chat"}]})
        .to_string();
        // The root coordinator's entry: the seat does not have it, and no hub can be asked.
        let ledger = serde_json::json!({"entries": [{"key": "k", "name": "coordinator",
            "life": {"state": "open", "thread": "chat"}}]})
        .to_string();
        let (seat_at, taken_at) = (crate::seat::path(Path::new("")), taken::path(Path::new("")));
        let ledger_at = Path::new("t3code-ledger.json").to_path_buf();
        let all = [
            (&seat_at, &seat),
            (&taken_at, &taken),
            (&ledger_at, &ledger),
        ];
        let broken = "{".to_string();
        let mut cases = vec![(vec![], "chat", false, "let through")];
        // Each file alone names it, or cannot be read.
        for (at, text) in all {
            cases.push((vec![(at, text)], "chat", false, "refused"));
            cases.push((vec![(at, &broken)], "chat", false, "refused"));
            // A terminal of the person, in no chat.
            cases.push((vec![(at, &broken)], "", false, "let through"));
        }
        // A chat with a pane's mark too.
        cases.push((vec![all[0]], "chat", true, "refused"));
        // The person's own chat, beside those of the fleet.
        cases.push((all.to_vec(), "of-a-person", false, "let through"));
        for (files, thread, marked, wanted) in cases {
            let dir = tempfile::tempdir().unwrap();
            for (at, text) in &files {
                std::fs::write(dir.path().join(at), text).unwrap();
            }
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            again
                .args(["--exact", "--nocapture", "--test-threads=1"])
                .arg("cli::onboard::merge_mode::tests::a_chat_of_the_fleet_is_refused_and_a_persons_own_is_not")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                // clap builds every command on the stack of the test's thread.
                .env("RUST_MIN_STACK", "16777216")
                .env("HOME", dir.path())
                .env("AGENT_FLEET_HOME", dir.path())
                .env("AGENT_FLEET_CONFIG_DIR", dir.path())
                .env(CHILD, dir.path());
            if !thread.is_empty() {
                again.env("T3CODE_THREAD_ID", thread);
            }
            if marked {
                again.env(crate::seat::PANE_MARKS[0], "x");
            }
            let out = again.output().unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                said.contains(&format!("ANSWER {wanted}")),
                "{files:?} {thread:?}: {said}{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn a_choice_beside_a_move_is_refused_and_not_dropped() {
        assert!(not_with_a_move(None).is_ok());
        assert!(not_with_a_move(Some("leads")).is_err());
    }

    #[test]
    fn an_answer_is_a_number_of_the_four_and_anything_else_is_asked_again() {
        let all: Vec<_> = ["1", " 2 ", "3", "4"].iter().map(|a| picked(a)).collect();
        assert_eq!(
            all,
            [Some("ask"), Some("visible"), Some("leads"), Some("never")]
        );
        for wrong in ["0", "5", "-1", "", "leads", "1 2"] {
            assert_eq!(picked(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn the_flag_takes_the_four_words_and_refuses_the_rest() {
        for (word, ..) in MODES {
            assert_eq!(given_with(Some(word), true).unwrap(), Some(word));
            // Each word ends its line, but for the one with a note beside it.
            let yes = format!("yes: --merges {word}");
            let named = |line: &str| line.ends_with(&yes) || line.contains(&format!("{yes}  "));
            assert!(CHOICE.lines().any(named), "{word}");
        }
        assert_eq!(given_with(None, true).unwrap(), None);
        assert_eq!(
            given_with(Some("all"), true).unwrap_err().to_string(),
            "--merges takes ask, visible, leads or never, not \"all\". Nothing was changed."
        );
        assert!(given_with(Some("Ask"), true).is_err());
    }

    /// #2823: until every hub and host reads the key, no word of it is seen and nothing is
    /// written.
    #[test]
    fn with_the_switch_off_there_is_no_such_flag_and_nothing_is_written() {
        assert!(given_with(None, false).unwrap().is_none());
        let refused = given_with(Some("ask"), false).unwrap_err().to_string();
        assert_eq!(refused, "unexpected argument '--merges' found");
        let dir = tempfile::tempdir().unwrap();
        // No fleet.toml is there: a write would fail.
        for chosen in [Some("leads"), None] {
            let done = write_with(dir.path(), chosen, true, false).unwrap();
            assert_eq!(done, Done::Kept);
        }
    }

    #[test]
    fn the_mode_goes_into_the_merge_table_and_every_other_line_stays() {
        for (src, want) in [
            ("", "\n[merge]\nmode = \"ask\"\n"),
            (
                "brief = \"b\" # mine\n[merge] # ours\ngate = \"g\"\n[idle]\nstale_min = 1\n",
                "brief = \"b\" # mine\n[merge] # ours\nmode = \"ask\"\ngate = \"g\"\n[idle]\nstale_min = 1\n",
            ),
            (
                "[merge]\ngate = \"g\"\nmode = \"leads\"\n",
                "[merge]\ngate = \"g\"\nmode = \"ask\"\n",
            ),
            // A repository's own mode is not the machine's.
            (
                "[merge.repos.\"o/r\"]\nmode = \"leads\"\n",
                "[merge.repos.\"o/r\"]\nmode = \"leads\"\n\n[merge]\nmode = \"ask\"\n",
            ),
        ] {
            assert_eq!(set(src, "ask").unwrap(), want);
            assert_eq!(set(want, "ask").unwrap(), want, "a second time");
        }
    }

    #[test]
    fn a_file_it_cannot_edit_is_refused_and_not_guessed_at() {
        for src in [
            "merge = { gate = \"g\" }\n",
            "merge.gate = \"g\"\n",
            "merge = 1\n",
            "x = \"\"\"\n[merge]\n\"\"\"\n",
        ] {
            let e = set(src, "ask").unwrap_err().to_string();
            assert!(e.contains("by hand"), "{src}: {e}");
        }
        assert!(set("[merge", "ask").is_err());
    }

    #[test]
    fn the_lines_have_the_agreed_words() {
        let shown = |l: Line| l.render(false);
        for (word, line) in [
            ("ask", "the fleet asks you every time"),
            (
                "visible",
                "the fleet asks you about what a user sees, leads decide the rest",
            ),
            ("leads", "leads decide"),
            ("never", "the fleet does not merge, people do it"),
            // Read as the careful one.
            ("later", "the fleet asks you every time"),
        ] {
            assert_eq!(
                shown(mode_line(Some(word))),
                format!("  ✓ merges: {line}\n")
            );
        }
        assert_eq!(
            shown(mode_line(None)),
            "  · merges: not set, so only the agents' texts say who decides. To set it: \
             agent-fleet setup --merges ask (or visible, leads, never)\n"
        );
        assert_eq!(
            shown(not_held("o/r")),
            "  · o/r is not on GitHub: its agents are told this choice, but no program holds \
             them to it\n"
        );
    }

    /// A machine whose fleet.toml and whose repository's own say `machine` and `own`.
    fn fleet(machine: &str, own: Option<&str>) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (dir, checkout) = (t.path().join("cfg"), t.path().join("co"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(checkout.join(".agent-fleet")).unwrap();
        std::fs::write(dir.join("fleet.toml"), machine).unwrap();
        if let Some(own) = own {
            let file = checkout.join(".agent-fleet/fleet.toml");
            std::fs::write(file, format!("brief = \"b.md\"\n{own}")).unwrap();
        }
        (t, dir, checkout)
    }

    fn end(machine: &str, own: Option<&str>, chosen: Option<&str>, new: bool) -> Vec<String> {
        let (_t, dir, checkout) = fleet(machine, own);
        let done = write_with(&dir, chosen, new, true).unwrap();
        let about = About {
            dir: &dir,
            repo: "o/r",
            checkout: &checkout,
            state: None,
            here: "h",
        };
        let lines = said_on(done, &about);
        lines.iter().map(|l| l.text.clone()).collect()
    }

    #[test]
    fn the_end_of_a_run_says_the_mode_that_is_in_force() {
        let ask = "merges: the fleet asks you every time";
        // A new fleet: chosen, and not.
        assert_eq!(
            end("", None, Some("leads"), true)[0],
            "merges: leads decide"
        );
        assert_eq!(end("", None, None, true)[0], NOBODY_CHOSE);
        // One that stands: as it is, and none is written for it.
        assert_eq!(end("", None, None, false), [NOT_SET]);
        assert_eq!(end("[merge]\nmode = \"ask\"\n", None, None, false), [ask]);
        // Settings that were there before the first run are not written over.
        assert_eq!(
            end("[merge]\nmode = \"leads\"\n", None, None, true),
            ["merges: leads decide"]
        );
    }

    /// The choice is the fleet's; a stricter one of the repository's file counts there.
    #[test]
    fn a_repository_with_a_mode_of_its_own_is_not_promised_the_fleets() {
        let own = "o/r has a setting of its own, which counts there: ";
        let strict = end("", Some("[merge]\nmode = \"ask\"\n"), Some("leads"), false);
        assert_eq!(strict[0], "merges: leads decide");
        assert_eq!(strict[1], format!("{own}the fleet asks you every time"));
        let softer = end("", Some("[merge]\nmode = \"leads\"\n"), Some("ask"), false);
        assert!(!softer.iter().any(|l| l.starts_with(own)), "{softer:?}");
        let section = "[merge.repos.\"o/r\"]\nmode = \"never\"\n";
        let section = end(section, None, Some("visible"), false);
        assert_eq!(
            section[1],
            format!("{own}the fleet does not merge, people do it")
        );
    }

    #[test]
    fn a_host_of_another_build_one_that_names_none_and_one_away_are_each_named() {
        let now = chrono::Utc::now();
        let host = |ago, commit: Option<&str>| -> crate::state::Host {
            let ts = now - chrono::Duration::hours(ago);
            let said = serde_json::json!({
                "disk_free": 0, "disk_total": 0, "agents": 0, "ts": ts, "commit": commit
            });
            serde_json::from_value(said).unwrap()
        };
        let mut state = State::default();
        state.hosts.insert("here".into(), host(0, Some("other")));
        state.hosts.insert("same".into(), host(0, Some("mine")));
        assert!(hosts(&state, "here", "mine", now).is_empty());
        state.hosts.insert("mac".into(), host(0, Some("other")));
        state.hosts.insert("old".into(), host(0, None));
        state.hosts.insert("zzz".into(), host(24, Some("mine")));
        let said: Vec<String> = hosts(&state, "here", "mine", now)
            .iter()
            .map(|l| l.render(false))
            .collect();
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(said[0].starts_with("  ! the host `mac` runs another build"));
        assert!(said[1].starts_with("  ! the host `old` runs another build"));
        assert_eq!(
            said[2],
            "  ! the host `zzz` is away: update it before it comes back.\n"
        );
    }
}
