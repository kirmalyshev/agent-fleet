//! Which instances of this machine still count as a fleet once `setup --remove` is through
//! (#2968). Only when none does is it written down that the fleet was taken away.

use std::path::Path;

use super::made::Made;
use super::shift::At;
use super::{listens, run};
use crate::client::Paths;
use crate::fleet_config::host_runs;
use crate::since;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Why {
    Runs,
    /// `setup` made it, and it was not removed.
    SetUp,
    /// A host ran in it and `setup` never did: nothing says that it is over.
    ByHand,
    Unread,
}

impl Why {
    fn said(self) -> &'static str {
        match self {
            Why::Runs => "its hub or host runs",
            Why::SetUp => "setup's panes or services of it are still on record",
            Why::ByHand => "it was started without setup, so nothing says that it is over",
            Why::Unread => "its folder cannot be read",
        }
    }
}

fn look(name: &str, dir: &Path) -> anyhow::Result<Option<Why>> {
    let paths = Paths { dir: dir.into() };
    if host_runs(dir)?
        || (paths.hub_db().try_exists()?
            && paths.hub_file().try_exists()?
            && paths.hub_url(name).is_some_and(|hub| listens(&hub)))
    {
        return Ok(Some(Why::Runs));
    }
    if !Made::load(dir)?.panes.is_empty()
        || !run::services(dir)?.units.is_empty()
        || run::stands(dir)? != At::Panes
    {
        return Ok(Some(Why::SetUp));
    }
    Ok((paths.replica().try_exists()? && !run::recorded(dir)?).then_some(Why::ByHand))
}

/// Every instance that still counts, the one at `data_dir` (`name`) included; `None` when the
/// instances cannot be listed.
fn still_in(base: &Path, name: &str, data_dir: &Path) -> Option<Vec<(String, Why)>> {
    let own = crate::scan::real(&data_dir.to_string_lossy());
    let mut all = Paths::instance_dirs_in(base)?;
    all.retain(|(_, dir)| *dir != own);
    all.insert(0, (name.to_string(), own));
    let why = |name: &str, dir: &str| look(name, Path::new(dir)).unwrap_or(Some(Why::Unread));
    Some(
        all.into_iter()
            .filter_map(|(name, dir)| {
                let why = why(&name, &dir)?;
                Some((name, why))
            })
            .collect(),
    )
}

/// The last act of a removal that went through: writes down that the fleet is gone, or gives the
/// line that says why it is not.
pub(super) fn removed(name: &str, data_dir: &Path) -> anyhow::Result<Option<String>> {
    let Some(still) = still_in(&since::base(data_dir), name, data_dir) else {
        return Ok(Some(
            "\nThis computer still counts as one with a fleet: its instances cannot be listed."
                .into(),
        ));
    };
    if still.is_empty() {
        since::taken_away(data_dir)?;
        return Ok(None);
    }
    let named: Vec<String> = still
        .iter()
        .map(|(name, why)| format!("  instance `{name}`: {}", why.said()))
        .collect();
    Ok(Some(format!(
        "\nThis computer still counts as one with a fleet:\n{}",
        named.join("\n")
    )))
}

/// What `doctor` adds to its line: the instances no `setup --remove` can end.
pub(crate) fn by_hand(name: &str, data_dir: &Path) -> Option<String> {
    let still = still_in(&since::base(data_dir), name, data_dir)?;
    said_by_hand(&still)
}

fn said_by_hand(still: &[(String, Why)]) -> Option<String> {
    const SHOWN: usize = 3;
    let names: Vec<String> = still
        .iter()
        .filter(|(_, why)| *why == Why::ByHand)
        .map(|(name, _)| format!("`{name}`"))
        .collect();
    let more = match names.len().saturating_sub(SHOWN) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    let shown = &names[..names.len().min(SHOWN)];
    (!names.is_empty()).then(|| {
        format!(
            "; `setup --remove` leaves it so because of what was started without setup and does \
             not run: {}{more}",
            shown.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instance_counts_until_setup_took_it_away() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path();
        let own = base.join("instances/own");
        std::fs::create_dir_all(&own).unwrap();
        let still = || still_in(base, "own", &own).unwrap();
        assert_eq!(still(), []);

        // Its log and the record of a setup that was removed stay: gone.
        std::fs::write(own.join("replica.db"), "").unwrap();
        std::fs::write(own.join("setup-record.json"), "{}").unwrap();
        assert_eq!(still(), []);

        let other = base.join("instances/other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("replica.db"), "").unwrap();
        assert_eq!(still(), [("other".to_string(), Why::ByHand)]);
        assert!(said_by_hand(&still()).unwrap().ends_with("run: `other`"));

        std::fs::write(other.join("setup-record.json"), "{").unwrap();
        assert_eq!(still(), [("other".to_string(), Why::Unread)]);
        assert_eq!(said_by_hand(&still()), None);

        std::fs::write(other.join("setup-record.json"), "{}").unwrap();
        let pane = r#"{"panes":[{"role":"host","pane":"p","workspace":"w"}]}"#;
        std::fs::write(other.join("setup.json"), pane).unwrap();
        assert_eq!(still(), [("other".to_string(), Why::SetUp)]);

        std::fs::write(other.join("setup.json"), "{}").unwrap();
        let _held = crate::lock::lock_blocking(&other.join("served-repos.lock")).unwrap();
        assert_eq!(still(), [("other".to_string(), Why::Runs)]);
    }

    #[test]
    fn many_instances_are_counted_not_listed() {
        let all: Vec<_> = (0..5).map(|n| (n.to_string(), Why::ByHand)).collect();
        assert!(said_by_hand(&all).unwrap().ends_with("`2` and 2 more"));
    }
}
