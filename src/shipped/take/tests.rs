use super::*;

const OLD: &str = "# Fleet\n\nOld words\nin two lines.\n\n## Merging\n\n- One.\n- Two.\n\n## Guards\n\nNever round a guard.\n";
const NOW: &str = "# Fleet\n\nNew words.\n\n## Merging\n\n- One.\n- Two.\n\n## Disk\n\nLook at the disk.\n\n## Guards\n\nNever round a guard.\n";
/// A line of the person's, one passage changed inside, one left out and a fence of their own.
const EDITED: &str = "# Fleet\n\nOld words in\ntwo lines.\n\n## Merging\n\n- One, on a Monday.\n- Two.\n- Never on a Friday.\n\n```\n- a list\n\nin a fence\n```\n\n## Guards\n\nNever round a guard.\n";
const OURS: &str = "# Ours\n\nBe kind.\n";

fn texts() -> [Text; 1] {
    let lines = |of: Vec<String>| -> &'static str {
        let all: BTreeSet<String> = of.into_iter().collect();
        let all: String = all.iter().map(|l| format!("{l}\n")).collect();
        Box::leak(all.into_boxed_str())
    };
    let ever = [OLD, NOW].into_iter().flat_map(super::super::blocks);
    [Text {
        name: "coordinator.md",
        now: NOW,
        history: lines([OLD, NOW].map(|t| hash(t.as_bytes())).to_vec()),
        passages: lines(ever.map(|b| hash(b.as_bytes())).collect()),
        after: "",
    }]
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
    assert_eq!(
        of(&split.lacks),
        ["New words.", "- One.", "Look at the disk."]
    );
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
        "# Ours\n\nBe kind.\n\n# From your coordinator.md: for the coordinator alone\n\n\
         ## Merging\n\n- One, on a Monday.\n\n- Never on a Friday.\n\n\
         ```\n- a list\n\nin a fence\n```\n"
    );
    // A second one finds nothing, and does not lose the way back.
    assert_eq!(go(dir, false), None);
    assert_eq!(files(dir), now);
    let undone = undo_of(&texts(), dir).unwrap().unwrap();
    assert_eq!(undone.back, ["coordinator.md"]);
    assert!(!undone.rules_stay && undone.edited.is_empty());
    let mut back = files(dir);
    let kept = back.remove("coordinator.md.before-1");
    assert_eq!(kept.as_deref(), Some(EDITED));
    assert_eq!(back, before);
    assert_eq!(undo_of(&texts(), dir).unwrap(), None);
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

/// The program itself died: what it wrote stands, and the next run takes it back first.
#[test]
fn a_take_that_died_is_taken_back_by_the_next_one() {
    let dir = dir_with(EDITED);
    let dir = dir.path();
    go(dir, false).unwrap();
    let whole = files(dir);
    let mut half = record(dir).unwrap().unwrap();
    half.phase = Phase::Taking;
    write_record(dir, &half).unwrap();
    std::fs::write(dir.join("coordinator.md"), EDITED).unwrap();
    assert!(unfinished(dir));
    assert_eq!(go(dir, false).unwrap().parts, 3);
    assert_eq!(files(dir), whole, "the parts are in rules.md once");
}

#[test]
fn what_is_left_out_stays_out_and_what_protects_the_person_does_not() {
    let dir = dir_with("# Fleet\n\nNew words.\n\n## Merging\n\n- Two.\n");
    let dir = dir.path();
    let took = go(dir, true).unwrap();
    assert_eq!((took.parts, took.left_out), (0, 2), "One and the disk");
    assert!(!dir.join(RULES).exists(), "nothing of the person's to move");
    let force = without(NOW, &marked(dir, "coordinator.md").unwrap());
    for (words, stays) in [("- One.", false), ("disk", false), ("Never round", true)] {
        assert_eq!(force.contains(words), stays, "{words}:\n{force}");
    }
    undo_of(&texts(), dir).unwrap().unwrap();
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
    assert!(undo_of(&texts(), dir).unwrap().unwrap().rules_stay);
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
        go(dir, true).unwrap();
        let whole = files(dir)[file].clone();
        for bad in ["{", "{\"phase\": \"a later one\", \"copies\": {}}"] {
            std::fs::write(dir.join(file), bad).unwrap();
            let before = files(dir);
            let undone = undo_of(&texts(), dir).unwrap_err();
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
        assert!(undo_of(&texts(), dir).unwrap().is_some(), "{file}");
        assert_eq!(files(dir)["coordinator.md"], EDITED);
    }
}
