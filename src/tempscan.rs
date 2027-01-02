//! `doctor`'s temp-dir report (#1179): each folder under the machine's temp roots that holds
//! more than a limit (any directory in a temp root, a stray git worktree among them; Claude's
//! scratchpads `claude-<uid>/s/<id>/scratchpad` have their own finding) with its size, its
//! owner by positive proof, and whether that owner is up. Report only: nothing is removed here.
//!
//! Proof of an owner is one of: a spawn record of this host whose worktree is the folder, or
//! the folder holds the worktree's own Claude scratch name (`transcripts::encode`); a live
//! process whose cwd is inside the folder is reported as holding it. Nothing else names an
//! owner: a folder no proof reaches is `unknown`, never guessed.

use std::path::{Path, PathBuf};

use crate::scan::Procs;
use crate::state::State;

/// Folders smaller than this are not listed unless the machine's `[doctor] temp_min_mb` says so.
pub const TEMP_MIN: u64 = 500 << 20;

/// One listed folder.
#[derive(Debug, PartialEq)]
pub struct TempDir {
    pub path: PathBuf,
    pub bytes: u64,
    /// False: some entry was unreadable, `bytes` is a lower bound.
    pub exact: bool,
    pub owner: Owner,
    /// A git worktree (its `.git` is a file).
    pub worktree: bool,
    /// Live processes with their cwd inside it: `(pid, name)`.
    pub holders: Vec<(u32, String)>,
}

#[derive(Debug, PartialEq)]
pub enum Owner {
    /// A spawn record of this host names it; `up` is whether that agent is up now.
    Agent {
        id: String,
        up: bool,
    },
    Unknown,
}

/// The child directories of `roots` (temp roots, such as `/tmp`) worth listing, symlinks, the
/// fleet's own per-agent dir (`own`) and Claude's per-uid scratch root excluded: scratchpads
/// are `doctor`'s `scratchpad` finding (#1180), not repeated here.
pub fn candidates(roots: &[PathBuf], scratch: &Path, own: Option<&Path>) -> Vec<PathBuf> {
    // Roots may be symlinks (macOS `/tmp` is `/private/tmp`, and both may be listed): every
    // path is compared and kept by its real spelling.
    let real = |p: &Path| PathBuf::from(crate::scan::real(&p.to_string_lossy()));
    let (scratch, own) = (real(scratch), own.map(real));
    let mut out: std::collections::BTreeSet<PathBuf> = Default::default();
    for r in roots {
        for e in std::fs::read_dir(r).into_iter().flatten().flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let d = real(&e.path());
            if d != scratch && !own.as_ref().is_some_and(|o| o.starts_with(&d)) {
                out.insert(d);
            }
        }
    }
    out.into_iter().collect()
}

/// The directories among `cands` over `min` bytes, largest first, each with its owner proof.
pub fn report(s: &State, host: &str, cands: &[PathBuf], min: u64, procs: &Procs) -> Vec<TempDir> {
    // Worktrees this host's spawns were given, by agent id.
    let spawned: Vec<(String, String)> = s
        .spawns
        .iter()
        .filter(|(_, sp)| sp.request.host == host)
        .filter_map(|(_, sp)| {
            let r = sp.result()?;
            Some((r.agent.clone(), r.worktree.clone()?))
        })
        .collect();
    let mut out: Vec<TempDir> = cands
        .iter()
        .filter_map(|p| {
            let (bytes, exact) = crate::tmpdir::size_known(p);
            (bytes > min).then(|| {
                let here = crate::scan::real(&p.to_string_lossy());
                let owner = spawned
                    .iter()
                    .find(|(_, w)| {
                        let w = crate::scan::real(w);
                        w == here
                            || crate::scan::inside(&w, &here)
                            || p.file_name().is_some_and(|n| {
                                *n.to_string_lossy() == crate::transcripts::encode(&w)
                            })
                    })
                    .map_or(Owner::Unknown, |(a, _)| Owner::Agent {
                        id: a.clone(),
                        up: s.agents.contains_key(a),
                    });
                let mut holders: Vec<(u32, String)> = procs
                    .0
                    .iter()
                    .filter(|(_, pr)| {
                        !pr.zombie
                            && pr
                                .cwd
                                .as_deref()
                                .is_some_and(|c| crate::scan::inside(c, &here))
                    })
                    .map(|(&pid, pr)| (pid, pr.name.clone()))
                    .collect();
                holders.sort();
                TempDir {
                    path: p.clone(),
                    bytes,
                    exact,
                    owner,
                    worktree: p.join(".git").is_file(),
                    holders,
                }
            })
        })
        .collect();
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    out
}

