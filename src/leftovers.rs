//! Worktrees nobody owns (#1830): the host asks the likely maker once, then that agent's lead,
//! and keeps one card per host for the trees neither answered for. It deletes nothing: a claim
//! marks the tree, a lead removes what nothing needs, and the operator's answer on the card goes
//! to the root coordinator.

mod card;
pub(crate) mod old;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration as Wait, Instant, SystemTime};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::event::{ActorKind, AskRaised, AskWithdrawn, GiveupResult, Known, MsgSent};
use crate::host::Host;
use crate::lockowner::Owner;
use crate::mux::Mux;
use crate::retire::reviewed::{Look, Wanted};
use crate::state::{AskState, Giveup, State, Worktree};
use crate::worktree::{Others, asks_other_fleets, up_in_any_fleet};

/// How long the one asked has before the next is.
const ANSWER_IN: Duration = Duration::minutes(30);
/// The least time between two cards nobody answered: a tree that joins waits for it, and a card
/// somebody else withdrew does not come straight back.
const CARD_EVERY: Duration = Duration::hours(1);
/// How long a tree the operator gave up may still stand before it is on a card again, and how
/// long that lets one from before the fleet go.
const GIVEN_UP_FOR: Duration = Duration::days(1);
/// A tree younger than this may still get its mark from the hook that saw it made.
const SETTLE: Wait = Wait::from_secs(15 * 60);
/// The most trees one card lists; the rest come on the next.
const LISTED: usize = 12;
/// The pass walks the disk, so it does not run at each turn of the host's loop.
const PASS_EVERY: Wait = Wait::from_secs(60);

/// Where one ownerless tree stands. No entry: nobody was asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    Maker {
        to: String,
        at: DateTime<Utc>,
    },
    Lead {
        to: String,
        at: DateTime<Utc>,
    },
    /// On the card. `asked`: a maker or a lead was asked about it first.
    Card {
        #[serde(default)]
        asked: bool,
    },
    GivenUp {
        at: DateTime<Utc>,
    },
    Kept,
}

/// The transition table. A tree that gets an owner, or goes, loses its entry instead.
fn may(from: Option<&Stage>, to: &Stage) -> bool {
    use Stage::*;
    matches!(
        (from, to),
        (None, Maker { .. } | Lead { .. } | Card { asked: false })
            | (Some(Maker { .. }), Lead { .. } | Card { asked: true })
            | (Some(Lead { .. }), Card { asked: true })
            | (Some(Card { asked: false }), Maker { .. } | Lead { .. })
            // An answer wins over an asking begun since the card that lists the tree.
            | (Some(Maker { .. } | Lead { .. } | Card { .. }), Kept | GivenUp { .. })
            | (Some(GivenUp { .. }), Card { asked: true })
    )
}

/// What the host remembers between passes.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    trees: BTreeMap<String, Stage>,
    /// When the last card was raised.
    #[serde(default)]
    raised: Option<DateTime<Utc>>,
    /// The answered card already applied.
    #[serde(default)]
    applied: Option<String>,
}

impl Ledger {
    fn put(&mut self, path: &str, to: Stage) -> bool {
        let ok = may(self.trees.get(path), &to);
        if ok {
            self.trees.insert(path.to_string(), to);
        }
        ok
    }
}

/// One ownerless tree as a pass sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub path: String,
    /// The likely maker, while it is up.
    pub maker: Option<String>,
    /// Who answers for the likely maker's task: asked when the maker does not.
    pub lead: Option<String>,
    /// Somebody is using it: it goes on no card.
    pub busy: bool,
    /// It is from before the fleet and has a card of its own (`old`). It keeps its place here, so
    /// an answer to a card that still lists it counts.
    pub old: bool,
    /// A person or a running program locked it: nobody is asked while that lock is on (#2965).
    pub locked: bool,
    /// Settled: nobody is asked, and it leaves the card. Landed: it leaves the card too, but its
    /// maker and lead are asked. Running: nothing is asked anew.
    pub look: Look,
}

/// The host's latest card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    pub question: String,
    /// The operator is answering it now.
    pub pending: bool,
    pub open: bool,
    pub answer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Ask {
        to: String,
        path: String,
        lead: bool,
    },
    /// Raise one card listing these.
    Raise(Vec<String>),
    Withdraw(String),
}

/// Puts the answer of `card` on its trees, once. True when the answer named one.
fn apply_answer(ledger: &mut Ledger, card: Option<&Card>, now: DateTime<Utc>) -> bool {
    let Some(c) = card else { return false };
    let Some(answer) = &c.answer else {
        return false;
    };
    if ledger.applied.as_ref() == Some(&c.id) {
        return false;
    }
    let said = verdicts(answer, &listed(&c.question));
    // One that names no tree: the card comes back, not at once.
    if said.is_empty() {
        ledger.raised = Some(now);
    }
    let named = !said.is_empty();
    for (path, keep) in said {
        let to = match keep {
            true => Stage::Kept,
            false => Stage::GivenUp { at: now },
        };
        ledger.put(&path, to);
    }
    ledger.applied = Some(c.id.clone());
    named
}

/// What a pass does, and the ledger after it.
pub fn plan(
    trees: &[Tree],
    mut ledger: Ledger,
    card: Option<&Card>,
    now: DateTime<Utc>,
) -> (Vec<Step>, Ledger) {
    let mut steps = Vec::new();
    // `Kept` stays: an agent may work in a kept tree for a while, and it is not asked again.
    ledger
        .trees
        .retain(|p, s| *s == Stage::Kept || trees.iter().any(|t| t.path == *p));
    let answered = apply_answer(&mut ledger, card, now);
    let asked = |t: &&Tree| matches!(t.look, Look::Unsettled | Look::Landed) && !t.locked;
    for t in trees.iter().filter(asked) {
        let due = |at: &DateTime<Utc>| now - *at >= ANSWER_IN;
        let lead = || {
            t.lead.clone().map(|to| {
                (
                    Stage::Lead {
                        to: to.clone(),
                        at: now,
                    },
                    Some((to, true)),
                )
            })
        };
        let carded = (Stage::Card { asked: true }, None);
        let first = || match &t.maker {
            Some(m) => Some((
                Stage::Maker {
                    to: m.clone(),
                    at: now,
                },
                Some((m.clone(), false)),
            )),
            None => lead(),
        };
        let next = match ledger.trees.get(&t.path) {
            None => Some(first().unwrap_or((Stage::Card { asked: false }, None))),
            // Nobody was there to ask: somebody may be now.
            Some(Stage::Card { asked: false }) => first(),
            Some(Stage::Maker { to, at }) if due(at) || t.maker.as_ref() != Some(to) => {
                let other = t.lead.as_ref() != Some(to);
                Some(other.then(lead).flatten().unwrap_or(carded))
            }
            Some(Stage::Lead { at, .. }) if due(at) => Some(carded),
            Some(Stage::GivenUp { at }) if !t.old && now - *at >= GIVEN_UP_FOR => Some(carded),
            _ => None,
        };
        let Some((stage, ask)) = next else {
            continue;
        };
        // It waits where it is (#3100): once a file differs, the step to the card is due.
        if t.look == Look::Landed && matches!(stage, Stage::Card { .. }) {
            continue;
        }
        if ledger.put(&t.path, stage)
            && let Some((to, lead)) = ask
        {
            steps.push(Step::Ask {
                to,
                path: t.path.clone(),
                lead,
            });
        }
    }
    let open = card.filter(|c| c.open);
    let on_card = open.map(|c| listed(&c.question)).unwrap_or_default();
    let lists = |t: &Tree| match t.look {
        Look::Settled | Look::Landed => false,
        Look::Unsettled => true,
        Look::Running => on_card.contains(&t.path),
    };
    let wanted: Vec<String> = ledger
        .trees
        .iter()
        .filter(|(p, s)| {
            matches!(s, Stage::Card { .. })
                && trees
                    .iter()
                    .any(|t| t.path == **p && !t.busy && !t.old && !t.locked && lists(t))
        })
        .map(|(p, _)| p.clone())
        .take(LISTED)
        .collect();
    if card.is_some_and(|c| c.pending) {
        return (steps, ledger);
    }
    // A tree locked since leaves with the next card that is due anyway: a new card rings, and
    // what the person said "keep" to is no news to them.
    let locked = |p: &String| trees.iter().any(|t| t.path == *p && t.locked);
    let same = open.is_some()
        && wanted.iter().all(|p| on_card.contains(p))
        && on_card.iter().all(|p| wanted.contains(p) || locked(p));
    let soon = !answered && ledger.raised.is_some_and(|at| now - at < CARD_EVERY);
    if wanted.is_empty() {
        steps.extend(open.map(|c| Step::Withdraw(c.id.clone())));
    } else if !same && !soon {
        steps.extend(open.map(|c| Step::Withdraw(c.id.clone())));
        steps.push(Step::Raise(wanted));
        ledger.raised = Some(now);
    }
    (steps, ledger)
}

/// Whether `caller` may carry out a give-up of the tree at `path`, on the host's own record of
/// what it asked (#1830): anyone once the operator gave it up; else the one asked about it, or
/// the root coordinator. `None`: a person at a shell.
fn gives_up(
    stage: Option<&Stage>,
    caller: Option<&str>,
    root: Option<&str>,
) -> Result<(), &'static str> {
    let is_root = caller.is_some() && caller == root;
    match stage {
        Some(Stage::GivenUp { .. }) => Ok(()),
        Some(Stage::Kept) => Err("the operator kept it"),
        Some(Stage::Maker { to, .. } | Stage::Lead { to, .. })
            if is_root || caller == Some(to.as_str()) =>
        {
            Ok(())
        }
        Some(Stage::Card { .. }) if is_root => Ok(()),
        Some(Stage::Card { .. }) => Err(
            "it is on the operator's card with no answer: until then only the root coordinator \
             gives it up",
        ),
        Some(_) => Err("only the one asked about it, or the root coordinator, gives it up"),
        None => Err("the host asked nobody about it"),
    }
}

