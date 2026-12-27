//! What Claude Code writes of its sessions (#2409, measured on 2.1.358).
//!
//! `←` on an empty prompt, `/background` and "Move to background" hand the pane's session to a
//! daemon as a new session under a new id, and `/exit` in one opened from the list goes back to
//! the list. `sessions/<pid>.json` is one live process; `daemon/roster.json` is what the daemon
//! runs, and `jobs/<id>/state.json` what it ran.

use crate::program::{Detaching, Live, Records};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) const DETACHING: Detaching = Detaching {
    folder,
    held,
    records,
    unreadable,
    has_background,
    background,
    folder_var: "CLAUDE_CONFIG_DIR",
    stop: "stop",
    remove: "rm",
    shell_session: "CLAUDE_CODE_SESSION_ID",
    shell_notes: "CLAUDE_CODE_CHILD_NOTES_DIR",
};

fn folder(var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    match var(DETACHING.folder_var).filter(|d| !d.is_empty()) {
        Some(set) => Some(PathBuf::from(set)),
        None => Some(PathBuf::from(var("HOME")?).join(".claude")),
    }
}

/// The JSON of `file`; `Ok(None)` when there is no such file.
fn read(file: &Path) -> Result<Option<Value>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let value = serde_json::from_str(&text).with_context(|| format!("read {}", file.display()))?;
    Ok(Some(value))
}

/// The entries of the folder `dir`; none when there is no such folder.
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    match std::fs::read_dir(dir) {
        Ok(all) => Ok(all.filter_map(|e| Some(e.ok()?.path())).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("list {}", dir.display())),
    }
}

/// Whether `file` is there. Only a clean "no such file" says it is not.
fn found(file: &Path) -> Result<bool> {
    match std::fs::metadata(file) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("read {}", file.display())),
    }
}

fn held(folder: &Path, pid: u32) -> Result<Option<(String, i64)>> {
    let file = folder.join(format!("sessions/{pid}.json"));
    let Some(record) = read(&file)? else {
        return Ok(None);
    };
    let (Some(session), Some(since_ms)) =
        (record["sessionId"].as_str(), record["startedAt"].as_i64())
    else {
        bail!("{} lacks its session or start", file.display());
    };
    Ok(Some((session.to_string(), since_ms)))
}

fn has_background(folder: &Path) -> bool {
    !matches!(found(&folder.join("daemon/roster.json")), Ok(false))
}

fn background(folder: &Path, pid: u32) -> bool {
    let record = read(&folder.join(format!("sessions/{pid}.json")));
    record.ok().flatten().is_some_and(|r| r["kind"] == "bg")
}

// `records` stops at the first; this asks every file, and `records` for what only it sees (a
// record without its fields).
fn unreadable(folder: &Path) -> Vec<String> {
    let mut why = Vec::new();
    let mut files = vec![folder.join("daemon/roster.json")];
    match entries(&folder.join("sessions")) {
        Ok(all) => files.extend(
            all.into_iter()
                .filter(|f| f.extension().is_some_and(|e| e == "json")),
        ),
        Err(e) => why.push(format!("{e:#}")),
    }
    match entries(&folder.join("jobs")) {
        Ok(all) => files.extend(
            all.into_iter()
                .filter(|j| j.is_dir())
                .map(|j| j.join("state.json")),
        ),
        Err(e) => why.push(format!("{e:#}")),
    }
    why.extend(
        files
            .iter()
            .filter_map(|f| Some(format!("{:#}", read(f).err()?))),
    );
    if why.is_empty() {
        why.extend(records(folder).err().map(|e| format!("{e:#}")));
    }
    why
}

fn records(folder: &Path) -> Result<Records> {
    let mut out = Records::default();
    let mut in_background = false;
    for file in entries(&folder.join("sessions"))? {
        if file.extension().is_none_or(|e| e != "json") {
            continue;
        }
        // One that ended between the listing and the read is gone.
        let Some(s) = read(&file)? else { continue };
        let (Some(session), Some(pid), Some(since_ms)) = (
            s["sessionId"].as_str(),
            s["pid"].as_u64(),
            s["startedAt"].as_i64(),
        ) else {
            bail!("{} lacks its session, pid or start", file.display());
        };
        in_background |= s["kind"] == "bg";
        out.live.push(Live {
            session: session.to_string(),
            pid: pid as u32,
            since_ms,
            job: s["jobId"].as_str().map(str::to_string),
            at_rest: matches!(s["status"].as_str(), Some("idle" | "shell")),
            own_worktree: true,
        });
    }
    let roster = folder.join("daemon/roster.json");
    match read(&roster)? {
        None if in_background => bail!("{} is not there, and a session runs", roster.display()),
        None => {}
        Some(all) => {
            let workers = all["workers"].as_object();
            let workers =
                workers.with_context(|| format!("{} lists no workers", roster.display()))?;
            for (job, w) in workers {
                let dispatch = &w["dispatch"];
                let source = dispatch["source"].as_str();
                let source =
                    source.with_context(|| format!("{}: {job} has no source", roster.display()))?;
                let from = dispatch["launch"]["sessionId"].as_str();
                // A spare waits for work and has no session yet.
                let Some(session) = w["sessionId"].as_str() else {
                    if source == "spare" {
                        continue;
                    }
                    bail!("{}: {job} names no session", roster.display());
                };
                // A spare that still waits has no conversation. One that took work keeps the
                // source `spare`: its job's state is written before its prompt is recorded or
                // any hook of it runs (measured on 2.1.358).
                // Not proved: the state came some 3 s after the keys, so words typed within
                // that time before a look are not seen by it.
                if source == "spare" && !found(&folder.join("jobs").join(job).join("state.json"))? {
                    out.live.retain(|l| l.session != session);
                    continue;
                }
                if source == "shell" || source == "spare" {
                    out.born.insert(session.to_string());
                }
                // `slash` is the program moving a session; `shell` is a person's own `--bg`. A
                // move names the old transcript; `/fork` names a copy of its own.
                if source == "slash"
                    && let Some(from) = from.and_then(|f| f.strip_suffix(".jsonl"))
                    && let Some(from) = Path::new(from).file_name().and_then(|f| f.to_str())
                    && from != "parent-transcript"
                {
                    out.moved.push((from.to_string(), session.to_string()));
                }
                match out.live.iter_mut().find(|l| l.session == session) {
                    Some(live) => live.job = Some(job.clone()),
                    None => out.live.push(Live {
                        session: session.to_string(),
                        pid: w["replPid"]
                            .as_u64()
                            .or(w["pid"].as_u64())
                            .with_context(|| format!("{}: {job} has no pid", roster.display()))?
                            as u32,
                        since_ms: w["startedAt"].as_i64().unwrap_or(i64::MAX),
                        job: Some(job.clone()),
                        at_rest: false,
                        own_worktree: true,
                    }),
                }
            }
        }
    }
    for job in entries(&folder.join("jobs"))? {
        // Beside the jobs' folders there are files of its own (`pins.json`).
        match std::fs::metadata(&job) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            // Removed since the listing (`claude rm`): gone is gone.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", job.display())),
        }
        let Some(state) = read(&job.join("state.json"))? else {
            continue;
        };
        let Some(session) = state["sessionId"].as_str() else {
            continue;
        };
        if let Some(from) = state["movedFromSessionId"].as_str() {
            out.moved.push((from.to_string(), session.to_string()));
        }
        for live in out.live.iter_mut().filter(|l| l.session == session) {
            live.own_worktree = state["bgIsolation"] != "none";
        }
    }
    Ok(out)
}
