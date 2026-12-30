//! #2876: which profiles could not start an agent now, and whose limits changed. Nothing here is
//! a rule of its own: each reason is asked of what a spawn asks. It runs no program, asks no
//! network and writes nothing, so what only a program can say (its sign-in) is not said.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};

use super::{Finding, finding};
use crate::fleet_config::{FleetConfig, quota_kind};
use crate::state::State;

/// How long `doctor` goes on saying that a program's windows changed.
const CHANGE_SHOWN: Duration = Duration::days(7);

/// One line for each program account whose windows changed in the last week. The account is named
/// by its program alone: a key of another one names its folder or its key file. For the CLI's
/// `doctor` alone: the board, the TUI and `status` show what `findings_with` gives (#2876).
pub fn window_findings(s: &State, now: DateTime<Utc>) -> Vec<Finding> {
    let changed = s.windows.iter().filter_map(|(key, w)| {
        let change = w.change(now).filter(|c| now - c.at < CHANGE_SHOWN)?;
        let (host, kind) = key.split_once(':')?;
        let program = kind.split('@').next().unwrap_or(kind);
        let list = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(", ");
        Some(finding(
            "limits-changed",
            format!("{host}:{program}"),
            format!(
                "its limit windows changed {}: it reported {}, now {}",
                change.at.format("%F %H:%M UTC"),
                list(change.from),
                list(change.to)
            ),
        ))
    });
    changed.collect()
}

/// What a spawn of `name` would be refused for on `host`, for the profile's own sake. What the
/// host reads from its own files is asked only where `host` is this machine.
#[allow(clippy::too_many_arguments)]
fn refusal(
    cfg: &FleetConfig,
    s: &State,
    repo: &str,
    name: &str,
    host: &str,
    here: &str,
    home: Option<&Path>,
    now: DateTime<Utc>,
) -> Option<String> {
    let prof = cfg.profiles.get(name)?;
    let account = quota_kind(prof);
    crate::spawn::profile_refused(cfg, s, host, name, now)
        // The account's key may name a folder or a key file.
        .map(|why| why.replace(&account, &prof.kind))
        .or_else(|| {
            if host != here {
                return None;
            }
            if let Some(why) = crate::program::unknown(&prof.kind) {
                return Some(why.to_string());
            }
            // The variable, never the path: a key file's name may name its account.
            prof.env_file.iter().find_map(|(var, path)| {
                let one = BTreeMap::from([(var.clone(), path.clone())]);
                let ok = home.is_some_and(|h| crate::pane_setup::check_env_files(&one, h).is_ok());
                (!ok).then(|| format!("the env_file of {var} cannot be used"))
            })
        })
        .or_else(|| {
            let refused = crate::spawn::check_mcp_kind(name, &prof.kind, &prof.mcp);
            refused.err().map(|e| e.to_string())
        })
        .or_else(|| {
            crate::review::untrusted(s, &prof.kind, host, repo)
                .then(|| format!("Claude Code untrusted for {repo}"))
        })
}

/// What a spawn by the rules would do in place of the refused `name`.
fn instead(
    cfg: &FleetConfig,
    s: &State,
    repo: &str,
    name: &str,
    here: &str,
    home: Option<&Path>,
    now: DateTime<Utc>,
) -> String {
    if !cfg.classes.is_empty() {
        return "with [classes] a spawn takes no fallback".into();
    }
    let mut seen = BTreeSet::from([name]);
    let mut next = cfg.profiles.get(name).and_then(|p| p.fallback.as_deref());
    if next.is_none() {
        return "it has no fallback".into();
    }
    while let Some(to) = next.filter(|to| seen.insert(to)) {
        let Some(prof) = cfg.profiles.get(to) else {
            break;
        };
        let host = prof.host.as_deref().unwrap_or(here);
        if refusal(cfg, s, repo, to, host, here, home, now).is_none() {
            return format!("a spawn would fall back to {to}");
        }
        next = prof.fallback.as_deref();
    }
    "no profile of its fallback chain can start either".into()
}

