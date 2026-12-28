//! `agent-fleet rules --take` (#2823): of an edited copy, what the program once shipped is the
//! program's again, and every other part moves to the operator's `rules.md`, word for word. Until
//! then an edited copy stays in full force. Nothing is deleted, and `--undo` brings the old files
//! back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{
    LeftOut, Part, TEXTS, Text, hash, lacking_parts, left_out_path, left_outs, parts,
    replace as write,
};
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
    /// Parts of the program's text that are neither in the copy nor marked as left out, and
    /// that came no later than the newest part of the copy: its person took them out.
    pub gone: Vec<Passage>,
    /// Those that came later: the copy never had them.
    pub newer: Vec<Passage>,
    /// The hashes of those of `gone` that may be left out: what `--leave-out` marks.
    missing: Vec<String>,
    /// The person's notes above the line where a brief begins: no agent is given them.
    pub notes: bool,
}

/// The sections of a text that protect the person: no part of them can be left out.
const PROTECT: [&str; 2] = ["## Guards", "## Asking the human"];

impl Passage {
    pub fn protects(&self) -> bool {
        protects(self.under.as_deref())
    }
}

impl Split {
    /// How many of the parts taken out of it may be left out for good.
    pub fn leavable(&self) -> usize {
        self.gone.iter().filter(|p| !p.protects()).count()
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
            if part.heading.is_some() {
                at = Some(part.raw(text));
            }
            (part, at.clone())
        })
        .collect()
}

/// The parts `which` picks, none of them a heading that has a picked part under it.
fn passages(text: &str, which: impl Fn(&Part, Option<&str>) -> bool) -> Vec<Passage> {
    let all = under_headings(text);
    let picked: Vec<bool> = all.iter().map(|(p, h)| which(p, h.as_deref())).collect();
    let mut out: Vec<Passage> = Vec::new();
    let mut end = None;
    for (i, (part, under)) in all.iter().enumerate().filter(|(i, _)| picked[*i]) {
        let heading = part.heading.is_some();
        let next = all.get(i + 1).zip(picked.get(i + 1));
        if heading && next.is_some_and(|((p, _), yes)| *yes && p.heading.is_none()) {
            continue;
        }
        out.push(Passage {
            under: under.clone().filter(|_| !heading),
            text: part.raw(text),
            close: end == Some(part.from),
        });
        end = Some(part.to);
    }
    out
}

fn split(text: &Text, whole: &str, left: &BTreeSet<String>) -> Split {
    // As a brief is read: what stands above that line reaches no agent, and must not begin to.
    let copy = match text.name {
        "brief.md" => crate::brief::brief_body(whole),
        _ => whole,
    };
    let first = text.first_versions();
    let version = |p: &Part| first.get(&hash(p.words.as_bytes())).copied();
    let known = |p: &Part| version(p).is_some();
    let copys = parts(copy).iter().filter_map(version).max().unwrap_or(0);
    let theirs = passages(copy, |p, _| !known(p));
    let programs = parts(copy)
        .iter()
        .filter(|p| p.heading.is_none() && known(p))
        .count();
    let missing: BTreeSet<String> = lacking_parts(text.now, copy)
        .iter()
        .map(|p| hash(p.words.as_bytes()))
        .collect();
    let stays_out = |h: &String, under: Option<&str>| left.contains(h) && !protects(under);
    let lacks = |p: &Part, under: Option<&str>| {
        let h = hash(p.words.as_bytes());
        missing.contains(&h) && !stays_out(&h, under)
    };
    // One in no list is a fault of the list: it comes back, as what is new does.
    let had = |p: &Part| version(p).is_some_and(|v| v <= copys);
    let gone = |p: &Part, under: Option<&str>| lacks(p, under) && had(p);
    Split {
        name: text.name,
        programs,
        theirs,
        gone: no_bare_headings(passages(text.now, gone)),
        newer: no_bare_headings(passages(text.now, |p, under| lacks(p, under) && !had(p))),
        missing: under_headings(text.now)
            .iter()
            .filter(|(p, h)| p.heading.is_none() && gone(p, h.as_deref()))
            .filter(|(_, h)| !protects(h.as_deref()))
            .map(|(p, _)| hash(p.words.as_bytes()))
            .collect(),
        notes: copy.len() < whole.trim_start_matches('\n').len(),
    }
}

fn no_bare_headings(mut parts: Vec<Passage>) -> Vec<Passage> {
    parts.retain(|p| p.under.is_some() || !p.text.starts_with('#'));
    parts
}

/// The parts of one text that its person left out for good.
#[derive(Debug, Default)]
pub struct LeftOutParts {
    /// The days on which they said so.
    pub on: Vec<String>,
    /// Those no agent gets.
    pub out: Vec<Passage>,
    /// Those that are in force all the same: they stand in the copy, which was edited since.
    pub again: Vec<Passage>,
}

/// What of the text `name` was left out for good in `dir`.
pub fn left_out_parts(dir: &Path, name: &str) -> Result<LeftOutParts> {
    left_out_parts_of(&TEXTS, dir, name)
}

