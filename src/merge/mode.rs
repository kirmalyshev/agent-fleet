//! Who says yes to a merge (#2823 part 10): `[merge] mode`, as the PR's base branch has it over
//! the machine's file. It adds to the proofs and takes none away. With no mode nothing here
//! holds a merge.

use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, Utc};

use super::{Ask, Config, carried, config, fleet_toml, of_base};
use crate::fleet_config::MergeMode;
use crate::state::{AskState, MERGE_APPROVAL as RULE, State};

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

/// What the operator has said on a merge card.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Word {
    /// Nothing that counts: open, or a first press that an Undo can still take back.
    NotYet,
    /// A new answer waits for its Undo time (#1269): neither it nor the one before counts.
    Changing,
    Answered {
        yes: bool,
    },
}

/// The operator's answered or open card about the merge of this pull request.
#[derive(Debug)]
struct Card {
    /// The head a yes to it would approve, 40 hex; `None`: a yes to it approves none.
    head: Option<String>,
    at: DateTime<Utc>,
    word: Word,
}

/// The operator's merge cards, those of [`RULE`] whose `--ref` is this pull request, the newest
/// first. An answer that another agent gave is not the operator's. One withdrawn with the
/// operator's words from the chat marks the change and is no yes; with none, the lead took back
/// its own judgement and it leaves nothing.
fn cards(s: &State, repo: &str, pr: u64) -> Vec<Card> {
    let about = |a: &crate::state::Ask| {
        s.merge_card_pr(a)
            .is_some_and(|(r, n)| n == pr && r.eq_ignore_ascii_case(repo))
    };
    let head = |a: &crate::state::Ask, question: &str| {
        let named = s.merge_named(a.reference.as_deref(), question);
        named.ok().map(|m| m.head)
    };
    // Each state by its name: one added later says here what it means for a merge.
    let card = |ask: &AskState| match ask {
        AskState::Open(a) | AskState::Passed(crate::state::Passed { ask: a, .. }) => {
            about(a).then(|| Card {
                head: head(a, &a.question),
                at: a.since,
                word: Word::NotYet,
            })
        }
        AskState::Pending(p) => about(&p.ask).then(|| Card {
            head: head(&p.ask, &p.ask.question),
            at: p.at,
            word: match p.prior {
                Some(_) => Word::Changing,
                None => Word::NotYet,
            },
        }),
        AskState::Answered(a) => (a.by.is_none() && about(&a.ask)).then(|| Card {
            // An approval is of the exact question text it names.
            head: head(&a.ask, a.approves.as_deref().unwrap_or(&a.ask.question)),
            at: a.at,
            word: Word::Answered { yes: a.approve },
        }),
        // No head: what is said in chat decides nothing, the press on the board does.
        AskState::Withdrawn(w) => (w.answer.is_some() && about(&w.ask)).then_some(Card {
            head: None,
            at: w.at,
            word: Word::NotYet,
        }),
    };
    let mut out: Vec<Card> = s.asks.values().filter_map(card).collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.at));
    out
}

