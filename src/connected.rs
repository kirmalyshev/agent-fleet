//! Whether a worktree is the fleet's to act on by itself (#3060): in a repository connected on
//! this computer, or made by the fleet or its agent. The host also sees repositories an agent
//! only stood in; what is there is somebody else's.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Context as _;

use crate::sweep::{Keep, Phrase};
use crate::tmpdir::repos;

enum List {
    /// A test that says nothing of connections.
    #[cfg(test)]
    Every,
    /// The git folder of each connected repository: the same from any worktree or symlink.
    Folders(BTreeSet<PathBuf>),
    Unread(String),
}

/// What was read at one moment: read it anew before a removal.
pub(crate) struct Ground {
    list: List,
    /// The trees a spawn on record made here. Before #1830 it left no birth record.
    spawned: BTreeSet<String>,
    /// The remotes of the connected ones, read for a clone under the agents' folders only.
    remotes: OnceLock<BTreeSet<String>>,
}

fn folder(repo: &Path) -> Option<PathBuf> {
    let bare = || repo.join("objects").is_dir().then(|| repo.to_path_buf());
    std::fs::canonicalize(repos::common_dir(repo).or_else(bare)?).ok()
}

/// The remotes of the repository at `folder`, as they are compared: a path by its git folder.
fn remotes(at: &Path) -> BTreeSet<String> {
    let said = |url: String| match Path::new(&url).is_absolute() {
        true => folder(Path::new(&url)).map(|f| f.display().to_string()),
        false => crate::fleet_config::slug_from_url(&url).map(|s| s.to_lowercase()),
    };
    let urls = repos::remotes(at).unwrap_or_default();
    urls.into_iter().filter_map(said).collect()
}

/// The checkout of every repository connected on this machine: the `[repos]` of `own`'s
/// fleet.toml and of every other instance's, and the `--repo` flags of their hosts.
pub(crate) fn list(own: &str) -> anyhow::Result<Vec<PathBuf>> {
    let dirs = crate::client::Paths::instance_dirs().context("the instances cannot be listed")?;
    let instances = dirs.into_iter().map(|(name, data)| {
        let config = crate::fleet_config::machine_dir(&name);
        (PathBuf::from(data), config)
    });
    let mut all = served_by(instances)?;
    if let Some(dir) = crate::fleet_config::machine_dir(own) {
        all.extend(crate::fleet_config::registered(&dir)?.into_values());
    }
    Ok(all)
}

/// What the instances with these data and config folders serve.
fn served_by(
    instances: impl Iterator<Item = (PathBuf, Option<PathBuf>)>,
) -> anyhow::Result<Vec<PathBuf>> {
    let mut all = Vec::new();
    for (data, config) in instances {
        all.extend(crate::fleet_config::served(&data, config.as_deref())?.into_values());
    }
    Ok(all)
}

impl Ground {
    /// For a caller with no host at hand. A spawn's own tree is then no proof: it is no extra.
    pub(crate) fn here() -> Self {
        #[cfg(not(test))]
        let list = list("default");
        #[cfg(test)]
        let Some(list) = tests::pretended() else {
            return Self::every();
        };
        Self::new(list, BTreeSet::new())
    }

