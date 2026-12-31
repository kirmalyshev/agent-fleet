//! Who says yes to a merge (#2823 part 10): `[merge] mode`, as the PR's base branch has it over
//! the machine's file. It adds to the proofs and takes none away. With no mode nothing here
//! holds a merge.

use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};

use super::{Ask, Config, carried, config, fleet_toml, of_base};
use crate::fleet_config::MergeMode;
use crate::state::{
    AskState, MERGE_APPROVAL as RULE, MergeAbout as About, MergeWord as Word, State,
};

/// The `[merge]` of the base branch read once more, right before the merge: the gate takes
/// minutes. A read that fails refuses only where a mode was already set.
pub(super) async fn again(a: &Ask<'_>, base: &str, admitted: &Config) -> Result<Config> {
    match config(a.gh, a.repo, base, a.machine).await {
        Ok(now) => Ok(now),
        Err(e)
            if admitted.mode.is_some()
                || admitted.review.readers.is_some()
                || !admitted.review.one_more_for.is_empty() =>
        {
            Err(e)
        }
        Err(_) => Ok(admitted.clone()),
    }
}

/// The operator's answered or open card about the merge of this pull request.
#[derive(Debug)]
struct Card {
    /// Its `ask.raised` id, for the refusal: a lead opens the card by it.
    id: String,
    about: About,
    at: DateTime<Utc>,
    word: Word,
}

/// The operator's merge cards, those of [`RULE`] about this pull request, the newest
/// first. An answer that another agent gave is not the operator's. One withdrawn with the
/// operator's words from the chat holds like a no; with none, the lead took back
/// its own judgement and it leaves nothing.
fn cards(s: &State, repo: &str, pr: u64) -> Vec<Card> {
    let card = |(id, ask): (&String, &AskState)| {
        let (at, word) = ask.merge_word()?;
        // An approval is of the exact question text it names.
        let question = match ask {
            AskState::Answered(a) => a.approves.as_deref().unwrap_or(&a.ask.question),
            other => &other.ask().question,
        };
        Some(Card {
            id: id.clone(),
            about: s.merge_about(ask.ask(), question, repo, pr)?,
            at,
            word,
        })
    };
    let mut out: Vec<Card> = s.asks.iter().filter_map(card).collect();
    // Of two at one time the yes counts last.
    out.sort_by_key(|c| (std::cmp::Reverse(c.at), c.word == Word::Yes));
    out
}