fn left_out_parts_of(texts: &[Text], dir: &Path, name: &str) -> Result<LeftOutParts> {
    let Some(text) = texts.iter().find(|t| t.name == name) else {
        return Ok(LeftOutParts::default());
    };
    let copy = read(&dir.join(name))?.filter(|copy| !is_programs(text, copy));
    let marks = marked(dir, name)?;
    // Of an edited copy, what is in it is in force; of the program's text nothing marked is.
    let lacking: Option<BTreeSet<String>> = copy.map(|copy| {
        let lacking = lacking_parts(text.now, &copy);
        lacking.iter().map(|p| hash(p.words.as_bytes())).collect()
    });
    let of = |again: bool| {
        no_bare_headings(passages(text.now, |p, under| {
            let h = hash(p.words.as_bytes());
            let in_copy = lacking.as_ref().is_some_and(|l| !l.contains(&h));
            marks.contains(&h) && !protects(under) && in_copy == again
        }))
    };
    let now: BTreeSet<String> = parts(text.now)
        .iter()
        .map(|p| hash(p.words.as_bytes()))
        .collect();
    let on: BTreeSet<String> = left_outs(dir)?
        .remove(name)
        .into_iter()
        .flatten()
        .filter(|m| m.cut && now.contains(&m.passage))
        .map(|m| m.at.split(' ').next().unwrap_or_default().to_string())
        .collect();
    Ok(LeftOutParts {
        on: on.into_iter().collect(),
        out: of(false),
        again: of(true),
    })
}

fn is_programs(text: &Text, copy: &str) -> bool {
    copy == text.now || text.history.lines().any(|l| l == hash(copy.as_bytes()))
}

/// The passages of `name` no agent is given. A mark of `doctor --left-out` is none of them.
fn marked(dir: &Path, name: &str) -> Result<BTreeSet<String>> {
    let all = left_outs(dir)?;
    let of = all.get(name).into_iter().flatten().filter(|m| m.cut);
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
    in_force_of(&TEXTS, path, text)
}

fn in_force_of(texts: &[Text], path: &Path, text: String) -> String {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return text;
    };
    // One of an older version too: an updated program reads it before the host renews it.
    match texts
        .iter()
        .find(|t| name == t.name && is_programs(t, &text))
    {
        // A list that cannot be read leaves nothing out.
        Some(t) => without(&text, &marked(dir, t.name).unwrap_or_default()),
        None => text,
    }
}

/// `text` without the parts in `left`. A heading goes with the last part under it, and stays as
/// long as one does: a part that a later version brings has its heading.
fn without(text: &str, left: &BTreeSet<String>) -> String {
    let all = under_headings(text);
    let mut cut: Vec<bool> = all
        .iter()
        .map(|(p, h)| {
            p.heading.is_none()
                && left.contains(&hash(p.words.as_bytes()))
                && !protects(h.as_deref())
        })
        .collect();
    if !cut.contains(&true) {
        return text.to_string();
    }
    for i in 0..all.len() {
        let Some(level) = all[i].0.heading else {
            continue;
        };
        let mut under = (i + 1..all.len())
            .take_while(|j| all[*j].0.heading.is_none_or(|l| l > level))
            .filter(|j| all[*j].0.heading.is_none())
            .peekable();
        cut[i] = under.peek().is_some() && under.all(|j| cut[j]);
    }
    let gone: BTreeSet<usize> = all
        .iter()
        .zip(&cut)
        .filter(|(_, cut)| **cut)
        .flat_map(|((p, _), _)| p.from..p.to)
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

/// Every `--take` that was not undone, the newest last; `rules-taken.json` beside the files.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Takes {
    takes: Vec<Record>,
}

/// What one `--take` did, for `--undo`.
#[derive(Clone, Debug, Serialize, Deserialize)]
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

fn takes(dir: &Path) -> Result<Vec<Record>> {
    let path = record_path(dir);
    let Some(text) = read(&path)? else {
        return Ok(Vec::new());
    };
    let all: Takes =
        serde_json::from_str(&text).with_context(|| format!("read {}", path.display()))?;
    Ok(all.takes)
}

/// Whether a `--take` ended half way: `--undo` takes it back, and no other begins before.
pub fn unfinished(dir: &Path) -> bool {
    takes(dir).is_ok_and(|all| all.last().is_some_and(|r| r.phase == Phase::Taking))
}