/// The newest card that holds for `head`: one that names it, or a head that only clean merges
/// of the base lead from to it, the proof a `READY` is carried by.
async fn card_for(
    a: &Ask<'_>,
    cards: Vec<Card>,
    base: &str,
    head: &str,
    proven: &mut HashSet<String>,
    say: &(dyn Fn(String) + Sync),
) -> Option<Card> {
    for card in cards {
        let Some(x) = card.head.clone() else { continue };
        if x.eq_ignore_ascii_case(head) || carried(a, base, head, &x, proven, say).await.is_ok() {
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
    let all = cards(state, repo, n);
    let card = format!(
        "`agent-fleet ask <task> \"Merge {repo}#{n} at {head}?\" --ref {repo}#{n} --rule \"{RULE}\" --why \"...\"`"
    );
    // What a user sees is the lead's to judge. A merge card says it is such a change, whatever
    // its head and answer: from then on it needs the yes at this head.
    if mode == MergeMode::Visible && all.is_empty() {
        return Ok(());
    }
    match card_for(a, all, base, head, proven, say)
        .await
        .map(|c| c.word)
    {
        Some(Word::Answered { yes: true }) => {
            say(format!("#{n}: the operator's yes is on record"));
            Ok(())
        }
        Some(Word::Answered { yes: false }) => {
            bail!("#{n}: the operator's answer on its card was not an approval")
        }
        Some(Word::Changing) => {
            bail!("#{n}: the operator is changing the answer on its card: retry")
        }
        Some(Word::NotYet) => bail!("#{n}: the operator has not answered its card yet"),
        None => bail!(
            "#{n}: this merge needs the operator's yes at {head}, and none is on record. Raise {card}"
        ),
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
        assert_eq!(found[0].head.as_deref(), Some(HEAD));
        assert_eq!(found[0].word, Word::NotYet);
    }

    /// `hold` in the mode `ask` for `repo#pr` at `head`, with no carry to prove.
    async fn held(state: &State, repo: &str, pr: u64, head: &str) -> Result<()> {
        let machine = Config::default();
        let cfg = of_base("[merge]\nmode = \"ask\"\n", &machine).unwrap();
        let checkout = || -> Result<std::path::PathBuf> { panic!("no carry is asked for") };
        let ask = Ask {
            gh: "/no-gh",
            repo,
            pr,
            sha: head,
            allow_pin_rewind: None,
            skip_review: None,
            caller: None,
            hub: None,
            hub_now: None,
            machine: &machine,
            checkout: &checkout,
            tick: std::time::Duration::ZERO,
            gh_limit: std::time::Duration::from_secs(5),
        };
        let mut proven = HashSet::new();
        hold(&ask, &cfg, Some(state), "main", head, &mut proven, &|_| {}).await
    }

    /// #2898: from the board's own route through the hub to the merge: `approve: true` on the
    /// card passes, a "Not yet" refuses.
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
        for (pr, answer, approve) in [
            (7, "Approve this merge", true),
            (8, "Not yet \u{2014} the phone page first", false),
        ] {
            let raised = crate::event::Envelope::new(
                crate::event::Actor {
                    kind: crate::event::ActorKind::Agent,
                    id: "agent:h/s/lead".into(),
                },
                "p",
                serde_json::from_value::<crate::event::Known>(serde_json::json!({
                    "type": "ask.raised",
                    "data": {"question": format!("Merge o/r#{pr} at {HEAD}?"),
                             "reference": format!("o/r#{pr}"), "rule": RULE},
                }))
                .unwrap(),
            )
            .task("task:p/1");
            let id = raised.id.clone();
            post("/events", serde_json::to_value(raised).unwrap()).await;
            let board = get("/board").await;
            let items = board["inbox"].as_array().unwrap();
            let item = items.iter().find(|i| i["id"] == id.as_str()).unwrap();
            assert_eq!(
                item["merge"],
                serde_json::json!({"repo": "o/r", "pr": pr, "head": HEAD})
            );
            let body = serde_json::json!({"ask": id, "answer": answer, "approve": approve});
            post("/board/answer", body).await;
            let state: State = serde_json::from_value(get("/state").await).unwrap();
            let passes = held(&state, "o/r", pr, HEAD).await;
            assert_eq!(passes.is_ok(), approve, "{passes:?}");
        }
    }

    /// #2898: the Inbox marks a card exactly where its approval passes the merge, and any other
    /// answer to it does not.
    #[tokio::test]
    async fn a_card_with_the_mark_is_one_whose_approval_passes() {
        let refs = [
            Some("o/r#7"),
            Some("O/R#pr7"),
            Some("o/r#8"),
            Some("o/r"),
            Some("#7"),
            Some("r#7"),
            None,
        ];
        let rules = [Some(RULE), Some(" Merge Approval "), Some("money"), None];
        let questions = [
            format!("Merge o/r#7 at {HEAD}?"),
            format!("Merge {}?", HEAD.to_uppercase()),
            "Merge o/r#7 at 0123456?".to_string(),
            format!("Merge O/R#7 at {HEAD}, so {HEAD}?"),
            format!("Merge o/r#9 at {HEAD}?"),
            format!("Merge o/r#7 at {HEAD} or {}?", "abcdef0123".repeat(4)),
        ];
        let mut marked = 0;
        for reference in refs {
            for rule in rules {
                for to in [None, Some("coordinator")] {
                    for question in &questions {
                        let raised = serde_json::json!({"id": "a1", "v": 1,
                            "ts": "2026-12-01T00:00:00Z", "project": "p", "type": "ask.raised",
                            "actor": {"kind": "agent", "id": "agent:h/s/lead"},
                            "data": {"question": question, "reference": reference,
                                     "addressee": to, "rule": rule}});
                        for approve in [true, false] {
                            let answered = serde_json::json!({"id": "a2", "re": "a1", "v": 1,
                                "ts": "2026-12-01T00:01:00Z", "project": "p",
                                "actor": {"kind": "human", "id": "human:board"},
                                "type": "ask.answered",
                                "data": {"answer": "x", "approve": approve, "msg": "m1",
                                         "approves": approve.then_some(question)}});
                            let events = [&raised, &answered]
                                .map(|v| serde_json::from_value(v.clone()).unwrap());
                            let state = State::fold(&events);
                            let mark = (state.inbox().into_iter())
                                .find(|i| i.id == "a1")
                                .and_then(|i| i.merge);
                            // Each pull request that the card names in any way.
                            for pr in [7, 8, 9] {
                                let passes = held(&state, "o/r", pr, HEAD).await;
                                let is_its = mark.as_ref().is_some_and(|m| m.pr == pr);
                                assert_eq!(
                                    passes.is_ok(),
                                    is_its && approve,
                                    "{raised} {approve} {pr}: {passes:?}"
                                );
                            }
                            marked += usize::from(mark.is_some());
                        }
                    }
                }
            }
        }
        // #7 in two spellings by three questions, #8 by the one that names no pull request; each
        // in two spellings of the rule and with two answers.
        assert_eq!(marked, (2 * 3 + 1) * 2 * 2);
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
                "brief = \"b.md\"\n[profiles.p]\nkind = \"claude\"\n[merge]\nmode = \"{mode}\"\n"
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
                        said.contains("is changing the answer on its card: retry"),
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