    /// `list`: the checkouts of every connected repository, of any instance ([`list`]).
    pub(crate) fn new(list: anyhow::Result<Vec<PathBuf>>, spawned: BTreeSet<String>) -> Self {
        Self {
            list: match list {
                Ok(all) => List::Folders(all.iter().filter_map(|c| folder(c)).collect()),
                Err(e) => List::Unread(format!("{e:#}")),
            },
            spawned,
            remotes: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn every() -> Self {
        Self {
            list: List::Every,
            spawned: BTreeSet::new(),
            remotes: OnceLock::new(),
        }
    }

    pub(crate) fn unread(&self) -> bool {
        matches!(self.list, List::Unread(_))
    }

    /// Whether an agent's lock goes on the tree that holds `place`. It protects, so an
    /// unreadable list takes none away.
    pub(crate) fn may_lock(&self, place: &str) -> bool {
        self.unread() || self.keeps(place).is_none()
    }

    /// Whether the repository of the checkout or worktree at `place` is connected, or is an
    /// agents' clone of one: a gate run over ssh leaves such a clone under their folders.
    pub(crate) fn serves(&self, place: &Path) -> bool {
        let folders = match &self.list {
            #[cfg(test)]
            List::Every => return true,
            List::Folders(folders) => folders,
            List::Unread(_) => return false,
        };
        let Some(at) = folder(place) else {
            return false;
        };
        if folders.contains(&at) {
            return true;
        }
        let known = || {
            let own = folders.iter().map(|f| f.display().to_string());
            own.chain(folders.iter().flat_map(|f| remotes(f))).collect()
        };
        crate::sweep::under_extra_roots(&at)
            && !remotes(&at).is_disjoint(self.remotes.get_or_init(known))
    }

    /// Why the fleet by itself leaves the worktree that holds `place` alone. A bare mark proves
    /// nothing: the host writes one by guess, into a tree an agent stood in or is named like.
    pub(crate) fn keeps(&self, place: &str) -> Option<Keep> {
        if let List::Unread(why) = &self.list {
            let why = format!("the connected repositories are unreadable: {why}");
            return Some(Keep::unproven(why));
        }
        let real = crate::scan::real(place);
        let top = (Path::new(&real).ancestors()).find(|d| d.join(".git").exists());
        let tree = top.map_or(real.clone(), |t| t.display().to_string());
        let ours = self.serves(Path::new(&tree))
            || self.spawned.contains(&tree)
            || crate::born::read(&tree).is_some();
        (!ours).then(|| Keep::quiet(Phrase::NotConnected.text()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        static LIST: std::cell::RefCell<Option<Result<Vec<PathBuf>, String>>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(crate) struct Pretend;

    impl Drop for Pretend {
        fn drop(&mut self) {
            LIST.set(None);
        }
    }

    /// Only `list` is connected on this thread until the value is dropped; without it all is.
    pub(crate) fn pretend(list: Result<Vec<PathBuf>, String>) -> Pretend {
        LIST.set(Some(list));
        Pretend
    }

    pub(crate) fn pretended() -> Option<anyhow::Result<Vec<PathBuf>>> {
        LIST.with_borrow(|l| l.clone().map(|l| l.map_err(anyhow::Error::msg)))
    }

    fn git(at: &Path, args: &[&str]) {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(at)
            .args(args)
            .status()
            .unwrap();
        assert!(done.success(), "{args:?}");
    }

    fn ground(list: &[&Path]) -> Ground {
        let list = list.iter().map(|p| p.to_path_buf()).collect();
        Ground::new(Ok(list), BTreeSet::new())
    }

    #[test]
    fn connected_counts_for_every_tree_and_spelling_of_the_repository_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (co, tree) = crate::host::tests::repo_tree(&root, "a");
        let (other, others) = crate::host::tests::repo_tree(&root, "b");
        let link = root.join("link");
        std::os::unix::fs::symlink(&co, &link).unwrap();
        // The connected checkout may itself be a linked worktree.
        for listed in [&co, &link, &tree] {
            let g = ground(&[listed]);
            assert!(g.serves(&co) && g.serves(&tree), "{listed:?}");
            assert!(!g.serves(&other) && !g.serves(&others), "{listed:?}");
            std::fs::create_dir_all(tree.join("in/side")).unwrap();
            let inside = tree.join("in/side");
            assert!(g.keeps(&inside.to_string_lossy()).is_none());
            let why = g.keeps(&others.to_string_lossy()).unwrap();
            assert_eq!(why.reason(), Phrase::NotConnected.text());
        }
        // One that is gone from disk is no error for the rest.
        assert!(ground(&[&root.join("gone"), &co]).serves(&tree));
    }

    #[test]
    fn a_clone_of_a_connected_repository_is_served_under_the_agents_folders_alone() {
        // Tests' folders are under the temp dir, which is one of them.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (co, _) = crate::host::tests::repo_tree(&root, "a");
        let (other, _) = crate::host::tests::repo_tree(&root, "b");
        let clone = root.join("clone");
        git(&root, &["clone", "-q", co.to_str().unwrap(), "clone"]);
        assert!(ground(&[&co]).serves(&clone));
        assert!(!ground(&[&other]).serves(&clone));
        // By name, however each spells it.
        git(&co, &["remote", "add", "origin", "git@github.com:O/r.git"]);
        let url = ["remote", "set-url", "origin", "https://github.com/o/R"];
        git(&clone, &url);
        assert!(ground(&[&co]).serves(&clone));
    }

    #[test]
    fn what_the_fleet_made_is_its_own_and_with_no_list_nothing_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (_, tree) = crate::host::tests::repo_tree(&root, "a");
        let at = tree.display().to_string();
        crate::sweep::mark(&at, "agent:h/s/x");
        assert!(ground(&[]).keeps(&at).is_some(), "a bare mark is no proof");
        assert!(!ground(&[]).may_lock(&at));
        let spawned = BTreeSet::from([at.clone()]);
        assert!(
            Ground::new(Ok(vec![]), spawned.clone())
                .keeps(&at)
                .is_none()
        );
        let (_, born) = crate::host::tests::repo_tree(&root, "b");
        crate::born::record(&crate::born::Birth {
            path: born.display().to_string(),
            agent: "agent:h/s/x".into(),
            session: None,
            task: None,
            at: chrono::Utc::now(),
            command: None,
        });
        let born = born.display().to_string();
        assert!(ground(&[]).keeps(&born).is_none());
        let unread = Ground::new(Err(anyhow::anyhow!("torn")), spawned);
        for tree in [&at, &born] {
            assert!(unread.keeps(tree).unwrap().contains("torn"));
            assert!(unread.may_lock(tree), "a lock only protects");
        }
    }

    /// #3060: `--repo` connects as `[repos]` does, for the hosts of the other instances too.
    #[tokio::test]
    async fn a_repository_served_by_a_flag_alone_is_connected_for_every_instance() {
        let dir = tempfile::tempdir().unwrap();
        let [flags, toml] = ["flags", "toml"].map(|n| dir.path().join(n));
        let flag = [("o/flag".to_string(), "/co/flag".into())].into();
        let _held = crate::fleet_config::note_flags(&flags, &flag)
            .await
            .unwrap();
        std::fs::create_dir(&toml).unwrap();
        let file = toml.join("fleet.toml");
        std::fs::write(&file, "[repos]\n\"o/toml\" = \"/co/toml\"\n").unwrap();
        let all = || {
            let own = (toml.clone(), Some(toml.clone()));
            served_by([(flags.clone(), None), own].into_iter())
        };
        let want: Vec<PathBuf> = vec!["/co/flag".into(), "/co/toml".into()];
        assert_eq!(all().unwrap(), want);
        std::fs::write(&file, "[repos").unwrap();
        assert!(all().is_err(), "one that cannot be read is no empty one");
    }
}
