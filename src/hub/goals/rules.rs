//! The board's Rules screen of one repository (#2823): who says yes to its merges and who
//! decides what. It reads what `agent-fleet repo rules` reads, from the repository's checkout on
//! this machine and the machine's own settings, and writes nothing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::Extension;
use axum::extract::{Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::super::{Scope, Shared, error, operator_only, reject};
use crate::fleet_config::MergeMode;

/// How long one reading is served again.
const KEPT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Rules {
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<Mode>,
    /// The repository's own `mode`, looser than the person's, so it is not taken.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<&'static str>,
    rows: Vec<Line>,
    writes: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Mode {
    word: &'static str,
    /// `repository` or `yours`.
    from: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Line {
    decision: &'static str,
    who: &'static str,
    source: &'static str,
}

/// Readings of the last [`KEPT`], by project.
#[derive(Default)]
pub(crate) struct Readings(std::collections::HashMap<String, (Instant, Rules)>);

fn word(m: MergeMode) -> &'static str {
    match m {
        MergeMode::Ask => "ask",
        MergeMode::Visible => "visible",
        MergeMode::Leads => "leads",
        MergeMode::Never => "never",
    }
}

/// The one connected repository of `project` and its checkout. Two of that name: none, as the
/// board cannot say which is meant.
pub(super) fn connected(machine: &Path, project: &str) -> Option<(String, PathBuf)> {
    let all = crate::fleet_config::registered(machine).ok()?;
    let mut named = (all.into_iter())
        .filter(|(slug, _)| crate::state::task_project(slug).eq_ignore_ascii_case(project));
    let one = named.next()?;
    named.next().is_none().then_some(one)
}

/// What `slug`, checked out at `checkout`, merges by: its fleet.toml as the default branch has
/// it (`origin/HEAD`, as of the last fetch) over the machine's.
fn read(machine: &Path, project: &str, slug: &str, checkout: &Path) -> Result<Rules> {
    let git = |args: &[&str]| crate::worktree::git(checkout, args);
    let path = ".agent-fleet/fleet.toml";
    let on_base = match git(&["rev-parse", "--abbrev-ref", "origin/HEAD"]) {
        Some(base) => git(&["show", &format!("{base}:{path}")]),
        None => std::fs::read_to_string(checkout.join(path)).ok(),
    };
    let theirs = on_base.filter(|s| !crate::fleet_config::is_addition(s));
    let yours = crate::merge::machine_config(Some(machine), slug)?;
    let (merge, asked) = match &theirs {
        Some(src) => {
            let asked = crate::merge::merge_table(src)?
                .get("mode")
                .and_then(toml::Value::as_str)
                .map(MergeMode::of);
            (crate::merge::of_base(src, &yours)?, asked)
        }
        None => (yours.clone(), None),
    };
    let mode = merge.mode().map(|held| Mode {
        word: word(held),
        from: if yours.mode() == Some(held) {
            "yours"
        } else {
            "repository"
        },
    });
    let asked = asked
        .filter(|a| merge.mode().is_some_and(|held| *a < held))
        .map(word);
    let rows = (crate::decide::rows().iter())
        .map(|r| Line {
            decision: r.decision,
            who: r.who.words(),
            source: r.source.words(),
        })
        .collect();
    Ok(Rules {
        project: project.into(),
        mode,
        asked,
        rows,
        writes: crate::writers::WRITERS_ON,
    })
}

#[derive(Deserialize)]
pub(crate) struct RulesQuery {
    project: String,
}

/// `GET /board/goals/rules?project=`: git is run off the hub's lock, and one reading serves a
/// minute.
pub(crate) async fn get_rules(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Query(q): Query<RulesQuery>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let machine = {
        let hub = hub.lock().unwrap();
        if let Some((at, rules)) = hub.rules_read.0.get(&q.project)
            && at.elapsed() < KEPT
        {
            return axum::Json(rules.clone()).into_response();
        }
        hub.machine_dir.clone()
    };
    let project = q.project.clone();
    let read = tokio::task::spawn_blocking(move || {
        let dir = machine?;
        let (slug, checkout) = connected(&dir, &project)?;
        Some(read(&dir, &project, &slug, &checkout))
    })
    .await;
    match read {
        Ok(Some(Ok(rules))) => {
            let mut hub = hub.lock().unwrap();
            let kept = (Instant::now(), rules.clone());
            hub.rules_read.0.insert(q.project, kept);
            axum::Json(rules).into_response()
        }
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            &format!("no repository of {} is connected on the hub", q.project),
        ),
        Ok(Some(Err(e))) => error(StatusCode::CONFLICT, &format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_with(yours: &str, theirs: &str) -> Rules {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("co");
        std::fs::create_dir_all(checkout.join(".agent-fleet")).unwrap();
        std::fs::write(checkout.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        let yours = format!("{yours}\n[repos]\n\"o/shop\" = {:?}\n", checkout);
        std::fs::write(dir.path().join("fleet.toml"), yours).unwrap();
        let (slug, co) = connected(dir.path(), "shop").unwrap();
        read(dir.path(), "shop", &slug, &co).unwrap()
    }

    #[test]
    fn a_rules_screen_says_which_mode_holds_and_where_it_is_set() {
        let got = read_with("[merge]\nmode = \"visible\"", "[merge]\nmode = \"leads\"");
        assert_eq!(
            got.mode.map(|m| (m.word, m.from)),
            Some(("visible", "yours"))
        );
        assert_eq!(got.asked, Some("leads"));
        let got = read_with("[merge]\nmode = \"visible\"", "[merge]\nmode = \"ask\"");
        assert_eq!(
            got.mode.map(|m| (m.word, m.from)),
            Some(("ask", "repository"))
        );
        assert_eq!(got.asked, None);
        let got = read_with("", "");
        assert_eq!((got.mode, got.asked, got.writes), (None, None, false));
        assert_eq!(got.rows.len(), crate::decide::rows().len());
    }
}
