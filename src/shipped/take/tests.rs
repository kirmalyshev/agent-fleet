use super::*;

const OLD: &str = "# Fleet\n\nOld words\nin two lines.\n\n## Merging\n\n- One.\n- Two.\n\n## Guards\n\nNever round a guard.\n";
const NOW: &str = "# Fleet\n\nNew words.\n\n## Merging\n\n- One.\n- Two.\n\n## Disk\n\nLook at the disk.\n\n## Guards\n\nNever round a guard.\n";
/// A line of the person's, one passage changed inside, one left out and a fence of their own.
const EDITED: &str = "# Fleet\n\nOld words in\ntwo lines.\n\n## Merging\n\n- One, on a Monday.\n- Two.\n- Never on a Friday.\n\n```\n- a list\n\nin a fence\n```\n\n## Guards\n\nNever round a guard.\n";
const OURS: &str = "# Ours\n\nBe kind.\n";

fn texts_of(versions: &[&str], now: &'static str) -> [Text; 1] {
    let lines = |of: Vec<String>| -> &'static str {
        let all: String = of.iter().map(|l| format!("{l}\n")).collect();
        Box::leak(all.into_boxed_str())
    };
    let mut first = BTreeMap::new();
    for (i, text) in versions.iter().enumerate() {
        for block in super::super::blocks(text) {
            first.entry(hash(block.as_bytes())).or_insert(i + 1);
        }
    }
    [Text {
        name: "coordinator.md",
        now,
        history: lines(versions.iter().map(|t| hash(t.as_bytes())).collect()),
        passages: lines(first.iter().map(|(h, at)| format!("{h} {at}")).collect()),
        after: "",
    }]
}

fn texts() -> [Text; 1] {
    texts_of(&[OLD, NOW], NOW)
}

fn undo_one(dir: &Path) -> Undone {
    let mut undone = undo_of(&texts(), dir, false).unwrap();
    assert_eq!(undone.len(), 1);
    undone.remove(0)
}

fn files(dir: &Path) -> BTreeMap<String, String> {
    let all = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap());
    all.map(|f| (f.file_name().into_string().unwrap(), f.path()))
        .filter(|(name, _)| !name.ends_with(".lock"))
        .map(|(name, path)| (name, std::fs::read_to_string(path).unwrap()))
        .collect()
}

fn dir_with(copy: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("coordinator.md"), copy).unwrap();
    dir
}

fn by() -> By<'static> {
    By {
        who: "a person",
        at: "now",
    }
}

fn go(dir: &Path, leave_out: bool) -> Option<Took> {
    take_of(&texts(), dir, "1", leave_out.then(by), &mut |_| Ok(())).unwrap()
}

fn of(parts: &[Passage]) -> Vec<&str> {
    parts.iter().map(|p| p.text.as_str()).collect()
}

#[test]
fn an_edited_copy_is_told_part_by_part() {
    let split = split(&texts()[0], EDITED, &BTreeSet::new());
    let fence = "```\n- a list\n\nin a fence\n```";
    assert_eq!(
        of(&split.theirs),
        ["- One, on a Monday.", "- Never on a Friday.", fence]
    );
    let merging = Some("## Merging");
    assert!(split.theirs.iter().all(|p| p.under.as_deref() == merging));
    assert_eq!(split.programs, 3, "rewrapped words are the same words");
    // The copy is of the first version: what the second brought was never taken out of it.
    assert_eq!(of(&split.gone), ["- One."]);
    assert_eq!(of(&split.newer), ["New words.", "Look at the disk."]);
}

#[test]
fn a_copy_nobody_edited_holds_nothing_to_take() {
    for copy in [OLD, NOW] {
        let dir = dir_with(copy);
        assert_eq!(go(dir.path(), false), None);
        assert_eq!(files(dir.path()).len(), 1, "nothing was written");
    }
}