/// The card that decides, the cards newest first. One that is not a yes holds whatever head it
/// names, and no proof is asked for it: a proof that fails can only refuse. A yes counts for the
/// one head it names, or a head that only clean merges of the base lead from to it, the proof a
/// `READY` is carried by; any other yes is passed over.
async fn card_for(
    a: &Ask<'_>,
    cards: Vec<Card>,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Option<Card> {
    for card in cards {
        let decides = match (card.word, &card.about) {
            (Word::NotYet | Word::Changing | Word::InChat | Word::YesWithNote | Word::No, _) => {
                true
            }
            (Word::Yes, About::Whole(_)) => false,
            (Word::Yes, About::One(x)) => {
                x.eq_ignore_ascii_case(head) || carried(a, base, head, x, proven, say).await.is_ok()
            }
        };
        if decides {
            return Some(card);
        }
    }
    None
}

/// The mode this merge is held to: the base's, and `ask` for a pull request whose own head
/// would loosen it.
async fn held_to(a: &Ask<'_>, cfg: &Config, head: &str) -> Result<Option<MergeMode>> {
    let mode = cfg.mode();
    if !matches!(mode, Some(MergeMode::Leads | MergeMode::Visible)) {
        return Ok(mode);
    }
    let file = match &cfg.on_server {
        Some((co, _)) => super::server::head_file(co, head).await?,
        None => fleet_toml(a.gh, a.repo, head).await?,
    };
    let theirs = match file {
        Some(src) => of_base(&src, a.machine).map_err(|e| {
            anyhow!(
                "#{}: the head's .agent-fleet/fleet.toml does not load: {e:#}",
                a.pr
            )
        })?,
        None => a.machine.clone(),
    };
    Ok(match theirs.mode() < mode {
        true => Some(MergeMode::Ask),
        false => mode,
    })
}

/// Refuses the merge that lacks the yes its mode asks for.
pub(super) async fn hold(
    a: &Ask<'_>,
    cfg: &Config,
    state: Option<&State>,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    // The other thing a repository adds to the proofs, asked at the same places.
    super::readers::hold(a, cfg, state, base, head, proven, say).await?;
    let (repo, n) = (a.repo, a.pr);
    let Some(mode) = held_to(a, cfg, head).await? else {
        return Ok(());
    };
    if mode == MergeMode::Never {
        bail!("#{n}: the fleet does not merge in {repo} ([merge] mode): a person merges it");
    }
    if mode == MergeMode::Leads {
        return Ok(());
    }
    let Some(state) = state else {
        bail!("#{n}: the hub is unreadable, so no yes of the operator shows: retry");
    };
    operators_yes(a, mode, state, base, head, proven, say).await
}

/// `hold` in the modes `ask` and `visible`: what the operator said on the merge cards.
async fn operators_yes(
    a: &Ask<'_>,
    mode: MergeMode,
    state: &State,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let (repo, n) = (a.repo, a.pr);
    let all = cards(state, repo, n);
    let name = state.pr_reference(repo, n);
    let mark = crate::state::mark_flags("Merge it", &format!("{name}@{head}"));
    let card = format!(
        "`agent-fleet ask <task> \"Merge {name}: <what it does>?\" --rule \"{RULE}\" --why \"...\" --option \"Merge it\" --option \"Do not merge\" {mark}`"
    );
    // What a user sees is the lead's to judge. A merge card says it is such a change, whatever
    // its head and answer: from then on it needs the yes at this head.
    if mode == MergeMode::Visible && all.is_empty() {
        return Ok(());
    }
    let Some(newest) = card_for(a, all, base, head, proven, say).await else {
        bail!(
            "#{n}: this merge needs the operator's yes at {head}, and none is on record. Raise {card}"
        );
    };
    let id = &newest.id;
    let refused = match newest.word {
        Word::Yes => {
            say(format!("#{n}: the operator's yes is on record (card {id})"));
            return Ok(());
        }
        Word::No => "the operator's answer was not an approval",
        Word::YesWithNote => {
            "the operator's yes came with a note, so it is no yes yet: do what the note says and ask again"
        }
        Word::Changing => "the operator is changing the answer: retry",
        Word::NotYet => "the operator has not answered it yet",
        Word::InChat => "the operator answered it in the chat; the yes is a press on the board",
    };
    match newest.about {
        About::One(x) if !x.eq_ignore_ascii_case(head) => bail!(
            "#{n}: card {id}: {refused}. It is at {}, an earlier card of this pull request. Raise a new one: {card}",
            super::short(&x)
        ),
        About::One(_) if matches!(newest.word, Word::InChat | Word::YesWithNote) => {
            bail!("#{n}: card {id}: {refused}. Raise a new one: {card}")
        }
        About::One(_) => bail!("#{n}: card {id}: {refused}"),
        About::Whole(why) => {
            bail!(
                "#{n}: card {id}: {refused}. It approves no merge, as {why}. Raise a new one: {card}"
            )
        }
    }
}

/// Whether nothing could prove a merge into `base` of `repo`, by what the merge itself asks: a
/// check the base requires by name, which `gh pr checks --required` would list, or a gate of the
/// repository's own. A ruleset with an empty list names none. What cannot be read counts as
/// possible.
pub(crate) async fn nothing_could_prove(
    gh: &str,
    repo: &str,
    base: &str,
    machine: &Config,
) -> bool {
    if crate::forge::remote_of(repo).is_some() {
        return false;
    }
    match config(gh, repo, base, machine).await {
        Ok(cfg) if !cfg.gate_proves() => crate::red_main::required_names(gh, repo, base)
            .await
            .is_ok_and(|names| names.is_empty()),
        _ => false,
    }
}

/// Why no merge card for `repo#pr` should be raised ([`nothing_could_prove`]).
pub(crate) async fn no_card_here(
    gh: &str,
    repo: &str,
    pr: u64,
    machine: &Config,
) -> Option<String> {
    let base = crate::forge::base_branch(super::forge_of(gh), repo, pr)
        .await
        .ok()?;
    let base = base.trim();
    if base.is_empty() || !nothing_could_prove(gh, repo, base, machine).await {
        return None;
    }
    Some(format!(
        "nothing was raised: {repo}#{pr} cannot be merged whatever the answer: {base} requires no status check and the repository has no [merge] gate. Require a check in {base}'s branch protection, or set [merge] gate in .agent-fleet/fleet.toml on {base}: https://github.com/kirmalyshev/agent-fleet/blob/main/docs/GUIDE.md#give-a-repository-a-check"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789012345678901234567890123456789";

    #[test]
    fn a_card_is_the_operators_about_this_pull_request() {
        let ask = |id: &str, reference: &str, to: Option<&str>, rule: &str| {
            serde_json::json!({
                "id": id, "v": 1, "ts": "2026-12-01T00:00:00Z", "project": "p",
                "actor": {"kind": "agent", "id": "agent:h/s/lead"},
                "type": "ask.raised",
                "data": {"question": format!("Merge o/r#7 at {HEAD}?"),
                         "reference": reference, "addressee": to, "rule": rule},
            })
        };
        let events: Vec<crate::event::Event> = [
            ask("a1", "o/r#7", None, "Merge Approval"),
            ask("a2", "o/r#8", None, RULE),
            ask("a3", "o/r#7", Some("coordinator"), RULE),
            ask("a4", "o/r#7", None, "money"),
        ]
        .into_iter()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
        let found = cards(&State::fold(&events), "O/R", 7);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].about, About::One(HEAD.into()));
        assert_eq!(found[0].word, Word::NotYet);
    }

    fn asked<'a>(
        machine: &'a Config,
        checkout: &'a (dyn Fn() -> Result<std::path::PathBuf> + Sync),
        repo: &'a str,
        pr: u64,
        head: &'a str,
    ) -> Ask<'a> {
        Ask {
            gh: "/no-gh",
            repo,
            pr,
            sha: head,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine,
            checkout,
            tick: std::time::Duration::ZERO,
            gh_limit: std::time::Duration::from_secs(5),
            place: super::super::Place::now(),
        }
    }

    /// `hold` in the mode `ask` for `repo#pr` at `head`, with no carry to prove.
    async fn held(state: &State, repo: &str, pr: u64, head: &str) -> Result<()> {
        let machine = Config::default();
        let cfg = of_base("[merge]\nmode = \"ask\"\n", &machine).unwrap();
        let checkout = || -> Result<std::path::PathBuf> { panic!("no carry is asked for") };
        let ask = asked(&machine, &checkout, repo, pr, head);
        let mut proven = HashSet::new();
        hold(&ask, &cfg, Some(state), "main", head, &mut proven, &|_| {}).await
    }

    /// The words a question can have and what can have become of the card, for the table below.
    const QUESTIONS: [&str; 5] = [
        "this head",
        "another head",
        "no head",
        "two heads",
        "another PR",
    ];
    const WORDS: [&str; 8] = [
        "open",
        "first press pending",
        "no",
        "yes",
        "no being changed",
        "yes being changed",
        "withdrawn with words",
        "withdrawn without",
    ];

    /// The events of one card `id` that has `question` and got as far as `word`, from `minute` on.
    fn a_card(id: &str, question: &str, word: &str, minute: u32) -> Vec<crate::event::Event> {
        let other = "abcdef0123".repeat(4);
        let question = match question {
            "this head" => format!("Merge o/r#7 at {HEAD}?"),
            "another head" => format!("Merge o/r#7 at {other}?"),
            "no head" => "Merge o/r#7 at 0123456?".to_string(),
            "two heads" => format!("Merge o/r#7 at {HEAD} or {other}?"),
            "another PR" => format!("After o/r#9, merge o/r#7 at {HEAD}?"),
            _ => unreachable!("{question}"),
        };
        let event = |n: u32, kind: &str, data: serde_json::Value| {
            let who = match kind {
                "ask.raised" | "ask.withdrawn" => ("agent", "agent:h/s/lead"),
                _ => ("human", "human:board"),
            };
            serde_json::from_value(serde_json::json!({
                "id": if n == 0 { id.to_string() } else { format!("{id}-{n}") },
                "re": (n > 0).then_some(id), "v": 1, "project": "p", "type": kind,
                "actor": {"kind": who.0, "id": who.1},
                "ts": format!("2026-12-01T00:{:02}:00Z", minute + n), "data": data,
            }))
            .unwrap()
        };
        let answered = |yes: bool| {
            let data = serde_json::json!({"answer": if yes { "yes" } else { "no" },
                "approve": yes, "msg": "m", "approves": yes.then_some(&question)});
            event(1, "ask.answered", data)
        };
        let held = |n: u32, yes: bool, replaces: Option<&str>| {
            let data = serde_json::json!({"answer": if yes { "yes" } else { "no" },
                "approve": yes, "replaces": replaces, "press": "p",
                "until": "2026-12-01T01:00:00Z"});
            event(n, "answer.held", data)
        };
        let withdrawn = |answer: Option<&str>| {
            let data = serde_json::json!({"reason": "settled", "answer": answer});
            event(1, "ask.withdrawn", data)
        };
        let data = serde_json::json!({"question": question, "reference": "o/r#7", "rule": RULE});
        let mut events = vec![event(0, "ask.raised", data)];
        events.extend(match word {
            "open" => vec![],
            "first press pending" => vec![held(1, true, None)],
            "no" => vec![answered(false)],
            "yes" => vec![answered(true)],
            "no being changed" => vec![answered(false), held(2, true, Some("no"))],
            "yes being changed" => vec![answered(true), held(2, false, Some("yes"))],
            "withdrawn with words" => vec![withdrawn(Some("yes, merge it"))],
            "withdrawn without" => vec![withdrawn(None)],
            _ => unreachable!("{word}"),
        });
        events
    }

    /// #2898: the newest card decides. Any word but a yes holds the merge, whatever head it names;
    /// a yes counts only at this head, any other is passed over; in `visible` the merge also
    /// passes if no card of the rule stands at all. Every pair of cards, each alone too, in both
    /// modes; what is expected is written here from these words and asks none of the code's own
    /// functions.
    #[tokio::test]
    async fn the_newest_card_decides() {
        #[derive(PartialEq)]
        enum Says {
            Yes,
            Holds,
            /// A yes that approves nothing here, but the card stands.
            Nothing,
            Gone,
        }
        let says = |(question, word): (&str, &str)| match (question, word) {
            (_, "withdrawn without") => Says::Gone,
            ("this head", "yes") => Says::Yes,
            (_, "yes") => Says::Nothing,
            _ => Says::Holds,
        };
        let machine = Config::default();
        let checkout = || -> Result<std::path::PathBuf> { bail!("no head is carried here") };
        let ask = asked(&machine, &checkout, "o/r", 7, HEAD);
        let kinds: Vec<(&str, &str)> = (QUESTIONS.iter())
            .flat_map(|q| WORDS.iter().map(move |w| (*q, *w)))
            .collect();
        let (mut passed, mut refused) = (0, 0);
        for older in std::iter::once(None).chain(kinds.iter().copied().map(Some)) {
            for &newer in &kinds {
                // The cards' ids say nothing of their order.
                for (first, second) in [("a1", "a2"), ("a2", "a1")] {
                    let mut events = Vec::new();
                    if let Some((question, word)) = older {
                        events.extend(a_card(first, question, word, 0));
                    }
                    events.extend(a_card(second, newer.0, newer.1, 10));
                    let state = State::fold(&events);
                    let said: Vec<Says> = [Some(newer), older]
                        .into_iter()
                        .flatten()
                        .map(says)
                        .collect();
                    let speaks = said.iter().find(|s| matches!(s, Says::Yes | Says::Holds));
                    for mode in [MergeMode::Visible, MergeMode::Ask] {
                        let expected = match speaks {
                            Some(s) => *s == Says::Yes,
                            None => {
                                mode == MergeMode::Visible && said.iter().all(|s| *s == Says::Gone)
                            }
                        };
                        let mut proven = HashSet::new();
                        let got =
                            operators_yes(&ask, mode, &state, "main", HEAD, &mut proven, &|_| {})
                                .await;
                        assert_eq!(
                            got.is_ok(),
                            expected,
                            "{mode:?}, older {older:?}, newer {newer:?}: {got:?}"
                        );
                        match got {
                            Ok(()) => passed += 1,
                            Err(_) => refused += 1,
                        }
                    }
                }
            }
        }
        assert_eq!(passed + refused, 41 * 40 * 2 * 2);
        assert!(passed > 0 && refused > 0);
    }

    /// A proof that fails can only refuse: none is asked for a card that is no yes, so no failed
    /// fetch lets an older yes count over it.
    #[tokio::test]
    async fn a_failing_checkout_never_passes_over_a_card_that_is_no_yes() {
        let machine = Config::default();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let checkout = || -> Result<std::path::PathBuf> {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            bail!("git fetch: no route to host")
        };
        let ask = asked(&machine, &checkout, "o/r", 7, HEAD);
        let passes = async |events: Vec<crate::event::Event>, mode| {
            let (state, mut proven) = (State::fold(&events), HashSet::new());
            operators_yes(&ask, mode, &state, "main", HEAD, &mut proven, &|_| {})
                .await
                .is_ok()
        };
        let mut pairs = 0;
        for newer in QUESTIONS {
            for word in WORDS {
                if ["yes", "withdrawn without"].contains(&word) {
                    continue;
                }
                for older in QUESTIONS {
                    for older_word in WORDS {
                        for mode in [MergeMode::Visible, MergeMode::Ask] {
                            let mut events = a_card("a1", older, older_word, 0);
                            events.extend(a_card("a2", newer, word, 10));
                            let at = format!("{older} {older_word}, then {newer} {word}: {mode:?}");
                            assert!(!passes(events, mode).await, "{at}");
                            pairs += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(pairs, 5 * 6 * 40 * 2);
        let proofs = || calls.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(proofs(), 0, "a proof was asked for a card that is no yes");
        // The counter does see the proof that a yes at another head asks for.
        assert!(!passes(a_card("a1", "another head", "yes", 0), MergeMode::Ask).await);
        assert_eq!(proofs(), 1);
    }

    /// Each refusal names the card, and where a new one is needed says why and how to raise it.
    #[tokio::test]
    async fn a_refusal_names_the_card_that_holds() {
        let raise = "Raise a new one: `agent-fleet ask <task>";
        let in_chat = "answered it in the chat; the yes is a press on the board";
        let table: [(&str, &str, &[&str]); 7] = [
            ("this head", "open", &["has not answered it yet"]),
            ("this head", "no", &["was not an approval"]),
            (
                "this head",
                "yes being changed",
                &["is changing the answer: retry"],
            ),
            ("this head", "withdrawn with words", &[in_chat, raise]),
            (
                "no head",
                "withdrawn with words",
                &[in_chat, "names no full head", raise],
            ),
            ("two heads", "no", &["more than one full head", raise]),
            (
                "another head",
                "no",
                &["It is at abcdef01", "an earlier card", raise],
            ),
        ];
        for (question, word, parts) in table {
            let state = State::fold(&a_card("a1", question, word, 0));
            let said = held(&state, "o/r", 7, HEAD).await.unwrap_err().to_string();
            for part in ["#7: card a1: "].iter().chain(parts) {
                assert!(said.contains(part), "{part}: {said}");
            }
        }
    }

    /// The command a refusal prints raises a card whose yes passes, also where the forge numbers
    /// issues and pull requests apart.
    #[tokio::test]
    async fn the_printed_ask_raises_a_card_that_can_approve() {
        for (apart, name) in [(false, "o/r#7"), (true, "o/r#pr7")] {
            let mut state = State::default();
            if apart {
                state.numbers_apart.insert("o/r".into());
            }
            let said = held(&state, "o/r", 7, HEAD).await.unwrap_err().to_string();
            let command = said.split('`').nth(1).unwrap();
            // The odd parts between the quotes are one argument each.
            let args = (command.split('"').enumerate()).flat_map(|(i, part)| match i % 2 {
                1 => vec![part],
                _ => part.split_whitespace().collect(),
            });
            let cli = crate::cli::Cli::try_parse_from(args).unwrap();
            let crate::cli::Cmd::Ask {
                question: Some(question),
                options,
                merge_yes: Some(option),
                heads,
                ..
            } = cli.cmd
            else {
                panic!("{said}");
            };
            let [(reference, merge)] = &heads[..] else {
                panic!("{said}");
            };
            assert_eq!(reference, name, "{said}");
            for e in a_card("a1", "this head", "yes", 0) {
                let mut raw = serde_json::to_value(&e).unwrap();
                if raw["type"] == "ask.raised" {
                    let data = &mut raw["data"];
                    data["question"] = question.as_str().into();
                    data["reference"] = reference.as_str().into();
                    data["options"] = serde_json::json!(options);
                    data["merge_yes"] = serde_json::json!({"option": option, "merges": [merge]});
                    let card = serde_json::from_value(data.clone()).unwrap();
                    assert_eq!(state.refuses_merge_yes(&card), None, "{said}");
                } else {
                    raw["data"]["approves"] = question.as_str().into();
                    raw["data"]["answer"] = option.as_str().into();
                }
                state.apply(&serde_json::from_value(raw).unwrap());
            }
            held(&state, "o/r", 7, HEAD).await.unwrap();
        }
    }

    /// #2898: a no that is being changed cannot be withdrawn away: the merge stays held.
    #[tokio::test]
    async fn a_no_being_changed_holds_through_a_withdrawal() {
        let hub = crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(hub, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = async |path: &str, body: serde_json::Value| {
            let sent = http.post(format!("{base}{path}")).bearer_auth("tok");
            let r = sent.json(&body).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        };
        let machine = Config::default();
        let checkout = || -> Result<std::path::PathBuf> { panic!("no carry is asked for") };
        let ask = asked(&machine, &checkout, "o/r", 7, HEAD);
        let refused = async |at: &str| {
            let r = http.get(format!("{base}/state")).bearer_auth("tok").send();
            let state: State = r.await.unwrap().json().await.unwrap();
            for mode in [MergeMode::Visible, MergeMode::Ask] {
                let mut proven = HashSet::new();
                let got =
                    operators_yes(&ask, mode, &state, "main", HEAD, &mut proven, &|_| {}).await;
                assert!(got.is_err(), "{at}: {mode:?}");
            }
        };
        let event = |kind: &str, data: serde_json::Value, re: Option<&str>| {
            let actor = crate::event::Actor {
                kind: crate::event::ActorKind::Agent,
                id: "agent:h/s/lead".into(),
            };
            let body = serde_json::json!({"type": kind, "data": data});
            let body = serde_json::from_value::<crate::event::Known>(body).unwrap();
            let e = crate::event::Envelope::new(actor, "p", body).task("task:p/1");
            match re {
                Some(re) => e.re(re),
                None => e,
            }
        };
        let raised = event(
            "ask.raised",
            serde_json::json!({"question": format!("Merge o/r#7 at {HEAD}?"),
                "reference": "o/r#7", "rule": RULE}),
            None,
        );
        let id = raised.id.clone();
        let sent = post("/events", serde_json::to_value(raised).unwrap()).await;
        assert_eq!(sent.0, 200, "{}", sent.1);
        let no = serde_json::json!({"ask": id, "answer": "Not yet", "approve": false});
        assert_eq!(post("/board/answer", no).await.0, 200);
        refused("answered no").await;
        let yes = serde_json::json!({"ask": id, "answer": "Yes, merge", "approve": true,
            "replaces": "Not yet", "hold": true, "press": "p1"});
        let (status, said) = post("/board/answer", yes).await;
        assert_eq!(status, 200, "{said}");
        refused("being changed").await;
        let gone = event(
            "ask.withdrawn",
            serde_json::json!({"reason": "stale"}),
            Some(&id),
        );
        let (status, said) = post("/events", serde_json::to_value(gone).unwrap()).await;
        assert_eq!(status, 409, "{said}");
        assert!(said.contains(crate::state::BEING_ANSWERED), "{said}");
        refused("after the withdrawal").await;
    }

    /// #2898: from the board's own route through the hub to the merge: the marked option
    /// passes, and nothing else does.
    #[tokio::test]
    async fn the_boards_answer_reaches_the_merge() {
        let hub = crate::hub::Hub::new(crate::store::Store::memory().unwrap()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = crate::hub::router(hub, "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = async |path: &str, body: serde_json::Value| {
            let sent = http.post(format!("{base}{path}")).bearer_auth("tok");
            let r = sent.json(&body).send().await.unwrap();
            let status = r.status();
            let said = r.text().await.unwrap();
            assert!(status.is_success(), "{path}: {status} {said}");
        };
        let get = async |path: &str| {
            let r = http.get(format!("{base}{path}")).bearer_auth("tok").send();
            r.await.unwrap().json::<serde_json::Value>().await.unwrap()
        };
        // The page posts `approve: false` with every press (#1969). The last is a card sent back
        // (#2881) by a client that says yes with it: never one.
        let note = "Yes, merge \u{2014} the phone page first";
        for (pr, answer, approve, sent_back) in [
            (7, "Yes, merge", true, false),
            (8, "Not yet", false, false),
            (9, note, false, false),
            (10, "Decide this yourself", false, true),
        ] {
            let raised = crate::event::Envelope::new(
                crate::event::Actor {
                    kind: crate::event::ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                serde_json::from_value::<crate::event::Known>(serde_json::json!({
                    "type": "ask.raised",
                    "data": {"question": format!("Merge o/r#{pr}?"),
                             "options": ["Yes, merge", "Not yet"],
                             "merge_yes": {"option": "Yes, merge",
                                 "merges": [{"repo": "o/r", "pr": pr, "head": HEAD}]},
                             "reference": format!("o/r#{pr}"), "rule": RULE},
                }))
                .unwrap(),
            )
            .task("task:p/1");
            let id = raised.id.clone();
            post("/events", serde_json::to_value(raised).unwrap()).await;
            let mut body = serde_json::json!({"ask": id, "answer": answer, "approve": false});
            if sent_back {
                body["approve"] = true.into();
                body["avoidable"] = true.into();
            }
            post("/board/answer", body).await;
            let state: State = serde_json::from_value(get("/state").await).unwrap();
            let passes = held(&state, "o/r", pr, HEAD).await;
            assert_eq!(passes.is_ok(), approve, "{passes:?}");
        }
    }

    /// #2898: one card may ask for several merges. Its yes is of each at its own head: a head that
    /// moves drops its own yes and no other, a no holds each, and a newer card counts for the
    /// pull requests it names alone.
    #[tokio::test]
    async fn a_card_of_several_merges_is_a_yes_to_each_at_its_own_head() {
        let (h7, h8, moved) = (HEAD, "abcdef0123".repeat(4), "9876543210".repeat(4));
        let card = |id: &str, minute: u32, answer: Option<(&str, bool)>, prs: &[(u64, &str)]| {
            let merges: Vec<_> = (prs.iter())
                .map(|(pr, head)| serde_json::json!({"repo": "O/R", "pr": pr, "head": head}))
                .collect();
            let event = |id: String, re: Option<&str>, who: &str, kind: &str, m: u32, data| {
                let actor = serde_json::json!({"kind": who, "id": format!("{who}:x")});
                serde_json::from_value::<crate::event::Event>(
                    serde_json::json!({"id": id, "re": re,
                    "v": 1, "project": "p", "type": kind, "actor": actor,
                    "ts": format!("2026-12-01T00:{m:02}:00Z"), "data": data}),
                )
                .unwrap()
            };
            let raised = serde_json::json!({"question": "Merge them?", "rule": RULE,
                "reference": format!("o/r#{}", prs[0].0), "options": ["Merge all", "No"],
                "merge_yes": {"option": "Merge all", "merges": merges}});
            let mut events = vec![event(
                id.into(),
                None,
                "agent",
                "ask.raised",
                minute,
                raised,
            )];
            if let Some((answer, approve)) = answer {
                let data = serde_json::json!({"answer": answer, "approve": approve, "msg": "m",
                    "approves": approve.then_some("Merge them?")});
                let id2 = format!("{id}-1");
                events.push(event(
                    id2,
                    Some(id),
                    "human",
                    "ask.answered",
                    minute + 1,
                    data,
                ));
            }
            events
        };
        let both = [(7, h7), (8, h8.as_str())];
        let all = ("Merge all", true);
        let passes = async |events: &[crate::event::Event], pr: u64, head: &str| {
            let machine = Config::default();
            let checkout = || -> Result<std::path::PathBuf> { bail!("no head is carried here") };
            let ask = asked(&machine, &checkout, "o/r", pr, head);
            let mut proven = HashSet::new();
            let state = State::fold(events);
            operators_yes(
                &ask,
                MergeMode::Ask,
                &state,
                "main",
                head,
                &mut proven,
                &|_| {},
            )
            .await
            .map_err(|e| e.to_string())
        };
        let yes = card("a1", 0, Some(all), &both);
        assert_eq!(passes(&yes, 7, h7).await, Ok(()));
        assert_eq!(passes(&yes, 8, &h8).await, Ok(()));
        assert!(
            passes(&yes, 9, h7).await.is_err(),
            "a pull request it does not name"
        );
        assert!(
            passes(&yes, 7, &h8).await.is_err(),
            "the head of the other one"
        );
        assert!(passes(&yes, 7, &moved).await.is_err(), "its head moved");
        assert_eq!(passes(&yes, 8, &h8).await, Ok(()), "the other one stands");

        // Nothing else is a yes, also where an older hub wrote what a post said.
        for (answer, said) in [
            ("No", "was not an approval"),
            ("Merge all \u{2014} but fix the title", "came with a note"),
            ("Merge", "was not an approval"),
        ] {
            for approve in [true, false] {
                let events = card("a1", 0, Some((answer, approve)), &both);
                for (pr, head) in both {
                    let why = passes(&events, pr, head).await.unwrap_err();
                    assert!(
                        why.contains(said) && why.contains("card a1"),
                        "{answer}: {why}"
                    );
                }
            }
        }
        let open = card("a1", 0, None, &both);
        assert!(
            passes(&open, 8, &h8)
                .await
                .unwrap_err()
                .contains("not answered")
        );

        // The newest card decides for each on its own.
        let mut events = yes.clone();
        events.extend(card("a2", 10, Some(("No", false)), &[(8, &h8)]));
        assert_eq!(passes(&events, 7, h7).await, Ok(()));
        assert!(passes(&events, 8, &h8).await.is_err());
        let mut events = card("a1", 0, Some(("No", false)), &both);
        events.extend(card("a2", 10, Some(all), &[(7, &moved)]));
        assert_eq!(passes(&events, 7, &moved).await, Ok(()));
        assert!(passes(&events, 8, &h8).await.is_err());
    }

    /// #2898: a word that holds a merge is not forgotten while an older card about the same pull
    /// request stands: here a yes to #7 and #8, whose #8 stays open. #7 closes for longer than an
    /// answer stays, or the state knows nothing of it for 30 days, and then it is open again.
    #[tokio::test]
    async fn a_newer_word_is_not_forgotten_while_an_older_yes_stands() {
        const DAY: i64 = 24 * 60;
        let start: DateTime<Utc> = "2026-12-01T00:00:00Z".parse().unwrap();
        let event = |id: &str, re: Option<&str>, kind: &str, minute: i64, data| {
            let who = match kind {
                "ask.raised" | "ask.withdrawn" => ("agent", "agent:h/s/lead"),
                "pr.state" => ("host", "host:h"),
                _ => ("human", "human:board"),
            };
            serde_json::from_value::<crate::event::Event>(serde_json::json!({"id": id, "re": re,
                "v": 1, "project": "p", "type": kind, "data": data,
                "actor": {"kind": who.0, "id": who.1},
                "ts": start + chrono::Duration::minutes(minute)}))
            .unwrap()
        };
        // A card about `prs`, raised at `minute` and answered a minute later.
        let card = |id: &str, minute: i64, word: &str, prs: &[u64], marked: bool| {
            let question = format!("Merge o/r#{} at {HEAD}?", prs[0]);
            let mut data = serde_json::json!({"question": question, "rule": RULE,
                "reference": format!("o/r#{}", prs[0]), "options": ["yes", "no"]});
            if marked {
                let merges: Vec<_> = (prs.iter())
                    .map(|pr| serde_json::json!({"repo": "o/r", "pr": pr, "head": HEAD}))
                    .collect();
                data["merge_yes"] = serde_json::json!({"option": "yes", "merges": merges});
            }
            let raised = event(id, None, "ask.raised", minute, data);
            let (kind, data) = match word {
                "chat" => (
                    "ask.withdrawn",
                    serde_json::json!({"reason": "r", "answer": "no"}),
                ),
                word => (
                    "ask.answered",
                    serde_json::json!({"answer": word, "approve": word == "yes",
                        "approves": (word == "yes").then_some(question), "msg": format!("m-{id}")}),
                ),
            };
            let said = event(&format!("{id}-1"), Some(id), kind, minute + 1, data);
            vec![raised, said]
        };
        let pr = |n: u64, state: &str, minute: i64| {
            let data = serde_json::json!({"repo": "o/r", "pr": n, "state": state, "head": HEAD});
            event(&format!("pr{n}-{minute}"), None, "pr.state", minute, data)
        };
        let machine = Config::default();
        let checkout = || -> Result<std::path::PathBuf> { bail!("no head is carried here") };
        let ask = asked(&machine, &checkout, "o/r", 7, HEAD);
        let passes = async |state: &State| {
            let mut out = Vec::new();
            for mode in [MergeMode::Ask, MergeMode::Visible] {
                let mut proven = HashSet::new();
                let got = operators_yes(&ask, mode, state, "main", HEAD, &mut proven, &|_| {});
                out.push(got.await.is_ok());
            }
            out
        };
        // The state folded in one go, and the one read back from a snapshot after every event.
        let folded = |events: &[crate::event::Event]| {
            let whole = State::fold(events);
            let mut read_back = State::default();
            for e in events {
                read_back.apply(e);
                let wire = serde_json::to_value(&read_back).unwrap();
                read_back = serde_json::from_value(wire).unwrap();
            }
            assert_eq!(whole.asks, read_back.asks);
            whole
        };
        for word in ["no", "yes \u{2014} fix the title first", "chat"] {
            for marked in [true, false] {
                for known in [true, false] {
                    let at = format!("{word}, marked {marked}, #7 known {known}");
                    let mut events = vec![pr(8, "open", 0)];
                    if known {
                        events.push(pr(7, "open", 0));
                    }
                    events.extend(card("a1", 10, "yes", &[7, 8], true));
                    events.extend(card("a2", 20, word, &[7], marked));
                    let later = if known { 3 * DAY } else { 32 * DAY };
                    if known {
                        events.push(pr(7, "closed", 30));
                    }
                    events.push(pr(8, "open", later));
                    events.push(pr(7, "open", later + 1));
                    assert_eq!(passes(&folded(&events)).await, [false, false], "{at}");
                    // The yes alone would pass: it is the newer word that holds.
                    let without: Vec<_> = (events.iter())
                        .filter(|e| !e.id.starts_with("a2"))
                        .cloned()
                        .collect();
                    assert_eq!(passes(&folded(&without)).await, [true, true], "{at}");
                    // All go once every pull request has ended, in one pass.
                    events.push(pr(7, "merged", later + 2));
                    events.push(pr(8, "closed", later + 3));
                    events.push(pr(9, "open", later + 4));
                    assert!(folded(&events).asks.is_empty(), "{at}");
                }
            }
        }

        // Three cards: a yes is kept by no card, whatever stands, and a no to it goes with it;
        // the no to #7 stays, as the first yes does. The ids say nothing of the order.
        let mut events = vec![pr(8, "open", 0)];
        events.extend(card("c", 10, "yes", &[7, 8], true));
        events.extend(card("d", 15, "no", &[7], false));
        events.extend(card("a", 20, "yes", &[7, 9], true));
        events.extend(card("b", 30, "no", &[9], false));
        events.extend([pr(7, "closed", 40), pr(9, "closed", 40)]);
        events.push(pr(8, "open", 3 * DAY));
        let left = folded(&events);
        assert_eq!(left.asks.keys().collect::<Vec<_>>(), ["c", "d"]);

        // An older no is kept by no newer yes; one of the same minute is, as it wins there.
        for (minute, left) in [(10, vec!["a2"]), (20, vec!["a1", "a2"])] {
            let mut events = vec![pr(8, "open", 0)];
            events.extend(card("a1", minute, "no", &[7], true));
            events.extend(card("a2", 20, "yes", &[7, 8], true));
            events.push(pr(7, "closed", 30));
            events.push(pr(8, "open", 3 * DAY));
            let state = folded(&events);
            assert_eq!(state.asks.keys().collect::<Vec<_>>(), left);
        }

        // The yes is being changed when the no's own time is up; an Undo brings the yes back.
        let mut events = vec![pr(8, "open", 0)];
        events.extend(card("a1", 10, "yes", &[7, 8], true));
        events.extend(card("a2", 20, "no", &[7], true));
        events.push(pr(7, "closed", 30));
        let at = 3 * DAY;
        let until = start + chrono::Duration::minutes(at + 5);
        let held = serde_json::json!({"answer": "no", "replaces": "yes", "press": "p",
            "until": until});
        events.push(event("h", Some("a1"), "answer.held", at, held));
        events.push(pr(8, "open", at + 1));
        assert!(folded(&events).asks["a1"].pending().is_some());
        let undone = serde_json::json!({"held": "h"});
        events.push(event("u", Some("a1"), "answer.undone", at + 2, undone));
        events.push(pr(7, "open", at + 3));
        let state = folded(&events);
        assert!(state.asks["a1"].answered().is_some_and(|a| a.approve));
        assert_eq!(passes(&state).await, [false, false]);
    }
}

#[cfg(test)]
mod server_tests {
    use super::*;

    /// A server's merge reads the head's mode and its changed paths from the checkout: `gh`
    /// fails here if it is called.
    #[tokio::test]
    async fn a_server_merge_reads_the_head_from_the_checkout_and_asks_no_gh() {
        let dir = tempfile::tempdir().unwrap();
        let co = dir.path().to_path_buf();
        let git = |args: &[&str]| {
            let mut cmd = std::process::Command::new("git");
            let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
            let out = cmd.arg("-C").arg(&co).args(id).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let commit = |path: &str, text: &str| {
            std::fs::create_dir_all(co.join(path).parent().unwrap()).unwrap();
            std::fs::write(co.join(path), text).unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-qm", path]);
            git(&["rev-parse", "HEAD"])
        };
        let file = |mode: &str| {
            format!(
                "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[merge]\nmode = \"{mode}\"\n\
                 [decide]\nuser_sees = \"lead\"\n"
            )
        };
        git(&["init", "-q"]);
        let gh = co.join("../no-gh").display().to_string();
        let tip = commit(".agent-fleet/fleet.toml", &file("visible"));
        let other = commit("docs/a.md", "a");
        let loosens = commit(".agent-fleet/fleet.toml", &file("leads"));

        let machine = Config::default();
        let checkout = || -> Result<std::path::PathBuf> { panic!("no carry is asked for") };
        let ask = Ask {
            gh: &gh,
            repo: "o/r",
            pr: 7,
            sha: &other,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine: &machine,
            checkout: &checkout,
            tick: std::time::Duration::ZERO,
            gh_limit: std::time::Duration::from_secs(5),
            place: super::super::Place::now(),
        };
        let held = async |mode: &str, head: &str, paths: &[&str]| {
            let mut cfg = super::super::of_base(&file(mode), &machine).unwrap();
            cfg.review.one_more_for = paths.iter().map(|p| p.to_string()).collect();
            cfg.on_server = Some((co.clone(), tip.clone()));
            let state = State::default();
            let mut proven = HashSet::new();
            hold(&ask, &cfg, Some(&state), "main", head, &mut proven, &|_| {})
                .await
                .map_err(|e| e.to_string())
        };
        assert_eq!(held("leads", &other, &[]).await, Ok(()));
        // Nothing raised a card, so `visible` alone holds nothing and a loosening head asks.
        assert_eq!(held("visible", &other, &[]).await, Ok(()));
        let asks = held("visible", &loosens, &[]).await.unwrap_err();
        assert!(asks.contains("needs the operator's yes"), "{asks}");
        let read = held("leads", &other, &["docs/*"]).await.unwrap_err();
        assert!(read.contains("no reader shows"), "{read}");
        assert_eq!(held("leads", &other, &["src/*"]).await, Ok(()));
    }

    /// #2898: while the operator changes an answer, the card is no yes and hides every older
    /// one; an Undo brings the answer back.
    #[tokio::test]
    async fn an_answer_being_changed_is_no_yes() {
        let dir = tempfile::tempdir().unwrap();
        let co = dir.path().to_path_buf();
        let git = |args: &[&str]| {
            let mut cmd = std::process::Command::new("git");
            let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
            let out = cmd.arg("-C").arg(&co).args(id).args(args).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "a"]);
        let head = git(&["rev-parse", "HEAD"]);

        let event = |id: &str, re: Option<&str>, minute: u32, kind: &str, data| {
            let who = match kind {
                "ask.raised" => serde_json::json!({"kind": "agent", "id": "agent:h/s/lead"}),
                _ => serde_json::json!({"kind": "human", "id": "human:board"}),
            };
            serde_json::from_value::<crate::event::Event>(serde_json::json!({
                "id": id, "re": re, "v": 1, "project": "p", "actor": who, "type": kind,
                "ts": format!("2026-12-01T00:{minute:02}:00Z"), "data": data,
            }))
            .unwrap()
        };
        let question = format!("Merge o/r#7 at {head}?");
        let raised = |id: &str, minute| {
            let data =
                serde_json::json!({"question": question, "reference": "o/r#7", "rule": RULE});
            event(id, None, minute, "ask.raised", data)
        };
        let word = |yes: bool| if yes { "yes" } else { "no" };
        let answered = |id: &str, card: &str, minute, yes: bool| {
            let data = serde_json::json!({"answer": word(yes), "approve": yes, "msg": "m",
                "approves": yes.then_some(&question)});
            event(id, Some(card), minute, "ask.answered", data)
        };
        let machine = Config::default();
        let checkout = || -> Result<std::path::PathBuf> { panic!("no carry is asked for") };
        let ask = Ask {
            gh: "/no-gh",
            repo: "o/r",
            pr: 7,
            sha: &head,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine: &machine,
            checkout: &checkout,
            tick: std::time::Duration::ZERO,
            gh_limit: std::time::Duration::from_secs(5),
            place: super::super::Place::now(),
        };
        let held = async |mode: &str, state: &State| {
            let file = format!("[merge]\nmode = \"{mode}\"\n");
            let mut cfg = super::super::of_base(&file, &machine).unwrap();
            cfg.on_server = Some((co.clone(), head.clone()));
            let mut proven = HashSet::new();
            hold(&ask, &cfg, Some(state), "main", &head, &mut proven, &|_| {})
                .await
                .map_err(|e| e.to_string())
        };
        for mode in ["visible", "ask"] {
            for older_yes in [false, true] {
                for (before, after) in [(false, false), (false, true), (true, false)] {
                    let at = format!("{mode} {older_yes} {before}->{after}");
                    let mut events = vec![raised("a1", 1), answered("b1", "a1", 2, before)];
                    if older_yes {
                        events.insert(0, answered("b0", "a0", 0, true));
                        events.insert(0, raised("a0", 0));
                    }
                    let mut state = State::fold(&events);
                    assert_eq!(held(mode, &state).await.is_ok(), before, "{at}");
                    let data = serde_json::json!({"answer": word(after), "approve": after,
                        "replaces": word(before), "press": "p1", "until": "2026-12-01T00:04:00Z"});
                    state.apply(&event("c1", Some("a1"), 3, "answer.held", data));
                    assert!(state.asks["a1"].pending().is_some(), "{at}");
                    let said = held(mode, &state).await.unwrap_err();
                    assert!(
                        said.contains("is changing the answer: retry"),
                        "{at}: {said}"
                    );
                    let mut sent = state.clone();
                    let undo = serde_json::json!({"held": "c1"});
                    state.apply(&event("d1", Some("a1"), 3, "answer.undone", undo));
                    assert!(state.asks["a1"].pending().is_none(), "{at}: undone");
                    assert_eq!(held(mode, &state).await.is_ok(), before, "{at}: undone");
                    sent.apply(&answered("d2", "a1", 4, after));
                    assert_eq!(held(mode, &sent).await.is_ok(), after, "{at}: sent");
                }
            }
        }
    }
}