/// Adds to `found` what stops a spawn of each profile of the connected repositories, each judged
/// on the host it is pinned to, else on `here`. A host that never reported is not judged. A full
/// `cap` is not said: that is ordinary work. What holds a whole host is said once.
#[allow(clippy::too_many_arguments)]
pub fn profile_findings(
    found: &mut Vec<Finding>,
    s: &State,
    here: &str,
    checkouts: &BTreeMap<String, PathBuf>,
    machine: Option<&Path>,
    home: Option<&Path>,
    now: DateTime<Utc>,
) {
    let mut own: BTreeSet<(String, String)> = BTreeSet::new();
    let mut held: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
    let mut unknown: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (repo, checkout) in checkouts {
        // A fleet.toml that does not load is another finding's to tell.
        let Ok((cfg, _)) = crate::fleet_config::load_in(checkout, machine) else {
            continue;
        };
        for (name, prof) in &cfg.profiles {
            let host = prof.host.as_deref().unwrap_or(here);
            if !s.hosts.contains_key(host) {
                continue;
            }
            let whole = crate::spawn::host_refused(&cfg, s, host);
            if !whole.is_empty() {
                let (names, why) = held.entry(host.to_string()).or_default();
                names.insert(name.clone());
                why.extend(whole);
            }
            if let Some(why) = refusal(&cfg, s, repo, name, host, here, home, now) {
                let mut detail = format!(
                    "cannot start on {host}: {why}; {}",
                    instead(&cfg, s, repo, name, here, home, now)
                );
                if let Some(to) = &prof.on_quota
                    && why.contains("quota")
                {
                    detail.push_str(&format!("; `on_quota` moves a running one to {to}"));
                }
                own.insert((name.clone(), detail));
            } else if !s
                .quotas
                .contains_key(&format!("{host}:{}", quota_kind(prof)))
            {
                unknown
                    .entry(host.to_string())
                    .or_default()
                    .insert(name.clone());
            }
        }
    }
    let list = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>().join(", ");
    found.extend(
        own.into_iter()
            .map(|(name, detail)| finding("profile", name, detail)),
    );
    for (host, (names, why)) in held {
        let names = list(&names);
        match found
            .iter_mut()
            .find(|f| f.kind == "host" && f.subject == host)
        {
            Some(f) => {
                for why in &why {
                    if !f.detail.contains(why.as_str()) {
                        f.detail.push_str(&format!("; {why}"));
                    }
                }
                f.detail.push_str(&format!("; no spawn of {names} there"));
            }
            None => {
                let why = why.into_iter().collect::<Vec<_>>().join("; ");
                let detail = format!("no spawn of {names} there: {why}");
                found.push(finding("profile", host, detail));
            }
        }
    }
    found.extend(unknown.into_iter().map(|(host, names)| {
        let detail = format!(
            "limits not known for {}: no report of them, so nothing says they can do work",
            list(&names)
        );
        finding("profile-limits", host, detail)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Quota;

    fn quota(used: f64, now: DateTime<Utc>) -> Quota {
        Quota {
            windows: vec![crate::event::QuotaWindow {
                name: "week".into(),
                used_pct: used,
                resets_at: Some(now + Duration::days(1)),
            }],
            plan: None,
            exhausted: used >= 100.0,
            read_at: now,
            ts: now,
            exhausted_since: None,
        }
    }

    const CFG: &str = r#"
session = "s"
brief = "b.md"
[profiles.a]
kind = "devin"
fallback = "b"
on_quota = "c"
[profiles.b]
kind = "codex"
cap = 0
fallback = "c"
[profiles.c]
kind = "claude"
[profiles.d]
kind = "cursor"
[profiles.e]
kind = "claude"
env_file = { THE_KEY = "~/keys/someone@example.com" }
[[rules]]
profile = "a"
"#;

    fn look(s: &State, found: &mut Vec<Finding>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".agent-fleet")).unwrap();
        std::fs::write(dir.path().join(".agent-fleet/fleet.toml"), CFG).unwrap();
        let checkouts = BTreeMap::from([("o/r".to_string(), dir.path().to_path_buf())]);
        let home = dir.path();
        profile_findings(found, s, "h", &checkouts, None, Some(home), Utc::now());
    }

    fn said(found: &[Finding]) -> Vec<(&str, &str, &str)> {
        found
            .iter()
            .map(|f| (f.kind, f.subject.as_str(), f.detail.as_str()))
            .collect()
    }

    #[test]
    fn a_change_of_windows_is_in_the_clis_doctor_alone() {
        let now = Utc::now();
        let mut s = State::default();
        let set = |name: &str| BTreeSet::from([name.to_string()]);
        s.windows.insert(
            "h:claude@%2Fsomeone".into(),
            crate::state::Windows {
                settled: set("week"),
                differs: None,
                changed: Some(crate::state::Changed {
                    from: set("5h"),
                    at: now - Duration::days(1),
                }),
            },
        );
        let got = window_findings(&s, now);
        assert_eq!(
            (got[0].kind, got[0].subject.as_str()),
            ("limits-changed", "h:claude")
        );
        let shown = crate::doctor::findings(&s, now);
        assert!(shown.iter().all(|f| f.kind != "limits-changed"));
        assert!(window_findings(&s, now + Duration::days(7)).is_empty());
    }

    /// A finding is about the profile asked for, however far its fallback chain is spent.
    #[test]
    fn a_profile_that_cannot_start_is_named_with_what_would_start_instead() {
        let now = Utc::now();
        let mut s = State::default();
        let host = serde_json::from_value(serde_json::json!({
            "disk_free": 0, "disk_total": 0, "agents": 0, "ts": now, "repos": ["o/r"]
        }));
        s.hosts.insert("h".into(), host.unwrap());
        let profiles = |s: &State| {
            let mut found = Vec::new();
            look(s, &mut found);
            found
                .into_iter()
                .filter(|f| f.kind == "profile")
                .map(|f| (f.subject, f.detail))
                .collect::<BTreeMap<_, _>>()
        };
        let key = "the env_file of THE_KEY cannot be used; it has no fallback";

        // Nothing spent; `b` at its cap is not said.
        let got = profiles(&s);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["e"]);
        assert_eq!(got["e"], format!("cannot start on h: {key}"));

        s.quotas.insert("h:devin".into(), quota(100.0, now));
        let got = profiles(&s);
        assert_eq!(got.keys().collect::<Vec<_>>(), ["a", "e"]);
        assert_eq!(
            got["a"],
            "cannot start on h: devin quota exhausted; a spawn would fall back to b; \
             `on_quota` moves a running one to c"
        );

        s.quotas.insert("h:codex".into(), quota(100.0, now));
        let got = profiles(&s);
        assert!(
            got["a"].contains("a spawn would fall back to c"),
            "{}",
            got["a"]
        );
        assert!(
            got["b"].contains("a spawn would fall back to c"),
            "{}",
            got["b"]
        );

        s.quotas.insert("h:claude".into(), quota(100.0, now));
        let got = profiles(&s);
        for name in ["a", "b"] {
            let none = "no profile of its fallback chain can start either";
            assert!(got[name].contains(none), "{}", got[name]);
        }
        assert!(got["c"].contains("claude quota exhausted"), "{}", got["c"]);
        assert!(!format!("{got:?}").contains("someone@"), "{got:?}");

        // Where nothing reports limits, that is said, never that all is well.
        let mut found = Vec::new();
        look(&s, &mut found);
        let unknown = said(&found);
        assert!(
            unknown.contains(&(
                "profile-limits",
                "h",
                "limits not known for d: no report of them, so nothing says they can do work"
            )),
            "{unknown:?}"
        );

        // What holds the whole host is said once, on the host's own line where there is one.
        s.hosts.get_mut("h").unwrap().mux_down = Some("no multiplexer".into());
        let mut found = vec![finding("host", "h", "no multiplexer".into())];
        look(&s, &mut found);
        let whole: Vec<_> = found
            .iter()
            .filter(|f| f.detail.contains("no multiplexer"))
            .collect();
        assert_eq!(whole.len(), 1, "{:?}", said(&found));
        assert!(
            whole[0]
                .detail
                .ends_with("; no spawn of a, b, c, d, e there")
        );
    }
}
