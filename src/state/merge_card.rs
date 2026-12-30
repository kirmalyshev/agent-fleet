//! Which card asks the operator's yes to a merge, to what, and which answer is that yes (#2898).
//! One rule for the merge that looks for the yes (`merge/mode.rs`), for the hub that takes the
//! card and its answer, and for `ask`.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};

use super::{Answered, Ask, AskState, State};
use crate::event::{AskRaised, MergeAsked, MergeYes};

/// The `--rule` of the only card that says yes to a merge.
pub const MERGE_APPROVAL: &str = "merge approval";

/// Whether `rule` is [`MERGE_APPROVAL`], in any case.
pub fn is_merge_approval(rule: Option<&str>) -> bool {
    rule.is_some_and(|r| r.trim().eq_ignore_ascii_case(MERGE_APPROVAL))
}

/// The option words for which the board opens a note field and sends nothing bare, as
/// `needsNote` in `web/src/inbox.ts` has them: such an option cannot be the yes to a merge, as no
/// press sends it alone. Both sides are tested on `web/test/noteOptions.json`.
pub(crate) fn wants_note(option: &str) -> bool {
    let label = option.split(" \u{2014} ").next().unwrap_or(option).trim();
    if label.ends_with('\u{2026}') || label.ends_with("...") {
        return true;
    }
    let text = option.to_lowercase();
    let letter = |c: char| c.is_alphabetic();
    // Whether `word` stands in the text at the start of a word, and, with `whole`, ends one.
    let has = |word: &str, whole: bool| {
        text.match_indices(word).any(|(i, m)| {
            !text[..i].ends_with(letter) && !(whole && text[i + m.len()..].starts_with(letter))
        })
    };
    const STEMS: [&str; 26] = [
        "заметк",
        "правк",
        "поправк",
        "другой вариант",
        "переделат",
        "доработ",
        "изменения",
        "изменений",
        "напиш",
        "впиш",
        "допиш",
        "свой вариант",
        "свою версию",
        "свои слова",
        "change requested",
        "changes requested",
        "change needed",
        "changes needed",
        "request changes",
        "requesting changes",
        "need changes",
        "needs changes",
        "something else",
        "your own",
        "in the note",
        "with a note",
    ];
    const MORE: [&str; 4] = ["write it", "write them", "write your", "add a note"];
    const WHOLE: [&str; 9] = [
        "другое",
        "иначе",
        "edit first",
        "edits first",
        "edit needed",
        "edits needed",
        "edit requested",
        "edits requested",
        "edit it",
    ];
    let start = text.trim_start();
    let first = ["other", "changes", "edit first"]
        .iter()
        .any(|w| (start.strip_prefix(w)).is_some_and(|rest| !rest.starts_with(letter)));
    (first
        || STEMS.iter().chain(&MORE).any(|w| has(w, false))
        || WHOLE.iter().any(|w| has(w, true)))
        && !has("без изменени", false)
}

/// How `ask` marks the yes of a merge card: the merge's refusal and the warning of a card without
/// a mark both print it. `head` is `<owner/repo>#<n>@<full sha>`.
pub(crate) fn mark_flags(option: &str, head: &str) -> String {
    format!("--merge-yes \"{option}\" --head {head}")
}

impl MergeYes {
    /// Whether both marks ask for the same merges at the same heads, in any order.
    pub(crate) fn same_merges(&self, other: &MergeYes) -> bool {
        let merges = |m: &MergeYes| -> BTreeSet<_> {
            (m.merges.iter())
                .map(|m| (m.repo.to_lowercase(), m.pr, m.head.to_lowercase()))
                .collect()
        };
        merges(self) == merges(other)
    }

    /// Whether `answer` is the marked option, to the letter: the press the page posts.
    pub(crate) fn is_yes(&self, answer: &str) -> bool {
        answer == self.option
    }

    /// Whether `answer` is the marked option with words behind it, as the page joins a note to
    /// it. For the wording alone: it approves nothing.
    pub(crate) fn is_yes_with_note(&self, answer: &str) -> bool {
        (answer.strip_prefix(self.option.as_str())).is_some_and(|r| r.starts_with(" \u{2014} "))
    }
}