#[test]
fn a_take_moves_the_persons_parts_and_an_undo_brings_the_old_files_back() {
    let dir = dir_with(EDITED);
    let dir = dir.path();
    std::fs::write(dir.join(RULES), OURS).unwrap();
    let before = files(dir);
    let took = go(dir, false).unwrap();
    assert_eq!((took.parts, took.left_out), (3, 0));
    assert_eq!(took.kept, ["coordinator.md.before-1"]);
    let now = files(dir);
    assert_eq!(now["coordinator.md"], NOW);
    assert_eq!(now["coordinator.md.before-1"], EDITED);
    assert_eq!(
        now[RULES],
        "# Ours\n\nBe kind.\n\n".to_string()
            + BELOW
            + "\n\n# From your coordinator.md: for the coordinator alone\n\n\
         ## Merging\n\n- One, on a Monday.\n\n- Never on a Friday.\n\n\
         ```\n- a list\n\nin a fence\n```\n"
    );
    // A second one finds nothing, and does not lose the way back.
    assert_eq!(go(dir, false), None);
    assert_eq!(files(dir), now);
    let undone = undo_one(dir);
    assert_eq!(undone.back, ["coordinator.md"]);
    assert!(!undone.rules_stay && undone.edited.is_empty());
    let mut back = files(dir);
    let kept = back.remove("coordinator.md.before-1");
    assert_eq!(kept.as_deref(), Some(EDITED));
    assert_eq!(back, before);
    assert!(undo_of(&texts(), dir, false).unwrap().is_empty());
}

#[test]
fn a_write_that_fails_half_way_leaves_the_old_files_in_use() {
    for at in [RULES, "left", "coordinator.md", "record"] {
        let dir = dir_with(EDITED);
        let dir = dir.path();
        std::fs::write(dir.join(RULES), OURS).unwrap();
        let mut reached = false;
        let e = take_of(&texts(), dir, "1", Some(by()), &mut |step| {
            reached |= step == at;
            if step == at {
                bail!("disk full");
            }
            Ok(())
        })
        .unwrap_err();
        assert!(reached && format!("{e:#}").contains("nothing was taken"));
        let now = files(dir);
        assert_eq!(now["coordinator.md"], EDITED, "{at}");
        assert_eq!(now[RULES], OURS, "{at}");
        assert!(marked(dir, "coordinator.md").unwrap().is_empty(), "{at}");
        assert!(!unfinished(dir), "{at}");
    }
}

/// The program itself died, and the person edited the copy since: no other take begins, and
/// the undo names where the new words are.
#[test]
fn a_take_that_died_stops_the_next_one_until_it_is_undone() {
    let dir = dir_with(EDITED);
    let dir = dir.path();
    go(dir, false).unwrap();
    let mut half = takes(dir).unwrap();
    half[0].phase = Phase::Taking;
    write_takes(dir, &half).unwrap();
    let newer = format!("{EDITED}\nA new rule.\n");
    std::fs::write(dir.join("coordinator.md"), &newer).unwrap();
    assert!(unfinished(dir));
    let before = files(dir);
    let e = take_of(&texts(), dir, "1", None, &mut |_| Ok(())).unwrap_err();
    assert!(e.to_string().contains("agent-fleet rules --undo"), "{e:#}");
    assert_eq!(files(dir), before);
    let undone = undo_one(dir);
    assert_eq!(files(dir)[&undone.edited[0].1], newer);
    assert_eq!(files(dir)["coordinator.md"], EDITED);
    assert_eq!(go(dir, false).unwrap().parts, 3);
}

#[test]
fn what_is_left_out_stays_out_and_what_protects_the_person_does_not() {
    // "New words" came with the second version, so the copy is as new as that.
    let dir = dir_with("# Fleet\n\nNew words.\n\n## Merging\n\n- Two.\n");
    let dir = dir.path();
    let took = go(dir, true).unwrap();
    assert_eq!((took.parts, took.left_out), (0, 2), "One and the disk");
    assert!(!dir.join(RULES).exists(), "nothing of the person's to move");
    let force = without(NOW, &marked(dir, "coordinator.md").unwrap());
    for (words, stays) in [("- One.", false), ("disk", false), ("Never round", true)] {
        assert_eq!(force.contains(words), stays, "{words}:\n{force}");
    }
    undo_one(dir);
    assert!(marked(dir, "coordinator.md").unwrap().is_empty());
}

#[test]
fn an_undo_keeps_what_was_written_since() {
    let dir = dir_with(EDITED);
    let dir = dir.path();
    go(dir, false).unwrap();
    std::fs::write(dir.join("coordinator.md"), "my new file\n").unwrap();
    let rules = files(dir)[RULES].replace("a Friday", "any Friday");
    std::fs::write(dir.join(RULES), &rules).unwrap();
    assert!(undo_one(dir).rules_stay);
    let now = files(dir);
    assert_eq!(now["coordinator.md"], EDITED);
    assert_eq!(now["coordinator.md.before-undo"], "my new file\n");
    assert_eq!(now[RULES], rules);
}

