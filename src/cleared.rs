//! What one cleanup removed, by repository and kind, as the code that removed it measured it: what
//! its `disk.freed` records say (#1715). Bytes it did not measure by kind are not in here.

use std::collections::BTreeMap;

use crate::event::{DiskFreed, FreedKinds};
use crate::tmpdir::Sizes;

/// The kind a removal's bytes are.
pub type Kind = fn(&mut FreedKinds) -> &mut u64;

pub const BUILD_OUTPUT: Kind = |k| &mut k.build_output;
pub const CACHES: Kind = |k| &mut k.caches;
pub const TEMPORARY: Kind = |k| &mut k.temporary;
pub const TRANSCRIPTS: Kind = |k| &mut k.transcripts;

fn kinds(k: &mut FreedKinds) -> [&mut u64; 6] {
    [
        &mut k.worktree_files,
        &mut k.build_output,
        &mut k.packages,
        &mut k.caches,
        &mut k.temporary,
        &mut k.transcripts,
    ]
}

/// By the repository the bytes came from; `None` for none or one not known.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Cleared(BTreeMap<Option<String>, FreedKinds>);

impl Cleared {
    pub fn add(&mut self, repo: Option<&str>, kind: Kind, bytes: u64) {
        if bytes > 0 {
            *kind(self.0.entry(repo.map(str::to_string)).or_default()) += bytes;
        }
    }

    /// A removed worktree that freed `total`, of which `built` and `packages` were measured
    /// inside its build and dependency directories.
    pub fn tree(&mut self, repo: Option<&str>, total: u64, built: u64, packages: u64) {
        let built = built.min(total);
        let packages = packages.min(total - built);
        self.add(repo, |k| &mut k.worktree_files, total - built - packages);
        self.add(repo, BUILD_OUTPUT, built);
        self.add(repo, |k| &mut k.packages, packages);
    }

    /// `tree` for a removed tree as it was measured, in disk blocks.
    pub fn tree_freed(&mut self, repo: Option<&str>, s: &Sizes) {
        self.tree(repo, s.disk, s.built.disk, s.packages.disk);
    }

    pub fn absorb(&mut self, other: &Cleared) {
        for (repo, more) in &other.0 {
            let mut more = *more;
            let into = self.0.entry(repo.clone()).or_default();
            for (into, more) in kinds(into).into_iter().zip(kinds(&mut more)) {
                *into += *more;
            }
        }
    }

    /// One record a repository. Together they never say more than `said`, what the notice or
    /// answer they detail says was freed: it is rounded, and may be under the sum measured.
    pub fn records(&self, host: &str, said: u64) -> Vec<DiskFreed> {
        let mut left = said;
        let mut out = Vec::new();
        for (repo, bytes) in &self.0 {
            let mut bytes = *bytes;
            for n in kinds(&mut bytes) {
                *n = (*n).min(left);
                left -= *n;
            }
            if bytes != FreedKinds::default() {
                out.push(DiskFreed {
                    host: host.into(),
                    repo: repo.clone(),
                    bytes,
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_split_a_tree_and_never_say_more_than_was_said() {
        let mut c = Cleared::default();
        c.tree(Some("app"), 100, 60, 30);
        c.add(None, TRANSCRIPTS, 50);
        let mut twice = Cleared::default();
        twice.absorb(&c);
        twice.absorb(&c);
        let got = twice.records("h", 250);
        let sum = |k: FreedKinds| {
            let mut k = k;
            kinds(&mut k).iter().map(|n| **n).sum::<u64>()
        };
        assert_eq!(got.iter().map(|r| sum(r.bytes)).sum::<u64>(), 250);
        let app = got.iter().find(|r| r.repo.is_some()).unwrap().bytes;
        assert_eq!(
            (app.worktree_files, app.build_output, app.packages),
            (20, 120, 10),
            "the last kind is the one cut"
        );
        assert_eq!(c.records("h", 0), []);
    }

    #[test]
    fn a_tree_never_counts_more_than_it_freed_and_nothing_is_an_empty_record() {
        let mut c = Cleared::default();
        c.tree(None, 10, 30, 30);
        assert_eq!(c.records("h", 100)[0].bytes.build_output, 10);
        assert_eq!(c.records("h", 100)[0].bytes.packages, 0);
        assert_eq!(Cleared::default().records("h", 100), []);
    }
}
