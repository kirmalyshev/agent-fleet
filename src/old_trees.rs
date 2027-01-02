//! The one card about the worktrees from before the fleet (#2968), and what the person said to it:
//! `old-trees.json` in the host's data folder, and for each project connected later one of its own,
//! a file in `old-trees/` beside the list of projects (`connected_since`). One state for the whole
//! card, a state machine (docs/STATE-MACHINES.md). It is written before the card is sent and
//! before a tree goes. `leftovers::old` is the host's pass that raises the card, and it alone
//! removes on it: an agent's `retire` never gets this yes. A file nobody can read is never "no
//! file": no card is raised by it, nothing is a yes and nothing goes.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::state::{Ask, AskState, State};

const FILE: &str = "old-trees.json";
/// The folder of the later projects' cards, for every instance.
const LATER: &str = "old-trees";

/// Which card it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum About {
    /// What was here before the fleet, in the projects connected from the start.
    Start,
    /// What was in a project connected later.
    Project {
        /// Its git folder, as `connected_since` has it.
        folder: String,
        name: String,
    },
}

/// The file of a later project's card.
#[derive(Serialize, Deserialize)]
struct Later {
    /// Its name when the card was made.
    project: String,
    /// The data folder of the instance that raised it, which alone follows it.
    by: PathBuf,
    #[serde(flatten)]
    card: Card,
}

impl About {
    /// What the trees of the card are from before.
    pub(crate) fn before(&self) -> String {
        match self {
            About::Start => "the fleet".into(),
            About::Project { name, .. } => format!("{name} was connected"),
        }
    }

    /// The cause of the card. It begins as the one of `leftovers`' own card, which every version
    /// of the slow pass leaves alone (`Ask::no_stall`), and ends as an older hub and page know
    /// this one (`Ask::about_old_trees`).
    pub(crate) fn cause(&self, host: &str) -> String {
        match self {
            About::Start => format!("ownerless@{host}/before-fleet"),
            About::Project { name, .. } => format!("ownerless@{host}/{name}/before-fleet"),
        }
    }

    pub(crate) fn file(&self, data_dir: &Path) -> PathBuf {
        match self {
            About::Start => file(data_dir),
            About::Project { folder, .. } => {
                let sum = ring::digest::digest(&ring::digest::SHA256, folder.as_bytes());
                let name: String = sum.as_ref()[..8]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                let beside = crate::connected_since::file(data_dir);
                beside.with_file_name(LATER).join(name + ".json")
            }
        }
    }

    /// The same under the name its card was made with: the list may name the project otherwise
    /// since then, and the cause on the board does not change.
    pub(crate) fn as_raised(&self, data_dir: &Path) -> Result<About, String> {
        let About::Project { folder, .. } = self else {
            return Ok(self.clone());
        };
        let later: Option<Later> = load(&self.file(data_dir))?;
        Ok(later.map_or_else(
            || self.clone(),
            |l| About::Project {
                folder: folder.clone(),
                name: l.project,
            },
        ))
    }

    /// The card; `Ok(None)`: none was raised yet, or another instance did and follows it.
    pub(crate) fn read(&self, data_dir: &Path) -> Result<Option<Card>, String> {
        match self {
            About::Start => load(&file(data_dir)),
            About::Project { .. } => {
                let later: Option<Later> = load(&self.file(data_dir))?;
                Ok(later.filter(|l| l.by == data_dir).map(|l| l.card))
            }
        }
    }

    /// Written whole beside the file and renamed over it. The caller holds the pass's lock.
    pub(crate) fn write(&self, data_dir: &Path, card: &Card) -> Result<(), String> {
        let file = self.file(data_dir);
        match self {
            About::Start => save(&file, card),
            About::Project { name, .. } => {
                let dir = file.parent().unwrap_or(&file);
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let (project, by, card) = (name.clone(), data_dir.into(), card.clone());
                save(&file, &Later { project, by, card })
            }
        }
    }
}

