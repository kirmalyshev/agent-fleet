//! The board's Rules screen of one repository (#2823): who says yes to its merges and who
//! decides what. It reads what `agent-fleet repo rules` reads, from the repository's checkout on
//! this machine and the machine's own settings. Its one write is the person's answer to a
//! repository that asks for a softer mode: the machine's `[merge.repos."owner/repo"] mode`,
//! never a file of a repository.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use axum::Extension;
use axum::Json;
use axum::extract::{Query, State as AxState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

pub(crate) mod save;

use super::super::{Scope, Shared, error, operator_only, reject};
use crate::event::Event;
use crate::fleet_config::{MergeMode, Role};
use crate::store::Store;

/// How long one reading is served again.
const KEPT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Rules {
    project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<Mode>,
    /// The repository's own `mode`, looser than the person's, so it is not taken. Where the
    /// machine's section for the repository has a mode, the person has answered: asked again only
    /// after Save's yes to this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<&'static str>,
    rows: Vec<Line>,
    /// Which model each role starts on. Empty without `[classes]`: the rules alone pick.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    models: Vec<Start>,
    writes: bool,
    /// Who is named to lead the project; read at every ask, so never stale.
    #[serde(rename = "projectLead", skip_serializing_if = "Option::is_none")]
    project_lead: Option<super::Lead>,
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

/// Readings of the last [`KEPT`], by project.
#[derive(Default)]
pub(crate) struct Readings {
    by_project: std::collections::HashMap<String, (Instant, Rules)>,
    /// Writes so far: a reading begun before one is not kept.
    written: u64,
    unopened: save::Unopened,
}

impl Readings {
    /// A write: `project` is read again.
    fn forget(&mut self, project: &str) {
        self.by_project.remove(project);
        self.written += 1;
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

/// The log's questions and answers: the state drops an old answer, the log keeps it. Read off
/// the hub's lock.
fn asks_in_log(hub: &Shared) -> Result<Vec<Event>> {
    let db = hub.lock().unwrap().db.clone();
    let read = |s: &Store| s.of_types(&["ask.raised", "ask.answered"], 0, "", usize::MAX);
    let events = match db {
        Some(db) => read(&Store::open_readonly(&db)?)?,
        None => read(&hub.lock().unwrap().store)?,
    };
    Ok(events.into_iter().map(|(_, e)| e).collect())
}

/// Whether the newest press for `slug` is Save's yes to `mode`. A log that cannot be read
/// says no: nothing is asked.
fn saved_yes(hub: &Shared, slug: &str, mode: &str) -> bool {
    asks_in_log(hub).is_ok_and(|asks| save::last_is_yes(&asks, slug, mode))
}

/// What `slug`, checked out at `checkout`, merges by, as [`crate::merge::rules::modes`] reads it.
/// `yes`: [`saved_yes`] of this repository, asked only where the answer matters.
fn read(
    machine: &Path,
    project: &str,
    slug: &str,
    checkout: &Path,
    yes: &dyn Fn(&str) -> bool,
) -> Result<Rules> {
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
        .filter(|a| held.is_some_and(|held| *a < held))
        .map(word)
        .filter(|a| !modes.own || yes(a));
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
        project_lead: None,
    })
}

/// `rules` with who leads the project now.
fn answered(hub: &Shared, mut rules: Rules) -> Response {
    let hub = hub.lock().unwrap();
    rules.project_lead = super::project_lead(&hub.state, &rules.project, chrono::Utc::now());
    axum::Json(rules).into_response()
}

#[derive(Deserialize)]
pub(crate) struct RulesQuery {
    project: String,
}

/// `src` with `mode` in `[merge.repos."<slug>"]`, every other line kept. The result is read
/// again and must say exactly that, or nothing is changed.
fn with_mode(src: &str, slug: &str, mode: &str) -> Result<String> {
    let by_hand = "cannot set the repository's [merge.repos] mode in place; write it by hand";
    let mut want: toml::Table = src.parse()?;
    let table = |t: &mut toml::Table, key: &str| -> Result<toml::Table> {
        match t.remove(key) {
            None => Ok(toml::Table::new()),
            Some(toml::Value::Table(t)) => Ok(t),
            Some(_) => bail!(by_hand),
        }
    };
    let mut merge = table(&mut want, "merge")?;
    let mut repos = table(&mut merge, "repos")?;
    let listed = repos.keys().find(|k| k.eq_ignore_ascii_case(slug)).cloned();
    let key = listed.unwrap_or_else(|| slug.to_string());
    let mut section = table(&mut repos, &key)?;
    section.insert("mode".into(), mode.into());
    repos.insert(key.clone(), section.into());
    merge.insert("repos".into(), repos.into());
    want.insert("merge".into(), merge.into());

    let entry = format!("mode = {}", toml::Value::String(mode.into()));
    let is_ours = |line: &String| {
        let line = line.trim();
        let parsed = line
            .starts_with('[')
            .then(|| line.parse::<toml::Table>().ok());
        parsed.flatten().is_some_and(|t| {
            let repos = t.get("merge").and_then(|m| m.get("repos"));
            repos.and_then(|r| r.get(&key)).is_some()
        })
    };
    let mut lines: Vec<String> = src.lines().map(String::from).collect();
    match lines.iter().position(is_ours) {
        Some(h) => {
            let end = (h + 1..lines.len())
                .find(|&i| crate::setup::is_header(&lines[i], None))
                .unwrap_or(lines.len());
            let old =
                (h + 1..end).find(|&i| crate::setup::key_of(&lines[i]).as_deref() == Some("mode"));
            match old {
                Some(i) => lines[i] = entry,
                None => lines.insert(h + 1, entry),
            }
        }
        None => {
            let name = toml::Value::String(key.clone());
            lines.extend([String::new(), format!("[merge.repos.{name}]"), entry]);
        }
    }
    let out = lines.join("\n") + "\n";
    if out.parse::<toml::Table>().ok().as_ref() != Some(&want) {
        bail!(by_hand);
    }
    Ok(out)
}

/// The other computers of this hub, each with the repositories it last reported: one that is
/// away still counts.
type Others = Vec<(String, Vec<String>)>;

/// Why the press would change nothing that a merge of `slug` reads: the merges run on another
/// computer than the one whose file this writes. `host` is `[merge] host` as it counts there,
/// with `here` for whether a name is the hub's own computer.
fn runs_elsewhere(
    slug: &str,
    host: Option<&str>,
    here: impl Fn(&str) -> bool,
    others: &Others,
) -> Option<String> {
    let there: Vec<&str> = match host {
        Some(h) if here(h) => Vec::new(),
        Some(h) => vec![h],
        None => (others.iter())
            .filter(|(_, repos)| repos.iter().any(|r| r.eq_ignore_ascii_case(slug)))
            .map(|(name, _)| name.as_str())
            .collect(),
    };
    (!there.is_empty()).then(|| {
        format!(
            "merges of {slug} run on {}: this setting belongs in the fleet.toml there",
            there.join(", ")
        )
    })
}

/// "Allow it" (`mode` is what the repository asks for) or "Keep mine" (`mode` is what holds).
/// `on` is [`crate::writers::WRITERS_ON`]. A press for what the screen no longer asks is refused,
/// and one already written is done. `Some(slug)`: "Keep mine" was written now, to be recorded.
fn allow(
    machine: &Path,
    project: &str,
    mode: &str,
    on: bool,
    here: impl Fn(&str) -> bool,
    others: &Others,
    yes: &dyn Fn(&str, &str) -> bool,
) -> Result<Option<String>> {
    if !on {
        bail!("this release does not write merge rules yet");
    }
    let (slug, checkout) = connected(machine, project)
        .ok_or_else(|| anyhow!("no repository of {project} is connected on the hub"))?;
    let host = crate::merge::rules::modes(&slug, &checkout, machine)?.host;
    if let Some(why) = runs_elsewhere(&slug, host.as_deref(), here, others) {
        bail!(why);
    }
    let now = read(machine, project, &slug, &checkout, &|m| yes(&slug, m))?;
    let offered = [now.asked, now.mode.as_ref().map(|m| m.word)];
    if now.asked.is_none() || !offered.contains(&Some(mode)) {
        let modes = crate::merge::rules::modes(&slug, &checkout, machine)?;
        if modes.own && modes.yours.as_deref() == Some(mode) {
            return Ok(None);
        }
        bail!("what {slug} asks for is not what this page showed; look again");
    }
    crate::setup::edit_machine(machine, |src| with_mode(src, &slug, mode))
        .context("the machine's settings were not changed")?;
    Ok((now.asked != Some(mode)).then_some(slug))
}

#[derive(Deserialize)]
pub(crate) struct Allowed {
    project: String,
    mode: String,
}

/// `POST /board/goals/rules`: the person's press on the yellow box.
pub(crate) async fn post_rules(
    AxState(hub): AxState<Shared>,
    Extension(scope): Extension<Scope>,
    Json(b): Json<Allowed>,
) -> Response {
    if let Err(r) = operator_only(&scope) {
        return reject(r);
    }
    let (machine, local, others) = {
        let hub = hub.lock().unwrap();
        let others: Others = (hub.state.hosts.iter())
            .filter(|(name, _)| !crate::hub::panes::is_here(&hub.local, name))
            .map(|(name, h)| (name.clone(), h.repos.clone()))
            .collect();
        (hub.machine_dir.clone(), hub.local.clone(), others)
    };
    let on = crate::writers::WRITERS_ON;
    let shared = hub.clone();
    let done = tokio::task::spawn_blocking(move || {
        let dir = machine.context("the hub has no settings folder")?;
        let here = |name: &str| crate::hub::panes::is_here(&local, name);
        let yes = |slug: &str, mode: &str| saved_yes(&shared, slug, mode);
        if let Some(slug) = allow(&dir, &b.project, &b.mode, on, here, &others, &yes)? {
            let mut hub = shared.lock().unwrap();
            save::keep(&mut hub, &b.project, &slug, &b.mode)
                .context("yours holds, but Keep mine is not recorded; press it again")?;
        }
        anyhow::Ok(b.project)
    })
    .await;
    match done {
        Ok(Ok(project)) => {
            let mut hub = hub.lock().unwrap();
            hub.rules_read.forget(&project);
            Json(serde_json::json!({})).into_response()
        }
        Ok(Err(e)) => error(StatusCode::CONFLICT, &format!("{e:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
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
    let shared_hub = hub.clone();
    let (machine, written) = {
        let hub = hub.lock().unwrap();
        if let Some((at, rules)) = hub.rules_read.by_project.get(&q.project)
            && at.elapsed() < KEPT
        {
            let rules = rules.clone();
            drop(hub);
            return answered(&shared_hub, rules);
        }
        (hub.machine_dir.clone(), hub.rules_read.written)
    };
    let project = q.project.clone();
    let shared = hub.clone();
    let read = tokio::task::spawn_blocking(move || {
        let dir = machine?;
        let (slug, checkout) = connected(&dir, &project)?;
        let yes = |mode: &str| saved_yes(&shared, &slug, mode);
        Some(read(&dir, &project, &slug, &checkout, &yes))
    })
    .await;
    match read {
        Ok(Some(Ok(rules))) => {
            let mut held = hub.lock().unwrap();
            if held.rules_read.written == written {
                let kept = (Instant::now(), rules.clone());
                held.rules_read.by_project.insert(q.project, kept);
            }
            drop(held);
            answered(&hub, rules)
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
        read_saved(yours, theirs, &|_| false)
    }

    /// [`read_of`]; `yes`: the mode whose Save yes is the newest press.
    fn read_saved(yours: &str, theirs: Option<&str>, yes: &dyn Fn(&str) -> bool) -> Rules {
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
        read(dir.path(), "shop", &slug, &co, yes).unwrap()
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

    #[test]
    fn allow_it_writes_the_one_key_of_the_machines_section_and_keeps_every_line() {
        let src = "# mine\n[merge]\nmode = \"visible\" # fleet\n";
        let added = with_mode(src, "o/shop", "leads").unwrap();
        assert_eq!(
            added,
            format!("{src}\n[merge.repos.\"o/shop\"]\nmode = \"leads\"\n")
        );
        let held = "[merge.repos.'O/Shop'] # ours\ngate = \"make\"\n\n[repos]\n";
        assert_eq!(
            with_mode(held, "o/shop", "ask").unwrap(),
            "[merge.repos.'O/Shop'] # ours\nmode = \"ask\"\ngate = \"make\"\n\n[repos]\n"
        );
        let again = with_mode(&added, "o/shop", "ask").unwrap();
        assert_eq!(again, added.replace("\"leads\"", "\"ask\""));
        assert!(with_mode("[merge]\nrepos = { \"o/shop\" = {} }\n", "o/shop", "ask").is_err());
    }

    #[test]
    fn a_press_on_the_yellow_box_is_taken_once_and_only_while_the_switch_is_on() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, co) = (dir.path().join("origin"), dir.path().join("co"));
        std::fs::create_dir_all(origin.join(".agent-fleet")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        let theirs = "[merge]\nmode = \"leads\"\n";
        std::fs::write(origin.join(".agent-fleet/fleet.toml"), theirs).unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "-q", "-m", "rules"]);
        git(dir.path(), &["clone", "-q", "origin", "co"]);
        let file = dir.path().join("fleet.toml");
        let mine = format!("[merge]\nmode = \"visible\"\n[repos]\n\"o/shop\" = {co:?}\n");
        for (mode, held) in [("leads", "leads"), ("visible", "visible")] {
            std::fs::write(&file, &mine).unwrap();
            let alone = Others::new();
            let here = |h: &str| h == "me";
            let press = |on| allow(dir.path(), "shop", mode, on, here, &alone, &|_, _| false);
            assert!(press(false).is_err(), "switch off");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
            let never = allow(dir.path(), "shop", "never", true, here, &alone, &|_, _| {
                false
            });
            assert!(never.is_err(), "not offered");
            let other = vec![("box".to_string(), vec!["O/Shop".to_string()])];
            let why =
                allow(dir.path(), "shop", mode, true, here, &other, &|_, _| false).unwrap_err();
            assert!(why.to_string().contains("run on box"), "{why}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), mine);
            press(true).unwrap();
            press(true).unwrap();
            let got = read(dir.path(), "shop", "o/shop", &co, &|_| false).unwrap();
            assert_eq!((got.asked, got.mode.unwrap().word), (None, held));
        }
    }

    #[test]
    fn a_looser_file_is_asked_over_the_machines_mode_after_saves_yes_alone() {
        let yours = "[merge.repos.\"o/shop\"]\nmode = \"ask\"";
        for (yes, asked) in [("leads", Some("leads")), ("visible", None)] {
            let got = read_saved(yours, Some("[merge]\nmode = \"leads\""), &|m| m == yes);
            assert_eq!(got.asked, asked, "{yes}");
            assert_eq!(got.mode.map(|m| (m.word, m.from)), Some(("ask", "yours")));
        }
        let got = read_saved(yours, Some("[merge]\nmode = \"never\""), &|_| true);
        assert_eq!(got.asked, None, "stricter");
    }

    #[test]
    fn a_press_is_taken_only_where_the_hubs_own_computer_runs_the_merges() {
        let here = |h: &str| h == "me";
        let works = |name: &str, repo: &str| (name.to_string(), vec![repo.to_string()]);
        let others = vec![works("box", "o/shop"), works("mac", "o/other")];
        let said = |host, others: &Others| runs_elsewhere("o/shop", host, here, others);
        assert_eq!(said(Some("me"), &others), None);
        assert!(
            said(Some("big"), &Others::new())
                .unwrap()
                .contains("run on big")
        );
        assert!(said(None, &others).unwrap().contains("run on box:"));
        assert_eq!(said(None, &vec![works("mac", "o/other")]), None);
    }
}
