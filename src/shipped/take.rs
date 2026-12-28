//! `agent-fleet rules --take` (#2823): of an edited copy, what the program once shipped is the
//! program's again, and every other part moves to the operator's `rules.md`, word for word. Until
//! then an edited copy stays in full force. Nothing is deleted, and `--undo` brings the old files
//! back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{LeftOut, Part, TEXTS, Text, hash, lacking_parts, left_out_path, left_outs, parts};
use crate::roles::{RULES, RULES_START};

/// A part of a copy or of the program's text, as it stands there, and the heading it is under.
#[derive(Debug, Clone, PartialEq)]
pub struct Passage {
    pub under: Option<String>,
    pub text: String,
    /// It follows the one before with no empty line between.
    close: bool,
}

/// What `--take` would do to one edited copy.
#[derive(Debug)]
pub struct Split {
    pub name: &'static str,
    /// Parts of the copy that were shipped once: headings are not counted.
    pub programs: usize,
    pub theirs: Vec<Passage>,
    /// Parts of the program's text that are neither in the copy nor marked as left out.
    pub lacks: Vec<Passage>,
    /// Their hashes, headings too: what `--leave-out` marks.
    missing: Vec<String>,
}

/// The sections of a text that protect the person: no part of them can be left out.
const PROTECT: [&str; 2] = ["## Guards", "## Asking the human"];

impl Passage {
    pub fn protects(&self) -> bool {
        protects(self.under.as_deref())
    }
}

impl Split {
    /// How many of the parts it lacks may be left out for good.
    pub fn leavable(&self) -> usize {
        self.lacks.iter().filter(|p| !p.protects()).count()
    }
}

fn protects(under: Option<&str>) -> bool {
    under.is_some_and(|h| PROTECT.contains(&h.trim()))
}

/// Each part of `text` with the heading it stands under; a heading stands under itself.
fn under_headings(text: &str) -> Vec<(Part, Option<String>)> {
    let mut at = None;
    parts(text)
        .into_iter()
        .map(|part| {
            if part.heading {
                at = Some(part.raw(text));
            }
            (part, at.clone())
        })
        .collect()
}

/// The parts `which` picks, none of them a heading that has a picked part under it. What belongs
/// to one fenced block is one part, with the lines between.
fn passages(text: &str, which: impl Fn(&Part, Option<&str>) -> bool) -> Vec<Passage> {
    let all = under_headings(text);
    let mut picked: Vec<bool> = all.iter().map(|(p, h)| which(p, h.as_deref())).collect();
    // A fence cut in two would be none any more: one picked part of it takes the rest along.
    let fences: BTreeSet<usize> = all
        .iter()
        .zip(&picked)
        .filter_map(|((p, _), yes)| p.fence.filter(|_| *yes))
        .collect();
    for ((part, _), yes) in all.iter().zip(&mut picked) {
        *yes |= part.fence.is_some_and(|f| fences.contains(&f));
    }
    let mut out: Vec<Passage> = Vec::new();
    let mut last: Option<Part> = None;
    for (i, (part, under)) in all.iter().enumerate().filter(|(i, _)| picked[*i]) {
        let next = all.get(i + 1).zip(picked.get(i + 1));
        if part.heading && next.is_some_and(|((p, _), yes)| *yes && !p.heading) {
            continue;
        }
        let joins = last
            .as_ref()
            .filter(|l| l.fence.is_some() && l.fence == part.fence);
        let whole = Part {
            from: joins.map_or(part.from, |l| l.from),
            ..part.clone()
        };
        if joins.is_some() {
            out.pop();
        }
        let text_ = whole.raw(text);
        out.push(Passage {
            under: under.clone().filter(|_| !part.heading),
            text: text_,
            close: last.as_ref().is_some_and(|l| l.to == whole.from),
        });
        last = Some(whole);
    }
    out
}