/// One line: size, kind, owner and whether it is up, the processes holding it.
pub fn describe(t: &TempDir) -> String {
    let size = format!(
        "{}{:.0} MB{}",
        if t.exact { "" } else { "at least " },
        t.bytes as f64 / (1u64 << 20) as f64,
        if crate::sweep::lies_in_memory(&t.path) {
            " of memory"
        } else {
            ""
        }
    );
    let kind = if t.worktree { " (git worktree)" } else { "" };
    let owner = match &t.owner {
        Owner::Agent { id, up: true } => format!("owner {id}, up"),
        Owner::Agent { id, up: false } => format!("owner {id}, not up"),
        Owner::Unknown => "owner unknown".into(),
    };
    let held = if t.holders.is_empty() {
        String::new()
    } else {
        let n: Vec<String> = t
            .holders
            .iter()
            .take(3)
            .map(|(p, n)| format!("{n} {p}"))
            .collect();
        format!(
            "; held by {}{}",
            n.join(", "),
            if t.holders.len() > 3 { ", ..." } else { "" }
        )
    };
    format!("{size}{kind}, {owner}{held}: {}", t.path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(d: &Path, n: usize) {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("x"), vec![0u8; n]).unwrap();
    }

    #[test]
    fn candidates_are_temp_children_not_scratchpads_or_the_fleets_own() {
        let t = tempfile::tempdir().unwrap();
        let (tmp, scratch) = (t.path().join("tmp"), t.path().join("tmp/claude-1"));
        let own = t.path().join("tmp/own");
        fill(&scratch.join("s/a/scratchpad"), 1); // a scratchpad has its own finding
        fill(&tmp.join("wt"), 1);
        fill(&own, 1);
        std::fs::write(tmp.join("file"), "x").unwrap();
        let want = [PathBuf::from(crate::scan::real(
            &tmp.join("wt").to_string_lossy(),
        ))];
        let got = candidates(std::slice::from_ref(&tmp), &scratch, Some(&own));
        assert_eq!(got, want);
        // A symlinked spelling of the root (macOS `/tmp`) lists nothing twice and still
        // excludes the scratch root and the fleet's own dir.
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&tmp, &link).unwrap();
        let got = candidates(
            &[tmp.clone(), link.clone()],
            &link.join("claude-1"),
            Some(&link.join("own")),
        );
        assert_eq!(got, want);
    }

    #[test]
    fn report_lists_over_the_limit_largest_first_with_proven_owners_only() {
        let t = tempfile::tempdir().unwrap();
        let big = t.path().join("big");
        let small = t.path().join("small");
        let owned = t.path().join("owned");
        fill(&big, 3000);
        fill(&small, 10);
        fill(&owned, 5000);
        std::fs::write(owned.join(".git"), "gitdir: x").unwrap();
        let mut s = State::default();
        let sp = crate::state::Spawn::requested(
            serde_json::from_value(serde_json::json!({
                "name": "n", "agent": "agent:h/s/n", "host": "h", "session": "s",
                "repo": "o/r", "branch": "b", "profile": "p", "brief": "x", "why": "t"
            }))
            .unwrap(),
            "x".into(),
            "p".into(),
            chrono::Utc::now(),
        )
        .with_answer_for_test(
            Some(crate::event::SpawnResult {
                branch: None,
                agent: "agent:h/s/n".into(),
                ok: true,
                pane: None,
                worktree: Some(owned.to_string_lossy().into()),
                error: None,
                model: None,
            }),
            None,
        );
        s.spawns.insert("spawn:1".into(), sp);
        let mut procs = Procs::default();
        procs.0.insert(
            7,
            crate::scan::Proc {
                name: "node".into(),
                cwd: Some(format!("{}/sub", crate::scan::real(&big.to_string_lossy()))),
                ..Default::default()
            },
        );
        let r = report(&s, "h", &[small, big.clone(), owned.clone()], 1000, &procs);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].path, owned);
        assert_eq!(
            r[0].owner,
            Owner::Agent {
                id: "agent:h/s/n".into(),
                up: false
            }
        );
        assert!(r[0].worktree);
        assert_eq!(r[1].owner, Owner::Unknown);
        assert_eq!(r[1].holders, [(7, "node".to_string())]);
        assert!(describe(&r[1]).contains("owner unknown; held by node 7"));
        assert!(describe(&r[0]).contains("owner agent:h/s/n, not up"));
        // another host's spawn proves nothing
        assert_eq!(
            report(&s, "other", &[owned], 1000, &procs)[0].owner,
            Owner::Unknown
        );
    }
}
