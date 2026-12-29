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
use crate::fleet_config::{MergeMode, Role};

/// How long one reading is served again.
const KEPT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Rules {
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<Mode>,
    /// The repository's own `mode`, looser than the person's, so it is not taken. Absent once the
    /// machine's section for the repository has a mode: the person has answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<&'static str>,
    rows: Vec<Line>,
    /// Which model each role starts on. Empty without `[classes]`: the rules alone pick.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    models: Vec<Start>,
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

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Start {
    role: &'static str,
    model: String,
}

/// The roles of the drawn list, as a spawn in `checkout` reads them; a file it cannot read shows
/// none. An implementer's class is the lead's estimate, so no model is named for it.
fn models(machine: &Path, checkout: &Path) -> Vec<Start> {
    let Ok((cfg, _)) = crate::fleet_config::load_in(checkout, Some(machine)) else {
        return Vec::new();
    };
    let all = cfg.models();
    // A model's short word is written as a name; an id stays as it is.
    // `--model=` with nothing after it names no model.
    let model =
        |p: &String| crate::starts::model_of(&cfg.profiles[p].args).filter(|m| !m.is_empty());
    let name = |profile: &String| match model(profile) {
        Some(m) if m.chars().all(|c| c.is_ascii_lowercase()) => {
            m[..1].to_ascii_uppercase() + &m[1..]
        }
        Some(m) => m,
        None => profile.clone(),
    };
    let of = |role: Role| {
        let mut names = Vec::new();
        for n in all
            .iter()
            .find(|m| m.role == role)?
            .profiles
            .iter()
            .map(name)
        {
            if !names.contains(&n) {
                names.push(n);
            }
        }
        (!names.is_empty()).then(|| names.join(", "))
    };
    let lead_picks = (!cfg.classes.is_empty()).then(|| "The lead picks by the task".to_string());
    [
        ("Project lead", of(Role::ProjectLead)),
        ("Goal lead", of(Role::GoalLead)),
        ("Implementer", lead_picks),
        ("Reviewer", of(Role::Reader)),
    ]
    .into_iter()
    .filter_map(|(role, model)| {
        Some(Start {
            role,
            model: model?,
        })
    })
    .collect()
}

/// Readings of the last [`KEPT`], by project; and which projects have a screen, as of the
/// machine's fleet.toml they were read from.
#[derive(Default)]
pub(crate) struct Readings(
    std::collections::HashMap<String, (Instant, Rules)>,
    std::cell::RefCell<Option<(Stamp, std::collections::BTreeSet<String>)>>,
);

/// The file's time and size.
type Stamp = Option<(std::time::SystemTime, u64)>;

impl Readings {
    /// [`connected_projects`], read again only when the file has changed: the board asks every
    /// few seconds, under the hub's lock.
    pub(super) fn connected(&self, machine: &Path) -> std::collections::BTreeSet<String> {
        let stamp = crate::fleet_config::machine_stamp(machine);
        let mut kept = self.1.borrow_mut();
        match &*kept {
            Some((read, projects)) if *read == stamp => projects.clone(),
            _ => {
                let projects = connected_projects(machine);
                *kept = Some((stamp, projects.clone()));
                projects
            }
        }
    }
}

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

/// The projects, in lower case, whose Rules screen answers: what [`connected`] finds, read once
/// for a whole answer of the board.
pub(super) fn connected_projects(machine: &Path) -> std::collections::BTreeSet<String> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for (slug, _) in crate::fleet_config::registered(machine).unwrap_or_default() {
        let project = crate::state::task_project(&slug).to_lowercase();
        *counts.entry(project).or_default() += 1;
    }
    let ones = counts.into_iter().filter(|(_, n)| *n == 1);
    ones.map(|(project, _)| project).collect()
}