fn split(text: &Text, copy: &str, left: &BTreeSet<String>) -> Split {
    let shipped: BTreeSet<&str> = text.passages.lines().collect();
    let known = |p: &Part| shipped.contains(hash(p.words.as_bytes()).as_str());
    let theirs = passages(copy, |p, _| !known(p));
    let programs = parts(copy)
        .iter()
        .filter(|p| !p.heading && known(p))
        .count();
    let missing: BTreeSet<String> = lacking_parts(text.now, copy)
        .iter()
        .map(|p| hash(p.words.as_bytes()))
        .collect();
    let stays_out = |h: &String, under: Option<&str>| left.contains(h) && !protects(under);
    let new = |p: &Part, under: Option<&str>| {
        let h = hash(p.words.as_bytes());
        missing.contains(&h) && !stays_out(&h, under)
    };
    let mut lacks = passages(text.now, |p, under| new(p, under));
    lacks.retain(|p| p.under.is_some() || !p.text.starts_with('#'));
    Split {
        name: text.name,
        programs,
        theirs,
        lacks,
        missing: under_headings(text.now)
            .iter()
            .filter(|(p, h)| new(p, h.as_deref()) && !protects(h.as_deref()))
            .map(|(p, _)| hash(p.words.as_bytes()))
            .collect(),
    }
}

fn is_programs(text: &Text, copy: &str) -> bool {
    copy == text.now || text.history.lines().any(|l| l == hash(copy.as_bytes()))
}

fn marked(dir: &Path, name: &str) -> Result<BTreeSet<String>> {
    let all = left_outs(dir)?;
    let of = all.get(name).into_iter().flatten();
    Ok(of.map(|m| m.passage.clone()).collect())
}

/// The edited copies in `dir`, each split; none is changed.
pub fn splits(dir: &Path) -> Result<Vec<Split>> {
    splits_of(&TEXTS, dir)
}

fn splits_of(texts: &[Text], dir: &Path) -> Result<Vec<Split>> {
    let mut out = Vec::new();
    for text in texts {
        let Some(copy) = read(&dir.join(text.name))? else {
            continue;
        };
        if !is_programs(text, &copy) {
            out.push(split(text, &copy, &marked(dir, text.name)?));
        }
    }
    Ok(out)
}

/// `text`, read from the copy at `path`, without the passages its person left out for good. An
/// edited copy is in force as it stands.
pub fn in_force(path: &Path, text: String) -> String {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return text;
    };
    match TEXTS.iter().find(|t| name == t.name && t.now == text) {
        // A list that cannot be read leaves nothing out.
        Some(t) => without(&text, &marked(dir, t.name).unwrap_or_default()),
        None => text,
    }
}

fn without(text: &str, left: &BTreeSet<String>) -> String {
    if left.is_empty() {
        return text.to_string();
    }
    let gone: BTreeSet<usize> = under_headings(text)
        .iter()
        .filter(|(p, h)| left.contains(&hash(p.words.as_bytes())) && !protects(h.as_deref()))
        .flat_map(|(p, _)| p.from..p.to)
        .collect();
    let kept = text.lines().enumerate().filter(|(i, _)| !gone.contains(i));
    kept.map(|(_, line)| format!("{line}\n")).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    /// Files are being written: one that ended here is taken back.
    Taking,
    Taken,
}

/// What the last `--take` did, for `--undo`; in `rules-taken.json` beside the files.
#[derive(Debug, Serialize, Deserialize)]
struct Record {
    phase: Phase,
    /// Each copy it replaced, and the name its old text is kept under.
    copies: BTreeMap<String, String>,
    /// What it added to `rules.md`.
    #[serde(default)]
    added: String,
    /// The passages it marked as left out, by file name.
    #[serde(default)]
    left: BTreeMap<String, Vec<String>>,
}

fn record_path(dir: &Path) -> PathBuf {
    dir.join("rules-taken.json")
}

fn record(dir: &Path) -> Result<Option<Record>> {
    let path = record_path(dir);
    read(&path)?
        .map(|t| serde_json::from_str(&t).with_context(|| format!("read {}", path.display())))
        .transpose()
}

/// Whether a `--take` ended half way: the next `--take` or `--undo` takes it back first.
pub fn unfinished(dir: &Path) -> bool {
    matches!(record(dir), Ok(Some(r)) if r.phase == Phase::Taking)
}

fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Through a file beside it and a rename: a reader finds the old text or the new one.
fn write(path: &Path, text: &str) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".taking");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))
}