/// The checks of a give-up on the host's record: the tree still has no owner and the caller may
/// give it up. `data_dir` holds the record. `Ok(true)`: the operator gave it up; without that no
/// agent takes a tree from before the fleet.
fn may_on_record(
    s: &State,
    host: &str,
    data_dir: &Path,
    path: &str,
    caller: Option<&str>,
) -> Result<bool, String> {
    let tree = crate::scan::real(path);
    let file = data_dir.join(LEDGER);
    let mut ledger: Ledger = std::fs::read_to_string(&file)
        .map_err(|e| e.to_string())
        .and_then(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let known = |p: &String| crate::scan::real(p) == tree;
    // An answer on the card counts from the moment it is given, not from the next pass.
    apply_answer(&mut ledger, card_of(s, host).as_ref(), Utc::now());
    let stage = ledger.trees.iter().find(|(p, _)| known(p)).map(|(_, s)| s);
    gives_up(stage, caller, s.coordinator()).map_err(|why| {
        let who = caller.unwrap_or("no agent's pane, and --as is not read");
        format!("{tree}: {why} (run from: {who})")
    })?;
    if !crate::doctor::ownerless(s, host)
        .iter()
        .any(|(_, w)| known(&w.state.path))
    {
        return Err(format!("{tree} has an owner now, or is not in the scan"));
    }
    // On a tree from before the fleet, which no card lists again, the give up stands for a day.
    let persons_yes =
        matches!(stage, Some(Stage::GivenUp { at }) if Utc::now() - *at < GIVEN_UP_FOR);
    match crate::retire::needs_yes(s, host, &tree) {
        Some(why) if !persons_yes => Err(why),
        _ => Ok(persons_yes),
    }
}

/// The checks of `retire --worktree <path> --give-up` that are not the retire's own: those of
/// the record, and nothing in the tree unsaved or unpushed.
#[cfg(test)]
pub fn may_give_up(
    s: &State,
    host: &str,
    data_dir: &Path,
    path: &str,
    caller: Option<&str>,
) -> Result<(), String> {
    may_on_record(s, host, data_dir, path, caller)?;
    clean_and_pushed(s, Path::new(&crate::scan::real(path)))
}

/// How long one pass waits, for all its trees together, to hear which of them are settled and
/// what a give-up would refuse.
const HINT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// What a give-up of `tree` would refuse now; `None` too once `until` is past.
async fn refusal_by(s: &State, tree: &str, until: tokio::time::Instant) -> Option<String> {
    if tokio::time::Instant::now() >= until {
        return None;
    }
    tokio::time::timeout_at(until, proven_aside(s, tree))
        .await
        .ok()?
        .err()
}

/// How old a `giveup.requested` may be and still be carried out: one that waited for its host
/// longer is asked again by whoever still means it.
const GIVEUP_WAIT: Duration = Duration::minutes(10);

/// `retire --worktree <path> --give-up` on this host: `may_give_up`, the idle shells' panes, then
/// the retire. Whether the tree went, and what to print.
pub async fn give_up(
    s: &State,
    host: &str,
    data_dir: &Path,
    machine: Option<PathBuf>,
    mux: Option<&Mux>,
    path: &str,
    caller: Option<&str>,
) -> (bool, String) {
    let tree = crate::scan::real(path);
    // No pane is closed for a tree that stays.
    let may = match may_on_record(s, host, data_dir, &tree, caller) {
        Ok(yes) => match stopping_lock(&tree) {
            Some(lock) => Err(format!("{tree} is {}", lock.said())),
            None => proven_aside(s, &tree).await.map(|_| yes),
        },
        Err(why) => Err(why),
    };
    let persons_yes = matches!(may, Ok(true));
    let cleared = match may {
        Ok(_) => crate::retire::close_idle_shells(mux, &tree).await,
        Err(why) => Err(why),
    };
    let removable = match cleared {
        Ok(left) => still_removable(s, &tree, &left)
            .await
            .map(|proof| (left, proof)),
        Err(why) => Err(why),
    };
    let (left, proof) = match removable {
        Ok(removable) => removable,
        Err(why) => return (false, format!("{why}; nothing removed")),
    };
    // Cleared by the retire, past its refusals and under its locks.
    let did = std::sync::Mutex::new(None);
    let clear = || {
        let (wrote, done) = match crate::sweep::deletions::clear(Path::new(&tree), &proof) {
            Ok(wrote) => (wrote, Ok(())),
            Err(stopped) => (stopped.did, Err(stopped.why)),
        };
        *did.lock().unwrap_or_else(|e| e.into_inner()) = wrote;
        done
    };
    let args = crate::retire::PathArgs {
        state: s,
        wt: &tree,
        host,
        decide: None,
        machine,
        data_dir,
        rule: false,
        given_up: Some(&left),
        persons_yes,
        prs: &crate::retire::gh_prs,
    };
    let done = crate::retire::run_path_after(&args, Some(&clear)).await;
    let mut text = done.text;
    // Said whether the tree went or not.
    if let Some(wrote) = did.lock().unwrap_or_else(|e| e.into_inner()).take() {
        text = format!("{text}\n{wrote}");
    }
    if done.ok {
        let line = format!("removed {tree}; last commit {}", proof.tip);
        eprintln!("agent-fleet: give-up: {line}");
        text = format!("{text}\n{line}");
    }
    for pid in left.iter().filter(|_| done.ok) {
        text += &format!("\nleft running: an idle shell outside every herdr pane (pid {pid})");
    }
    (done.ok, text)
}

/// The answer to one `giveup.requested` of this host.
async fn answer_giveup(
    s: &State,
    g: &Giveup,
    data_dir: &Path,
    machine: Option<PathBuf>,
    mux: Option<&Mux>,
    now: DateTime<Utc>,
) -> (bool, String) {
    let path = g.request.path.as_str();
    if now - g.since > GIVEUP_WAIT {
        return (
            false,
            format!("{path}: asked too long ago; nothing removed"),
        );
    }
    if g.card.is_some() {
        return (false, format!("{path}: a card is not carried out here"));
    }
    // A host that restarted between the removal and its answer.
    if !Path::new(path).exists() {
        return (true, format!("{path} is gone"));
    }
    // A person at a shell writes as their host: only the operator's give up lets them.
    let caller = (g.by_kind == ActorKind::Agent).then_some(g.by.as_str());
    give_up(s, &g.request.host, data_dir, machine, mux, path, caller).await
}

/// How long a refusal is held back before it is answered. A machine runs one host agent per
/// herdr session, all under one host name, and only the one that lists the pane of a tree's
/// shell can close it: the others refuse, and theirs must not be the answer.
const HOLD_REFUSAL: Duration = Duration::minutes(3);

/// What this host agent took up: the refusal it is holding back, or `None` once it answered.
pub type Taken = BTreeMap<String, Option<(DateTime<Utc>, String)>>;

/// The `giveup.requested` this host agent has something to do for: naming its host, unanswered,
/// and either new to it or with a refusal it held long enough. Forgets the answered ones.
fn due_giveups(
    s: &State,
    host: &str,
    taken: &mut Taken,
    now: DateTime<Utc>,
) -> Vec<(String, Giveup, Option<String>)> {
    taken.retain(|id, _| s.giveups.get(id).is_some_and(|g| g.result.is_none()));
    s.giveups
        .iter()
        .filter(|(_, g)| g.request.host == host && g.result.is_none())
        .filter_map(|(id, g)| {
            let held = match taken.get(id) {
                None => None,
                Some(Some((at, why))) if now - *at >= HOLD_REFUSAL => Some(why.clone()),
                Some(_) => return None,
            };
            Some((id.clone(), g.clone(), held))
        })
        .collect()
}

/// A held refusal, once due: another host agent may have removed the tree meanwhile.
fn after_hold(path: &str, why: String) -> (bool, String) {
    if Path::new(path).exists() {
        (false, why)
    } else {
        (true, format!("{path} is gone"))
    }
}

/// Where this host looks for the folder a card names.
fn places_of(host: &Host) -> card::Places {
    let checkouts = host
        .cfg
        .checkouts_now()
        .map(|c| c.values().cloned().collect())
        .map_err(|e| format!("connected repos: {e:#}"));
    card::Places {
        base: crate::tmpdir::base(),
        pads: crate::transcripts::scratch_root(),
        configs: crate::transcripts::config_dirs_here(checkouts, host.cfg.config_dir.as_deref()),
        probe: crate::sweep::real_probe,
    }
}

/// The host's side of `giveup.requested`. One host agent of the machine works at a time.
pub async fn serve_giveups(host: &Host, taken: &mut Taken) {
    let Ok(view) = host.view() else { return };
    for (id, g, held) in due_giveups(&view.state, &host.cfg.host, taken, Utc::now()) {
        let lock = std::env::temp_dir().join("agent-fleet-giveup.lock");
        let Ok(_one) =
            crate::lock::lock_file(&lock, Wait::ZERO, "another host agent's give-up").await
        else {
            return;
        };
        let Some(_busy) = host.busy_guard(format!("give-up of {}", g.request.path)) else {
            return;
        };
        // Read again under the lock: the one before this may have answered it.
        let Ok(view) = host.view() else { return };
        if view
            .state
            .giveups
            .get(&id)
            .is_none_or(|g| g.result.is_some())
        {
            continue;
        }
        let (ok, text) = match held {
            // A card's refusal stands: a folder that is not there proves nothing of it.
            Some(why) if g.card.is_some() => (false, why),
            Some(why) => after_hold(&g.request.path, why),
            None => {
                let got = match g.card.as_deref() {
                    Some(card) if Utc::now() - g.since <= GIVEUP_WAIT => {
                        let places = places_of(host);
                        let now = || {
                            let view = host.view();
                            view.map(|v| v.state.clone())
                                .map_err(|e| format!("the fleet state cannot be read: {e:#}"))
                        };
                        card::give_up(&now, &host.cfg.host, &places, &g, card).await
                    }
                    _ => {
                        answer_giveup(
                            &view.state,
                            &g,
                            &host.cfg.data_dir,
                            host.cfg.config_dir.clone(),
                            Some(&host.cfg.mux),
                            Utc::now(),
                        )
                        .await
                    }
                };
                if !got.0 {
                    taken.insert(id, Some((Utc::now(), got.1)));
                    continue;
                }
                got
            }
        };
        taken.insert(id.clone(), None);
        let result = Known::GiveupResult(GiveupResult { ok, text });
        host.publish(host.presence(result).re(&id)).await;
    }
}

/// Nothing is lost with the tree (`sweep::deletions`).
#[cfg(test)]
fn clean_and_pushed(s: &State, tree: &Path) -> Result<(), String> {
    proven(tree, &reviewed_by_name(s, &tree.to_string_lossy())).map(drop)
}

/// The proof that nothing is lost with `tree`: what the default branch of `origin` or a merged PR
/// head holds is not (#2441). It asks git, and GitHub: never on the runtime's thread.
/// `reviewed`: the pull requests on record whose repository may hold its HEAD (#2882).
fn proven(
    tree: &Path,
    reviewed: &crate::retire::reviewed::Prs,
) -> Result<crate::sweep::deletions::Proof, String> {
    let mut landed: Vec<String> = crate::sweep::deletions::default_branch(tree)
        .into_iter()
        .collect();
    let unread = match crate::retire::merged_pr_heads(tree) {
        Ok(heads) => {
            landed.extend(heads);
            None
        }
        Err(e) => Some(e),
    };
    let saved = |sha: &str| {
        let of = crate::fleet_config::slug_of(tree).unwrap_or_default();
        crate::retire::reviewed::on_forge(tree, &of, reviewed, sha)
    };
    let now = SystemTime::now();
    crate::sweep::deletions::prove_saved(tree, now, &landed, &saved).map_err(|why| match &unread {
        None => why,
        Some(e) => format!(
            "{why} (the merged PRs could not be read: {e}, so only the default branch counted)"
        ),
    })
}

/// The pull requests on record for the tree at `path`: those of the agent its mark or its name
/// points at, and those reviewed at its HEAD.
fn reviewed_by_name(s: &State, path: &str) -> crate::retire::reviewed::Prs {
    let head = crate::worktree::git(Path::new(path), &["rev-parse", "HEAD"]);
    let who = crate::scan::marked_agent(path).or_else(|| maker_of(s, path));
    s.reviewed_prs(who.as_deref(), head.unwrap_or_default().trim())
}

/// Which of these trees, each with the HEAD on record, nobody needs to be asked about (#2882):
/// the HEAD is saved in the repository of a pull request that was reviewed, and nothing else in
/// the tree is unique. The cleanup takes it by its own rules. For a question only: a removal
/// proves it again. The caller's loop waits, for all of them together, until `until`.
/// With `landed` also which hold only what the default branch has (#3100), as git here knows it:
/// GitHub is asked nothing for that. A lock that stops the cleanup leaves the tree on the card, or
/// nobody would hear of it.
/// One that goes only on a person's yes is never settled: the cleanup leaves it (#2968).
pub(crate) async fn settles(
    s: &State,
    host: &str,
    trees: &[(&str, &str)],
    until: tokio::time::Instant,
    landed: bool,
) -> Vec<Look> {
    let bases = match landed {
        true => default_branches(s, host, trees).await,
        false => BTreeMap::new(),
    };
    let mut wanted = Vec::new();
    let mut asked = Vec::new();
    for &(path, head) in trees {
        let who = crate::scan::marked_agent(path).or_else(|| maker_of(s, path));
        let reviewed = s.reviewed_prs(who.as_deref(), head);
        let base = bases
            .get(path)
            .cloned()
            .filter(|_| stopping_lock(path).is_none());
        let look = (!reviewed.is_empty() || base.is_some())
            && crate::retire::old_here(s, host, path).is_none();
        asked.push(look);
        if !look {
            continue;
        }
        let at = PathBuf::from(path);
        wanted.push(Wanted {
            path: path.to_string(),
            head: head.to_string(),
            base: base.clone(),
            look: Box::new(move || {
                let settled =
                    !reviewed.is_empty() && proven(&at, &reviewed).is_ok_and(|p| p.clean());
                let on_default = || {
                    let now = SystemTime::now();
                    base.is_some()
                        && crate::sweep::deletions::prove_default(&at, now, &|_| Some(false))
                            .is_ok()
                };
                let look = match settled {
                    true => Look::Settled,
                    false if on_default() => Look::Landed,
                    false => return Look::Unsettled,
                };
                match crate::retire::repos_pushed_in_pass(&at) {
                    Ok(()) => look,
                    Err(_) => Look::Unsettled,
                }
            }),
        });
    }
    let mut looks = crate::retire::reviewed::looks(wanted, until)
        .await
        .into_iter();
    let of = |asked| match asked {
        true => looks.next().unwrap_or(Look::Running),
        false => Look::Unsettled,
    };
    asked.into_iter().map(of).collect()
}

/// The default branch of each of `trees` whose repository has one, by the tree's path. One look
/// a repository.
async fn default_branches(
    s: &State,
    host: &str,
    trees: &[(&str, &str)],
) -> BTreeMap<String, String> {
    let repo = |path: &str| {
        let w = s.worktrees.get(&crate::state::worktree_key(host, path))?;
        Some((path.to_string(), w.state.repo.clone()))
    };
    let of: Vec<(String, String)> = trees.iter().filter_map(|(p, _)| repo(p)).collect();
    let look = move || {
        let mut known: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut out = BTreeMap::new();
        for (path, repo) in of {
            let base = known.entry(repo).or_insert_with_key(|repo| {
                crate::sweep::deletions::default_branch(Path::new(repo))
            });
            out.extend(base.clone().map(|base| (path, base)));
        }
        out
    };
    tokio::task::spawn_blocking(look).await.unwrap_or_default()
}

/// The end of a pass's wait that begins now.
pub(crate) fn pass_limit() -> tokio::time::Instant {
    tokio::time::Instant::now() + HINT_WAIT
}

/// [`proven`] off the runtime.
async fn proven_aside(s: &State, tree: &str) -> Result<crate::sweep::deletions::Proof, String> {
    let (at, reviewed) = (PathBuf::from(tree), reviewed_by_name(s, tree));
    tokio::task::spawn_blocking(move || proven(&at, &reviewed))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

/// The proof again, past the idle shells' panes. A tree that is not clean may have nothing in
/// it but the shells left running.
async fn still_removable(
    s: &State,
    tree: &str,
    left: &[u32],
) -> Result<crate::sweep::deletions::Proof, String> {
    let proof = proven_aside(s, tree).await?;
    if !proof.clean() {
        let probe = crate::sweep::real_probe(Path::new(tree)).await?;
        if probe.holders.iter().any(|pid| !left.contains(pid)) {
            return Err(format!("{tree} has a process in it"));
        }
    }
    Ok(proof)
}

/// The trees a card's question lists, in its order: its lines `<n>. <path> | …`.
fn listed(question: &str) -> Vec<String> {
    question
        .lines()
        .filter_map(|line| {
            let (n, rest) = line.split_once(". ")?;
            n.parse::<usize>().ok()?;
            Some(rest.split_once(" | ")?.0.to_string())
        })
        .collect()
}

/// What an answer says of each tree it names: `keep 1, 3; give up 2`, or `keep all`. `true` is
/// keep. A part between `;` or lines holds clauses, each begun by a verb. A word this cannot
/// read (`all except 3`, `not`) makes its whole part say nothing, and so does the whole answer
/// for a tree it says both of: a tree wrongly kept is never listed again.
fn verdicts(answer: &str, listed: &[String]) -> Vec<(String, bool)> {
    let mut said: BTreeMap<&String, Option<bool>> = BTreeMap::new();
    for part in answer.to_lowercase().split([';', '\n']) {
        let mut words = part
            .split([',', ' ', '\t'])
            .map(|w| w.trim_end_matches('.'))
            .filter(|w| !w.is_empty() && *w != "and");
        let mut verb = None;
        let mut here = Vec::new();
        let read = loop {
            let Some(word) = words.next() else {
                break true;
            };
            match word {
                "keep" => verb = Some(true),
                "give" if words.next() == Some("up") => verb = Some(false),
                _ => {
                    let Some(keep) = verb else {
                        break false;
                    };
                    if word == "all" {
                        here.extend(listed.iter().map(|p| (p, keep)));
                    } else if let Some(p) = word
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| listed.get(n.checked_sub(1)?))
                    {
                        here.push((p, keep));
                    } else {
                        break false;
                    }
                }
            }
        };
        if !read {
            continue;
        }
        for (path, keep) in here {
            said.entry(path)
                .and_modify(|v| *v = v.filter(|v| *v == keep))
                .or_insert(Some(keep));
        }
    }
    said.into_iter()
        .filter_map(|(p, v)| Some((p.clone(), v?)))
        .collect()
}

fn cause(host: &str) -> String {
    format!("ownerless@{host}")
}

/// The latest card of `host` the state still holds.
fn card_of(s: &State, host: &str) -> Option<Card> {
    let cause = cause(host);
    s.asks
        .iter()
        .filter(|(_, a)| a.ask().cause.as_ref() == Some(&cause))
        .max_by_key(|(_, a)| a.ask().since)
        .map(|(id, a)| Card {
            id: id.clone(),
            question: a.ask().question.clone(),
            pending: matches!(a, AskState::Pending(_)),
            open: matches!(a, AskState::Open(_) | AskState::Passed(_)),
            answer: match a {
                AskState::Answered(x) => Some(x.answer.clone()),
                _ => None,
            },
        })
}

/// Who the name of the tree's directory points at, under the name it has now. A name that is
/// one agent's own wins over one it only extends (`o-x-lead` is not `o-x`'s).
fn maker_of(s: &State, path: &str) -> Option<String> {
    let dir = Path::new(path).file_name()?.to_str()?;
    let mut id = crate::cache::id_named(s, dir).or_else(|| crate::cache::tree_owner(s, dir))?;
    let mut seen = vec![id.clone()];
    while let Some(next) = s.renamed.get(&id) {
        if seen.contains(next) {
            break;
        }
        id = next.clone();
        seen.push(id.clone());
    }
    Some(id)
}

/// The likely maker of the tree at `path` on `host` in the checkout `repo` while it is up, and who to ask
/// next: the maker's own lead, else the repository's domain lead, else whoever its tells
/// escalate to. Nobody for one from before the fleet: only the person is asked, on a card of its own.
fn who(
    s: &State,
    host: &str,
    path: &str,
    repo: &str,
    now: DateTime<Utc>,
) -> (Option<String>, Option<String>) {
    if crate::retire::old_here(s, host, path).is_some() {
        return (None, None);
    }
    let maker = maker_of(s, path);
    let root = s.coordinator();
    let own = maker
        .as_deref()
        .and_then(|m| s.roles.get(m)?.lead.as_deref())
        .filter(|l| s.agents.contains_key(l) && root != Some(*l))
        .map(str::to_string);
    let lead = own
        .or_else(|| {
            let name = Path::new(repo).file_name()?.to_str()?;
            s.repo_lead(name, now)
        })
        .or_else(|| {
            let m = maker.as_deref()?;
            crate::doctor::escalate(s, m).map(str::to_string)
        });
    (maker.filter(|m| s.agents.contains_key(m)), lead)
}

fn ask_text(path: &str, host: &str, lead: bool) -> String {
    match lead {
        false => format!(
            "the worktree {path} on host {host} has no owner, and its name says you made it. If you did, run \
             `agent-fleet worktree claim {path}`."
        ),
        true => format!(
            "the worktree {path} on host {host} has no owner, and the agent its name points to did not take it. \
             Look inside: if nothing in it is needed, run `agent-fleet retire --worktree {path} \
             --give-up` there, or with `--host {host}` from another machine. It takes no unsaved or unpushed work (a change the default branch or a merged \
             PR already holds is neither), and a refusal names the files; the operator gets a card for what stays."
        ),
    }
}

/// What a walk for the card finds of one tree.
#[derive(Debug, Default, Clone)]
struct Walked {
    bytes: u64,
    /// All of it was read.
    exact: bool,
    /// The files that are not on the default branch, when they alone keep it from going (#3100).
    differs: Option<String>,
}

/// The card: what to answer, then one line a tree with its size, age, likely maker and contents.
fn question(s: &State, host: &str, paths: &[String], walked: &[Walked]) -> String {
    let mut out = format!(
        "Worktrees on {host} that no agent claimed. Keep or give up each: a tree given up is \
         removed with `agent-fleet retire --worktree <path> --give-up` (from another machine add \
         `--host {host}`), and its branch stays. Answer one, or several like \
         `keep 1, 3; give up 2`."
    );
    for (i, path) in paths.iter().enumerate() {
        let Walked {
            bytes,
            exact,
            differs,
        } = walked.get(i).cloned().unwrap_or_default();
        let at_least = if exact { "" } else { "at least " };
        let age = crate::sweep::made_at(path)
            .and_then(|m| m.elapsed().ok())
            .map_or_else(
                || "age unknown".to_string(),
                |a| format!("{} days old", a.as_secs() / 86400),
            );
        let maker = maker_of(s, path)
            .map_or_else(|| "maker unknown".to_string(), |m| format!("maybe {m}'s"));
        let inside = crate::doctor::holds(s, host, path);
        let lock = stopping_lock(path).map_or_else(String::new, |o| format!("; {}", o.said()));
        let differs = differs.map_or_else(String::new, |files| {
            format!("; not on the default branch: {files}")
        });
        out += &format!(
            "\n{}. {path} | {at_least}{} MB, {age}, {maker}; {inside}{differs}{lock}",
            i + 1,
            bytes >> 20
        );
    }
    out
}

/// Each tree's size and what in it is not on the default branch, read off the host's loop.
async fn walk(paths: Vec<String>) -> Vec<Walked> {
    let one = |p: &String| {
        let (bytes, exact) = crate::tmpdir::size_known(Path::new(p));
        let now = SystemTime::now();
        let proof = crate::sweep::deletions::prove_default(Path::new(p), now, &|_| Some(true));
        Walked {
            bytes,
            exact,
            differs: proof
                .err()
                .and_then(|why| crate::sweep::deletions::what_differs(&why)),
        }
    };
    let walk = move || paths.iter().map(one).collect();
    tokio::task::spawn_blocking(walk).await.unwrap_or_default()
}

fn options(n: usize) -> Vec<String> {
    let mut out = vec!["keep all".to_string(), "give up all".to_string()];
    for i in 1..=n {
        out.push(format!("keep {i}"));
        out.push(format!("give up {i}"));
    }
    out
}

/// Whether the pass takes the tree at `path`: one it already knows, or one old enough.
fn settled(path: &str, known: bool, now: SystemTime) -> bool {
    known
        || crate::sweep::made_at(path)
            .and_then(|made| now.duration_since(made).ok())
            .is_some_and(|age| age >= SETTLE)
}

/// What stops a give-up of the tree at `path`: any lock but the fleet's own, which it lifts.
fn stopping_lock(path: &str) -> Option<Owner> {
    crate::lockowner::owner_of(Path::new(path), |_| false)
        .filter(|o| !matches!(o, Owner::Fleet { .. }))
}

/// Whether the lock on the tree at `path` answers the card's question: a person's says "keep",
/// and a running program or an agent of any fleet here needs its tree. A lock that does not tell
/// who made it answers nothing.
fn kept_by_lock(s: &State, others: &Others, path: &str) -> bool {
    let up = |agent: &str| up_in_any_fleet(s, others, agent);
    matches!(
        crate::lockowner::owner_of(Path::new(path), up),
        Some(Owner::Person { .. } | Owner::Runs { .. } | Owner::Fleet { up: true, .. })
    )
}

/// How long after its state last changed a tree still counts as in use.
const QUIET_FOR: Duration = Duration::hours(1);

/// Whether somebody is using the tree: something that is no shell runs in it, or what git says
/// of it changed lately. Nobody is asked to give such a tree up (#1830).
fn busy(s: &State, w: &Worktree, now: DateTime<Utc>) -> bool {
    let key = crate::state::worktree_key(&w.state.host, &w.state.path);
    let runs = s.worktree_procs.get(&key).is_some_and(|p| {
        p.procs
            .names
            .iter()
            .any(|n| !crate::sweep::SHELLS.contains(&n.trim_start_matches('-')))
    });
    runs || now - w.since < QUIET_FOR
}

/// The ownerless trees of `host` somebody may be asked about: not the merge gate's own, which
/// only the fleet uses and the gate makes again (#1970). This narrows the question only.
fn asked_about<'a>(s: &'a State, host: &str) -> Vec<&'a Worktree> {
    crate::doctor::ownerless(s, host)
        .into_iter()
        .map(|(_, w)| w)
        .filter(|w| !crate::merge::is_gate_tree(&w.state.repo, &w.state.path))
        .collect()
}