/// What `slug`, checked out at `checkout`, merges by, as [`crate::merge::rules::modes`] reads it.
fn read(machine: &Path, project: &str, slug: &str, checkout: &Path) -> Result<Rules> {
    let modes = crate::merge::rules::modes(slug, checkout, machine)?;
    if let Some(e) = modes.unread {
        return Err(e.context(format!("{slug}'s .agent-fleet/fleet.toml")));
    }
    let held = modes.held.as_deref().map(MergeMode::of);
    let mode = held.map(|held| Mode {
        word: word(held),
        from: if modes.yours.as_deref().map(MergeMode::of) == Some(held) {
            "yours"
        } else {
            "repository"
        },
    });
    let asked = (modes.theirs.as_deref().map(MergeMode::of))
        .filter(|a| !modes.own && held.is_some_and(|held| *a < held))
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
        models: models(machine, checkout),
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

    fn git(dir: &Path, args: &[&str]) {
        let mut git = std::process::Command::new("git");
        git.current_dir(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"]);
        assert!(
            git.args(args).output().unwrap().status.success(),
            "{args:?}"
        );
    }

    /// A checkout with an origin whose default branch has `theirs`, and a working tree that says
    /// something else.
    fn read_with(yours: &str, theirs: &str) -> Rules {
        read_of(yours, Some(theirs))
    }

    /// [`read_with`]; no `theirs`: the repository has no fleet.toml at all.
    fn read_of(yours: &str, theirs: Option<&str>) -> Rules {
        let dir = tempfile::tempdir().unwrap();
        let (origin, checkout) = (dir.path().join("origin"), dir.path().join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let file = origin.join(".agent-fleet/fleet.toml");
        match theirs {
            Some(said) => std::fs::write(file, said).unwrap(),
            None => std::fs::write(origin.join("readme"), "shop").unwrap(),
        }
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-q", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let working = "[merge]\nmode = \"never\"";
        if theirs.is_some() {
            std::fs::write(checkout.join(".agent-fleet/fleet.toml"), working).unwrap();
        }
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
        // "Allow it" or "Keep mine" wrote the section: the box is not shown again.
        for said in ["visible", "leads"] {
            let yours =
                format!("[merge]\nmode = \"visible\"\n[merge.repos.\"o/shop\"]\nmode = \"{said}\"");
            let got = read_with(&yours, "[merge]\nmode = \"leads\"");
            assert_eq!(got.asked, None, "{said}");
            assert_eq!(got.mode.map(|m| (m.word, m.from)), Some((said, "yours")));
        }
        let got = read_with("", "");
        assert_eq!((got.mode, got.asked, got.writes), (None, None, false));
        assert_eq!(got.rows.len(), crate::decide::rows().len());
    }

    #[test]
    fn a_rules_screen_names_a_model_by_role_only_with_classes() {
        let profiles = "brief = \"b.md\"\n[profiles.big]\nkind = \"claude\"\nargs = [\"--model\", \"opus\"]\n\
                        [profiles.mid]\nkind = \"codex\"\n[[rules]]\nprofile = [\"big\", \"mid\"]\n";
        assert!(read_with(profiles, "").models.is_empty());
        let got = read_with(
            &format!("{profiles}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n"),
            "",
        );
        // A repository with no file of its own reads the machine's `[classes]` too.
        let bare = read_of(
            &format!("{profiles}[classes]\nstrong = [\"big\"]\nmedium = [\"mid\"]\n"),
            None,
        );
        assert_eq!(bare.models, got.models);
        let said: Vec<_> = got
            .models
            .iter()
            .map(|m| (m.role, m.model.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                ("Project lead", "Opus"),
                ("Goal lead", "mid"),
                ("Implementer", "The lead picks by the task"),
                ("Reviewer", "Opus"),
            ]
        );
    }

    #[test]
    fn an_empty_model_argument_shows_the_profiles_name() {
        let toml = "brief = \"b.md\"\n[profiles.blank]\nkind = \"claude\"\nargs = [\"--model=\"]\n\
                    [[rules]]\nprofile = \"blank\"\n[classes]\nstrong = [\"blank\"]\n";
        let got = read_with(toml, "");
        assert_eq!(got.models[0].model, "blank", "{:?}", got.models.len());
    }
}