/// What the operator has said on a merge card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum MergeWord {
    /// Nothing that counts: open, or a first press that an Undo can still take back.
    NotYet,
    /// A new answer waits for its Undo time (#1269): neither it nor the one before counts.
    Changing,
    Yes,
    No,
    /// The marked option with the operator's words behind it: no yes.
    YesWithNote,
    /// Withdrawn with the operator's words from the chat: never a yes, whatever they say, as the
    /// yes is a press on the board. It holds like a no.
    InChat,
}

impl Answered {
    /// What this answer says on a merge card; `None`: an agent gave it, not the operator.
    fn merge_word(&self) -> Option<MergeWord> {
        let is_yes = match &self.ask.merge_yes {
            Some(mark) if mark.is_yes_with_note(&self.answer) => {
                return self.by.is_none().then_some(MergeWord::YesWithNote);
            }
            // The answer itself is looked at too: a hub that knows no mark wrote what the post
            // said.
            Some(mark) => self.approve && mark.is_yes(&self.answer),
            None => self.approve,
        };
        let word = if is_yes {
            MergeWord::Yes
        } else {
            MergeWord::No
        };
        self.by.is_none().then_some(word)
    }
}

impl AskState {
    /// The operator's word on a merge card and its time, by which the newest decides. Each state
    /// by its name: one added later says here what it means for a merge. `None`: it leaves
    /// nothing, as the lead took back its own judgement, or an agent answered.
    pub(crate) fn merge_word(&self) -> Option<(DateTime<Utc>, MergeWord)> {
        match self {
            AskState::Open(a) | AskState::Passed(super::Passed { ask: a, .. }) => {
                Some((a.since, MergeWord::NotYet))
            }
            AskState::Pending(p) => Some(match p.prior {
                Some(_) => (p.at, MergeWord::Changing),
                None => (p.at, MergeWord::NotYet),
            }),
            AskState::Answered(a) => Some((a.at, a.merge_word()?)),
            AskState::Withdrawn(w) => (w.answer.is_some()).then_some((w.at, MergeWord::InChat)),
        }
    }

    /// The time of the yes that counts on this card, or would again after an Undo.
    pub(crate) fn merge_yes_at(&self) -> Option<DateTime<Utc>> {
        let (at, word) = match self {
            AskState::Pending(p) => {
                let prior = p.prior.as_ref()?;
                (prior.at, prior.merge_word()?)
            }
            said => said.merge_word()?,
        };
        (word == MergeWord::Yes).then_some(at)
    }
}

/// What a merge card asks of one pull request.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MergeAbout {
    /// The merge of this one head, 40 hex.
    One(String),
    /// The pull request as a whole: the card names no one merge, and this is why. A yes to it
    /// approves nothing.
    Whole(&'static str),
}

fn is_full_head(word: &str) -> bool {
    word.len() == 40 && word.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The full heads `text` names, each once: its 40-hex words.
fn heads_named(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| is_full_head(w))
        .map(str::to_ascii_lowercase)
        .collect()
}

