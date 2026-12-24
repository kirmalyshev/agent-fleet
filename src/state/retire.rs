//! Worktrees in the reducer: who works in a tree, who holds it, and which tree a closed pane
//! retires.

use super::*;

/// Which agent keeps a worktree from being retired, and the kind of claim it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TreeHolder {
    /// A reviewer working in its author's tree (#569).
    BorrowingReviewer(String),
    /// A newer handoff into the tree, answered or still landing.
    NewerHandoff(String),
    /// An agent up in the tree now.
    UpInTree(String),
}

impl TreeHolder {
    pub(crate) fn agent(&self) -> &str {
        match self {
            Self::BorrowingReviewer(agent) | Self::NewerHandoff(agent) | Self::UpInTree(agent) => {
                agent
            }
        }
    }

    pub(crate) fn why(&self) -> &'static str {
        match self {
            Self::BorrowingReviewer(_) => "a borrowing reviewer",
            Self::NewerHandoff(_) => "a newer handoff to it",
            Self::UpInTree(_) => "up in it",
        }
    }
}

/// Why an agent with a recorded tree has no retire target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RetireBlock {
    /// No answered-ok spawn on this host gave the agent a worktree it owns.
    NoWorktree,
    /// The tree exists in the log, but nothing proves the fleet made it. The path is the
    /// tree the records name — what the retire leaves and says it left (#903).
    NotFleetMade(String),
    /// Another agent still holds the tree.
    Held(TreeHolder),
}

struct RetireTree<'a> {
    mine: &'a Spawn,
    tree: String,
    made: bool,
    holder: Option<TreeHolder>,
}
/// The worktree an agent works in: the deepest one on its host containing its cwd.
pub fn worktree_of<'a>(s: &'a State, a: &Agent) -> Option<(&'a String, &'a Worktree)> {
    containing(s, &a.host, a.usage.as_ref()?.cwd.as_deref()?)
}

/// The deepest known worktree on `host` containing `dir`.
fn containing<'a>(s: &'a State, host: &str, dir: &str) -> Option<(&'a String, &'a Worktree)> {
    s.worktrees
        .iter()
        .filter(|(_, w)| {
            w.state.host == host
                && (dir == w.state.path || dir.starts_with(&format!("{}/", w.state.path)))
        })
        .max_by_key(|(_, w)| w.state.path.len())
}

// How many times this thread walked the fleet in `workers`, for the tests of its callers.
#[cfg(test)]
thread_local!(pub(crate) static WORKER_WALKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

/// Worktree key → the live agents that work in it: their cwd is in it, or they were spawned into
/// it (`State::assigned_worktrees`). Neither `forgotten` nor `dev clean` touches these.
pub fn workers(s: &State) -> BTreeMap<String, Vec<String>> {
    #[cfg(test)]
    WORKER_WALKS.with(|n| n.set(n.get() + 1));
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut add = |key: String, id: &str| {
        let v = out.entry(key).or_default();
        if !v.iter().any(|a| a == id) {
            v.push(id.to_string());
        }
    };
    for (id, a) in &s.agents {
        if let Some((key, _)) = worktree_of(s, a) {
            add(key.clone(), id);
        }
    }
    let hosts: std::collections::BTreeSet<&String> = s.agents.values().map(|a| &a.host).collect();
    for host in hosts {
        for (id, tree) in s.assigned_worktrees(host) {
            if let Some(t) = tree {
                let key = containing(s, host, &t)
                    .map_or_else(|| crate::state::worktree_key(host, &t), |(k, _)| k.clone());
                add(key, &id);
            }
        }
    }
    out
}
/// The reviewer spawn at the root of `sp`'s handoff chain when it borrows its author's tree.
pub(crate) fn borrowed_root<'a>(
    s: &'a State,
    sp: &'a crate::state::Spawn,
) -> Option<&'a crate::state::Spawn> {
    let mut at = sp;
    loop {
        if made(at) && at.request.worktree.is_some() {
            return Some(at);
        }
        // Each step goes to an older spawn, so the walk ends. Only a replacement proven by
        // its target incarnation's handoff inherits what the target borrowed.
        at = s.handoff_target(at).map(|(_, sp)| sp)?;
    }
}