fn write_record(dir: &Path, record: &Record) -> Result<()> {
    write(&record_path(dir), &serde_json::to_string_pretty(record)?)
}

/// Keeps `text` beside `name` under a name no other text has, and answers that name.
fn keep(dir: &Path, name: &str, why: &str, text: &str) -> Result<String> {
    for n in 1.. {
        let kept = match n {
            1 => format!("{name}.{why}"),
            n => format!("{name}.{why}-{n}"),
        };
        match read(&dir.join(&kept))? {
            Some(there) if there == text => return Ok(kept),
            Some(_) => {}
            None => {
                write(&dir.join(&kept), text)?;
                return Ok(kept);
            }
        }
    }
    bail!("no free name for {name}")
}

/// What goes into `rules.md` for one copy. Every agent reads that file, so it says whose the
/// parts are.
fn section(split: &Split) -> String {
    let whose = match split.name {
        "coordinator.md" => "for the coordinator alone",
        _ => "for the agents that get a task",
    };
    let mut out = format!("# From your {}: {whose}\n", split.name);
    let mut under = None;
    for part in &split.theirs {
        if part.under != under {
            if let Some(heading) = &part.under {
                out.push_str(&format!("\n{heading}\n"));
            }
            under.clone_from(&part.under);
            out.push('\n');
        } else if !part.close {
            out.push('\n');
        }
        out.push_str(&part.text);
        out.push('\n');
    }
    out
}

#[derive(Debug, PartialEq)]
pub struct Took {
    /// How many parts are in `rules.md` now.
    pub parts: usize,
    /// The names the old files are kept under.
    pub kept: Vec<String>,
    /// How many passages were left out for good.
    pub left_out: usize,
}

/// Who asks and when, for the list of what was left out.
pub struct By<'a> {
    pub who: &'a str,
    pub at: &'a str,
}

/// Takes the program's texts in `dir`; `None` where no copy is edited. On any error the old
/// files are in use again.
pub fn take(dir: &Path, version: &str, leave_out: Option<By<'_>>) -> Result<Option<Took>> {
    take_of(&TEXTS, dir, version, leave_out, &mut |_| Ok(()))
}

