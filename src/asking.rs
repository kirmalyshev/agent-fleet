//! An agent that keeps asking for permissions (#2894): the rule, and what the fleet says of it.
//! It finds and tells; it changes nothing. A prompt counts where its program asks for a
//! permission: a question it puts to a person does not, nor does a screen before the agent
//! first worked, nor anything of the coordinator.

use chrono::{DateTime, Duration, Utc};

use crate::event::{AgentState, Level};
use crate::program::Program;
use crate::state::{EpisodeCause, State};

/// The prompts of one agent life that are too many when they fall within [`WINDOW`].
pub(crate) const TIMES: usize = 3;
/// How far back prompts are counted, and how long one may stand.
pub(crate) const WINDOW: Duration = Duration::minutes(15);
/// How far apart a program's word of a question and the prompt it made can arrive.
const SAME: Duration = Duration::minutes(1);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Asks {
    /// Prompts within [`WINDOW`].
    pub times: usize,
    /// How long the one that waits now has waited, when that is [`WINDOW`] or more.
    pub standing: Option<Duration>,
    /// It has no sandbox it asked for, so its first prompt is one too many (#2890).
    pub unsandboxed: bool,
}

impl Asks {
    pub(crate) fn words(&self) -> String {
        match self.standing {
            Some(d) => format!("has waited {} min at a permission prompt", d.num_minutes()),
            None if self.unsandboxed => "asks at each command: it has no sandbox".into(),
            None => format!(
                "asked for permission {} times in {} min",
                self.times,
                WINDOW.num_minutes()
            ),
        }
    }
}

/// What is said of an agent at its program's widest level in a checkout of its own, where the
/// fleet writes no guard hook.
pub(crate) const UNGUARDED: &str = "it runs with no question and no guard, in a person's own \
checkout, as its profile says. The way out is a worktree, or a lower level in the profile";

/// Whether the host of `id` said that of its present life.
pub(crate) fn unguarded(s: &State, id: &str) -> bool {
    let life = s.agents.get(id).map(|a| &a.life);
    let asks = s.permission_asks.get(id);
    asks.is_some_and(|p| p.unguarded && life == Some(&p.life))
}

/// Whether `screen` of `id` shows a question form its agent said it waits at (#3035): a declared
/// wait (`agent-fleet wait`), a question's footer, and its program's word, since that wait, that
/// the last prompt is a question: no more than the question's own prompt came since, and the
/// agent has not worked since. Where one of them is not certain the answer is no, so the alarm
/// stays; a tmux pane has no word of its program.
pub(crate) fn question_awaited(s: &State, id: &str, screen: &str) -> bool {
    let (Some(wait), Some(a)) = (s.wait_of(id), s.agents.get(id)) else {
        return false;
    };
    let Some(p) = s.permission_asks.get(id).filter(|p| p.life == a.life) else {
        return false;
    };
    let Some(q) = p.questions.iter().max().filter(|q| **q >= wait.since) else {
        return false;
    };
    a.worked.is_none_or(|w| w <= *q)
        && p.at.iter().all(|t| *t <= *q + SAME)
        && p.at.iter().filter(|t| **t >= *q).count() <= 1
        && crate::program::screen::question_footer(screen)
}

/// The prompts of `id`'s life within [`WINDOW`], questions left out.
pub(crate) fn times(s: &State, id: &str, now: DateTime<Utc>) -> usize {
    let life = s.agents.get(id).map(|a| &a.life);
    let Some(p) = s.permission_asks.get(id).filter(|p| life == Some(&p.life)) else {
        return 0;
    };
    let question = |t: DateTime<Utc>| p.questions.iter().any(|q| (t - *q).abs() <= SAME);
    p.at.iter()
        .filter(|t| now - **t <= WINDOW && !question(**t))
        .count()
}