/// Whether `sp` is a reviewer that works in its author's tree (#569), or a handoff of one
/// (`replaces`, followed back through the fold): that borrowed tree is the author's, never the
/// reviewer's to retire or to be counted against. A fresh reviewer owns its own tree (#616).
pub fn borrowed(s: &State, sp: &crate::state::Spawn) -> bool {
    borrowed_root(s, sp).is_some()
}
/// `retire.requested.rule` of a retire the idle policy asks for.
pub const AUTO_RETIRE_RULE: &str = "idle.auto_retire";

/// `retire.requested.rule` of the retire a host asks for an implementer once its task ended
/// (#903): asked once its pane sat quiet (`idle::QUIET_BEFORE_RETIRE`), unless `[idle]
/// auto_retire = false`; the host's own retire decides on the tree's live state and refuses on
/// work left behind.
pub const TASK_ENDED_RULE: &str = "idle.task_ended";

impl State {
    /// The retire request `id`.
    pub(crate) fn retire(&self, id: &str) -> Option<&crate::retire_state::Retire> {
        self.retires.get(id)
    }

    /// Whether the retire request `id` is open.
    pub(crate) fn retire_id_open(&self, id: &str) -> bool {
        self.retire(id).is_some_and(|r| r.open())
    }

    /// Every retire asked of `agent`, open or closed.
    pub(crate) fn retires_of<'a>(
        &'a self,
        agent: &'a str,
    ) -> impl Iterator<Item = &'a crate::retire_state::Retire> {
        self.retires
            .values()
            .filter(move |r| r.request.agent == agent)
    }

    /// Whether a retire of `agent` is still open.
    pub(crate) fn retire_open(&self, agent: &str) -> bool {
        self.retires_of(agent).any(|r| r.open())
    }

    /// Whether a retire removed `agent`: its pane and tree are gone, no newer life replaced it.
    pub(crate) fn retire_removed(&self, agent: &str) -> bool {
        self.retires_of(agent).any(|r| r.removed())
    }

    /// Every retire this `host` was asked to run.
    pub(crate) fn retires_on<'a>(
        &'a self,
        host: &'a str,
    ) -> impl Iterator<Item = &'a crate::retire_state::Retire> {
        self.retires
            .values()
            .filter(move |r| r.request.host == host)
    }

    /// `tree.claim` counts only from the agent it names; the latest claim of a path wins, and
    /// claims older than `TREE_CLAIM_KEPT` age out as one arrives. `fold_one` calls it for this
    /// variant only.
    // A `match`, as every fold has: the dispatch test reads its arms.
    #[allow(clippy::single_match)]
    pub(super) fn fold_retire(&mut self, e: &Event, k: &Known) {
        match k {
            Known::TreeClaim(c) => {
                if e.actor.kind == crate::event::ActorKind::Agent && e.actor.id == c.agent {
                    self.tree_claims.insert(
                        format!("{}:{}", c.host, c.tree),
                        TreeClaimed {
                            agent: c.agent.clone(),
                            since: e.ts,
                        },
                    );
                }
                self.tree_claims
                    .retain(|_, t| e.ts - t.since <= TREE_CLAIM_KEPT);
            }
            _ => {}
        }
    }

    /// The `<host>:<path>` of each tree `agent` claimed on a host other than `host` (#884).
    pub fn claimed_elsewhere(&self, agent: &str, host: &str, now: DateTime<Utc>) -> Vec<String> {
        let here = format!("{host}:");
        self.tree_claims
            .iter()
            .filter(|(k, c)| {
                c.agent == agent && !k.starts_with(&here) && now - c.since <= TREE_CLAIM_KEPT
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// The (repo, worktree, issue) to retire when `agent`'s last pane on `host` closes: the worktree of
    /// its latest answered-ok spawn, if the fleet MADE that tree (some spawn with no `worktree`
    /// in its request answered with it) and no newer spawn handed it to another agent. A handoff
    /// therefore retires nothing until its last agent closes; a spawn into an existing
    /// directory (a main checkout) never retires anything.
    pub fn retire_target(&self, agent: &str, host: &str) -> Option<(String, String, Option<u64>)> {
        let target = self.retire_tree(agent, host)?;
        (target.made && target.holder.is_none()).then(|| {
            (
                target.mine.request.repo.clone(),
                target.tree,
                target.mine.request.issue,
            )
        })
    }

    /// Why `retire_target` finds nothing for `agent` on `host`; `None` when there is a target.
    /// The split is the operator's next step: no tree here, no fleet-made tree, or a named
    /// holder to retire first (#708).
    pub(crate) fn retire_block(&self, agent: &str, host: &str) -> Option<RetireBlock> {
        let Some(target) = self.retire_tree(agent, host) else {
            return Some(RetireBlock::NoWorktree);
        };
        if !target.made {
            return Some(RetireBlock::NotFleetMade(target.tree));
        }
        if let Some(holder) = target.holder {
            return Some(RetireBlock::Held(holder));
        }
        None
    }

    /// The tree `agent`'s latest answered-ok spawn on `host` names, with the fleet-made proof
    /// and the holder that keeps it from being retired.
    fn retire_tree(&self, agent: &str, host: &str) -> Option<RetireTree<'_>> {
        // A failed answer that names a tree is one the spawn's undo could not remove (#196):
        // the tree is still the fleet's, so retire reaches it. No writer sends one yet (the
        // wire rule: readers first); a failed answer without a tree names nothing.
        let ok = |s: &Spawn| s.result().and_then(|r| r.worktree.clone());
        let (mine, tree) = self
            .spawns
            .values()
            .filter(|s| s.request.host == host && s.request.agent == agent)
            .filter_map(|s| ok(s).map(|t| (s, t)))
            .max_by_key(|(s, _)| s.since)?;
        // A READY reviewer works in its author's tree (#569): never its own to retire.
        if crate::state::borrowed(self, mine) {
            return None;
        }
        // A handoff answers the canonical spelling of the tree its request names; an older
        // record may still carry the request's spelling. Follow the replacements back, so the
        // maker's spelling is known however many handoffs ago the spelling changed.
        let mut spellings: HashSet<String> = [Some(tree.clone()), mine.request.worktree.clone()]
            .into_iter()
            .flatten()
            .collect();
        let mut seen: HashSet<&str> = [mine.request.agent.as_str()].into();
        let mut at = mine;
        while at.request.replaces.is_some() {
            let Some((_, prev)) = self.handoff_target(at) else {
                break;
            };
            if !seen.insert(prev.request.agent.as_str()) {
                break;
            }
            let prev_spellings: HashSet<String> = [
                prev.request.worktree.clone(),
                prev.result()
                    .filter(|r| r.ok)
                    .and_then(|r| r.worktree.clone()),
            ]
            .into_iter()
            .flatten()
            .collect();
            // A replacement hands over the tree its request names. Without a shared spelling this
            // is not that chain: importing the record would mark an unrelated tree as fleet-made.
            if spellings.is_disjoint(&prev_spellings) {
                break;
            }
            spellings.extend(prev_spellings);
            at = prev;
        }
        // A path string is only unique on one host: other hosts' spawns prove nothing here.
        let made = self.spawns.values().any(|s| {
            s.request.host == host && s.fleet_made().is_some_and(|w| spellings.contains(w))
        });
        // A borrowed submodule checkout is inside its author's tree (#617): retiring that
        // tree would remove the reviewer's cwd with it, so containment holds it too. The rule is
        // deliberately general, since removing an outer tree removes any nested worktree in it.
        // This is a pure path comparison of what the spawns recorded, not a filesystem lookup;
        // `tree_holder` also treats a reviewer whose spawn says it borrowed this agent's
        // tree as inside it, since canonical and recorded path spellings can differ.
        let holder = self.tree_holder(agent, host, mine.since, |w| {
            let claimed = std::path::Path::new(w);
            spellings
                .iter()
                .any(|tree| claimed.starts_with(std::path::Path::new(tree)))
        });
        Some(RetireTree {
            mine,
            tree,
            made,
            holder,
        })
    }

    /// The newest agent holding a tree `agent` got by its spawn of `since`, if one does. See
    /// `held_by_another` for the claim rules; the value names the agent a refusal must point
    /// at (#708).
    fn tree_holder(
        &self,
        agent: &str,
        host: &str,
        since: DateTime<Utc>,
        names: impl Fn(&str) -> bool,
    ) -> Option<TreeHolder> {
        let mut best: Option<(&Spawn, TreeHolder)> = None;
        for s in self.spawns.values().filter(|s| s.request.host == host) {
            let Some(holder) = self.hold_in_tree(s, agent, since, &names) else {
                continue;
            };
            let newer = match &best {
                None => true,
                Some((at, _)) => {
                    s.since > at.since || s.since == at.since && s.request.agent > at.request.agent
                }
            };
            if newer {
                best = Some((s, holder));
            }
        }
        best.map(|(_, holder)| holder)
    }

    /// `s`'s claim on the tree `agent` got by its spawn of `since`, if it is a holder.
    fn hold_in_tree(
        &self,
        s: &Spawn,
        agent: &str,
        since: DateTime<Utc>,
        names: &impl Fn(&str) -> bool,
    ) -> Option<TreeHolder> {
        if s.request.agent == agent {
            return None;
        }
        let holds = s.stands() && s.trees().any(names);
        let pending = holds && s.result().is_none();
        let in_tree = holds && !pending;
        // A replaced incarnation still up is a leftover a handoff failed to close
        // (#652), not a holder: the chain's last agent owns the tree and retires it.
        let up = self.agents.contains_key(&s.request.agent)
            && self.superseded(&s.request.agent).is_none();
        let borrowed_root = crate::state::borrowed_root(self, s);
        let borrows_agent = borrowed_root
            .and_then(|sp| crate::state::made_parts(&sp.request.why))
            .is_some_and(|(worker, ..)| worker == agent);
        let id = s.request.agent.clone();
        if borrowed_root.is_some() {
            let down = self
                .agents
                .away_since(&s.request.agent)
                .is_some_and(|t| t >= s.answered().unwrap_or(s.since));
            (pending || (in_tree || borrows_agent) && (up || !down))
                .then_some(TreeHolder::BorrowingReviewer(id))
        } else if in_tree && up {
            Some(TreeHolder::UpInTree(id))
        } else {
            (s.since > since && (in_tree || pending)).then_some(TreeHolder::NewerHandoff(id))
        }
    }
}

/// `retire.requested.rule` of the retire a host asks when a reviewer's review is recorded.
pub const RECORDED_RETIRE_RULE: &str = "review.recorded";

#[cfg(test)]
mod old {
    use super::*;
    impl State {
        fn old_retire_tree(&self, agent: &str, host: &str) -> Option<RetireTree<'_>> {
            // A failed answer that names a tree is one the spawn's undo could not remove (#196):
            // the tree is still the fleet's, so retire reaches it. No writer sends one yet (the
            // wire rule: readers first); a failed answer without a tree names nothing.
            let ok = |s: &Spawn| s.result().and_then(|r| r.worktree.clone());
            let (mine, tree) = self
                .spawns
                .values()
                .filter(|s| s.request.host == host && s.request.agent == agent)
                .filter_map(|s| ok(s).map(|t| (s, t)))
                .max_by_key(|(s, _)| s.since)?;
            // A READY reviewer works in its author's tree (#569): never its own to retire.
            if crate::state::borrowed(self, mine) {
                return None;
            }
            // A handoff answers the canonical spelling of the tree its request names; an older
            // record may still carry the request's spelling. Follow the replacements back, so the
            // maker's spelling is known however many handoffs ago the spelling changed.
            let mut spellings: HashSet<String> =
                [Some(tree.clone()), mine.request.worktree.clone()]
                    .into_iter()
                    .flatten()
                    .collect();
            let mut seen: HashSet<&str> = [mine.request.agent.as_str()].into();
            let mut at = mine;
            while at.request.replaces.is_some() {
                let Some((_, prev)) = self.handoff_target(at) else {
                    break;
                };
                if !seen.insert(prev.request.agent.as_str()) {
                    break;
                }
                let prev_spellings: HashSet<String> = [
                    prev.request.worktree.clone(),
                    prev.result()
                        .filter(|r| r.ok)
                        .and_then(|r| r.worktree.clone()),
                ]
                .into_iter()
                .flatten()
                .collect();
                // A replacement hands over the tree its request names. Without a shared spelling this
                // is not that chain: importing the record would mark an unrelated tree as fleet-made.
                if spellings.is_disjoint(&prev_spellings) {
                    break;
                }
                spellings.extend(prev_spellings);
                at = prev;
            }
            // A path string is only unique on one host: other hosts' spawns prove nothing here.
            let made = self.spawns.values().any(|s| {
                s.request.host == host
                    && s.request.worktree.is_none()
                    && !s.request.in_place
                    && ok(s).as_deref().is_some_and(|w| spellings.contains(w))
            });
            // A borrowed submodule checkout is inside its author's tree (#617): retiring that
            // tree would remove the reviewer's cwd with it, so containment holds it too. The rule is
            // deliberately general, since removing an outer tree removes any nested worktree in it.
            // This is a pure path comparison of what the spawns recorded, not a filesystem lookup;
            // `tree_holder` also treats a reviewer whose spawn says it borrowed this agent's
            // tree as inside it, since canonical and recorded path spellings can differ.
            let holder = self.old_tree_holder(agent, host, mine.since, |w| {
                let claimed = std::path::Path::new(w);
                spellings
                    .iter()
                    .any(|tree| claimed.starts_with(std::path::Path::new(tree)))
            });
            Some(RetireTree {
                mine,
                tree,
                made,
                holder,
            })
        }

        fn old_tree_holder(
            &self,
            agent: &str,
            host: &str,
            since: DateTime<Utc>,
            names: impl Fn(&str) -> bool,
        ) -> Option<TreeHolder> {
            let mut best: Option<(&Spawn, TreeHolder)> = None;
            for s in self.spawns.values().filter(|s| s.request.host == host) {
                let Some(holder) = self.old_hold_in_tree(s, agent, since, &names) else {
                    continue;
                };
                let newer = match &best {
                    None => true,
                    Some((at, _)) => {
                        s.since > at.since
                            || s.since == at.since && s.request.agent > at.request.agent
                    }
                };
                if newer {
                    best = Some((s, holder));
                }
            }
            best.map(|(_, holder)| holder)
        }

        fn old_hold_in_tree(
            &self,
            s: &Spawn,
            agent: &str,
            since: DateTime<Utc>,
            names: &impl Fn(&str) -> bool,
        ) -> Option<TreeHolder> {
            if s.request.agent == agent {
                return None;
            }
            let in_tree = s.result().is_some_and(|r| r.ok)
                && (s
                    .result()
                    .and_then(|r| r.worktree.as_deref())
                    .is_some_and(names)
                    || s.request.worktree.as_deref().is_some_and(names));
            let pending = s.result().is_none() && s.request.worktree.as_deref().is_some_and(names);
            // A replaced incarnation still up is a leftover a handoff failed to close
            // (#652), not a holder: the chain's last agent owns the tree and retires it.
            let up = self.agents.contains_key(&s.request.agent)
                && self.superseded(&s.request.agent).is_none();
            let borrowed_root = crate::state::borrowed_root(self, s);
            let borrows_agent = borrowed_root
                .and_then(|sp| crate::state::made_parts(&sp.request.why))
                .is_some_and(|(worker, ..)| worker == agent);
            let id = s.request.agent.clone();
            if borrowed_root.is_some() {
                let down = self
                    .agents
                    .away_since(&s.request.agent)
                    .is_some_and(|t| t >= s.answered().unwrap_or(s.since));
                (pending || (in_tree || borrows_agent) && (up || !down))
                    .then_some(TreeHolder::BorrowingReviewer(id))
            } else if in_tree && up {
                Some(TreeHolder::UpInTree(id))
            } else {
                (s.since > since && (in_tree || pending)).then_some(TreeHolder::NewerHandoff(id))
            }
        }
    }

    /// #1541 slice 2, removed in the next commit.
    #[test]
    fn slice2_a_retire_finds_the_tree_and_holder_as_before() {
        let mut seen = std::collections::BTreeMap::<String, usize>::new();
        let n = crate::tree::grid::each(|s| {
            for agent in ["agent:h/s/a", "agent:h/s/b"] {
                let read = |t: Option<RetireTree<'_>>| {
                    t.map(|t| (t.mine.clone(), t.tree, t.made, t.holder))
                };
                let new = read(s.retire_tree(agent, "h"));
                assert_eq!(new, read(s.old_retire_tree(agent, "h")), "{s:?}");
                let kind = new.map(|(_, _, made, holder)| (made, holder));
                *seen.entry(format!("{kind:?}")).or_default() += 1;
            }
        });
        println!("{n} states: {seen:?}");
        assert!(seen.len() > 6, "{seen:?}");
    }
}