/// `step` is told each write before it is done, for a test to fail it.
fn take_of(
    texts: &[Text],
    dir: &Path,
    version: &str,
    leave_out: Option<By<'_>>,
    step: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<Option<Took>> {
    let _held = crate::lock::lock_blocking(&dir.join("rules-taken.lock"))?;
    if let Some(half) = record(dir)?.filter(|r| r.phase == Phase::Taking) {
        restore(texts, dir, &half)?;
    }
    let splits = splits_of(texts, dir)?;
    if splits.is_empty() {
        return Ok(None);
    }
    let rules = read(&dir.join(RULES))?.filter(|r| !r.trim().is_empty());
    let theirs = splits.iter().filter(|s| !s.theirs.is_empty());
    let added: Vec<String> = theirs.map(section).collect();
    let mut plan = Record {
        phase: Phase::Taking,
        copies: BTreeMap::new(),
        added: added.join("\n"),
        left: BTreeMap::new(),
    };
    for split in &splits {
        let copy = read(&dir.join(split.name))?.unwrap_or_default();
        let kept = keep(dir, split.name, &format!("before-{version}"), &copy)?;
        plan.copies.insert(split.name.into(), kept);
        if leave_out.is_some() && !split.missing.is_empty() {
            plan.left.insert(split.name.into(), split.missing.clone());
        }
    }
    write_record(dir, &plan)?;
    let mut write_all = || -> Result<()> {
        // First, so that a part is for a moment in two files and never in none.
        if !plan.added.is_empty() {
            step(RULES)?;
            let had = rules.as_deref().unwrap_or(RULES_START);
            write(&dir.join(RULES), &joined(had, &plan.added))?;
        }
        if let Some(by) = &leave_out
            && !plan.left.is_empty()
        {
            step("left")?;
            let mut all = left_outs(dir)?;
            for (name, missing) in &plan.left {
                let of = all.entry(name.clone()).or_default();
                of.extend(missing.iter().map(|passage| LeftOut {
                    passage: passage.clone(),
                    why: "agent-fleet rules --take --leave-out".into(),
                    by: by.who.into(),
                    at: by.at.into(),
                }));
            }
            write(&left_out_path(dir), &serde_json::to_string_pretty(&all)?)?;
        }
        for text in texts.iter().filter(|t| plan.copies.contains_key(t.name)) {
            step(text.name)?;
            write(&dir.join(text.name), text.now)?;
        }
        step("record")?;
        write_record(
            dir,
            &Record {
                phase: Phase::Taken,
                copies: plan.copies.clone(),
                added: plan.added.clone(),
                left: plan.left.clone(),
            },
        )
    };
    if let Err(e) = write_all() {
        return Err(match restore(texts, dir, &plan) {
            Ok(_) => e.context("nothing was taken: your files are as they were"),
            Err(back) => e.context(format!(
                "not all was taken back ({back:#}): run `agent-fleet rules --undo`"
            )),
        });
    }
    Ok(Some(Took {
        parts: splits.iter().map(|s| s.theirs.len()).sum(),
        kept: plan.copies.values().cloned().collect(),
        left_out: match leave_out {
            Some(_) => splits.iter().map(Split::leavable).sum(),
            None => 0,
        },
    }))
}

fn joined(rules: &str, added: &str) -> String {
    format!("{}\n\n{added}", rules.trim_end())
}

#[derive(Debug, Default, PartialEq)]
pub struct Undone {
    /// The copies that have their old text again.
    pub back: Vec<String>,
    /// `rules.md` was changed since at the place of the parts, so they stay in it too.
    pub rules_stay: bool,
    /// A copy that was edited after the `--take`, and the name that text is kept under.
    pub edited: Vec<(String, String)>,
}

/// Brings back what the last `--take` replaced; `None` where there is none.
pub fn undo(dir: &Path) -> Result<Option<Undone>> {
    undo_of(&TEXTS, dir)
}

fn undo_of(texts: &[Text], dir: &Path) -> Result<Option<Undone>> {
    let _held = crate::lock::lock_blocking(&dir.join("rules-taken.lock"))?;
    record(dir)?.map(|r| restore(texts, dir, &r)).transpose()
}

/// The old copies first: while both are there, a part is in two files and never in none. May be
/// run again after it failed half way.
fn restore(texts: &[Text], dir: &Path, record: &Record) -> Result<Undone> {
    let mut out = Undone::default();
    // All is read before the first write: what cannot be read stops it with nothing changed.
    let mut left = match record.left.is_empty() {
        true => None,
        false => Some(left_outs(dir)?),
    };
    let rules = read(&dir.join(RULES))?;
    let mut olds = Vec::new();
    for (name, kept) in &record.copies {
        let old = read(&dir.join(kept))?
            .with_context(|| format!("{} is gone: nothing was undone", dir.join(kept).display()))?;
        olds.push((name, old));
    }
    for (name, old) in olds {
        let path = dir.join(name);
        let now = read(&path)?;
        if now.as_ref() == Some(&old) {
            continue;
        }
        let text = texts.iter().find(|t| t.name == name);
        if let Some(now) = now.filter(|now| !text.is_some_and(|t| is_programs(t, now))) {
            out.edited
                .push((name.clone(), keep(dir, name, "before-undo", &now)?));
        }
        write(&path, &old)?;
        out.back.push(name.clone());
    }
    let path = dir.join(RULES);
    if let Some(now) = rules.filter(|_| !record.added.is_empty()) {
        match now.split_once(&format!("\n{}", record.added)) {
            Some((before, after)) => {
                write(&path, &format!("{}\n{after}", before.trim_end()))?;
            }
            // Not yet written, or the person changed it: which one, the copies' state says.
            None => out.rules_stay = record.phase == Phase::Taken,
        }
    }
    if let Some(all) = &mut left {
        for (name, gone) in &record.left {
            if let Some(of) = all.get_mut(name) {
                of.retain(|m| !gone.contains(&m.passage));
            }
        }
        write(&left_out_path(dir), &serde_json::to_string_pretty(all)?)?;
    }
    std::fs::remove_file(record_path(dir)).context("delete rules-taken.json")?;
    Ok(out)
}

#[cfg(test)]
mod tests;