const LEDGER: &str = "ownerless.json";

/// The trees a person answered "keep" for on the card of any fleet on this machine, as
/// `scan::real` writes them (#3301): those on the fleets' records, and those of an answer no pass
/// has put there yet. `dir` is this fleet's data dir, `own` and `others` are the states. A record
/// that is missing keeps nothing; `Err`: one is there and cannot be read.
pub(crate) fn kept(
    dir: &Path,
    own: &State,
    others: &Others,
    host: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let dirs = fleets(dir).ok_or_else(|| anyhow::anyhow!("the instances cannot be listed"))?;
    let others = others.iter().flatten().filter_map(|(_, s)| s.as_ref().ok());
    let states: Vec<&State> = others.chain([own]).collect();
    kept_in(&dirs, &states, host).map_err(anyhow::Error::msg)
}

/// The data dirs of the fleets on this machine, `dir` among them.
fn fleets(dir: &Path) -> Option<Vec<PathBuf>> {
    // A test's fleet has no other beside it: those of the machine it runs on are not its.
    let dirs = match cfg!(test) {
        true => Vec::new(),
        false => crate::client::Paths::instance_dirs()?,
    };
    let dirs = dirs.into_iter().map(|(_, dir)| PathBuf::from(dir));
    let dirs: BTreeSet<PathBuf> = dirs.chain([dir.to_path_buf()]).collect();
    Some(dirs.into_iter().collect())
}

fn kept_in(dirs: &[PathBuf], states: &[&State], host: &str) -> Result<BTreeSet<String>, String> {
    let mut kept = BTreeSet::new();
    let mut applied = BTreeSet::new();
    for dir in dirs {
        let ledger = read_ledger(&dir.join(LEDGER))?;
        let of_it = ledger.trees.iter().filter(|(_, s)| **s == Stage::Kept);
        kept.extend(of_it.map(|(p, _)| crate::scan::real(p)));
        applied.extend(ledger.applied);
    }
    for s in states {
        // Another fleet may name this machine otherwise.
        let hosts: BTreeSet<&str> = s.hosts.keys().map(String::as_str).chain([host]).collect();
        let cards = hosts.into_iter().filter_map(|host| card_of(s, host));
        for card in cards.filter(|c| !applied.contains(&c.id)) {
            let said = verdicts(
                card.answer.as_deref().unwrap_or_default(),
                &listed(&card.question),
            );
            let keeps = said.into_iter().filter(|(_, keep)| *keep);
            kept.extend(keeps.map(|(p, _)| crate::scan::real(&p)));
        }
    }
    Ok(kept)
}

/// `doctor`: the record of what was asked is gone though a card was raised from it. What a person
/// answered "keep" for is then held by nothing. A fleet that never asked has none, and is well.
/// And each fleet's record that cannot be read: it holds every such tree of this machine.
pub(crate) fn findings(s: &State, host: &str, dir: &Path) -> Vec<crate::doctor::Finding> {
    let torn = |err: String| {
        let text = format!(
            "{err}: what a person answered \"keep\" for cannot be read, so no worktree nobody owns \
             is removed on this machine until this file is mended"
        );
        crate::doctor::finding("ownerless", host, text)
    };
    let dirs = fleets(dir).unwrap_or_default();
    let files = dirs.iter().map(|d| d.join(LEDGER));
    let torn: Vec<_> = files
        .filter_map(|f| read_ledger(&f).err().map(torn))
        .collect();
    let file = dir.join(LEDGER);
    if card_of(s, host).is_none() || !matches!(file.try_exists(), Ok(false)) {
        return torn;
    }
    let text = "the record of the worktrees nobody owns is gone, though a card was raised from it: \
                a \"keep\" on an earlier card no longer holds its tree. `git worktree lock` keeps one";
    let subject = format!("{host}:{}", file.display());
    vec![crate::doctor::finding("ownerless", subject, text.into())]
}

/// The record at `file`; empty while there is none.
fn read_ledger(file: &Path) -> Result<Ledger, String> {
    let text = match std::fs::read_to_string(file) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Ledger::default()),
        read => read.map_err(|err| format!("{}: {err}", file.display()))?,
    };
    serde_json::from_str(&text).map_err(|err| format!("{}: {err}", file.display()))
}

/// Only the disk says a kept tree is gone for good.
fn forget_gone(ledger: &mut Ledger) {
    ledger
        .trees
        .retain(|p, s| *s != Stage::Kept || Path::new(p).join(".git").exists());
}