impl State {
    /// The `owner/repo` and number of a reference to one pull request.
    fn owned_pr<'a>(&self, reference: Option<&'a str>) -> Option<(&'a str, u64)> {
        self.referred_pr(reference?).filter(|(slug, _)| {
            (slug.split_once('/'))
                .is_some_and(|(owner, repo)| !owner.is_empty() && !repo.is_empty())
        })
    }

    /// The pull requests of which [`Self::merge_about`] says that `ask` is a merge card, by their
    /// key in the state.
    pub(crate) fn merge_prs(&self, ask: &Ask) -> Vec<String> {
        if ask.addressee.is_some() || !is_merge_approval(ask.rule.as_deref()) {
            return Vec::new();
        }
        match &ask.merge_yes {
            Some(mark) => (mark.merges.iter())
                .map(|m| Self::verdict_key(&m.repo, m.pr))
                .collect(),
            None => (self.owned_pr(ask.reference.as_deref()).into_iter())
                .map(|(repo, pr)| Self::verdict_key(repo, pr))
                .collect(),
        }
    }

    /// What a yes to `ask` approves, for its tell: the merges of a marked card, each at its full
    /// head, as two cards may read alike; else the question.
    pub(crate) fn what_a_yes_approves(&self, ask: &Ask) -> String {
        let Some(mark) = &ask.merge_yes else {
            return ask.question.clone();
        };
        let name = |m: &MergeAsked| format!("{} at {}", self.pr_reference(&m.repo, m.pr), m.head);
        mark.merges.iter().map(name).collect::<Vec<_>>().join(", ")
    }

    /// The other open cards that ask for a merge the new marked card `new` asks for too, a line
    /// each for `me`, who raised it (#2898): a no pressed late on one holds that merge. A card
    /// whose answer is in its Undo time is none: the hub refuses its withdrawal.
    pub(crate) fn older_merge_cards(&self, me: &str, new: &str, mark: &MergeYes) -> Vec<String> {
        let keys = mark.merges.iter().map(|m| Self::verdict_key(&m.repo, m.pr));
        let asked: BTreeSet<String> = keys.collect();
        let names = |prs: Vec<&String>| {
            let name = |key: &&String| match key.rsplit_once('#') {
                Some((repo, n)) => n
                    .parse()
                    .map_or_else(|_| key.to_string(), |n| self.pr_reference(repo, n)),
                None => key.to_string(),
            };
            prs.iter().map(name).collect::<Vec<_>>().join(", ")
        };
        let mut lines = Vec::new();
        for (id, state) in &self.asks {
            let AskState::Open(a) = state else { continue };
            let prs = self.merge_prs(a);
            let (both, left): (Vec<_>, Vec<_>) = prs.iter().partition(|k| asked.contains(*k));
            if id == new || both.is_empty() {
                continue;
            }
            let what = format!("{id} still asks for {}", names(both));
            lines.push(if !self.may_withdraw(me, a) {
                format!("{what}: tell {}, who asked", self.current(&a.by))
            } else if left.is_empty() {
                format!("{what}: agent-fleet ask withdraw {id} --reason \"replaced by {new}\"")
            } else {
                format!(
                    "{what}, and for {}, which {new} leaves out: raise one card for all of them",
                    names(left)
                )
            });
        }
        lines.sort();
        lines
    }

    /// What `ask` puts to the operator of the merge of `repo#pr`; `None`: it is no merge card of
    /// that pull request. A card with a mark speaks of the merges in it; one without is read by
    /// its reference and `question`, the text its answer is of. Under `visible` a card holds the
    /// merge also where a yes to it would approve none.
    pub(crate) fn merge_about(
        &self,
        ask: &Ask,
        question: &str,
        repo: &str,
        pr: u64,
    ) -> Option<MergeAbout> {
        if ask.addressee.is_some() || !is_merge_approval(ask.rule.as_deref()) {
            return None;
        }
        let same = |r: &str, n: u64| n == pr && r.eq_ignore_ascii_case(repo);
        if let Some(mark) = &ask.merge_yes {
            let merge = mark.merges.iter().find(|m| same(&m.repo, m.pr))?;
            return Some(MergeAbout::One(merge.head.to_ascii_lowercase()));
        }
        let reference = ask.reference.as_deref();
        let (r, n) = self.owned_pr(reference)?;
        same(r, n).then(|| match self.merge_named(reference, question) {
            Ok(merge) => MergeAbout::One(merge.head),
            Err(why) => MergeAbout::Whole(why),
        })
    }

    /// Why the hub takes no card with this mark (#2898); `None`: it does, or there is no mark.
    /// The asker hears it when it raises the card, so the operator never sees one that no press
    /// can answer.
    pub(crate) fn refuses_merge_yes(&self, d: &AskRaised) -> Option<String> {
        let mark = d.merge_yes.as_ref()?;
        let why = self.wrong_mark(d, mark)?;
        Some(format!("merge_yes: {why}"))
    }

    fn wrong_mark(&self, d: &AskRaised, mark: &MergeYes) -> Option<String> {
        let option = &mark.option;
        if d.addressee.is_some() || d.cause.is_some() || !is_merge_approval(d.rule.as_deref()) {
            return Some(format!(
                "only a card to the operator with the rule \"{MERGE_APPROVAL}\" asks for a merge"
            ));
        }
        if option.is_empty() || option.trim() != option {
            return Some("the marked option is empty, or has a space at an end".into());
        }
        if d.options.iter().filter(|o| *o == option).count() != 1 {
            return Some(format!(
                "{option:?} is not exactly one of the card's options"
            ));
        }
        if d.note_options.contains(option) || wants_note(option) {
            return Some(format!(
                "the board sends {option:?} only with a note, and a yes with a note approves nothing: word it as a plain yes"
            ));
        }
        if mark.merges.is_empty() {
            return Some("it names no merge".into());
        }
        let text = [Some(d.question.as_str()), d.context.as_deref()];
        let text = text.into_iter().flatten().collect::<Vec<_>>().join("\n");
        let text = text.to_ascii_lowercase();
        let mut seen = BTreeSet::new();
        for m in &mark.merges {
            let name = self.pr_reference(&m.repo, m.pr);
            if self.owned_pr(Some(&name)) != Some((m.repo.as_str(), m.pr)) {
                return Some(format!("{name} is no pull request as owner/repo#n"));
            }
            if !is_full_head(&m.head) {
                return Some(format!("the head of {name} is not 40 hex digits"));
            }
            let name = name.to_ascii_lowercase();
            if !seen.insert(name.clone()) {
                return Some(format!("{name} is in it twice"));
            }
            let named = |form: &str| super::pr::names_pr(&text, form);
            if !named(&name) && !named(&format!("{}#pr{}", m.repo.to_ascii_lowercase(), m.pr)) {
                return Some(format!(
                    "neither the question nor the context names {name}: the operator must see what the yes approves"
                ));
            }
        }
        // Line by line: what the operator reads, the text of the button too.
        if let Some(why) = self.wrong_head(&format!("{text}\n{option}"), mark) {
            return Some(why);
        }
        let of_ref = |(repo, n): (&str, u64)| {
            (mark.merges.iter()).any(|m| m.pr == n && m.repo.eq_ignore_ascii_case(repo))
        };
        (!self.owned_pr(d.reference.as_deref()).is_some_and(of_ref))
            .then(|| "the pull request of `reference` is not among its merges".into())
    }

    /// Why the full heads a card shows are not those its mark approves: each is the head of one of
    /// the merges, and where pull requests are named before it on its line, of one of those.
    fn wrong_head(&self, text: &str, mark: &MergeYes) -> Option<String> {
        let text = text.to_ascii_lowercase();
        let (mut at, mut after) = (0, 0);
        for word in text.split(|c: char| !c.is_ascii_alphanumeric()) {
            let (from, to) = (at, at + word.len());
            at = to + text[to..].chars().next().map_or(0, char::len_utf8);
            if !is_full_head(word) {
                continue;
            }
            let of: Vec<_> = (mark.merges.iter())
                .filter(|m| m.head.eq_ignore_ascii_case(word))
                .collect();
            if of.is_empty() {
                return Some(format!(
                    "the card shows the commit {word}, which is the head of none of its merges: write any other commit short"
                ));
            }
            // What stands between the head before this one and this one.
            let before = &text[after..from];
            after = to;
            // A break ends the line, but not between a name and a head that follows it at once.
            let line = before.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
            let line = line.rsplit('\n').next().unwrap_or(line);
            let named = self.prs_named(line);
            let is_named = |m: &&MergeAsked| {
                (named.iter()).any(|(repo, pr)| {
                    m.pr == *pr && (repo.is_empty() || m.repo.eq_ignore_ascii_case(repo))
                })
            };
            // An issue may stand there too ("closes #12"): one right name is enough.
            if let Some((repo, pr)) = named.last()
                && !of.iter().any(is_named)
            {
                return Some(format!(
                    "the card shows the commit {word} behind {repo}#{pr}, but it is the head of {}",
                    self.pr_reference(&of[0].repo, of[0].pr)
                ));
            }
        }
        None
    }

    /// The pull requests `line` names, in its order, each as `owner/repo#n`, `owner/repo#pr<n>` or with no
    /// repository, which is then empty. Not `#n` of a repository where that is the issue.
    fn prs_named<'a>(&self, line: &'a str) -> Vec<(&'a str, u64)> {
        let slug = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
        let name = |(i, _): (usize, &str)| {
            let repo = &line[..i];
            let repo = &repo[repo.trim_end_matches(slug).len()..];
            let rest = &line[i + 1..];
            let digits = rest.strip_prefix("pr").unwrap_or(rest);
            let end = digits
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(digits.len());
            let name = &line[i - repo.len()..line.len() - digits.len() + end];
            self.referred_pr(name)
        };
        line.match_indices('#').filter_map(name).collect()
    }

    /// The one merge that a merge card's reference and question name together, or why they name
    /// none: the person reads the question, the merge looks for the reference.
    pub(crate) fn merge_named(
        &self,
        reference: Option<&str>,
        question: &str,
    ) -> Result<MergeAsked, &'static str> {
        let Some((repo, pr)) = self.owned_pr(reference) else {
            return Err("--ref names no pull request as owner/repo#n");
        };
        if let Some((asked, n)) = self.pr_in("", question)
            && (n != pr || !asked.eq_ignore_ascii_case(repo))
        {
            return Err("the question names another pull request than --ref");
        }
        let mut heads = heads_named(question).into_iter();
        match (heads.next(), heads.next()) {
            (Some(head), None) => Ok(MergeAsked {
                repo: repo.into(),
                pr,
                head,
            }),
            (None, _) => Err("the question names no full head (40 hex digits)"),
            (Some(_), Some(_)) => Err("the question names more than one full head"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_is_named_by_one_pull_request_and_one_full_head() {
        let (head, other) = ("0123456789".repeat(4), "abcdef0123".repeat(4));
        let s = State::default();
        let why = |reference: &str, question: String| {
            s.merge_named(Some(reference), &question).map(|m| m.head)
        };
        assert_eq!(
            why("o/r#7", format!("Merge O/R#7 at {head}.")),
            Ok(head.clone())
        );
        assert_eq!(
            why("o/r#7", format!("{head}, yes {head}?")),
            Ok(head.clone())
        );
        for reference in ["r#7", "#7", "/r#7", "o/#7", "o/r"] {
            let said = why(reference, format!("Merge at {head}?")).unwrap_err();
            assert!(said.contains("owner/repo#n"), "{reference}: {said}");
        }
        let said = why("o/r#7", format!("Merge o/r#9 at {head}?")).unwrap_err();
        assert!(said.contains("another pull request"), "{said}");
        let said = why("o/r#7", "Merge o/r#7 at 0123456?".into()).unwrap_err();
        assert!(said.contains("no full head"), "{said}");
        let said = why("o/r#7", format!("Merge {head} or {other}?")).unwrap_err();
        assert!(said.contains("more than one"), "{said}");
    }

    /// The page and the hub read an option alike: one list of cases, and the page's own words as
    /// they were when `wants_note` was written.
    #[test]
    fn an_option_that_opens_the_note_field_is_known_here_too() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Cases {
            wants_note: Vec<String>,
            plain: Vec<String>,
        }
        let cases: Cases =
            serde_json::from_str(include_str!("../../web/test/noteOptions.json")).unwrap();
        assert!(cases.wants_note.len() > 20 && cases.plain.len() > 15);
        for option in &cases.wants_note {
            assert!(wants_note(option), "needs a note: {option}");
        }
        for option in &cases.plain {
            assert!(!wants_note(option), "a plain pick: {option}");
        }
        let words = r"const NOTE_WORDS = /(?<!\p{L})(?:заметк|правк|поправк|другой вариант|переделат|доработ|изменени[яй]|напиш|впиш|допиш|другое(?!\p{L})|иначе(?!\p{L})|свой вариант|свою версию|свои слова)|^\s*(?:other|changes|edit first)(?!\p{L})|(?<!\p{L})(?:edits? (?:first|needed|requested)|edit it)(?!\p{L})|(?<!\p{L})(?:changes? (?:requested|needed)|request(?:ing)? changes|needs? changes|something else|write (?:it|them|your)|your own|in the note|with a note|add a note)/iu;";
        assert!(
            include_str!("../../web/src/inbox.ts").contains(words),
            "NOTE_WORDS of the page changed: change `wants_note` too, add its cases to web/test/noteOptions.json, then put the new line here"
        );
    }

    /// #2898: the asker of a new head's card is told of each older one still open, with the
    /// command where the hub takes it.
    #[test]
    fn an_older_open_card_of_the_same_pull_request_is_named() {
        let (old, head) = ("0123456789".repeat(4), "abcdef0123".repeat(4));
        let (me, mine, other) = ("agent:h/s/lead", "agent:h/s/worker", "agent:h/s/other");
        let mut s = State::default();
        let mut apply = |kind: &str, id: &str, actor: &str, re: Option<&str>, data| {
            let mut e = serde_json::json!({
                "id": id, "v": 1, "ts": "2026-12-30T12:00:00Z", "project": "p", "type": kind,
                "actor": {"kind": actor.split(':').next(), "id": actor}, "data": data,
            });
            if let Some(re) = re {
                e["re"] = re.into();
            }
            s.apply(&serde_json::from_value(e).unwrap());
        };
        let role = serde_json::json!({"agent": mine, "level": "implementer", "lead": me});
        apply("agent.role", "r1", "host:h", None, role);
        let card = |prs: &[u64], head: &str| {
            let merges: Vec<_> = (prs.iter())
                .map(|pr| serde_json::json!({"repo": "o/r", "pr": pr, "head": head}))
                .collect();
            serde_json::json!({
                "question": "Merge?", "reference": format!("o/r#{}", prs[0]),
                "rule": MERGE_APPROVAL, "options": ["Yes", "No"],
                "merge_yes": {"option": "Yes", "merges": merges},
            })
        };
        let mut unmarked = card(&[7], &old);
        unmarked["merge_yes"] = serde_json::Value::Null;
        let mut money = unmarked.clone();
        money["rule"] = "money".into();
        for (id, by, data) in [
            ("a1", me, card(&[7], &old)),
            ("a2", me, unmarked),
            ("a3", mine, card(&[7], &old)),
            ("a4", me, card(&[7, 9], &old)),
            ("a5", other, card(&[7], &old)),
            ("a6", me, card(&[7], &old)),
            ("a7", me, card(&[7], &old)),
            ("a8", me, card(&[9], &old)),
            ("a9", me, money),
            ("new", me, card(&[7, 8], &head)),
        ] {
            apply("ask.raised", id, by, None, data);
        }
        let held =
            serde_json::json!({"answer": "No", "press": "p1", "until": "2026-12-30T12:00:05Z"});
        apply("answer.held", "h1", "human:board", Some("a6"), held);
        let gone = serde_json::json!({"reason": "x"});
        apply("ask.withdrawn", "w1", me, Some("a7"), gone);

        assert!(s.asks["a6"].pending().is_some());
        let mark = s.asks["new"].ask().merge_yes.clone().unwrap();
        let withdraw = |id: &str| {
            format!(
                "{id} still asks for o/r#7: agent-fleet ask withdraw {id} --reason \"replaced by new\""
            )
        };
        assert_eq!(
            s.older_merge_cards(me, "new", &mark),
            [
                withdraw("a1"),
                withdraw("a2"),
                withdraw("a3"),
                "a4 still asks for o/r#7, and for o/r#9, which new leaves out: raise one card for all of them".into(),
                format!("a5 still asks for o/r#7: tell {other}, who asked"),
            ]
        );
    }

    /// Every mark the hub refuses, each one step away from one it takes.
    #[test]
    fn a_mark_that_does_not_fit_its_card_is_refused() {
        let (a, b) = ("0123456789".repeat(4), "abcdef0123".repeat(4));
        let card = |change: serde_json::Value| {
            let mut card = serde_json::json!({
                "question": "Merge o/r#7 and o/r#8?", "reference": "o/r#7",
                "rule": MERGE_APPROVAL, "options": ["Yes, both", "Only the first", "Other"],
                "merge_yes": {"option": "Yes, both", "merges": [
                    {"repo": "o/r", "pr": 7, "head": a}, {"repo": "o/r", "pr": 8, "head": b}]},
            });
            for (k, v) in change.as_object().unwrap() {
                match k.strip_prefix("yes.") {
                    Some(k) => card["merge_yes"][k] = v.clone(),
                    None => card[k.as_str()] = v.clone(),
                }
            }
            serde_json::from_value::<AskRaised>(card).unwrap()
        };
        let s = State::default();
        let one = |repo: &str, pr: u64, head: &str| serde_json::json!({"repo": repo, "pr": pr, "head": head});
        for taken in [
            serde_json::json!({}),
            serde_json::json!({"merge_yes": null, "options": []}),
            serde_json::json!({"rule": " Merge Approval ", "reference": "O/R#pr8"}),
            serde_json::json!({"question": "Merge both?", "context": "- O/R#7 a\n- `o/r#pr8`: b"}),
            serde_json::json!({"yes.merges": [one("O/R", 7, &a.to_uppercase())]}),
        ] {
            assert_eq!(s.refuses_merge_yes(&card(taken.clone())), None, "{taken}");
        }
        for (change, why) in [
            (
                serde_json::json!({"rule": "money"}),
                "only a card to the operator",
            ),
            (
                serde_json::json!({"rule": null}),
                "only a card to the operator",
            ),
            (
                serde_json::json!({"addressee": "coordinator"}),
                "only a card to the operator",
            ),
            (
                serde_json::json!({"cause": "x@h"}),
                "only a card to the operator",
            ),
            (serde_json::json!({"yes.option": "Yes"}), "not exactly one"),
            (
                serde_json::json!({"yes.option": "yes, both"}),
                "not exactly one",
            ),
            (
                serde_json::json!({"options": ["Yes, both", "Yes, both"]}),
                "not exactly one",
            ),
            (serde_json::json!({"options": []}), "not exactly one"),
            (serde_json::json!({"yes.option": ""}), "empty"),
            (
                serde_json::json!({"options": ["Yes "], "yes.option": "Yes "}),
                "a space",
            ),
            (
                serde_json::json!({"yes.option": "Other"}),
                "only with a note",
            ),
            (
                serde_json::json!({"note_options": ["Yes, both"]}),
                "only with a note",
            ),
            (serde_json::json!({"yes.merges": []}), "names no merge"),
            (
                serde_json::json!({"yes.merges": [one("o/r", 7, "0123456")]}),
                "not 40 hex",
            ),
            (
                serde_json::json!({"yes.merges": [one("o/r", 7, &"g".repeat(40))]}),
                "not 40 hex",
            ),
            (
                serde_json::json!({"yes.merges": [one("r", 7, &a)]}),
                "no pull request",
            ),
            (
                serde_json::json!({"yes.merges": [one("o/r", 0, &a)]}),
                "no pull request",
            ),
            (
                serde_json::json!({"yes.merges": [one("o/r", 7, &a), one("O/R", 7, &b)]}),
                "twice",
            ),
            (
                serde_json::json!({"question": "Merge o/r#7 and o/r#81?"}),
                "names o/r#8",
            ),
            (
                serde_json::json!({"yes.merges": [one("o/r", 8, &b)]}),
                "`reference`",
            ),
            (serde_json::json!({"reference": null}), "`reference`"),
        ] {
            let said = s.refuses_merge_yes(&card(change.clone()));
            let said = said.unwrap_or_else(|| panic!("taken: {change}"));
            assert!(said.contains(why), "{change}: {said}");
        }
        // Where issues are numbered apart, `#7` is the issue.
        let mut apart = State::default();
        apart.numbers_apart.insert("o/r".into());
        assert!(
            apart
                .refuses_merge_yes(&card(serde_json::json!({})))
                .is_some()
        );
        let named =
            serde_json::json!({"question": "Merge o/r#pr7, o/r#pr8?", "reference": "o/r#pr7"});
        assert_eq!(apart.refuses_merge_yes(&card(named)), None);
    }

    /// The heads a card shows are those its mark approves (#2898): in the question, the context
    /// and the text of the marked option.
    #[test]
    fn a_card_that_shows_another_head_than_its_mark_is_refused() {
        let (a, b) = ("0123456789".repeat(4), "abcdef0123".repeat(4));
        let (old, up) = ("9876543210".repeat(4), b.to_uppercase());
        let s = State::default();
        let said = |question: &str, context: &str, option: &str| {
            let card = serde_json::json!({
                "question": question, "context": context, "reference": "o/r#7",
                "rule": MERGE_APPROVAL, "options": [option, "No"],
                "merge_yes": {"option": option, "merges": [
                    {"repo": "o/r", "pr": 7, "head": a}, {"repo": "O/R", "pr": 8, "head": b}]},
            });
            s.refuses_merge_yes(&serde_json::from_value(card).unwrap())
        };
        let both = "Merge o/r#7 and o/r#8?";
        let right = format!("Merge o/r#7 at {a} and o/r#8 at {up}?");
        for (question, context, option) in [
            (both, String::new(), "Yes".to_string()),
            (both, "- o/r#7 was 9876543 before".into(), "Yes".into()),
            (&right, String::new(), "Yes".into()),
            (&right, format!("- {a}\n- {b}"), "Yes".into()),
            (
                both,
                format!("- #7 the page: {a}\n- #pr8 (`{b}`)"),
                "Yes".into(),
            ),
            (both, format!("- o/r#7\n  {a}\n- O/R#8:\n{b}"), "Yes".into()),
            // Other names stand there too: an issue, or both pull requests before both heads.
            (
                &format!("Merge o/r#7 (closes #2898) at {a} and o/r#8 (refs x/y#12, #3) at {b}?"),
                String::new(),
                "Yes".into(),
            ),
            (
                &format!("Merge o/r#7 and o/r#8 at {a} and {b}?"),
                "- o/r#7 closes o/r#2898: ready".into(),
                "Yes".into(),
            ),
            (
                both,
                format!("- For #2898, o/r#7: {a}\n- o/r#8, after #7, fixes #5\n  {b}"),
                format!("Merge #7 (closes #2898) at {a}"),
            ),
            // The next line is of its own: no pull request is named before the head there.
            (
                both,
                format!("Both are green.\nThe first is {a}, \u{444} {b}"),
                "Yes".into(),
            ),
            (
                both,
                format!("https://github.com/o/r/commit/{a}"),
                "Yes".into(),
            ),
            (
                both,
                String::new(),
                format!("Merge o/r#7 at {a} and #8 at {b}"),
            ),
        ] {
            let got = said(question, &context, &option);
            assert_eq!(got, None, "{question} {context} {option}");
        }
        // As leads write, on a card of one merge and of both.
        for line in [
            format!("Merge o/r#7 (closes #2898) at {a}?"),
            format!("- o/r#7 the phone page, Refs #2898, head {a}"),
            format!("Merge o/r#7 for o/r#2898 at {a}?"),
            format!("Merge o/r#7, built on #6, at {a}?"),
            format!("- o/r#7 is #1 on the list: {a}"),
            format!("- o/r#8 (needs #7) at {b}"),
        ] {
            assert_eq!(said(both, &line, "Yes"), None, "{line}");
            let (pr, head) = if line.contains(&a) { (7, &a) } else { (8, &b) };
            let one = serde_json::json!({
                "question": format!("Merge o/r#{pr}?"), "context": line,
                "reference": format!("o/r#{pr}"), "rule": MERGE_APPROVAL, "options": ["Yes"],
                "merge_yes": {"option": "Yes", "merges": [{"repo": "o/r", "pr": pr, "head": head}]},
            });
            let got = s.refuses_merge_yes(&serde_json::from_value(one).unwrap());
            assert_eq!(got, None, "one merge: {line}");
        }
        let (none, swapped) = ("the head of none of its merges", "but it is the head of");
        for (question, context, option, why) in [
            (
                format!("Merge o/r#7 at {old} and o/r#8?"),
                String::new(),
                "Yes".to_string(),
                none,
            ),
            (
                format!("Merge o/r#7 at {} and o/r#8?", old.to_uppercase()),
                String::new(),
                "Yes".into(),
                none,
            ),
            (
                right.clone(),
                format!("Before it was {old}."),
                "Yes".into(),
                none,
            ),
            (
                right.clone(),
                format!("https://github.com/o/r/commit/{old}"),
                "Yes".into(),
                none,
            ),
            (
                both.into(),
                String::new(),
                format!("Merge o/r#7 at {old}"),
                none,
            ),
            (
                format!("Merge o/r#7 at {b} and o/r#8 at {a}?"),
                String::new(),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("- #7 the page: {b}\n- #8 more: {a}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("- o/r#7\n  {b}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("- o/r#9 at {a}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("- o/r#8 (closes #2898) at {a}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("Refs #2898, head {a}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                format!("- x/r#7 at {a}"),
                "Yes".into(),
                swapped,
            ),
            (
                both.into(),
                String::new(),
                format!("Merge #8 at {a}"),
                swapped,
            ),
        ] {
            let got = said(&question, &context, &option).unwrap_or_default();
            assert!(got.contains(why), "{question} {context} {option}: {got:?}");
        }
        assert!(
            said(&format!("{both} {old}"), "", "Yes")
                .unwrap()
                .contains(&old)
        );
    }

    /// A card raised by a binary that knows no mark reads as before, and is written back as it was.
    #[test]
    fn a_card_without_a_mark_reads_as_before() {
        let old = serde_json::json!({"question": "q", "options": ["a"]});
        let d: AskRaised = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(d.merge_yes, None);
        assert_eq!(serde_json::to_value(&d).unwrap(), old);
    }
}