fn read(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn write_takes(dir: &Path, takes: &[Record]) -> Result<()> {
    if takes.is_empty() {
        return std::fs::remove_file(record_path(dir)).context("delete rules-taken.json");
    }
    let all = Takes {
        takes: takes.to_vec(),
    };
    write(&record_path(dir), &serde_json::to_string_pretty(&all)?)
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

/// Above the first part a `--take` put into `rules.md`; a comment, so no agent is given it.
const BELOW: &str = "\
<!-- What stands below was moved here by `agent-fleet rules --take`. Write your own rules above
this line: below it, a line belongs to the title it stands under. -->";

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
    /// How many parts of the program's text stay out of what agents are given.
    pub left_out: usize,
    /// How many of those an earlier `--take --leave-out` left out.
    pub before: usize,
    /// The old files whose notes above the brief stay there alone.
    pub notes: Vec<String>,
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
    let mut all = takes(dir)?;
    // Not taken back here: the copy may have been edited since, and that must be said.
    if all.last().is_some_and(|r| r.phase == Phase::Taking) {
        bail!("an earlier --take ended half way: run `agent-fleet rules --undo` first");
    }
    let splits = splits_of(texts, dir)?;
    if splits.is_empty() {
        return Ok(None);
    }
    let rules = read(&dir.join(RULES))?.filter(|r| !r.trim().is_empty());
    let theirs = splits.iter().filter(|s| !s.theirs.is_empty());
    let mut added: Vec<String> = theirs.map(section).collect();
    if !added.is_empty() && !rules.as_deref().unwrap_or_default().contains(BELOW) {
        added.insert(0, format!("{BELOW}\n"));
    }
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
    all.push(plan.clone());
    write_takes(dir, &all)?;
    let mut done = all.clone();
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
                    cut: true,
                }));
            }
            write(&left_out_path(dir), &serde_json::to_string_pretty(&all)?)?;
        }
        for text in texts.iter().filter(|t| plan.copies.contains_key(t.name)) {
            step(text.name)?;
            write(&dir.join(text.name), text.now)?;
        }
        step("record")?;
        if let Some(this) = done.last_mut() {
            this.phase = Phase::Taken;
        }
        write_takes(dir, &done)
    };
    if let Err(e) = write_all() {
        return Err(match restore(texts, dir, &mut all) {
            Ok(_) => e.context("nothing was taken: your files are as they were"),
            Err(back) => e.context(format!(
                "not all was taken back ({back:#}): run `agent-fleet rules --undo`"
            )),
        });
    }
    let mut left_out = 0;
    for split in &splits {
        left_out += left_out_parts_of(texts, dir, split.name)?.out.len();
    }
    let new: usize = match leave_out {
        Some(_) => splits.iter().map(Split::leavable).sum(),
        None => 0,
    };
    Ok(Some(Took {
        parts: splits.iter().map(|s| s.theirs.len()).sum(),
        kept: plan.copies.values().cloned().collect(),
        left_out,
        before: left_out.saturating_sub(new),
        notes: splits
            .iter()
            .filter(|s| s.notes)
            .filter_map(|s| plan.copies.get(s.name).cloned())
            .collect(),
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
    /// How many takes before it still stand.
    pub earlier: usize,
}

/// Brings back what the newest `--take` replaced, or with `every` what each of them did, the
/// newest first; empty where there is none.
pub fn undo(dir: &Path, every: bool) -> Result<Vec<Undone>> {
    undo_of(&TEXTS, dir, every)
}

fn undo_of(texts: &[Text], dir: &Path, every: bool) -> Result<Vec<Undone>> {
    let _held = crate::lock::lock_blocking(&dir.join("rules-taken.lock"))?;
    let mut all = takes(dir)?;
    let mut out = Vec::new();
    let last = if every {
        0
    } else {
        all.len().saturating_sub(1)
    };
    // Of all, before the first is undone: what is gone or cannot be read changes nothing.
    for (name, kept) in all[last..].iter().flat_map(|r| &r.copies) {
        old_copy(dir, name, kept)?;
    }
    while all.len() > last {
        out.push(restore(texts, dir, &mut all)?);
    }
    Ok(out)
}

fn old_copy(dir: &Path, name: &str, kept: &str) -> Result<String> {
    read(&dir.join(kept))?.with_context(|| {
        format!(
            "{}, the old {name}, is gone: nothing was undone",
            dir.join(kept).display()
        )
    })
}

/// Undoes the newest of `takes`. The old copies first: while both are there, a part is in two files and never in none. May be
/// run again after it failed half way.
fn restore(texts: &[Text], dir: &Path, takes: &mut Vec<Record>) -> Result<Undone> {
    let mut out = Undone::default();
    let Some(record) = takes.last() else {
        return Ok(out);
    };
    // All is read before the first write: what cannot be read stops it with nothing changed.
    let mut left = match record.left.is_empty() {
        true => None,
        false => Some(left_outs(dir)?),
    };
    let rules = read(&dir.join(RULES))?;
    let mut olds = Vec::new();
    for (name, kept) in &record.copies {
        olds.push((name, old_copy(dir, name, kept)?));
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
        match now.rsplit_once(&format!("\n{}", record.added)) {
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
                of.retain(|m| !(m.cut && gone.contains(&m.passage)));
            }
        }
        write(&left_out_path(dir), &serde_json::to_string_pretty(all)?)?;
    }
    takes.pop();
    write_takes(dir, takes)?;
    out.earlier = takes.len();
    Ok(out)
}

#[cfg(test)]
mod tests;