/// Both files are read by other versions of the program: a field this one does not know is no
/// fault, and a file it cannot read changes nothing.
#[test]
fn a_newer_field_is_read_over_and_an_unreadable_file_stops_with_nothing_changed() {
    for (file, field) in [
        ("rules-taken.json", "\"phase\""),
        ("shipped-left-out.json", "\"passage\""),
    ] {
        let dir = dir_with(EDITED);
        let dir = dir.path();
        assert_eq!(go(dir, true).unwrap().left_out, 1);
        let whole = files(dir)[file].clone();
        for bad in ["{", "{\"takes\": [{\"phase\": \"a later one\"}]}"] {
            std::fs::write(dir.join(file), bad).unwrap();
            let before = files(dir);
            let undone = undo_of(&texts(), dir, false).unwrap_err();
            assert!(format!("{undone:#}").contains(file), "{undone:#}");
            std::fs::write(dir.join("coordinator.md"), EDITED).unwrap();
            let took = take_of(&texts(), dir, "2", None, &mut |_| Ok(())).unwrap_err();
            assert!(format!("{took:#}").contains(file), "{took:#}");
            assert_eq!(files(dir)["coordinator.md"], EDITED);
            std::fs::write(dir.join("coordinator.md"), NOW).unwrap();
            assert_eq!(files(dir), before, "{file}");
        }
        let newer = whole.replacen(field, &format!("\"newer\": 1, {field}"), 1);
        std::fs::write(dir.join(file), newer).unwrap();
        assert!(!undo_of(&texts(), dir, false).unwrap().is_empty(), "{file}");
        assert_eq!(files(dir)["coordinator.md"], EDITED);
    }
}

/// Two takes: each is undone by itself, and all of them by one command.
#[test]
fn each_take_is_kept_until_it_is_undone() {
    let dir = dir_with(EDITED);
    let dir = dir.path();
    std::fs::write(dir.join(RULES), OURS).unwrap();
    let second = NOW.replace(
        "Look at the disk.",
        "Look at the disk.\n\nAnd at the clock.",
    );
    let twice = || {
        go(dir, false).unwrap();
        std::fs::write(dir.join("coordinator.md"), &second).unwrap();
        assert_eq!(go(dir, false).unwrap().parts, 1);
        assert!(files(dir)[RULES].contains("a Friday") && files(dir)[RULES].contains("the clock"));
    };
    twice();
    let undone = undo_one(dir);
    assert_eq!((undone.back.len(), undone.earlier), (1, 1));
    assert_eq!(files(dir)["coordinator.md"], second);
    assert!(files(dir)[RULES].contains("a Friday") && !files(dir)[RULES].contains("the clock"));
    let undone = undo_one(dir);
    assert_eq!(undone.earlier, 0);
    assert_eq!(files(dir)["coordinator.md"], EDITED);
    assert_eq!(files(dir)[RULES], OURS);

    twice();
    let undone = undo_of(&texts(), dir, true).unwrap();
    assert_eq!(undone.len(), 2);
    let now = files(dir);
    assert_eq!(
        (&now["coordinator.md"], &now[RULES]),
        (&EDITED.into(), &OURS.into())
    );
    // What was written between the two is in neither of those files, so its place is named.
    let (_, kept) = &undone[1].edited[0];
    assert_eq!(now[kept], second);

    // One old file is gone: not even the newer take is undone.
    twice();
    let first = takes(dir).unwrap()[0].copies["coordinator.md"].clone();
    std::fs::remove_file(dir.join(&first)).unwrap();
    let before = files(dir);
    let e = undo_of(&texts(), dir, true).unwrap_err();
    assert!(e.to_string().contains(&first), "{e:#}");
    assert_eq!(files(dir), before);
}