/// One tree of the card as it was when the card was made. One that differs now stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tree {
    pub path: String,
    /// Where the path led to then, every link followed.
    pub real: String,
    /// The main checkout it belongs to.
    pub repo: String,
    pub made: DateTime<Utc>,
    pub tip: String,
    /// The project's own cleanup script, which removes the tree in the fleet's place; `None`: it
    /// has none. The card names the projects that have one, and only this one may run.
    pub script: Option<Script>,
}

/// A `retire::caller_script`, and the content of the file it names. What that file calls is not
/// seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Script {
    pub run: String,
    pub sha256: String,
}

impl Script {
    /// `run`: what `retire::caller_script` said for the checkout `repo`.
    pub(crate) fn of(repo: &Path, run: Option<&str>) -> Result<Option<Self>, String> {
        let Some(run) = run else {
            return Ok(None);
        };
        let file = crate::fleet_config::command_in(repo, run).0;
        let body = std::fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let sum = ring::digest::digest(&ring::digest::SHA256, &body);
        Ok(Some(Self {
            run: run.into(),
            sha256: sum.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stayed {
    pub path: String,
    pub why: String,
}

/// What became of the trees already looked at after a "Delete".
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Judged {
    #[serde(default)]
    pub gone: Vec<String>,
    #[serde(default)]
    pub stayed: Vec<Stayed>,
}

/// The card as it was sent: the id of its `ask.raised`, and the option that deletes. A later
/// version of the program may word it otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Raised {
    pub id: String,
    pub delete: String,
}

impl Raised {
    pub(crate) fn new(id: String, trees: usize) -> Self {
        let [_, delete] = options(trees);
        Self { id, delete }
    }

    /// When the card was made, as its id tells; an id that tells none counts as long ago, and
    /// every tree as used since.
    pub(crate) fn at(&self) -> DateTime<Utc> {
        State::ulid_ts(&self.id)
    }
}

/// The card. No file: none was raised yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Card {
    /// No answer yet. `sent`: the hub or the spool has it; until then it is sent again, with the
    /// same id, which the hub takes once.
    Asked {
        card: Raised,
        trees: Vec<Tree>,
        sent: bool,
    },
    /// The person said "Delete": `left` are still to be looked at.
    Deleting {
        card: Raised,
        left: Vec<Tree>,
        judged: Judged,
    },
    /// "Keep", or words of their own. The person may still change it to "Delete".
    Kept {
        card: Raised,
        left: Vec<Tree>,
        judged: Judged,
    },
    /// The card was taken back, or its answer is on no record any more.
    Withdrawn { card: Raised, judged: Judged },
    /// Each tree was looked at after the "Delete".
    Done { card: Raised, judged: Judged },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Move {
    Sent,
    Delete,
    Keep,
    Withdraw,
    /// The tree at this path, the next of `left`, is gone.
    Went(String),
    Stays(Stayed),
}

/// The transition table: a pair it does not list is refused. No I/O, no clock.
pub(crate) fn next(from: &Card, m: &Move) -> Option<Card> {
    use {Card as C, Move as M};
    let card = from.card().clone();
    Some(match (from.clone(), m) {
        (
            C::Asked {
                trees, sent: false, ..
            },
            M::Sent,
        ) => C::Asked {
            card,
            trees,
            sent: true,
        },
        (C::Asked { trees: left, .. }, M::Delete) => C::Deleting {
            card,
            left,
            judged: Judged::default(),
        },
        (C::Kept { left, judged, .. }, M::Delete) => C::Deleting { card, left, judged },
        (C::Asked { trees: left, .. }, M::Keep) => C::Kept {
            card,
            left,
            judged: Judged::default(),
        },
        (C::Deleting { left, judged, .. }, M::Keep) => C::Kept { card, left, judged },
        (C::Asked { .. }, M::Withdraw) => C::Withdrawn {
            card,
            judged: Judged::default(),
        },
        (C::Deleting { judged, .. } | C::Kept { judged, .. }, M::Withdraw) => {
            C::Withdrawn { card, judged }
        }
        (
            C::Deleting {
                mut left,
                mut judged,
                ..
            },
            M::Went(_) | M::Stays(_),
        ) => {
            let path = match m {
                M::Stays(s) => &s.path,
                M::Went(p) => p,
                _ => return None,
            };
            let at = left.iter().position(|t| t.path == *path)?;
            left.remove(at);
            match m {
                M::Stays(s) => judged.stayed.push(s.clone()),
                _ => judged.gone.push(path.clone()),
            }
            match left.is_empty() {
                true => C::Done { card, judged },
                false => C::Deleting { card, left, judged },
            }
        }
        _ => return None,
    })
}

impl Card {
    pub(crate) fn card(&self) -> &Raised {
        match self {
            Card::Asked { card, .. }
            | Card::Deleting { card, .. }
            | Card::Kept { card, .. }
            | Card::Withdrawn { card, .. }
            | Card::Done { card, .. } => card,
        }
    }

    pub(crate) fn judged(&self) -> Option<&Judged> {
        match self {
            Card::Asked { .. } => None,
            Card::Deleting { judged, .. }
            | Card::Kept { judged, .. }
            | Card::Withdrawn { judged, .. }
            | Card::Done { judged, .. } => Some(judged),
        }
    }
}

pub(crate) fn file(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE)
}

fn load<T: serde::de::DeserializeOwned>(file: &Path) -> Result<Option<T>, String> {
    let unread = |e: &dyn std::fmt::Display| format!("{} cannot be read: {e}", file.display());
    match std::fs::read(file) {
        Ok(b) => serde_json::from_slice(&b).map(Some).map_err(|e| unread(&e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unread(&e)),
    }
}

fn save(file: &Path, card: &impl Serialize) -> Result<(), String> {
    let tmp = file.with_extension("json.tmp");
    let text = serde_json::to_vec_pretty(card).expect("a card is JSON");
    std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(&text).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, file))
        .map_err(|e| format!("{} cannot be written: {e}", file.display()))
}

/// The card's options: what keeps, and what deletes. An answer is one of them, or the person's
/// own words.
pub(crate) fn options(trees: usize) -> [String; 2] {
    let (them, these) = match trees {
        1 => ("it", "this 1".to_string()),
        n => ("them", format!("these {n}")),
    };
    [
        format!("Keep — you are not asked about {them} again"),
        format!("Delete — {these} only"),
    ]
}

/// What stands on the card now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Said {
    /// No answer, or one that can still be taken back.
    Nothing,
    Delete,
    /// "Keep", or the person's own words.
    Keep,
    Withdrawn,
    /// The state holds no such card: not there yet, or long over.
    NoCard,
}

/// Only the option itself, word for word, is a "Delete": one with words added may take some of it
/// back. The hub knows no press from the same line typed.
pub(crate) fn said(s: &State, about: &About, host: &str, card: &Raised) -> Said {
    let Some(a) = s.asks.get(&card.id) else {
        return Said::NoCard;
    };
    if a.ask().cause.as_deref() != Some(about.cause(host).as_str()) {
        return Said::NoCard;
    }
    match a {
        AskState::Answered(a) if a.by.is_some() => Said::Nothing,
        AskState::Answered(a) if a.answer == card.delete => Said::Delete,
        AskState::Answered(_) => Said::Keep,
        AskState::Withdrawn(_) => Said::Withdrawn,
        AskState::Open(_) | AskState::Passed(_) | AskState::Pending(_) => Said::Nothing,
    }
}

/// When the tree at `path` was made, as the card keeps it: to tell it from another there.
pub(crate) fn made(path: &str) -> Option<DateTime<Utc>> {
    crate::scan::written_at(path).map(Into::into)
}

impl Tree {
    /// Why the path is not the tree the person saw on the card: it leads elsewhere, or another
    /// tree stands there.
    pub(crate) fn another(&self) -> Option<&'static str> {
        let link = |p: &str| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink());
        if link(&self.path) || crate::scan::real(&self.path) != self.real {
            return Some("its path is a link to another place now");
        }
        (made(&self.path) != Some(self.made))
            .then_some("it is another worktree than the one on the card")
    }
}