/// Walk the trees at `paths` and raise their card. A task of its own: the walk is long, and the
/// host's loop does not wait for it.
async fn raise(host: Arc<Host>, paths: Vec<String>) {
    let walked = walk(paths.clone()).await;
    let name = host.cfg.host.as_str();
    let view = match host.view() {
        Ok(view) => view,
        Err(err) => return eprintln!("agent-fleet host: replica: {err}"),
    };
    let card = host.presence(Known::AskRaised(AskRaised {
        question: question(&view.state, name, &paths, &walked),
        options: options(paths.len()),
        recommendation: None,
        context: None,
        cause: Some(cause(name)),
        note_options: vec![],
        // Nobody's work waits for it.
        not_urgent: true,
        lead: None,
        reference: None,
        rule: Some("only a person decides on work nobody owns".into()),
        why: Some("No maker or lead answered for these trees.".into()),
        addressee: None,
        passes: vec![],
        merge_yes: None,
        builds: None,
    }));
    if !host.publish(card).await {
        eprintln!("agent-fleet host: the ownerless-worktree card was not sent");
    }
}

/// What the loop remembers: when the pass last ran, and the card still being written.
#[derive(Default)]
pub struct Seen {
    at: Option<Instant>,
    raising: Option<tokio::task::JoinHandle<()>>,
}