/// The person sees what stays out, and what an edit since put in force again.
#[test]
fn what_was_left_out_is_named_and_is_in_force_again_in_an_edited_copy() {
    let dir = dir_with("# Fleet\n\nNew words.\n\n## Merging\n\n- Two.\n");
    let dir = dir.path();
    let said = || left_out_parts_of(&texts(), dir, "coordinator.md").unwrap();
    assert!(said().out.is_empty() && said().on.is_empty());
    go(dir, true).unwrap();
    assert_eq!(of(&said().out), ["- One.", "Look at the disk."]);
    assert_eq!(said().on, ["now"]);
    assert!(said().again.is_empty());
    // The whole text stands in the file: with a line more it is an edited copy, all in force.
    std::fs::write(dir.join("coordinator.md"), format!("{NOW}\nMine.\n")).unwrap();
    assert!(said().out.is_empty());
    assert_eq!(of(&said().again), ["- One.", "Look at the disk."]);
    let took = go(dir, false).unwrap();
    assert_eq!(
        (took.left_out, took.before),
        (2, 2),
        "an earlier word still counts"
    );
    assert_eq!(said().out.len(), 2, "after a take they stay out again");
}

/// People keep these files in a repository of their own and link to them.
#[test]
fn a_file_that_is_a_link_stays_one_and_its_own_file_is_changed() {
    let own = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let own_file = |name: &str| std::fs::read_to_string(own.path().join(name)).unwrap();
    for (name, text) in [("coordinator.md", EDITED), (RULES, OURS)] {
        std::fs::write(own.path().join(name), text).unwrap();
        std::os::unix::fs::symlink(own.path().join(name), dir.join(name)).unwrap();
    }
    let links = || {
        ["coordinator.md", RULES].iter().all(|name| {
            std::fs::symlink_metadata(dir.join(name))
                .unwrap()
                .is_symlink()
        })
    };
    go(dir, false).unwrap();
    assert!(links());
    assert_eq!(own_file("coordinator.md"), NOW);
    assert!(own_file(RULES).starts_with(OURS) && own_file(RULES).contains("a Friday"));
    undo_one(dir);
    assert!(links());
    assert_eq!(own_file("coordinator.md"), EDITED);
    assert_eq!(own_file(RULES), OURS);

    // A link to nothing: the parts would land beside the person's own file.
    std::fs::remove_file(own.path().join(RULES)).unwrap();
    let e = take_of(&texts(), dir, "1", None, &mut |_| Ok(())).unwrap_err();
    assert!(format!("{e:#}").contains("nothing was taken"), "{e:#}");
    assert!(links());
    assert_eq!(own_file("coordinator.md"), EDITED);
}

/// After an update the old text is read until the host renews it.
#[test]
fn what_was_left_out_stays_out_of_an_older_text_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coordinator.md");
    let passage = "Look at the disk.";
    let mark = |text: &str| {
        let mark = serde_json::json!({"coordinator.md": [{"passage": hash(text.as_bytes()),
            "why": "w", "by": "b", "at": "now", "cut": true}]});
        std::fs::write(left_out_path(dir.path()), mark.to_string()).unwrap();
    };
    mark(passage);
    let [text] = texts_of(&[NOW, OLD], OLD);
    assert!(!in_force_of(&[text], &path, NOW.into()).contains(passage));
    let [text] = texts();
    let edited = format!("{NOW}\nMine.\n");
    assert_eq!(in_force_of(&[text], &path, edited.clone()), edited);
}

/// #2581: what `doctor --left-out` marked ends a reminder; an upgrade must not cut by it.
#[test]
fn a_mark_of_doctors_cuts_nothing() {
    let dir = dir_with(NOW);
    let dir = dir.path();
    let mark = serde_json::json!({"coordinator.md": [{"passage": hash(b"Look at the disk."),
        "why": "w", "by": "b", "at": "2026-01-01"}]});
    std::fs::write(left_out_path(dir), mark.to_string()).unwrap();
    let path = dir.join("coordinator.md");
    assert_eq!(in_force_of(&texts(), &path, NOW.into()), NOW);
    let said = left_out_parts_of(&texts(), dir, "coordinator.md").unwrap();
    assert!(said.out.is_empty() && said.on.is_empty());
    // In an edited copy such a part is like any other it lacks, and may be left out in truth.
    let edited = NOW.replace("Look at the disk.\n\n", "") + "\nMine.\n";
    std::fs::write(&path, edited).unwrap();
    let split = splits_of(&texts(), dir).unwrap().remove(0);
    assert_eq!(of(&split.gone), ["Look at the disk."]);
    assert_eq!(go(dir, true).unwrap().left_out, 1);
    assert!(!in_force_of(&texts(), &path, NOW.into()).contains("Look at the disk."));
    undo_one(dir);
    let left: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(left_out_path(dir)).unwrap()).unwrap();
    assert_eq!(left, mark, "doctor's own mark stays");
}