/// Whether `id` asks too often: [`TIMES`] prompts within [`WINDOW`], or one that has stood
/// that long, over the refusals and rings in between (`State::at_prompts_since`).
pub(crate) fn too_often(s: &State, id: &str, now: DateTime<Utc>) -> Option<Asks> {
    let a = s.agents.get(id)?;
    let coordinator = s
        .roles
        .get(id)
        .is_some_and(|r| r.level == Level::RootCoordinator);
    if coordinator {
        return None;
    }
    let times = times(s, id, now);
    let program = a.kind.as_deref().and_then(Program::of);
    let cause = s.episodes.get(id).map(|e| e.cause);
    let permission = match cause {
        Some(EpisodeCause::Permission) => true,
        Some(_) => false,
        // A program that says nothing of its prompts: a block after its first turn.
        None => !program.is_some_and(|p| p.asking.signalled) && a.worked.is_some(),
    };
    let asked_a_question = s
        .permission_asks
        .get(id)
        .is_some_and(|p| p.questions.iter().any(|q| (a.since - *q).abs() <= SAME));
    let standing = (a.state == AgentState::Blocked && permission && !asked_a_question)
        .then(|| s.at_prompts_since(id, now))
        .flatten()
        .map(|since| now - since)
        .filter(|d| *d >= WINDOW);
    let unsandboxed = s
        .permission_asks
        .get(id)
        .is_some_and(|p| p.life == a.life && p.unsandboxed);
    let limit = if unsandboxed { 1 } else { TIMES };
    (times >= limit || standing.is_some()).then_some(Asks {
        times,
        standing,
        unsandboxed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AgentSignal, Event, Known};
    use crate::state::ASKS_REF;
    use crate::state::prompts_tests::{A, LEAD, at, case, state, t0};

    fn signal(secs: i64, signal: &str, tool: Option<&str>) -> Event {
        let detail = tool.map(str::to_string);
        at(
            secs,
            "host:h",
            Known::AgentSignal(AgentSignal {
                agent: A.into(),
                program: "claude".into(),
                signal: signal.into(),
                detail,
            }),
        )
    }

    fn after(secs: i64) -> DateTime<Utc> {
        t0() + Duration::seconds(secs)
    }

    /// #3035: each proof alone, or two of them, leave the alarm.
    #[test]
    fn a_question_is_awaited_only_with_the_wait_the_form_and_the_programs_word() {
        let form = "Which?\n  1. A\n❯ Submit\n\nEnter to select · ↑/↓ to navigate · Esc to cancel";
        let permission =
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel · Tab to amend";
        let wait = |secs: i64| {
            at(
                secs,
                A,
                Known::BlockerRaised(crate::event::BlockerRaised {
                    agent: None,
                    what: "the person's answers".into(),
                    owner: None,
                    unblocks_when: None,
                    wake_at: None,
                    pid: None,
                    started: None,
                }),
            )
        };
        let awaited = |events: &[Event], screen: &str| {
            let (mut s, _) = case();
            for e in events {
                s.apply(e);
            }
            question_awaited(&s, A, screen)
        };
        let asked = signal(110, "asked", Some("AskUserQuestion"));
        let prompt = signal(116, "permission", None);
        let all = [wait(100), asked.clone(), prompt.clone()];
        assert!(awaited(&all, form));
        assert!(!awaited(&all, permission), "the screen");
        assert!(!awaited(&[asked.clone(), prompt.clone()], form), "no wait");
        assert!(
            !awaited(&[wait(100), prompt], form),
            "no word of a question"
        );
        assert!(!awaited(&[asked, wait(200)], form), "an earlier question");
        let later = signal(300, "permission", None);
        assert!(
            !awaited(&[all[0].clone(), all[1].clone(), later], form),
            "a later permission prompt"
        );
        // The form answered within `SAME`, then a prompt that draws a question's footer.
        let select =
            "Do you want to proceed?\n❯ 1. Yes\n  2. No\n enter to confirm · esc to cancel";
        let worked = state(120, AgentState::Working);
        let mut answered = all.to_vec();
        answered.extend([
            worked.clone(),
            signal(145, "asked", Some("Bash")),
            signal(150, "permission", None),
        ]);
        assert!(!awaited(&answered, select), "answered, then asked again");
        let mut back = all.to_vec();
        back.push(worked);
        assert!(!awaited(&back, form), "it has worked since");
        let mut two = all.to_vec();
        two.push(signal(150, "permission", None));
        assert!(!awaited(&two, select), "two prompts since the question");
    }

    /// An agent that worked and met `n` prompts, each answered, a minute apart.
    fn asked(n: i64, tool: &str) -> State {
        let (mut s, _) = case();
        for i in 0..n {
            let from = 100 + i * 60;
            s.apply(&signal(from, "asked", Some(tool)));
            s.apply(&state(from, AgentState::Blocked));
            s.apply(&signal(from + 6, "permission", None));
            s.apply(&state(from + 20, AgentState::Working));
        }
        s
    }

    #[test]
    fn three_permission_prompts_in_fifteen_minutes_are_too_many() {
        assert_eq!(too_often(&asked(2, "Bash"), A, after(300)), None);
        let s = asked(3, "Bash");
        let got = too_often(&s, A, after(300)).unwrap();
        assert_eq!((got.times, got.standing), (3, None));
        assert_eq!(got.words(), "asked for permission 3 times in 15 min");
        // The first falls out of the window.
        assert_eq!(too_often(&s, A, after(100 + 6 + 15 * 60 + 1)), None);
    }

    #[test]
    fn a_question_to_a_person_is_no_prompt_for_a_permission() {
        for tool in ["AskUserQuestion", "ExitPlanMode"] {
            assert_eq!(too_often(&asked(5, tool), A, after(600)), None, "{tool}");
        }
    }

    #[test]
    fn one_prompt_standing_fifteen_minutes_is_too_long() {
        let (mut s, _) = case();
        s.apply(&signal(66, "permission", None));
        assert_eq!(too_often(&s, A, after(60 + 14 * 60)), None);
        let got = too_often(&s, A, after(60 + 16 * 60)).unwrap();
        assert_eq!(got.standing, Some(Duration::minutes(16)));
        assert_eq!(got.words(), "has waited 16 min at a permission prompt");
        // A question standing as long is none.
        let (mut s, _) = case();
        s.apply(&signal(60, "asked", Some("AskUserQuestion")));
        s.apply(&signal(66, "permission", None));
        assert_eq!(too_often(&s, A, after(60 + 16 * 60)), None);
    }

    #[test]
    fn the_coordinator_a_new_life_and_the_word_asked_alone() {
        let mut s = asked(3, "Bash");
        s.roles.get_mut(A).unwrap().level = Level::RootCoordinator;
        assert_eq!(too_often(&s, A, after(300)), None);
        let mut s = asked(3, "Bash");
        s.agents.get_mut(A).unwrap().life = "another".into();
        assert_eq!(too_often(&s, A, after(300)), None);
        // The word of what is asked ends no stop.
        let (mut s, _) = case();
        s.apply(&signal(66, "permission", None));
        s.apply(&signal(70, "asked", Some("Bash")));
        assert_eq!(s.episodes[A].cause, EpisodeCause::Permission);
    }

    #[test]
    fn a_program_that_signals_no_prompt_is_counted_by_its_blocks() {
        let (mut s, _) = case();
        s.agents.get_mut(A).unwrap().kind = Some("agy".into());
        // The block `case` left it at was met while it was still one that signals.
        for i in 0..3 {
            s.apply(&state(100 + i * 60, AgentState::Working));
            s.apply(&state(120 + i * 60, AgentState::Blocked));
        }
        assert_eq!(times(&s, A, after(300)), 3);
        assert!(too_often(&s, A, after(300)).is_some());
    }

    #[test]
    fn ps_says_the_stop_that_stands_over_how_often_it_asked() {
        let mut s = asked(3, "Bash");
        let row = |s: &State| {
            let out = crate::ui::ps(s, after(300), &Default::default());
            out.lines().find(|l| l.starts_with(A)).unwrap().to_string()
        };
        assert!(row(&s).contains("permission x3"), "{}", row(&s));
        s.apply(&state(290, AgentState::Working));
        s.apply(&signal(295, "rate_limit", None));
        let row = row(&s);
        assert!(
            row.contains("rate_limit") && !row.contains("permission x"),
            "{row}"
        );
    }

    #[test]
    fn without_its_sandbox_the_first_prompt_tells_until_a_later_start_has_one() {
        let (mut s, _) = case();
        // The helper's life id is stamped with this machine's clock, not the test's.
        let born = |s: &mut State, secs| {
            let id = ulid::Ulid::from_datetime(after(secs).into());
            s.agents.get_mut(A).unwrap().life = id.to_string();
        };
        born(&mut s, 0);
        s.apply(&signal(61, "sandbox", Some("no user namespaces")));
        s.apply(&signal(66, "permission", None));
        let got = too_often(&s, A, after(120)).unwrap();
        assert_eq!(got.words(), "asks at each command: it has no sandbox");
        assert_eq!(s.no_sandbox["h"].why, "no user namespaces");
        // Its own start says nothing against it, and ends no stop.
        s.apply(&signal(70, "sandbox", None));
        assert!(s.no_sandbox.contains_key("h"));
        assert_eq!(s.episodes[A].cause, EpisodeCause::Permission);
        // A later life with one clears it.
        born(&mut s, 600);
        s.apply(&signal(700, "sandbox", None));
        assert!(s.no_sandbox.is_empty());
    }

    #[test]
    fn a_host_with_no_sandbox_is_named_for_a_week() {
        let n = crate::state::NoSandbox {
            agent: A.into(),
            why: "no user namespaces".into(),
            at: after(0),
        };
        let week = 7 * 24 * 3600;
        let found = crate::doctor::sandbox_finding("h", &n, after(week - 1)).unwrap();
        assert!(
            found.detail.ends_with("no user namespaces"),
            "{}",
            found.detail
        );
        assert!(crate::doctor::sandbox_finding("h", &n, after(week)).is_none());
    }

    #[test]
    fn one_with_no_question_and_no_guard_is_named_while_it_lives() {
        let (mut s, _) = case();
        let named = |s: &State| {
            let found = crate::doctor::findings(s, after(120)).into_iter();
            found.filter(|f| f.kind == "unguarded").collect::<Vec<_>>()
        };
        assert!(named(&s).is_empty());
        s.apply(&state(60, AgentState::Blocked));
        s.apply(&signal(66, "permission", None));
        s.apply(&signal(70, "unguarded", None));
        // It ends no stop.
        assert_eq!(s.episodes[A].cause, EpisodeCause::Permission);
        let found = named(&s);
        assert_eq!(found.len(), 1);
        let detail = &found[0].detail;
        for word in ["on h", "no question", "no guard", "worktree", "lower level"] {
            assert!(detail.contains(word), "{word}: {detail}");
        }
        s.agents.get_mut(A).unwrap().life = "another".into();
        assert!(named(&s).is_empty());
    }

    /// The wire rule: an older binary's record and state still read, and say nothing.
    #[test]
    fn what_an_older_binary_wrote_names_no_missing_guard() {
        let (mut s, _) = case();
        s.apply(&signal(70, "unguarded", None));
        let mut v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["permission_asks"][A]["unguarded"], true);
        let asks = v["permission_asks"][A].as_object_mut().unwrap();
        asks.remove("unguarded");
        let back: State = serde_json::from_value(v).unwrap();
        assert!(!unguarded(&back, A));

        let mut v = serde_json::to_value(crate::starts::Record {
            asks_nothing: true,
            ..Default::default()
        })
        .unwrap();
        v.as_object_mut().unwrap().remove("asks_nothing").unwrap();
        let back: crate::starts::Record = serde_json::from_value(v).unwrap();
        assert!(!back.asks_nothing);
    }

    #[test]
    fn a_tell_of_it_is_marked() {
        let mut s = asked(3, "Bash");
        let tell = serde_json::json!({ "to": LEAD, "kind": "INFO",
            "ref": format!("{ASKS_REF}{A}"), "text": "x" });
        let tell = Known::MsgSent(serde_json::from_value(tell).unwrap());
        s.apply(&at(400, "host:h", tell));
        assert!(s.permission_asks[A].told);
    }

    #[test]
    fn a_level_is_read_from_the_arguments() {
        let claude = Program::of("claude").unwrap().asking;
        let args = |a: &[&str]| a.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(claude.level(&args(&["--model", "x"])), "none");
        for a in [
            &["--permission-mode", "auto"][..],
            &["--permission-mode=auto"],
        ] {
            assert_eq!(claude.level(&args(a)), "--permission-mode auto");
        }
        let two = args(&[
            "--permission-mode",
            "auto",
            "--dangerously-skip-permissions",
        ]);
        assert_eq!(claude.level(&two), "unknown");
        // A value the list does not have is said as written, never as no level.
        for value in ["bypassPermissions", "dontAsk", "plan"] {
            let said = format!("--permission-mode {value}");
            assert_eq!(claude.level(&args(&["--permission-mode", value])), said);
            let joined = format!("--permission-mode={value}");
            assert_eq!(claude.level(&args(&[&joined])), said);
        }
    }

    #[test]
    fn the_widest_level_is_known_in_each_spelling() {
        let agy = Program::of("agy").unwrap().asking;
        let args = |a: &[&str]| a.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let skip = "--dangerously-skip-permissions";
        for a in [
            &[skip][..],
            &["--dangerously-skip-permissions=true"],
            &["--dangerously-skip-permissions=1"],
            &["-dangerously-skip-permissions"],
            &["--mode", "auto", skip],
            &["--model", "x", skip, "--mode=accept-edits"],
        ] {
            assert!(agy.widest(&args(a)), "{a:?}");
        }
        for a in [
            &[][..],
            &["--mode", "auto"],
            &["--mode=accept-edits"],
            &["--dangerously-skip-permissions=false"],
            &["--dangerously"],
        ] {
            assert!(!agy.widest(&args(a)), "{a:?}");
        }
        assert_eq!(
            agy.level(&args(&["--dangerously-skip-permissions=true"])),
            skip
        );
    }

    /// Each program reads the levels it has, the ones a file answers for too.
    #[test]
    fn each_program_reads_its_levels() {
        for program in crate::program::all() {
            let asking = program.asking;
            assert!(
                !asking.levels.is_empty(),
                "{}: say its permission levels in `asking.levels`, or in the `levels` of its file \
                 (docs/EXTENDING.md); if it has none, except it in this test and say why",
                program.kind
            );
            for level in asking.levels {
                let args: Vec<String> = level.iter().map(|a| a.to_string()).collect();
                assert_eq!(asking.level(&args), level.join(" "), "{}", program.kind);
            }
        }
    }
}