/// Ask about this host's ownerless trees and keep its card.
pub async fn serve(host: &Arc<Host>, s: &State, seen: &mut Seen) {
    // No pass while a card is being written: it would not see it, and might raise another.
    if seen.raising.as_ref().is_some_and(|t| !t.is_finished())
        || seen.at.is_some_and(|at| at.elapsed() < PASS_EVERY)
    {
        return;
    }
    seen.at = Some(Instant::now());
    let now = Utc::now();
    let name = host.cfg.host.as_str();
    let file = host.cfg.data_dir.join(LEDGER);
    let before = match read_ledger(&file) {
        Ok(ledger) => ledger,
        // Unread, it would ask everyone again.
        Err(err) => return eprintln!("agent-fleet host: {err}"),
    };
    let mut ledger = before.clone();
    forget_gone(&mut ledger);
    // One limit for the whole pass: this loop also spawns and retires.
    let until = pass_limit();
    let ground = host.ground(s);
    // Or the record of who was asked would be lost.
    if ground.unread() {
        return eprintln!("agent-fleet host: the connected repositories are unreadable");
    }
    let mut asked = asked_about(s, name);
    asked.retain(|w| ground.keeps(&w.state.path).is_none());
    let mut paths = asked.iter().map(|w| w.state.path.as_str());
    let others = match asks_other_fleets(s, &mut paths) {
        true => tokio::time::timeout_at(until, (host.others)(host.cfg.data_dir.clone()))
            .await
            .map_or_else(|late| Err(late.into()), |(others, ..)| others),
        false => Ok(Vec::new()),
    };
    let mut trees: Vec<Tree> = asked
        .into_iter()
        .filter(|w| {
            let known = before.trees.contains_key(&w.state.path);
            settled(&w.state.path, known, SystemTime::now())
        })
        .map(|w| {
            let (maker, lead) = who(s, name, &w.state.path, &w.state.repo, now);
            Tree {
                path: w.state.path.clone(),
                maker,
                lead,
                busy: busy(s, w, now),
                old: crate::retire::old_here(s, name, &w.state.path).is_some(),
                locked: kept_by_lock(s, &others, &w.state.path),
                look: Look::Unsettled,
            }
        })
        .collect();
    let heads: Vec<(&str, &str)> = (trees.iter())
        .map(|t| {
            let w = s.worktrees.get(&crate::state::worktree_key(name, &t.path));
            (t.path.as_str(), w.map_or("", |w| w.state.head.as_str()))
        })
        .collect();
    let found = settles(s, name, &heads, until, true).await;
    for (t, look) in trees.iter_mut().zip(found) {
        t.look = look;
    }
    let (steps, mut after) = plan(&trees, ledger, card_of(s, name).as_ref(), now);
    let save = |ledger: &Ledger| {
        let tmp = file.with_extension("json.tmp");
        serde_json::to_vec_pretty(ledger)
            .map_err(std::io::Error::other)
            .and_then(|b| std::fs::write(&tmp, b))
            .and_then(|()| std::fs::rename(&tmp, &file))
            .inspect_err(|err| eprintln!("agent-fleet host: {}: {err}", file.display()))
            .is_ok()
    };
    // Saved first: a pass that cannot remember what it asked asks nothing.
    if after != before && !save(&after) {
        return;
    }
    for step in steps {
        let withdraws = matches!(step, Step::Withdraw(_));
        let event = match step {
            Step::Ask { to, path, lead } => {
                let mut text = ask_text(&path, name, lead);
                // The one told to give it up hears now what would refuse (#2441). The host's
                // loop waits for the pass: past its deadline the tells go without it.
                if lead && let Some(why) = refusal_by(s, &path, until).await {
                    text += &format!(" As it is now, that is refused: {why}.");
                }
                host.presence(Known::MsgSent(MsgSent {
                    to,
                    kind: "OWNERLESS".into(),
                    text,
                    reference: path,
                    closes: Vec::new(),
                    group: None,
                    answer_by: None,
                }))
            }
            Step::Raise(paths) => {
                seen.raising = Some(tokio::spawn(raise(host.clone(), paths)));
                continue;
            }
            Step::Withdraw(ask) => host
                .presence(Known::AskWithdrawn(AskWithdrawn {
                    reason: "the list of ownerless worktrees changed".into(),
                    answer: None,
                    standing: None,
                }))
                .re(ask),
        };
        if !host.publish(event).await {
            eprintln!("agent-fleet host: an ownerless-worktree event was not sent");
            // The old card still stands, perhaps with a press on it: no second one beside it. The
            // next pass looks again.
            if withdraws {
                after.raised = before.raised;
                save(&after);
                return;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::event::{
        Actor, ActorKind, AgentDown, AgentRole, AgentState, AgentUp, AnswerHeld, AskAnswered,
        Envelope, Event, Level,
    };

    fn tree(path: &str, maker: Option<&str>, lead: Option<&str>) -> Tree {
        Tree {
            path: path.into(),
            maker: maker.map(Into::into),
            lead: lead.map(Into::into),
            busy: false,
            old: false,
            locked: false,
            look: Look::Unsettled,
        }
    }

    fn card(id: &str, paths: &[&str], answer: Option<&str>) -> Card {
        let lines: String = paths
            .iter()
            .enumerate()
            .map(|(i, p)| format!("\n{}. {p} | 1 MB", i + 1))
            .collect();
        Card {
            id: id.into(),
            question: format!("Worktrees. Answer like `keep 1`.{lines}"),
            pending: false,
            open: answer.is_none(),
            answer: answer.map(Into::into),
        }
    }

    fn ask(to: &str, path: &str, lead: bool) -> Step {
        Step::Ask {
            to: to.into(),
            path: path.into(),
            lead,
        }
    }

    fn raise(paths: &[&str]) -> Step {
        Step::Raise(paths.iter().map(|p| p.to_string()).collect())
    }

    #[test]
    fn the_maker_is_asked_once_then_the_lead_then_the_tree_is_carded() {
        let t0 = Utc::now();
        let at = |min| t0 + Duration::minutes(min);
        let trees = [tree("/w/a", Some("m"), Some("l"))];
        let (steps, l) = plan(&trees, Ledger::default(), None, t0);
        assert_eq!(steps, [ask("m", "/w/a", false)]);
        let (steps, l) = plan(&trees, l, None, at(29));
        assert!(steps.is_empty(), "not asked twice: {steps:?}");
        let (steps, l) = plan(&trees, l, None, at(30));
        assert_eq!(steps, [ask("l", "/w/a", true)]);
        let (steps, l) = plan(&trees, l, None, at(60));
        assert_eq!(steps, [raise(&["/w/a"])]);
        let (steps, l) = plan(&trees, l, Some(&card("c1", &["/w/a"], None)), at(300));
        assert!(steps.is_empty(), "the card stands: {steps:?}");
        // Claimed or removed: forgotten, and its card goes.
        let (steps, l) = plan(&[], l, Some(&card("c1", &["/w/a"], None)), at(301));
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
        assert!(l.trees.is_empty());
    }

    #[test]
    fn a_maker_who_is_gone_is_skipped_and_nobody_at_all_means_the_card() {
        let now = Utc::now();
        let trees = [
            tree("/w/gone", None, Some("l")),
            tree("/w/nobody", None, None),
            tree("/w/self", Some("l"), Some("l")),
        ];
        let (steps, l) = plan(&trees, Ledger::default(), None, now);
        assert_eq!(
            steps,
            [
                ask("l", "/w/gone", true),
                ask("l", "/w/self", false),
                raise(&["/w/nobody"])
            ]
        );
        // A lead who is the maker is not asked twice.
        let (steps, l) = plan(&trees, l, None, now + Duration::minutes(30));
        assert!(steps.is_empty(), "within the hour: {steps:?}");
        assert_eq!(l.trees["/w/self"], Stage::Card { asked: true });
    }

    #[test]
    fn a_new_tree_joins_the_one_card() {
        let t0 = Utc::now();
        let a = [tree("/w/a", None, None)];
        let (_, l) = plan(&a, Ledger::default(), None, t0);
        let both = [tree("/w/a", None, None), tree("/w/b", None, None)];
        let open = card("c1", &["/w/a"], None);
        let (steps, l) = plan(&both, l, Some(&open), t0 + Duration::minutes(5));
        assert!(steps.is_empty(), "{steps:?}");
        let (steps, l) = plan(&both, l, Some(&open), t0 + CARD_EVERY);
        assert_eq!(
            steps,
            [Step::Withdraw("c1".into()), raise(&["/w/a", "/w/b"])]
        );
        let pending = Card {
            pending: true,
            open: false,
            ..card("c2", &["/w/a"], None)
        };
        let (steps, _) = plan(&both, l, Some(&pending), t0 + Duration::days(1));
        assert!(steps.is_empty(), "not under the operator's hand: {steps:?}");
    }

    /// #2882: a tree with nothing unique in it is asked about by nobody, and leaves the card.
    #[test]
    fn a_settled_tree_raises_no_question_and_leaves_the_open_card() {
        let t0 = Utc::now();
        let settled = Tree {
            look: Look::Settled,
            ..tree("/w/a", Some("m"), Some("l"))
        };
        let (steps, l) = plan(std::slice::from_ref(&settled), Ledger::default(), None, t0);
        assert!(steps.is_empty() && l.trees.is_empty(), "{steps:?}");
        let both = [tree("/w/a", None, None), tree("/w/b", None, None)];
        let (steps, l) = plan(&both, Ledger::default(), None, t0);
        assert_eq!(steps, [raise(&["/w/a", "/w/b"])]);
        let open = card("c1", &["/w/a", "/w/b"], None);
        let later = t0 + Duration::hours(2);
        let now = [settled, tree("/w/b", None, None)];
        let (steps, l) = plan(&now, l, Some(&open), later);
        assert_eq!(steps, [Step::Withdraw("c1".into()), raise(&["/w/b"])]);
        let open = card("c2", &["/w/a"], None);
        let (steps, _) = plan(&now[..1], l, Some(&open), later);
        assert_eq!(steps, [Step::Withdraw("c2".into())]);
    }

    fn locked(path: &str) -> Tree {
        Tree {
            locked: true,
            ..tree(path, Some("m"), Some("l"))
        }
    }

    #[test]
    fn a_locked_tree_is_asked_about_by_nobody_until_the_lock_is_off() {
        let t0 = Utc::now();
        let (steps, l) = plan(&[locked("/w/a")], Ledger::default(), None, t0);
        assert!(steps.is_empty() && l.trees.is_empty(), "{steps:?}");
        let open = [tree("/w/a", None, None)];
        let (steps, l) = plan(&open, l, None, t0);
        assert_eq!(steps, [raise(&["/w/a"])]);
        // Locked, and the card gone: back on a card once the lock is off.
        let later = t0 + Duration::hours(2);
        let (steps, l) = plan(&[locked("/w/a")], l, None, later);
        assert!(steps.is_empty(), "{steps:?}");
        let (steps, _) = plan(&open, l, None, later);
        assert_eq!(steps, [raise(&["/w/a"])]);
    }

    #[test]
    fn a_tree_locked_since_leaves_the_open_card_without_a_ring_of_its_own() {
        let t0 = Utc::now();
        let free = |p| tree(p, None, None);
        let (_, l) = plan(&[free("/w/a"), free("/w/b")], Ledger::default(), None, t0);
        let card = card("c1", &["/w/a", "/w/b"], None);
        let later = t0 + Duration::hours(2);
        let now = [locked("/w/a"), free("/w/b")];
        let (steps, l) = plan(&now, l, Some(&card), later);
        assert!(steps.is_empty(), "no new card for it alone: {steps:?}");
        // One is due for another reason: it is not on it.
        let joined = [locked("/w/a"), free("/w/b"), free("/w/c")];
        let (steps, _) = plan(&joined, l.clone(), Some(&card), later);
        assert_eq!(
            steps,
            [Step::Withdraw("c1".into()), raise(&["/w/b", "/w/c"])]
        );
        // The last one: no empty card stays.
        let (steps, _) = plan(&[locked("/w/a"), locked("/w/b")], l, Some(&card), later);
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
    }

    /// #2965: only a person's lock and a running program's keep a tree off the card.
    #[test]
    fn a_lock_that_is_nobodys_answer_leaves_the_tree_on_the_card_and_is_named() {
        let (_d, _root, path, s) = nobodys_tree();
        let lock = crate::scan::worktree_gitdir(&path).unwrap().join("locked");
        let line = || question(&s, "h", std::slice::from_ref(&path), &[]);
        let kept = |path: &str| kept_by_lock(&s, &Ok(Vec::new()), path);
        assert!(!kept(&path) && !line().contains("locked"));
        let me = std::process::id();
        for keeps in [
            String::new(),
            "waits for pid 1".into(),
            format!("claude agent a (pid {me} start 1)"),
        ] {
            std::fs::write(&lock, &keeps).unwrap();
            assert!(kept(&path), "{keeps}");
        }
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let pid = ended.id();
        for (asks, said) in [
            (
                format!("claude agent a (pid {pid} start 1)"),
                format!("; locked by a program that is gone (pid {pid})"),
            ),
            (
                "initializing".into(),
                "; locked by a `git worktree add` that did not finish".into(),
            ),
            (
                "claude agent a (pid ? start 1)".into(),
                "; locked, and it cannot be told by whom: claude agent a (pid ? start 1)".into(),
            ),
            (
                crate::treelock::reason("agent:h/s/\u{1b}[31ma"),
                "; locked, and it cannot be told by whom: agent-fleet: agent:h/s/[31ma is up"
                    .into(),
            ),
            // A give-up lifts the fleet's own: nothing to say.
            (
                crate::treelock::reason("agent:h/s/gone"),
                "no process".into(),
            ),
        ] {
            std::fs::write(&lock, &asks).unwrap();
            assert!(!kept(&path), "{asks}");
            assert!(line().ends_with(&said), "{asks}: {}", line());
            assert_eq!(listed(&line()), std::slice::from_ref(&path));
        }
    }

    /// #2882: while a look runs nobody is told, no card is raised for its tree, and the open
    /// card that lists it stands as it is.
    #[test]
    fn a_tree_whose_look_still_runs_is_asked_about_no_further() {
        let t0 = Utc::now();
        let runs = |maker, lead| Tree {
            look: Look::Running,
            ..tree("/w/a", maker, lead)
        };
        for t in [runs(Some("m"), Some("l")), runs(None, None)] {
            let (steps, l) = plan(&[t], Ledger::default(), None, t0);
            assert!(steps.is_empty() && l.trees.is_empty(), "{steps:?}");
        }
        let seen = [tree("/w/a", None, None)];
        let (steps, l) = plan(&seen, Ledger::default(), None, t0);
        assert_eq!(steps, [raise(&["/w/a"])]);
        let later = t0 + Duration::hours(2);
        let open = card("c1", &["/w/a"], None);
        let (steps, l) = plan(&[runs(None, None)], l, Some(&open), later);
        assert!(steps.is_empty(), "the card stands: {steps:?}");
        let (steps, _) = plan(&[runs(None, None)], l, None, later);
        assert!(steps.is_empty(), "no card anew: {steps:?}");
    }

    /// #2882: the proof is the reviewed repository's, for the question and for the give-up.
    #[tokio::test]
    async fn a_tree_on_a_head_its_reviewed_repository_holds_settles_until_work_is_in_it() {
        let (d, tree, path, s) = nobodys_tree();
        let git = |at: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.arg("-C").arg(at);
            c.args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
            assert!(c.args(args).status().unwrap().success(), "{args:?}");
        };
        let tree = match tree.join(".git").exists() && tree.display().to_string() == path {
            true => tree,
            false => PathBuf::from(&path),
        };
        git(&tree, &["commit", "-q", "--allow-empty", "-m", "the PR"]);
        let head = crate::worktree::git(&tree, &["rev-parse", "HEAD"]).unwrap();
        let head = head.trim();
        let look = async |s: &State, head: &str| {
            settles(s, "h", &[(&path, head)], pass_limit(), false).await
        };
        assert_eq!(
            look(&s, head).await,
            [Look::Unsettled],
            "no record names a PR"
        );
        assert!(clean_and_pushed(&s, &tree).is_err());
        let other = d.path().join("other.git");
        git(d.path(), &["init", "-q", "--bare", "other.git"]);
        git(
            &tree,
            &[
                "push",
                "-q",
                other.to_str().unwrap(),
                "HEAD:refs/pull/7/head",
            ],
        );
        let key = format!("url.{}.insteadOf", other.display());
        git(&tree, &["config", &key, "https://github.com/other/lib.git"]);
        let mut s = s;
        let ended = serde_json::json!({"ended": {
            "sha": head, "at": "2026-01-01T00:00:00Z", "recorded_reviews":
            [{"sha": head, "findings": 0, "by": "agent:h/s/gone", "at": "2026-01-01T00:00:00Z"}],
        }});
        let ended = serde_json::from_value(ended).unwrap();
        s.prs.insert("other/lib#7".into(), ended);
        assert_eq!(clean_and_pushed(&s, &tree), Ok(()));
        assert_eq!(look(&s, head).await, [Look::Settled]);
        {
            let _line = crate::since::tests::fleet_comes_later();
            let got = look(&s, head).await;
            assert_eq!(got, [Look::Unsettled], "a person is asked: {got:?}");
        }
        std::fs::write(tree.join("mine"), "x").unwrap();
        assert!(clean_and_pushed(&s, &tree).is_err());
        let short = &head[..12];
        assert_eq!(look(&s, short).await, [Look::Unsettled], "looked at anew");
        std::fs::remove_file(tree.join("mine")).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
        let why = clean_and_pushed(&s, &tree).unwrap_err();
        assert!(why.contains("did not answer"), "{why}");
    }

    #[tokio::test]
    async fn a_pass_past_its_deadline_asks_without_the_hint() {
        let (_d, _co, tree) =
            crate::sweep::deletions::tests::tree_at("t", crate::sweep::deletions::tests::ago(7200));
        std::fs::write(tree.join("src/a"), "mine\n").unwrap();
        let path = tree.display().to_string();
        let now = tokio::time::Instant::now();
        assert_eq!(refusal_by(&State::default(), &path, now).await, None);
        let later = now + std::time::Duration::from_secs(600);
        let s = State::default();
        let why = refusal_by(&s, &path, later).await.unwrap();
        assert!(why.contains("src/a"), "{why}");
    }

    #[test]
    fn keep_is_not_asked_again_and_give_up_waits_a_day() {
        let t0 = Utc::now();
        let trees = [
            tree("/w/a", None, None),
            tree("/w/b", None, None),
            tree("/w/c", None, None),
        ];
        let (_, l) = plan(&trees, Ledger::default(), None, t0);
        let answered = card("c1", &["/w/a", "/w/b", "/w/c"], Some("Keep 1; give up 2"));
        let (steps, l) = plan(&trees, l, Some(&answered), t0 + Duration::minutes(1));
        assert_eq!(steps, [raise(&["/w/c"])], "the rest, at once");
        assert_eq!(l.trees["/w/a"], Stage::Kept);
        let (steps, l) = plan(&trees, l, Some(&answered), t0 + Duration::days(2));
        assert_eq!(
            steps,
            [raise(&["/w/b", "/w/c"])],
            "given up and still there"
        );
        assert_eq!(l.trees["/w/a"], Stage::Kept);
    }

    #[test]
    fn a_kept_tree_that_left_the_list_is_still_kept_when_it_returns() {
        let now = Utc::now();
        let trees = [tree("/w/a", None, None)];
        let mut kept = Ledger::default();
        kept.trees.insert("/w/a".into(), Stage::Kept);
        let (_, away) = plan(&[], kept, None, now);
        let (steps, _) = plan(&trees, away, None, now);
        assert!(steps.is_empty(), "{steps:?}");
    }

    #[test]
    fn a_kept_tree_is_forgotten_only_once_it_leaves_the_disk() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join(".git"), "gitdir: x").unwrap();
        let here = d.path().to_str().unwrap().to_string();
        let mut l = Ledger::default();
        l.trees.insert(here.clone(), Stage::Kept);
        l.trees.insert("/w/gone".into(), Stage::Kept);
        l.trees
            .insert("/w/carded".into(), Stage::Card { asked: true });
        forget_gone(&mut l);
        let left: Vec<&str> = l.trees.keys().map(String::as_str).collect();
        let mut want = ["/w/carded", here.as_str()];
        want.sort();
        assert_eq!(left, want);
    }

    #[test]
    fn the_message_names_the_host_the_tree_is_on() {
        for lead in [false, true] {
            let text = ask_text("/w/a", "box", lead);
            assert!(text.contains("/w/a on host box "), "{text}");
        }
    }

    #[test]
    fn a_tree_carded_with_nobody_to_ask_is_asked_about_once_somebody_is() {
        let now = Utc::now();
        let (_, l) = plan(&[tree("/w/a", None, None)], Ledger::default(), None, now);
        let found = [tree("/w/a", None, Some("l"))];
        let (steps, _) = plan(&found, l, Some(&card("c1", &["/w/a"], None)), now);
        assert_eq!(steps, [ask("l", "/w/a", true), Step::Withdraw("c1".into())]);
        // A card entry written before this field is one nobody was asked about.
        let old: Stage = serde_json::from_str(r#"{"stage":"card"}"#).unwrap();
        assert_eq!(old, Stage::Card { asked: false });
    }

    #[test]
    fn an_answer_on_the_card_wins_over_an_asking_begun_since() {
        let now = Utc::now();
        let nobody = [tree("/w/a", None, None), tree("/w/b", None, None)];
        let (_, l) = plan(&nobody, Ledger::default(), None, now);
        let found = [tree("/w/a", None, Some("l")), tree("/w/b", Some("m"), None)];
        let open = card("c1", &["/w/a", "/w/b"], None);
        // Within the hour the card is still open, or its answer is held.
        let pending = Card {
            pending: true,
            open: false,
            ..open.clone()
        };
        let (steps, l) = plan(&found, l, Some(&pending), now);
        assert_eq!(steps, [ask("l", "/w/a", true), ask("m", "/w/b", false)]);
        let answered = card("c1", &["/w/a", "/w/b"], Some("keep 1; give up 2"));
        let (_, l) = plan(&found, l, Some(&answered), now);
        assert_eq!(l.trees["/w/a"], Stage::Kept);
        assert_eq!(l.trees["/w/b"], Stage::GivenUp { at: now });
    }

    #[test]
    fn the_makers_own_lead_comes_before_the_domain_lead_unless_it_is_the_root() {
        const MAKER: &str = "agent:h/s/dv-1";
        const OWN: &str = "agent:h/s/own";
        const DOMAIN: &str = "agent:h/s/domain";
        const ROOT: &str = "agent:h/s/root";
        let role = |agent: &str, level, lead: Option<&str>, domain: Option<&str>| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: lead.map(Into::into),
                domain: domain.map(Into::into),
            })
        };
        let lead_of_maker = |own: &str| {
            let mut log: Vec<Known> = [MAKER, OWN, DOMAIN, ROOT]
                .map(|agent| {
                    Known::AgentUp(AgentUp {
                        agent: agent.into(),
                        host: "h".into(),
                        kind: None,
                        state: AgentState::Working,
                        pane: None,
                    })
                })
                .into();
            log.extend([
                role(ROOT, Level::RootCoordinator, None, None),
                role(DOMAIN, Level::DomainLead, None, Some("o/r")),
                role(MAKER, Level::Implementer, Some(own), None),
            ]);
            let mut s = State::default();
            for (i, body) in log.into_iter().enumerate() {
                s.apply(&event(&format!("e{i}"), 0, ActorKind::Host, body, None));
            }
            assert_eq!(s.coordinator(), Some(ROOT));
            who(&s, "h", "/w/dv-1", "/src/r", Utc::now()).1
        };
        assert_eq!(lead_of_maker(OWN).as_deref(), Some(OWN));
        assert_eq!(lead_of_maker(ROOT).as_deref(), Some(DOMAIN));
    }

    #[test]
    fn a_tree_in_use_is_on_no_card() {
        let now = Utc::now();
        let mut used = tree("/w/a", None, None);
        used.busy = true;
        let (steps, l) = plan(std::slice::from_ref(&used), Ledger::default(), None, now);
        assert!(steps.is_empty(), "{steps:?}");
        // Quiet again: carded. In use again: the open card goes at once.
        let quiet = [tree("/w/a", None, None)];
        let (steps, l) = plan(&quiet, l, None, now);
        assert_eq!(steps, [raise(&["/w/a"])]);
        let open = card("c1", &["/w/a"], None);
        let (steps, _) = plan(std::slice::from_ref(&used), l, Some(&open), now);
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
    }

    #[test]
    fn a_shell_alone_does_not_make_a_quiet_tree_busy() {
        let now = Utc::now();
        let body = serde_json::json!({
            "host": "h", "path": "/w/a", "repo": "/src/r", "head": "a", "unpushed": 0,
            "dirty": 0, "files": [], "last_commit": "2026-01-01T00:00:00Z",
        });
        let mut s = State::default();
        let state = Known::WorktreeState(serde_json::from_value(body).unwrap());
        s.apply(&event("t", 0, ActorKind::Host, state, None));
        let w = s.worktrees.values().next().unwrap().clone();
        let later = w.since + QUIET_FOR;
        assert!(busy(&s, &w, w.since), "changed just now");
        assert!(!busy(&s, &w, later));
        let procs = |names: &[&str]| crate::state::Procs {
            procs: crate::event::WorktreeProcs {
                host: "h".into(),
                path: "/w/a".into(),
                procs: 1,
                rss_kb: 1,
                cpu_pct: 0,
                names: names.iter().map(|n| n.to_string()).collect(),
                pids: vec![],
                orphaned: false,
                read_at: None,
            },
            ts: now,
        };
        let key = crate::state::worktree_key("h", "/w/a");
        s.worktree_procs.insert(key.clone(), procs(&["-zsh", "sh"]));
        assert!(!busy(&s, &w, later), "shells only");
        s.worktree_procs.insert(key, procs(&["sh", "sleep"]));
        assert!(busy(&s, &w, later));
    }

    #[test]
    fn a_give_up_is_the_asked_ones_the_roots_or_the_operators() {
        let now = Utc::now();
        let lead = Stage::Lead {
            to: "l".into(),
            at: now,
        };
        let ok = |stage: &Stage, caller| gives_up(Some(stage), caller, Some("root")).is_ok();
        assert!(ok(&lead, Some("l")));
        assert!(ok(&lead, Some("root")));
        assert!(!ok(&lead, Some("other")));
        assert!(!ok(&lead, None));
        let card = Stage::Card { asked: true };
        assert!(ok(&card, Some("root")));
        assert!(!ok(&card, Some("l")));
        assert!(ok(&Stage::GivenUp { at: now }, None));
        assert!(!ok(&Stage::Kept, Some("root")));
        assert!(gives_up(None, Some("root"), Some("root")).is_err());
        assert!(
            gives_up(Some(&card), None, None).is_err(),
            "nobody is no root"
        );
    }

    #[test]
    fn a_give_up_takes_no_unsaved_or_unpushed_work() {
        let d = tempfile::tempdir().unwrap();
        let tree = d.path().join("t");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&tree)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir(&tree).unwrap();
        git(&["init", "-q"]);
        git(&["config", "maintenance.auto", "false"]);
        git(&["commit", "-q", "--allow-empty", "-m", "a"]);
        let s = State::default();
        let why = clean_and_pushed(&s, &tree).unwrap_err();
        assert!(why.contains("1 commit on no remote"), "{why}");
        git(&["update-ref", "refs/remotes/origin/a", "HEAD"]);
        assert_eq!(clean_and_pushed(&s, &tree), Ok(()));
        std::fs::write(tree.join("x"), "x").unwrap();
        assert!(clean_and_pushed(&s, &tree).is_err(), "an untracked file");
    }

    /// A clean, pushed, detached tree nobody owns, and the state host `h` scanned it into.
    fn nobodys_tree() -> (tempfile::TempDir, PathBuf, String, State) {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let co = root.join("co");
        let tree = root.join("t").display().to_string();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&co)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        std::fs::create_dir(&co).unwrap();
        git(&["init", "-q"]);
        git(&["config", "maintenance.auto", "false"]);
        git(&["commit", "-q", "--allow-empty", "-m", "a"]);
        git(&["update-ref", "refs/remotes/origin/a", "HEAD"]);
        git(&["worktree", "add", "-q", "--detach", &tree]);
        let body = serde_json::json!({
            "host": "h", "path": tree, "repo": co, "head": "a", "unpushed": 0, "dirty": 0,
            "files": [], "last_commit": "2026-01-01T00:00:00Z",
        });
        let body = Known::WorktreeState(serde_json::from_value(body).unwrap());
        let mut s = State::default();
        s.apply(&event("t", 0, ActorKind::Host, body, None));
        (d, root, tree, s)
    }

    #[test]
    fn a_give_up_needs_the_record_and_a_tree_that_still_has_no_owner() {
        let (_d, root, tree, s) = nobodys_tree();
        let may = || may_give_up(&s, "h", &root, &tree, None);
        let why = may().unwrap_err();
        assert!(why.contains("ownerless.json"), "{why}");
        let mut ledger = Ledger::default();
        ledger
            .trees
            .insert(tree.clone(), Stage::GivenUp { at: Utc::now() });
        let text = serde_json::to_string(&ledger).unwrap();
        std::fs::write(root.join("ownerless.json"), text).unwrap();
        assert_eq!(may(), Ok(()));
        let gitdir = crate::scan::worktree_gitdir(&tree).unwrap();
        std::fs::write(gitdir.join(crate::scan::SPAWN_MARK), "agent:h/s/dv-1").unwrap();
        let why = may().unwrap_err();
        assert!(why.contains("has an owner now"), "{why}");
    }

    /// #1830: a request from another host is carried out on the same record, for the asker the
    /// event names, and not once it is old.
    #[tokio::test]
    async fn a_give_up_asked_through_the_hub_is_checked_against_the_asker() {
        let (_d, root, tree, s) = nobodys_tree();
        let mut ledger = Ledger::default();
        let asked = Stage::Lead {
            to: "agent:other/s/lead".into(),
            at: Utc::now(),
        };
        ledger.trees.insert(tree.clone(), asked);
        let text = serde_json::to_string(&ledger).unwrap();
        std::fs::write(root.join("ownerless.json"), text).unwrap();
        let now = Utc::now();
        let ask = |by: &str, since| Giveup {
            request: crate::event::GiveupRequested {
                host: "h".into(),
                path: tree.clone(),
            },
            by: by.into(),
            by_kind: ActorKind::Agent,
            since,
            result: None,
            card: None,
        };
        for (g, why) in [
            (ask("agent:other/s/dv-1", now), "only the one asked"),
            (
                ask("agent:other/s/lead", now - GIVEUP_WAIT * 2),
                "too long ago",
            ),
        ] {
            let (ok, text) = answer_giveup(&s, &g, &root, None, None, now).await;
            assert!(!ok && text.contains(why), "{text}");
            assert!(Path::new(&tree).exists());
        }
        let g = ask("agent:other/s/lead", now);
        let (ok, text) = answer_giveup(&s, &g, &root, None, None, now).await;
        assert!(ok, "{text}");
        assert!(!Path::new(&tree).exists(), "{text}");
        let (ok, text) = answer_giveup(&s, &g, &root, None, None, now).await;
        assert!(ok && text.ends_with("is gone"), "{text}");
    }

    /// #1830, #2348: a give-up of a tree a killed gate left takes it, and says the last commit.
    /// Work beside the deletions, or a process inside, keeps every file.
    #[tokio::test]
    async fn a_give_up_takes_a_killed_gates_tree_and_no_work_with_it() {
        use crate::sweep::deletions::tests::{ago, git_at, kill_gate, put};
        let (_d, root, tree, s) = nobodys_tree();
        let at = Path::new(&tree);
        let old = ago(7200);
        std::fs::write(
            at.join(".gitignore"),
            "node_modules/\ntarget/\n.expo/\ngen/\n",
        )
        .unwrap();
        put(at, "src/a");
        put(at, "app/b");
        git_at(at, old, &["add", "-A"]);
        git_at(at, old, &["commit", "-q", "-m", "work"]);
        git_at(at, old, &["update-ref", "refs/remotes/origin/a", "HEAD"]);
        kill_gate(at);
        let mut ledger = Ledger::default();
        let given = Stage::GivenUp { at: Utc::now() };
        ledger.trees.insert(tree.clone(), given);
        let text = serde_json::to_string(&ledger).unwrap();
        std::fs::write(root.join("ownerless.json"), text).unwrap();
        let go = || give_up(&s, "h", &root, None, None, &tree, None);

        // Locked by somebody: refused before anything is written.
        let co = root.join("co");
        git_at(&co, old, &["worktree", "lock", &tree]);
        let (ok, text) = go().await;
        assert!(!ok, "{text}");
        assert!(at.join("node_modules/m/i.js").exists() && !at.join("src/a").exists());
        git_at(&co, old, &["worktree", "unlock", &tree]);

        put(at, "notes.md");
        let (ok, text) = go().await;
        assert!(!ok, "{text}");
        assert!(at.join("node_modules/m/i.js").exists() && !at.join("src/a").exists());
        std::fs::remove_file(at.join("notes.md")).unwrap();

        let mut inside = tokio::process::Command::new("sleep")
            .arg("30")
            .current_dir(at.join("node_modules"))
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (ok, text) = go().await;
        assert!(!ok, "{text}");
        assert!(at.join("node_modules/m/i.js").exists());
        inside.kill().await.unwrap();

        let (ok, text) = go().await;
        assert!(ok, "{text}");
        assert!(!at.exists(), "{text}");
        assert!(
            text.contains("last commit ") && text.contains(&tree),
            "{text}"
        );
    }

    /// #2965: locked after the card was raised, and given up on it all the same.
    #[tokio::test]
    async fn a_give_up_of_a_tree_locked_since_is_refused_with_the_words_of_the_lock() {
        let (_d, root, tree, s) = nobodys_tree();
        let mut ledger = Ledger::default();
        let given = Stage::GivenUp { at: Utc::now() };
        ledger.trees.insert(tree.clone(), given);
        let text = serde_json::to_string(&ledger).unwrap();
        std::fs::write(root.join("ownerless.json"), text).unwrap();
        let lock = crate::scan::worktree_gitdir(&tree).unwrap().join("locked");
        std::fs::write(lock, "my notes are in it").unwrap();
        std::fs::write(Path::new(&tree).join("notes.md"), "work").unwrap();
        let (ok, text) = give_up(&s, "h", &root, None, None, &tree, None).await;
        assert!(!ok);
        let want = format!("{tree} is locked: my notes are in it; nothing removed");
        assert_eq!(text, want);
        let notes = std::fs::read_to_string(Path::new(&tree).join("notes.md"));
        assert_eq!(notes.unwrap(), "work");
    }

    /// #2965, #2968: the operator's yes lets a tree from before the fleet go, but not past a lock.
    #[tokio::test]
    async fn a_locked_tree_from_before_the_fleet_needs_the_yes_and_the_lock_off() {
        let (_d, root, tree, mut s) = nobodys_tree();
        const ROOT: &str = "agent:h/s/root";
        let up = serde_json::json!({"agent": ROOT, "host": "h", "state": "working"});
        let role = serde_json::json!({"agent": ROOT, "level": "root-coordinator"});
        let up = Known::AgentUp(serde_json::from_value(up).unwrap());
        let role = Known::AgentRole(serde_json::from_value(role).unwrap());
        s.apply(&event("u", 1, ActorKind::Host, up, None));
        s.apply(&event("r", 1, ActorKind::Host, role, None));
        let at = |stage: Stage| {
            let mut ledger = Ledger::default();
            ledger.trees.insert(tree.clone(), stage);
            let text = serde_json::to_string(&ledger).unwrap();
            std::fs::write(root.join("ownerless.json"), text).unwrap();
        };
        let lock = crate::scan::worktree_gitdir(&tree).unwrap().join("locked");
        let go = async || {
            let (ok, text) = give_up(&s, "h", &root, None, None, &tree, Some(ROOT)).await;
            assert_eq!(ok, !Path::new(&tree).exists(), "{text}");
            text
        };
        let _line = crate::since::tests::fleet_comes_later();
        std::fs::write(&lock, "mine").unwrap();
        at(Stage::Card { asked: false });
        assert!(go().await.contains("person's yes"));
        at(Stage::GivenUp { at: Utc::now() });
        assert_eq!(
            go().await,
            format!("{tree} is locked: mine; nothing removed")
        );
        std::fs::remove_file(&lock).unwrap();
        at(Stage::Card { asked: false });
        assert!(go().await.contains("person's yes"), "the lock is off");
        at(Stage::GivenUp { at: Utc::now() });
        let text = go().await;
        assert!(
            !Path::new(&tree).exists(),
            "the yes reached the retire: {text}"
        );
    }

    /// #2965: another fleet on this machine may have the agent the fleet's lock names.
    #[test]
    fn the_fleets_lock_keeps_a_tree_off_the_card_while_any_fleet_may_have_the_agent_up() {
        let (_d, _root, path, s) = nobodys_tree();
        let agent = "agent:h/two/a";
        let lock = crate::scan::worktree_gitdir(&path).unwrap().join("locked");
        assert!(!asks_other_fleets(&s, [path.as_str()].into_iter()));
        std::fs::write(lock, crate::treelock::reason(agent)).unwrap();
        assert!(asks_other_fleets(&s, [path.as_str()].into_iter()));
        let mut two = State::default();
        let up =
            serde_json::json!({"agent": agent, "host": "h", "kind": "claude", "state": "idle"});
        let up = Known::AgentUp(serde_json::from_value(up).unwrap());
        two.apply(&event("u", 0, ActorKind::Host, up, None));
        let kept = |others: Others| kept_by_lock(&s, &others, &path);
        assert!(kept(Ok(vec![("two".into(), Ok(two))])), "up in another");
        assert!(kept(Ok(vec![("two".into(), Err(anyhow::anyhow!("401")))])));
        assert!(kept(Err(anyhow::anyhow!("not listed"))));
        assert!(!kept(Ok(vec![("two".into(), Ok(State::default()))])));
    }

    /// #2960: a give-up takes no change git was told not to look at.
    #[tokio::test]
    async fn hidden_changes_stop_a_give_up() {
        use crate::sweep::deletions::tests::{ago, git_at, put};
        for flag in ["--assume-unchanged", "--skip-worktree"] {
            let (_d, root, tree, s) = nobodys_tree();
            let at = Path::new(&tree);
            put(at, "a");
            git_at(at, ago(7200), &["add", "a"]);
            git_at(at, ago(7200), &["commit", "-q", "-m", "work"]);
            git_at(
                at,
                ago(7200),
                &["update-ref", "refs/remotes/origin/a", "HEAD"],
            );
            let mut ledger = Ledger::default();
            let given = Stage::GivenUp { at: Utc::now() };
            ledger.trees.insert(tree.clone(), given);
            let text = serde_json::to_string(&ledger).unwrap();
            std::fs::write(root.join("ownerless.json"), text).unwrap();
            git_at(at, ago(0), &["update-index", flag, "a"]);
            std::fs::write(at.join("a"), "hidden\n").unwrap();
            let (ok, text) = give_up(&s, "h", &root, None, None, &tree, None).await;
            assert!(!ok && at.join("a").exists(), "{flag}: {text}");
            assert!(text.contains(": a, which"), "{flag}: {text}");
        }
    }

    /// Two herdr sessions of one machine are two host agents under one host name: both take a
    /// request up, the one that refuses holds its answer back, and drops it once the other's is
    /// in. A request of another host is taken by neither.
    #[test]
    fn a_give_up_is_taken_up_once_by_each_host_agent_of_its_host_until_answered() {
        let now = Utc::now();
        let mut s = State::default();
        for (id, host) in [("here", "h"), ("there", "other")] {
            let request = crate::event::GiveupRequested {
                host: host.into(),
                path: "/w/a".into(),
            };
            let g = Giveup {
                request,
                by: "agent:x/s/lead".into(),
                by_kind: ActorKind::Agent,
                since: now,
                result: None,
                card: None,
            };
            s.giveups.insert(id.into(), g);
        }
        let due = |s: &State, taken: &mut Taken, at| -> Vec<(String, Option<String>)> {
            let all = due_giveups(s, "h", taken, at);
            all.into_iter().map(|(id, _, held)| (id, held)).collect()
        };
        let (mut a, mut b) = (Taken::new(), Taken::new());
        for taken in [&mut a, &mut b] {
            assert_eq!(due(&s, taken, now), [("here".to_string(), None)]);
        }
        b.insert("here".into(), Some((now, "not my pane".into())));
        assert_eq!(due(&s, &mut b, now), []);
        let later = now + HOLD_REFUSAL;
        let held = Some("not my pane".to_string());
        assert_eq!(due(&s, &mut b, later), [("here".to_string(), held)]);
        s.giveups.get_mut("here").unwrap().result = Some(GiveupResult {
            ok: true,
            text: "retired".into(),
        });
        assert_eq!(due(&s, &mut b, later), []);
        assert!(b.is_empty(), "an answered request is forgotten");

        // A held refusal of a tree that is gone by then says so.
        assert_eq!(after_hold("/", "why".into()), (false, "why".into()));
        assert!(after_hold("/no/such/tree", "why".into()).0);
    }

    /// #1830: the operator's answer on the card lets the tree go before the host's pass has
    /// written it down; a `keep` holds it.
    #[test]
    fn a_give_up_counts_a_card_answer_the_pass_has_not_applied() {
        let (_d, root, tree, mut s) = nobodys_tree();
        let mut ledger = Ledger::default();
        ledger
            .trees
            .insert(tree.clone(), Stage::Card { asked: true });
        let text = serde_json::to_string(&ledger).unwrap();
        std::fs::write(root.join("ownerless.json"), text).unwrap();
        let question = format!("Keep or give up:\n1. {tree} | 1 MB");
        let answered = |s: &mut State, at: i64, answer: &str| {
            let raised = Known::AskRaised(
                serde_json::from_value(serde_json::json!({
                    "question": question, "cause": cause("h"),
                }))
                .unwrap(),
            );
            let mut ask = event("card", at, ActorKind::Host, raised, None);
            ask.id = format!("card-{at}");
            s.apply(&ask);
            let body = serde_json::json!({ "answer": answer, "msg": "m" });
            let body = Known::AskAnswered(serde_json::from_value(body).unwrap());
            let re = format!("card-{at}");
            s.apply(&event("said", at + 1, ActorKind::Human, body, Some(&re)));
        };
        let may = |s: &State| may_give_up(s, "h", &root, &tree, None);
        let why = may(&s).unwrap_err();
        assert!(
            why.contains("card with no answer") && why.contains("--as is not read"),
            "{why}"
        );
        answered(&mut s, 1, "give up all");
        assert_eq!(may(&s), Ok(()));
        answered(&mut s, 10, "keep 1");
        assert!(may(&s).unwrap_err().contains("kept it"));
    }

    /// #2968: a tree from before the fleet, or of unknown age, is asked of no agent, and neither
    /// the lead nor the root coordinator takes it without the operator's give up. A later one
    /// goes as before.
    #[tokio::test]
    async fn a_tree_from_before_the_fleet_goes_only_when_the_operator_gave_it_up() {
        use crate::since::tests::{fleet_was_first, pretend, sparing};
        const LEAD: &str = "agent:h/s/lead";
        const ROOT: &str = "agent:h/s/root";
        let now = Utc::now();
        // Whom a pass asks, and whether `by` gets the tree that stands at `stage`; `from`: the
        // host of a spawn that made a tree at the same path.
        let asked = |from: Option<&str>| {
            let (d, _, tree, mut s) = nobodys_tree();
            for (i, (agent, level)) in [(LEAD, Level::DomainLead), (ROOT, Level::RootCoordinator)]
                .into_iter()
                .enumerate()
            {
                let up = AgentUp {
                    agent: agent.into(),
                    host: "h".into(),
                    kind: None,
                    state: AgentState::Working,
                    pane: None,
                };
                let role = AgentRole {
                    agent: agent.into(),
                    level: Some(level),
                    lead: None,
                    domain: Some("o/co".into()),
                };
                for (n, body) in [Known::AgentUp(up), Known::AgentRole(role)]
                    .into_iter()
                    .enumerate()
                {
                    let id = format!("e{i}{n}");
                    s.apply(&event(&id, 1, ActorKind::Host, body, None));
                }
            }
            for e in from
                .map(|h| crate::retire::spawned_at(h, &tree))
                .into_iter()
                .flatten()
            {
                s.apply(&e);
            }
            let repo = d.path().join("co").display().to_string();
            let (maker, lead) = who(&s, "h", &tree, &repo, now);
            (d, tree, s, maker.or(lead))
        };
        let goes_from = async |from: Option<&str>, stage: Stage, by: &str| {
            let (d, tree, s, _) = asked(from);
            let root = d.path().canonicalize().unwrap();
            let mut ledger = Ledger::default();
            ledger.trees.insert(tree.clone(), stage);
            let text = serde_json::to_string(&ledger).unwrap();
            std::fs::write(root.join("ownerless.json"), text).unwrap();
            let g = Giveup {
                request: crate::event::GiveupRequested {
                    host: "h".into(),
                    path: tree.clone(),
                },
                by: by.into(),
                by_kind: ActorKind::Agent,
                since: now,
                result: None,
                card: None,
            };
            let (ok, text) = answer_giveup(&s, &g, &root, None, None, now).await;
            assert_eq!(ok, !Path::new(&tree).exists(), "{text}");
            // A spawn at the path, of whatever host, already keeps the tree off the list.
            let why = ["person's yes", "has an owner now"][usize::from(from.is_some())];
            assert!(ok || text.contains(why), "{text}");
            ok
        };
        let goes = async |stage, by| goes_from(None, stage, by).await;
        let to_lead = || Stage::Lead {
            to: LEAD.into(),
            at: now,
        };
        let card = || Stage::Card { asked: false };
        for line in sparing() {
            let _line = pretend(line);
            assert_eq!(asked(None).3, None);
            assert!(!goes(to_lead(), LEAD).await && !goes(to_lead(), ROOT).await);
            assert!(!goes(card(), ROOT).await);
            assert!(goes(Stage::GivenUp { at: now }, ROOT).await);
            let at = now - GIVEN_UP_FOR;
            assert!(!goes(Stage::GivenUp { at }, ROOT).await);
            // A path is one place on one host: only this host's own spawn made the tree here.
            let needs = |from| {
                let (_d, tree, s, _) = asked(Some(from));
                crate::retire::old_here(&s, "h", &tree).is_some()
            };
            assert!(needs("other") && !needs("h"));
            assert_eq!(asked(Some("other")).3, None);
            assert!(!goes_from(Some("other"), card(), ROOT).await);
            assert!(!goes_from(Some("other"), to_lead(), LEAD).await);
            assert_eq!(asked(Some("h")).3.as_deref(), Some(LEAD));
        }
        let _line = fleet_was_first();
        assert_eq!(asked(None).3.as_deref(), Some(LEAD));
        assert!(goes(to_lead(), LEAD).await && goes(card(), ROOT).await);
    }

    /// #2968: the trees from before the fleet leave a card that was open when the host was
    /// updated, and a number still means the tree the person saw under it.
    #[test]
    fn an_old_tree_leaves_the_card_and_an_answer_to_the_card_that_listed_it_counts() {
        let now = Utc::now();
        let old = |path: &str| Tree {
            old: true,
            ..tree(path, None, None)
        };
        let trees = [old("/w/a"), tree("/w/b", None, None), old("/w/c")];
        let all = ["/w/a", "/w/b", "/w/c"];
        let ledger = |raised| Ledger {
            trees: all
                .map(|p| (p.to_string(), Stage::Card { asked: true }))
                .into(),
            raised: Some(raised),
            applied: None,
        };
        let open = card("c1", &all, None);
        let (steps, after) = plan(&trees, ledger(now), Some(&open), now);
        assert_eq!(steps, [], "within the hour the open card stands");
        let given = card("c1", &all, Some("give up 2; keep 3"));
        let (_, after) = plan(&trees, after, Some(&given), now);
        assert_eq!(after.trees["/w/a"], Stage::Card { asked: true });
        assert_eq!(after.trees["/w/b"], Stage::GivenUp { at: now });
        assert_eq!(after.trees["/w/c"], Stage::Kept);

        let past = now - CARD_EVERY * 2;
        let (steps, _) = plan(&trees, ledger(past), Some(&open), now);
        let next = Step::Raise(vec!["/w/b".into()]);
        assert_eq!(steps, [Step::Withdraw("c1".into()), next]);
        let (steps, _) = plan(&[old("/w/a")], ledger(past), Some(&open), now);
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
        // One the person gave up on the old card may still go.
        let given = card("c1", &all, Some("give up 1"));
        let (_, after) = plan(&trees, ledger(past), Some(&given), now);
        assert_eq!(after.trees["/w/a"], Stage::GivenUp { at: now });
        // It stays so, for `doctor`: it comes back on no card.
        let (steps, after) = plan(&trees[..1], after, None, now + GIVEN_UP_FOR * 2);
        assert_eq!(steps, []);
        assert_eq!(after.trees["/w/a"], Stage::GivenUp { at: now });
    }

    #[test]
    fn answers_name_trees_by_their_number() {
        let l: Vec<String> = ["/w/a", "/w/b"].map(String::from).into();
        let all = |keep| vec![("/w/a".to_string(), keep), ("/w/b".to_string(), keep)];
        assert_eq!(verdicts("keep all", &l), all(true));
        assert_eq!(verdicts("give up 1, 2", &l), all(false));
        assert!(verdicts("keep 3; keep 0; look later", &l).is_empty());
        let one = |a: bool, b: bool| vec![("/w/a".to_string(), a), ("/w/b".to_string(), b)];
        assert_eq!(verdicts("keep 1, give up 2", &l), one(true, false));
        assert_eq!(verdicts("Keep 1 and give up 2.", &l), one(true, false));
        assert_eq!(verdicts("give up 1, keep 2", &l), one(false, true));
        for nothing in [
            "keep all except 2",
            "do not keep 1",
            "keep 1, not give up 2",
            "give up",
            "keep 1; give up 1",
        ] {
            assert!(verdicts(nothing, &l).is_empty(), "{nothing}");
        }
        assert_eq!(
            verdicts("keep all; give up 2", &l),
            [("/w/a".to_string(), true)],
            "2 is said both ways"
        );
    }

    fn event(id: &str, mins: i64, kind: ActorKind, body: Known, re: Option<&str>) -> Event {
        let actor = Actor {
            kind,
            id: "host:h".into(),
        };
        let mut e = Envelope::new(actor, "p", body);
        if let Some(re) = re {
            e = e.re(re);
        }
        e.id = id.into();
        e.ts = DateTime::from_timestamp(1_000_000 + mins * 60, 0).unwrap();
        e.into_event()
    }

    #[test]
    fn the_card_read_back_is_this_hosts_latest_with_the_trees_it_was_written_with() {
        let paths: Vec<String> = ["/w/a b", "/w/c"].map(String::from).into();
        let text = question(&State::default(), "h", &paths, &[]);
        assert_eq!(listed(&text), paths, "{text}");

        let mut s = State::default();
        let raised = |id: &str, mins, host: &str| {
            let body = Known::AskRaised(AskRaised {
                question: text.clone(),
                cause: Some(cause(host)),
                options: options(2),
                recommendation: None,
                context: None,
                note_options: vec![],
                not_urgent: false,
                lead: None,
                reference: None,
                rule: None,
                why: None,
                addressee: None,
                passes: vec![],
                merge_yes: None,
                builds: None,
            });
            event(id, mins, ActorKind::Host, body, None)
        };
        assert_eq!(card_of(&s, "h"), None);
        s.apply(&raised("c1", 0, "h"));
        s.apply(&raised("c2", 1, "h"));
        s.apply(&raised("x1", 2, "other"));
        let got = card_of(&s, "h").unwrap();
        assert_eq!(
            (got.id.as_str(), got.open, got.pending),
            ("c2", true, false)
        );
        assert_eq!(got.answer, None);

        let held = Known::AnswerHeld(AnswerHeld {
            answer: "keep all".into(),
            approve: false,
            replaces: None,
            press: "p".into(),
            until: Utc::now(),
            avoidable: None,
        });
        s.apply(&event("h1", 3, ActorKind::Human, held, Some("c2")));
        let got = card_of(&s, "h").unwrap();
        assert_eq!((got.open, got.pending), (false, true));

        let answered = Known::AskAnswered(AskAnswered {
            rule: None,
            why: None,
            answer: "keep all".into(),
            approve: false,
            approves: None,
            msg: "m".into(),
            avoidable: None,
        });
        s.apply(&event("a1", 4, ActorKind::Human, answered, Some("c2")));
        let got = card_of(&s, "h").unwrap();
        assert_eq!((got.open, got.pending), (false, false));
        assert_eq!(got.answer.as_deref(), Some("keep all"));
    }

    #[test]
    fn a_maker_is_asked_only_while_up_and_the_lead_either_way() {
        const MAKER: &str = "agent:h/s/dv-1";
        const LEAD: &str = "agent:h/s/lead";
        let up = |agent: &str| {
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            })
        };
        let role = Known::AgentRole(AgentRole {
            agent: MAKER.into(),
            level: Some(Level::Implementer),
            lead: Some(LEAD.into()),
            domain: None,
        });
        let mut s = State::default();
        for (i, body) in [up(MAKER), up(LEAD), role].into_iter().enumerate() {
            s.apply(&event(&format!("e{i}"), 0, ActorKind::Host, body, None));
        }
        let lead = Some(LEAD.to_string());
        let ask = |s: &State, dir: &str| who(s, "h", &format!("/w/{dir}"), "/src/r", Utc::now());
        assert_eq!(ask(&s, "shots-dv-1"), (Some(MAKER.into()), lead.clone()));
        assert_eq!(ask(&s, "unnamed"), (None, None));
        let down = Known::AgentDown(AgentDown {
            agent: MAKER.into(),
            reason: None,
            session: None,
        });
        s.apply(&event("d", 1, ActorKind::Host, down, None));
        assert_eq!(ask(&s, "shots-dv-1"), (None, lead.clone()));
        // Its name now.
        s.renamed.insert(MAKER.into(), LEAD.into());
        assert_eq!(ask(&s, "shots-dv-1").0, lead);
    }

    #[test]
    fn a_gone_maker_is_followed_by_the_repositorys_domain_lead() {
        const OLD: &str = "agent:h/s/o-r-lead";
        const OTHER: &str = "agent:h/s/o-r";
        const NEW: &str = "agent:h/s/r";
        let role = |agent: &str, level| {
            Known::AgentRole(AgentRole {
                agent: agent.into(),
                level: Some(level),
                lead: None,
                domain: Some("o/r".into()),
            })
        };
        let up = |agent: &str| {
            Known::AgentUp(AgentUp {
                agent: agent.into(),
                host: "h".into(),
                kind: None,
                state: AgentState::Working,
                pane: None,
            })
        };
        let mut s = State::default();
        let down = Known::AgentDown(AgentDown {
            agent: OLD.into(),
            reason: None,
            session: None,
        });
        let log = [
            up(OTHER),
            up(OLD),
            down,
            up(NEW),
            role(NEW, Level::DomainLead),
        ];
        for (i, body) in log.into_iter().enumerate() {
            s.apply(&event(&format!("e{i}"), 0, ActorKind::Host, body, None));
        }
        // `o-r-lead` is that agent's own name, though `o-r` claims it too.
        assert_eq!(maker_of(&s, "/w/o-r-lead").as_deref(), Some(OLD));
        assert_eq!(
            who(&s, "h", "/w/o-r-lead", "/src/r", Utc::now()),
            (None, Some(NEW.into()))
        );
        assert_eq!(
            who(&s, "h", "/w/unnamed", "/src/r", Utc::now()),
            (None, Some(NEW.into()))
        );
        assert_eq!(
            who(&s, "h", "/w/unnamed", "/src/else", Utc::now()),
            (None, None)
        );
    }

    #[test]
    fn a_new_tree_waits_for_its_mark_and_a_known_one_does_not() {
        let d = tempfile::tempdir().unwrap();
        let gitdir = d.path().join("gitdir");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(
            d.path().join(".git"),
            format!("gitdir: {}", gitdir.display()),
        )
        .unwrap();
        let tree = d.path().to_str().unwrap();
        let made = crate::sweep::made_at(tree).unwrap();
        assert!(!settled(tree, false, made + SETTLE - Wait::from_secs(1)));
        assert!(settled(tree, false, made + SETTLE));
        assert!(settled(tree, true, made));
    }

    /// #1970: of a checkout's ownerless trees, the gate's own two are asked about by nobody. A
    /// tree that only has such a name, or that begins with one, is asked about as any other. A
    /// real checkout as the scan reads it, under a link, as macOS spells its temp folder.
    #[tokio::test]
    async fn the_merge_gates_own_trees_are_not_asked_about() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("real")).unwrap();
        std::os::unix::fs::symlink(d.path().join("real"), d.path().join("link")).unwrap();
        let root = d.path().join("real").canonicalize().unwrap();
        let repo = root.join("co");
        std::fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            let ran = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(ran.status.success(), "git {args:?}: {ran:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "maintenance.auto", "false"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        for name in [
            "merge-gate.result",
            "merge-gate.replay",
            "merge-gate.result-mine",
            "else/merge-gate.result",
            "mine",
        ] {
            let path = root.join(name).display().to_string();
            git(&["worktree", "add", "-q", "--detach", &path]);
        }
        let mut s = State::default();
        let seen = crate::scan::worktrees("h", repo.to_str().unwrap(), None).await;
        let seen = seen.map(|s| s.states);
        for (i, w) in seen.unwrap().into_iter().enumerate() {
            let body = Known::WorktreeState(w);
            s.apply(&event(&format!("t{i}"), 0, ActorKind::Host, body, None));
        }
        let mut asked: Vec<&str> = asked_about(&s, "h")
            .iter()
            .filter_map(|w| w.state.path.strip_prefix(root.to_str()?))
            .collect();
        asked.sort_unstable();
        assert_eq!(
            asked,
            [
                "/else/merge-gate.result",
                "/merge-gate.result-mine",
                "/mine"
            ]
        );
        // A checkout connected by another spelling is the same checkout.
        assert!(crate::merge::is_gate_tree(
            d.path().join("link/co").to_str().unwrap(),
            root.join("merge-gate.replay").to_str().unwrap(),
        ));
        // The script makes the trees the pass leaves alone.
        let script = include_str!("../scripts/merge-gate.sh");
        for path in ["/merge-gate.result\"", "/merge-gate.replay\""] {
            assert!(script.contains(path), "{path}");
        }
    }

    #[test]
    fn a_move_the_table_does_not_list_is_refused() {
        let now = Utc::now();
        let lead = Stage::Lead {
            to: "l".into(),
            at: now,
        };
        assert!(may(None, &lead));
        assert!(!may(Some(&Stage::Card { asked: true }), &lead));
        assert!(may(Some(&Stage::Card { asked: false }), &lead));
        assert!(!may(Some(&Stage::Kept), &Stage::Card { asked: true }));
        assert!(!may(None, &Stage::Kept));
    }

    /// #3100: with every file on the default branch the maker and the lead are still asked, and no
    /// card comes: it may be somebody's, and is nothing for a person to decide.
    #[test]
    fn a_tree_the_default_branch_has_asks_its_maker_and_lead_and_raises_no_card() {
        let t0 = Utc::now();
        let landed = |maker, lead| Tree {
            look: Look::Landed,
            ..tree("/w/a", maker, lead)
        };
        let both = [landed(Some("m"), Some("l"))];
        let (steps, l) = plan(&both, Ledger::default(), None, t0);
        assert_eq!(steps, [ask("m", "/w/a", false)]);
        let (steps, l) = plan(&both, l, None, t0 + ANSWER_IN);
        assert_eq!(steps, [ask("l", "/w/a", true)]);
        let late = t0 + Duration::days(2);
        let (steps, l) = plan(&both, l, None, late);
        assert!(steps.is_empty(), "{steps:?}");
        assert!(matches!(l.trees["/w/a"], Stage::Lead { .. }));
        // One file differs since: the card is due at once.
        let (steps, _) = plan(&[tree("/w/a", Some("m"), Some("l"))], l, None, late);
        assert_eq!(steps, [raise(&["/w/a"])]);

        // Nobody to ask: no card, and no entry an answer could be read from.
        let (steps, l) = plan(&[landed(None, None)], Ledger::default(), None, t0);
        assert!(steps.is_empty() && l.trees.is_empty(), "{steps:?}");

        // On the card already, it leaves it.
        let (_, l) = plan(&[tree("/w/a", None, None)], Ledger::default(), None, t0);
        let open = card("c1", &["/w/a"], None);
        let (steps, _) = plan(&[landed(None, None)], l, Some(&open), late);
        assert_eq!(steps, [Step::Withdraw("c1".into())]);
    }

    /// #3100: what the question takes for the default branch's, and that it asks anew once that
    /// branch is another one.
    #[tokio::test]
    async fn a_look_finds_a_tree_the_default_branch_has_and_forgets_it_once_that_moves() {
        use crate::sweep::deletions::tests::{ago, git_at, many, tree_at};
        let look = async |co: &Path, tree: &Path, landed: bool| {
            let path = tree.display().to_string();
            let body = serde_json::json!({
                "host": "h", "path": path, "repo": co, "head": "a", "unpushed": 0, "dirty": 0,
                "files": [], "last_commit": "2026-01-01T00:00:00Z",
            });
            let body = Known::WorktreeState(serde_json::from_value(body).unwrap());
            let mut s = State::default();
            s.apply(&event("t", 0, ActorKind::Host, body, None));
            let late = tokio::time::Instant::now() + Wait::from_secs(60);
            settles(&s, "h", &[(&path, "a")], late, landed).await
        };
        for (n, want) in [(0, Look::Landed), (3, Look::Landed)] {
            let (_d, co, tree) = tree_at("t", ago(7200));
            many(&co, &tree, n);
            assert_eq!(
                look(&co, &tree, false).await,
                [Look::Unsettled],
                "not asked"
            );
            assert_eq!(look(&co, &tree, true).await, [want], "{n} files");
        }
        let (_d, co, tree) = tree_at("t", ago(7200));
        many(&co, &tree, 3);
        assert_eq!(look(&co, &tree, true).await, [Look::Landed]);
        // Rewritten within the hour the answer is remembered.
        let back = ["update-ref", "refs/remotes/origin/main", "HEAD~1"];
        git_at(&co, ago(0), &back);
        assert_eq!(look(&co, &tree, true).await, [Look::Unsettled]);

        type Make = fn(&Path, &Path);
        let cases: [(&str, Make); 3] = [
            ("a file that differs", |_, t| {
                std::fs::write(t.join("many/0"), "mine\n").unwrap();
            }),
            ("a commit on no remote", |_, t| {
                let args = ["commit", "-q", "--allow-empty", "-m", "mine"];
                git_at(t, ago(7200), &args);
            }),
            // The cleanup never takes it: it must be seen on the card.
            ("a lock that does not say whose it is", |_, t| {
                let gitdir = crate::scan::worktree_gitdir(&t.to_string_lossy()).unwrap();
                std::fs::write(gitdir.join("locked"), "mine").unwrap();
            }),
        ];
        for (what, make) in cases {
            let (_d, co, tree) = tree_at("t", ago(7200));
            many(&co, &tree, 3);
            make(&co, &tree);
            assert_eq!(look(&co, &tree, true).await, [Look::Unsettled], "{what}");
        }
    }

    /// #3100: the card names the file that keeps a tree, on its tree's one line.
    #[tokio::test]
    async fn the_card_names_the_files_the_default_branch_lacks() {
        use crate::sweep::deletions::tests::{ago, many, tree_at};
        let (_d, co, tree) = tree_at("t", ago(7200));
        many(&co, &tree, 3);
        std::fs::write(tree.join("many/1"), "mine\n").unwrap();
        std::fs::write(tree.join("x\n9. y | z"), "mine\n").unwrap();
        let paths = vec![tree.display().to_string()];
        let text = question(&State::default(), "h", &paths, &walk(paths.clone()).await);
        assert!(text.contains("; not on the default branch: "), "{text}");
        assert!(text.contains("x?9. y | z"), "{text}");
        assert_eq!(listed(&text), paths, "{text}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    /// #3301: a "keep" counts from the record of any fleet here, and from the answer before a pass
    /// wrote it down. A record that is missing keeps nothing; a torn one is an error.
    #[test]
    fn what_a_person_kept_is_read_from_every_record_and_the_latest_answer() {
        let d = tempfile::tempdir().unwrap();
        let dirs: Vec<PathBuf> = ["one", "two", "none"].map(|n| d.path().join(n)).into();
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
        }
        let save = |dir: &Path, ledger: &Ledger| {
            std::fs::write(dir.join(LEDGER), serde_json::to_string(ledger).unwrap()).unwrap();
        };
        let mut two = Ledger::default();
        two.trees.insert("/w/two".into(), Stage::Kept);
        two.trees
            .insert("/w/asked".into(), Stage::Card { asked: true });
        save(&dirs[1], &two);

        let mut s = State::default();
        let raised = Known::AskRaised(
            serde_json::from_value(serde_json::json!({
                "question": "Whose?\n1. /w/a | 1 MB\n2. /w/b | 1 MB", "cause": cause("h"),
                "options": options(2),
            }))
            .unwrap(),
        );
        s.apply(&event("c1", 1, ActorKind::Host, raised, None));
        let set = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<BTreeSet<_>>();
        let kept = |s: &State| kept_in(&dirs, &[s], "h").unwrap();
        assert_eq!(kept(&s), set(&["/w/two"]), "not answered yet");
        let answer = serde_json::json!({"answer": "keep 1; give up 2", "msg": "m"});
        let answer = Known::AskAnswered(serde_json::from_value(answer).unwrap());
        s.apply(&event("c2", 2, ActorKind::Human, answer, Some("c1")));
        assert_eq!(kept(&s), set(&["/w/a", "/w/two"]));
        // Once it is on a record that alone counts: the tree may be gone and made again.
        let one = Ledger {
            applied: Some("c1".into()),
            ..Ledger::default()
        };
        save(&dirs[0], &one);
        assert_eq!(kept(&s), set(&["/w/two"]));

        assert!(findings(&s, "h", &dirs[1]).is_empty());
        assert!(
            findings(&State::default(), "h", &dirs[2]).is_empty(),
            "it never asked"
        );
        assert_eq!(findings(&s, "h", &dirs[2]).len(), 1, "its record is gone");

        std::fs::write(dirs[0].join(LEDGER), "{").unwrap();
        let err = kept_in(&dirs, &[&s], "h").unwrap_err();
        let torn = findings(&s, "h", &dirs[0]);
        let file = dirs[0].join(LEDGER).display().to_string();
        assert!(
            err.contains(&file) && torn[0].detail.contains(&file),
            "{torn:?}"
        );
    }

    /// #3100: the card is no urgent question, and its choices are the ones it always had.
    #[tokio::test]
    async fn the_card_is_not_urgent_and_offers_what_it_always_did() {
        let dir = tempfile::tempdir().unwrap();
        let (host, _fake) = crate::host::tests::fake_host_with_hub(dir.path()).await;
        super::raise(host.clone(), vec!["/w/a".into()]).await;
        let view = host.view().unwrap();
        let ask = view.state.asks.values().next().unwrap().ask();
        assert!(ask.not_urgent);
        assert_eq!(
            ask.options,
            ["keep all", "give up all", "keep 1", "give up 1"]
        );
    }

    /// The record of a fleet whose person keeps `path`.
    pub(crate) fn a_ledger_keeping(path: &str) -> String {
        let mut ledger = Ledger::default();
        ledger.trees.insert(path.into(), Stage::Kept);
        serde_json::to_string(&ledger).unwrap()
    }
}
