//! Who says yes to a merge, as `setup` asks it, takes it with `--merges` and says it at the end
//! of a run (#2823 part 10). The mode is `[merge] mode` of the machine's fleet.toml; what each
//! means is `src/merge/`'s. All of it is behind [`crate::writers::WRITERS_ON`]: an older hub or
//! host refuses a fleet.toml with the key.

use std::path::Path;

use anyhow::{Context, Result, bail};

use super::stop::Halt;
use super::{Line, fyi, good, note};
use crate::cli::ctx::Ctx;
use crate::cli::remote_board;
use crate::forge::{self, Forge};
use crate::state::State;
use crate::writers::WRITERS_ON;
use crate::{doctor, setup};

/// The words of `--merges` in the order the question numbers them, and what the end of a run
/// says of each.
const MODES: [(&str, &str); 4] = [
    ("ask", "the fleet asks you every time"),
    (
        "visible",
        "the fleet asks you about what a user sees, leads decide the rest",
    ),
    ("leads", "leads decide"),
    ("never", "the fleet does not merge, people do it"),
];

/// What a fleet gets whose person chose nothing.
const CAREFUL: &str = MODES[0].0;

pub(super) const QUESTION: &str = "\
When a change is ready, who says yes to merging it (putting it into your project)?
  1  Ask me every time
  2  Ask me about what a user sees: screens and texts. Leads decide the rest
  3  Leads decide: the agents that lead the work
  4  The fleet does not merge: people do it
In each of them the repository's required checks must pass, and another agent
must have read the change.
It counts for every repository of this fleet, and you can change it later.
Your choice";

/// The part of the one stop.
pub(super) const CHOICE: &str =
    "  Your choice: who says yes to merging a change that is ready (putting it into
  your project).
    Ask me every time. It is this one if you do not choose.
                                              yes: --merges ask
    Ask me about what a user sees: screens and texts. Leads, the agents that
      lead the work, decide the rest.         yes: --merges visible
    Leads decide.                             yes: --merges leads
    The fleet does not merge: people do it.   yes: --merges never
    In each of them the repository's required checks must pass, and another
    agent must have read the change. That reading is paid by your own
    subscription to the AI program too.";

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
    match MODES.iter().find(|(known, _)| *known == word) {
        Some((known, _)) => Ok(Some(known)),
        None => bail!(
            "--merges takes ask, visible, leads or never, not \"{word}\". Nothing was changed."
        ),
    }
}

/// Refuses an agent of a fleet that is there, its coordinator too. The program cannot prove who
/// typed the flag; an agent of the fleet it knows.
pub(super) async fn persons_alone(ctx: &Ctx, word: &str) -> Result<()> {
    let agent = remote_board::fleet_agent_here(ctx).await? || is_coordinator(ctx).await?;
    match agent {
        true => Err(Halt::told(
            "an agent asked for another merge mode",
            format!("{REFUSED_AGENT} {word}"),
        )),
        false => Ok(()),
    }
}

async fn is_coordinator(ctx: &Ctx) -> Result<bool> {
    if ctx.cli.me.is_none() && std::env::var_os("HERDR_ENV").is_none() {
        return Ok(false);
    }
    let me = ctx.me().await?.id;
    Ok(ctx.state().await?.coordinator() == Some(me.as_str()))
}

/// Writes the mode into the fleet.toml of `dir`: what was chosen, or for a new fleet the careful
/// one. Answers whether a choice was written.
pub(super) fn write(dir: &Path, chosen: Option<&str>, new: bool) -> Result<()> {
    match chosen.or(new.then_some(CAREFUL)) {
        Some(word) if WRITERS_ON => setup::edit_machine(dir, |src| set(src, word)),
        _ => Ok(()),
    }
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

/// What the end of a run that set the mode, or began the fleet, says of it: the choice, a
/// repository that no program holds to it, and the hosts that may not hold a merge to it.
/// Nothing while the switch is off, or where neither happened.
pub(super) fn said(
    chosen: Option<&str>,
    new: bool,
    repo: &str,
    state: Option<&State>,
    here: &str,
) -> Vec<Line> {
    if !WRITERS_ON || (chosen.is_none() && !new) {
        return Vec::new();
    }
    let mut out = vec![mode_line(chosen)];
    if forge::to_ask(repo) != Forge::GitHub {
        out.push(not_held(repo));
    }
    if chosen.is_some()
        && let Some(state) = state
    {
        out.extend(hosts(
            state,
            here,
            crate::cmdline::build(),
            chrono::Utc::now(),
        ));
    }
    out
}

fn mode_line(chosen: Option<&str>) -> Line {
    match chosen.and_then(|word| MODES.iter().find(|(known, _)| *known == word)) {
        Some((_, says)) => good(format!("merges: {says}")),
        None => fyi(
            "merges: the fleet asks you every time, as nobody chose. To change it: `agent-fleet \
             setup --merges visible` (or leads, or never)",
        ),
    }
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
        for (word, _) in MODES {
            assert_eq!(given_with(Some(word), true).unwrap(), Some(word));
            assert!(
                CHOICE.contains(&format!("yes: --merges {word}\n")),
                "{word}"
            );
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
        const { assert!(!WRITERS_ON) }
        let dir = tempfile::tempdir().unwrap();
        // No fleet.toml is there: a write would fail.
        write(dir.path(), Some("leads"), true).unwrap();
        assert!(said(Some("leads"), true, "o/r", None, "h").is_empty());
        let mut help = <crate::cli::Cli as clap::CommandFactory>::command();
        let setup = help.find_subcommand_mut("setup").unwrap();
        let help = setup.render_long_help().to_string();
        assert!(
            help.contains("--agreed") && !help.contains("merges"),
            "{help}"
        );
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
        assert_eq!(
            shown(mode_line(Some("visible"))),
            "  ✓ merges: the fleet asks you about what a user sees, leads decide the rest\n"
        );
        assert_eq!(
            shown(mode_line(None)),
            "  · merges: the fleet asks you every time, as nobody chose. To change it: \
             `agent-fleet setup --merges visible` (or leads, or never)\n"
        );
        assert!(
            shown(not_held("o/r")).starts_with("  · o/r is not on GitHub: its agents are told")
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