/// The room for the worktrees' paths in the coordinator's tell.
const TOLD: usize = 16 * 1024;

/// What the coordinator, who hears every answer to a host's card, is told of this one; `prior`:
/// the answer it replaces. An answer in the person's own words never ends in silence: the card
/// comes once, and one who typed "Delete" would believe the folders are gone.
pub(crate) fn order(ask: &Ask, prior: Option<&str>, answer: &str) -> Option<String> {
    if !ask.about_old_trees() {
        return None;
    }
    let [keep, delete] = ask.options.as_slice() else {
        return None;
    };
    if answer == delete {
        let text = match prior {
            None => {
                "The host removes these worktrees itself, each after a new check: nobody else \
                 does anything. It tells you which stayed."
            }
            Some(_) => {
                "The host itself removes those still to be looked at, each after a new check: \
                 nobody else does anything. If an earlier Delete was carried out to the end, \
                 nothing more goes."
            }
        };
        return Some(text.into());
    }
    // Which answers there were before `prior`, and what went, is not known here.
    let done = match prior {
        None => "NOTHING WAS DELETED.",
        Some(_) => {
            "This answer deletes nothing: what still stands stays, what an earlier Delete removed \
             is gone."
        }
    };
    if answer == keep {
        return Some(format!("{done} Nobody does anything."));
    }
    let mut text = format!(
        "{done} An answer in their own words deletes nothing, only the card's option \"{delete}\" \
         does. Tell the operator so now, and that two ways are left: for 30 days this card still \
         stands in the Inbox, where Change and then that option deletes; or they run `git worktree \
         remove <path>` themselves. No agent removes one. The worktrees of the card:"
    );
    let paths = ask.context.as_deref().unwrap_or_default().lines();
    let paths: Vec<&str> = paths.filter(|l| l.starts_with("- ")).collect();
    let mut room = TOLD;
    for (n, line) in paths.iter().enumerate() {
        if line.len() > room {
            text += &format!("\n- and {} more, on the card", paths.len() - n);
            break;
        }
        room -= line.len();
        text += &format!("\n{line}");
    }
    Some(text)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::event::{Actor, ActorKind, AnswerHeld, AskAnswered, AskWithdrawn, Envelope, Known};

    fn said_start(s: &State, host: &str, card: &Raised) -> Said {
        said(s, &About::Start, host, card)
    }

    fn tree(path: &str) -> Tree {
        Tree {
            path: path.into(),
            real: path.into(),
            repo: "/co".into(),
            made: DateTime::from_timestamp(1_000_000, 0).unwrap(),
            tip: "a".into(),
            script: None,
        }
    }

    /// The card "c" about two trees.
    fn raised() -> Raised {
        Raised {
            id: "c".into(),
            delete: delete(2),
        }
    }

    /// The card `id` of `host` about `trees` trees, on the board.
    pub(crate) fn raise(s: &mut State, about: &About, host: &str, id: &str, trees: &[Tree]) {
        let ask = Known::AskRaised(crate::leftovers::old::card(about, host, trees));
        write_event(s, id, ActorKind::Host, ask, None);
    }

    fn write_event(s: &mut State, id: &str, kind: ActorKind, body: Known, re: Option<&str>) {
        let by = match kind {
            ActorKind::Agent => "agent:h/s/lead",
            _ => "host:h",
        };
        let actor = Actor {
            kind,
            id: by.into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        if let Some(re) = re {
            e = e.re(re);
        }
        if !id.is_empty() {
            e.id = id.into();
        }
        s.apply(&e.into_event());
    }

    pub(crate) fn answer(s: &mut State, id: &str, answer: &str) {
        let said = AskAnswered {
            said: None,
            answer: answer.into(),
            approve: false,
            approves: None,
            msg: "m".into(),
            avoidable: None,
            rule: None,
            why: None,
        };
        write_event(s, "", ActorKind::Human, Known::AskAnswered(said), Some(id));
    }

    pub(crate) fn delete(trees: usize) -> String {
        options(trees)[1].clone()
    }

    #[test]
    fn the_table_lists_every_legal_move_and_no_other() {
        let (a, b) = (tree("/a"), tree("/b"));
        let both = vec![a.clone(), b.clone()];
        let card = raised;
        let none = Judged::default;
        let gone = || Judged {
            gone: vec!["/a".into()],
            stayed: vec![],
        };
        let asked = |sent| Card::Asked {
            card: card(),
            trees: both.clone(),
            sent,
        };
        let deleting = |left: &[Tree], judged| Card::Deleting {
            card: card(),
            left: left.to_vec(),
            judged,
        };
        let kept = |left: &[Tree], judged| Card::Kept {
            card: card(),
            left: left.to_vec(),
            judged,
        };
        let over = |judged| Card::Withdrawn {
            card: card(),
            judged,
        };
        let done = |judged| Card::Done {
            card: card(),
            judged,
        };
        let one = std::slice::from_ref(&b);
        let went = |p: &str| Move::Went(p.into());
        let held = Stayed {
            path: "/b".into(),
            why: "used".into(),
        };
        let stays = Move::Stays(held.clone());
        let mixed = Judged {
            gone: vec!["/a".into()],
            stayed: vec![held.clone()],
        };
        let first = Judged {
            gone: vec![],
            stayed: vec![held],
        };
        let legal = [
            (asked(false), Move::Sent, asked(true)),
            (asked(false), Move::Delete, deleting(&both, none())),
            (asked(true), Move::Delete, deleting(&both, none())),
            (asked(false), Move::Keep, kept(&both, none())),
            (asked(true), Move::Keep, kept(&both, none())),
            (asked(false), Move::Withdraw, over(none())),
            (asked(true), Move::Withdraw, over(none())),
            (deleting(&both, none()), Move::Keep, kept(&both, none())),
            (deleting(&both, none()), Move::Withdraw, over(none())),
            (deleting(&both, none()), went("/a"), deleting(one, gone())),
            (
                deleting(&both, none()),
                stays.clone(),
                deleting(std::slice::from_ref(&a), first),
            ),
            (deleting(one, gone()), Move::Keep, kept(one, gone())),
            (deleting(one, gone()), Move::Withdraw, over(gone())),
            (deleting(one, gone()), stays.clone(), done(mixed)),
            (kept(one, gone()), Move::Delete, deleting(one, gone())),
            (kept(one, gone()), Move::Withdraw, over(gone())),
        ];
        let states = [
            asked(false),
            asked(true),
            deleting(&both, none()),
            deleting(one, gone()),
            kept(one, gone()),
            over(gone()),
            done(gone()),
        ];
        let moves = [
            Move::Sent,
            Move::Delete,
            Move::Keep,
            Move::Withdraw,
            went("/a"),
            stays,
        ];
        let mut found = 0;
        for from in &states {
            for m in &moves {
                let want = legal
                    .iter()
                    .find(|(f, by, _)| f == from && by == m)
                    .map(|(.., to)| to.clone());
                found += usize::from(want.is_some());
                assert_eq!(next(from, m), want, "{from:?} {m:?}");
            }
        }
        assert_eq!(found, legal.len());
    }

    /// Only the option itself, by a person, on this card of this host, and once it can no longer
    /// be taken back.
    #[test]
    fn only_a_persons_delete_on_this_card_is_a_delete() {
        let trees = [tree("/a"), tree("/b")];
        let on = |host: &str, words: Option<&str>| {
            let mut s = State::default();
            raise(&mut s, &About::Start, host, "c", &trees);
            if let Some(words) = words {
                answer(&mut s, "c", words);
            }
            s
        };
        let delete = delete(2);
        assert_eq!(delete, "Delete — these 2 only");
        assert_eq!(said_start(&on("h", None), "h", &raised()), Said::Nothing);
        assert_eq!(
            said_start(&on("h", Some(&delete)), "h", &raised()),
            Said::Delete
        );
        for words in [
            &options(2)[0],
            "Delete",
            "delete",
            "Delete.",
            "Delete only shop-login",
            "Delete — ",
            "delete — these 2 only",
            "Delete — these 3 only",
            &format!("{delete} — but not the second"),
        ] {
            assert_eq!(
                said_start(&on("h", Some(words)), "h", &raised()),
                Said::Keep,
                "{words}"
            );
        }
        let s = on("h", Some(&delete));
        assert_eq!(
            said_start(
                &s,
                "h",
                &Raised {
                    id: "other".into(),
                    ..raised()
                }
            ),
            Said::NoCard
        );
        // The same path may stand on another host.
        assert_eq!(said_start(&s, "other", &raised()), Said::NoCard);

        // The board holds a press for some seconds, and an answer in force while it is changed.
        let held = |answer: &str, replaces: Option<&str>| {
            Known::AnswerHeld(AnswerHeld {
                answer: answer.into(),
                approve: false,
                replaces: replaces.map(Into::into),
                press: "p".into(),
                until: Utc::now(),
                avoidable: None,
            })
        };
        let mut s = on("h", None);
        let press = held(&delete, None);
        write_event(&mut s, "", ActorKind::Human, press, Some("c"));
        assert!(matches!(s.asks["c"], AskState::Pending(_)));
        assert_eq!(said_start(&s, "h", &raised()), Said::Nothing);
        let mut s = on("h", Some(&delete));
        let change = held(&options(2)[0], Some(&delete));
        write_event(&mut s, "", ActorKind::Human, change, Some("c"));
        assert!(matches!(s.asks["c"], AskState::Pending(_)));
        assert_eq!(said_start(&s, "h", &raised()), Said::Nothing);

        // An agent's word is none.
        let mut s = on("h", Some(&delete));
        let Some(AskState::Answered(a)) = s.asks.get_mut("c") else {
            panic!()
        };
        a.by = Some("agent:h/s/lead".into());
        assert_eq!(said_start(&s, "h", &raised()), Said::Nothing);

        let mut s = on("h", None);
        let back = Known::AskWithdrawn(AskWithdrawn {
            reason: "x".into(),
            answer: Some(delete.clone()),
            standing: None,
            quoted: None,
        });
        write_event(&mut s, "", ActorKind::Host, back, Some("c"));
        assert_eq!(said_start(&s, "h", &raised()), Said::Withdrawn);
    }

    /// A computer that was off for days still finds the answer.
    #[test]
    fn the_answer_waits_for_a_host_that_was_off_for_days() {
        let mut s = State::default();
        raise(&mut s, &About::Start, "h", "c", &[tree("/a"), tree("/b")]);
        answer(&mut s, "c", &delete(2));
        let mut after = |days| {
            let actor = Actor {
                kind: ActorKind::Host,
                id: "host:h".into(),
            };
            let trees = [tree("/z")];
            let other = Known::AskRaised(crate::leftovers::old::card(&About::Start, "z", &trees));
            let mut e = Envelope::new(actor, "p", other);
            e.ts = Utc::now() + chrono::Duration::days(days);
            s.apply(&e.into_event());
            said_start(&s, "h", &raised())
        };
        assert_eq!(after(29), Said::Delete);
        assert_eq!(after(31), Said::NoCard);
    }

    #[test]
    fn a_file_nobody_can_read_is_not_no_file_and_no_yes() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(About::Start.read(d.path()), Ok(None));
        let card = Card::Deleting {
            card: raised(),
            left: vec![tree("/a")],
            judged: Judged::default(),
        };
        About::Start.write(d.path(), &card).unwrap();
        assert_eq!(About::Start.read(d.path()), Ok(Some(card)));
        let names: Vec<_> = std::fs::read_dir(d.path()).unwrap().collect();
        assert_eq!(names.len(), 1, "nothing is left beside it");
        for broken in ["", "{", r#"{"state":"of a later version"}"#] {
            std::fs::write(file(d.path()), broken).unwrap();
            assert!(
                About::Start.read(d.path()).unwrap_err().contains(FILE),
                "{broken}"
            );
        }
        std::fs::remove_file(file(d.path())).unwrap();
        std::fs::create_dir(file(d.path())).unwrap();
        assert!(About::Start.read(d.path()).is_err());
    }

    /// A program that words the option otherwise still knows the "Delete" of the card it finds.
    #[test]
    fn the_answer_is_compared_with_the_option_as_the_card_was_sent() {
        let mut s = State::default();
        raise(&mut s, &About::Start, "h", "c", &[tree("/a"), tree("/b")]);
        answer(&mut s, "c", "Remove both");
        assert_eq!(said_start(&s, "h", &raised()), Said::Keep);
        let older = Raised {
            delete: "Remove both".into(),
            ..raised()
        };
        assert_eq!(said_start(&s, "h", &older), Said::Delete);
    }

    #[test]
    fn the_coordinator_is_told_what_an_answer_did_and_what_is_left() {
        let mut s = State::default();
        raise(
            &mut s,
            &About::Start,
            "h",
            "c",
            &[tree("/w/a"), tree("/w/b")],
        );
        let ask = s.asks["c"].ask();
        let delete = delete(2);
        assert!(
            order(ask, None, &delete)
                .unwrap()
                .contains("The host removes")
        );
        let kept = order(ask, None, &options(2)[0]).unwrap();
        assert_eq!(kept, "NOTHING WAS DELETED. Nobody does anything.");
        for words in ["Delete", "delete only the first"] {
            let text = order(ask, None, words).unwrap();
            for want in [
                "NOTHING WAS DELETED.",
                "Tell the operator so now",
                "- a: /w/a\n- b: /w/b",
                "Change",
                "git worktree remove <path>",
                &delete,
            ] {
                assert!(text.contains(want), "{want}: {text}");
            }
        }
        // Delete, Keep, own words: some may have gone, whatever the answer just before was.
        let keep = &*options(2)[0];
        for (prior, words) in [(&*delete, keep), (keep, "stop"), ("stop", keep)] {
            let text = order(ask, Some(prior), words).unwrap();
            assert!(
                text.starts_with("This answer deletes nothing: ") && !text.contains("NOTHING"),
                "{text}"
            );
            assert!(text.contains("what an earlier Delete removed is gone"));
        }
        let again = order(ask, Some(&options(2)[0]), &delete).unwrap();
        assert!(again.contains("those still to be looked at"), "{again}");
        let other = Ask {
            cause: Some("ownerless@h".into()),
            ..ask.clone()
        };
        assert_eq!(order(&other, None, &options(2)[0]), None);
        let long: Vec<Tree> = (0..400)
            .map(|n| tree(&format!("/w/{n}/{}", "x".repeat(60))))
            .collect();
        raise(&mut s, &About::Start, "h", "long", &long);
        let text = order(s.asks["long"].ask(), None, "Delete").unwrap();
        assert!(text.len() < TOLD + 2048 && text.contains("more, on the card"));
    }
}