/// What is left out goes whole: no text that is shipped is left with half a fenced block, or
/// without a part that was not named.
#[test]
fn each_part_of_a_shipped_text_can_be_left_out_by_itself() {
    let fences = |text: &str| {
        let marks = text.lines().map(str::trim);
        marks
            .filter(|l| l.starts_with("```") || l.starts_with("~~~"))
            .count()
    };
    let words = |text: &str| -> Vec<String> {
        let parts = parts(text).into_iter().filter(|p| p.heading.is_none());
        parts.map(|p| p.words).collect()
    };
    let mut fenced = 0;
    for text in &TEXTS {
        let all = words(text.now);
        for (i, (part, under)) in under_headings(text.now)
            .into_iter()
            .filter(|(p, _)| p.heading.is_none())
            .enumerate()
        {
            fenced += usize::from(part.words.starts_with("```"));
            let left = BTreeSet::from([hash(part.words.as_bytes())]);
            let rest = without(text.now, &left);
            assert_eq!(fences(&rest) % 2, 0, "{}: {}", text.name, part.words);
            let mut wanted = all.clone();
            if !protects(under.as_deref()) {
                wanted.remove(i);
            }
            assert_eq!(words(&rest), wanted, "{}: {}", text.name, part.words);
        }
    }
    assert!(fenced > 0, "a text with a fenced block is among them");
}

/// A word changed inside a fenced block: the block is one part, and the text after it another.
#[test]
fn a_changed_fenced_block_is_one_part_whole() {
    const TEXT: &str = "Rules:\n- Write it so:\n\n  ```\n  - one\n\n  All green.\n  ```\n  A command goes elsewhere.\n- Last.\n";
    let [text] = texts_of(&[TEXT], TEXT);
    let split = split(
        &text,
        &TEXT.replace("All green", "All red"),
        &BTreeSet::new(),
    );
    assert_eq!(of(&split.gone), ["  ```\n  - one\n\n  All green.\n  ```"]);
    assert_eq!(split.theirs.len(), 1);
    let force = without(TEXT, &split.missing.into_iter().collect());
    assert_eq!(
        force,
        "Rules:\n- Write it so:\n\n  A command goes elsewhere.\n- Last.\n"
    );
}

/// A section that was left out whole gets a part in a later version.
#[test]
fn a_heading_stays_as_long_as_a_part_under_it_does() {
    let left = BTreeSet::from([hash(b"Look at the disk.")]);
    assert!(!without(NOW, &left).contains("## Disk"));
    let later = NOW.replace(
        "Look at the disk.",
        "Look at the disk.\n\nAnd at the memory.",
    );
    let force = without(&later, &left);
    assert!(force.contains("## Disk\n\n\nAnd at the memory.") && !force.contains("Look at"));
    // One of a deeper level counts for the one above it.
    let deep = NOW.replace(
        "Look at the disk.",
        "Look at the disk.\n\n### Sizes\n\nIn GB.",
    );
    assert!(without(&deep, &left).contains("## Disk"));
}

/// Notes above the line where a brief begins reach no agent, and do not begin to.
#[test]
fn the_notes_above_a_brief_stay_in_the_old_file() {
    let [mut text] = texts();
    text.name = "brief.md";
    let texts = [text];
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let copy = format!("My notes.\n--- brief ---\n\n{EDITED}");
    std::fs::write(dir.join("brief.md"), &copy).unwrap();
    let took = take_of(&texts, dir, "1", None, &mut |_| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(
        (took.parts, &took.notes[..]),
        (3, &["brief.md.before-1".to_string()][..])
    );
    let now = files(dir);
    assert!(!now[RULES].contains("notes") && !now[RULES].contains("--- brief ---"));
    assert_eq!(
        (&now["brief.md"], &now["brief.md.before-1"]),
        (&NOW.into(), &copy)
    );
    undo_of(&texts, dir, true).unwrap();
    assert_eq!(files(dir)["brief.md"], copy);
}
