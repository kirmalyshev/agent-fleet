//! `agent-fleet rules` (#2823): what of the copies in the settings folder is the person's and
//! what the program's, the finished text of a role, and `--take`, `--leave-out` and `--undo`.
//! `src/shipped/take.rs` does the work; here are its words.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::ctx::Ctx;
use super::{Cmd, RoleName, remote_board};
use crate::event::Level;
use crate::roles::RULES;
use crate::shipped::{self, By, LeftOutParts, Passage, Split, Took, Undone, in_fleet};

pub(crate) async fn run(ctx: &Ctx) -> Result<()> {
    let Cmd::Rules {
        show,
        new,
        repo,
        take,
        leave_out,
        undo,
        all,
    } = &ctx.cli.cmd
    else {
        unreachable!("only for `rules`")
    };
    let instance = ctx.cli.instance.as_str();
    let dir = crate::fleet_config::machine_dir(instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let said = if *take || *undo {
        let agent = remote_board::fleet_agent_here(ctx).await.with_context(|| {
            format!(
                "nothing was changed: this may be an agent's place, and only the hub can tell. If \
                 the hub is down, start it (`{}`); else run this in a terminal outside the \
                 fleet's panes",
                in_fleet("agent-fleet setup", instance)
            )
        })?;
        if agent {
            bail!(
                "only a person or the coordinator changes the rules of this fleet's agents, ask them"
            );
        }
        if *undo {
            undone(&shipped::undo(&dir, *all)?, instance)
        } else {
            if shipped::unfinished(&dir) {
                bail!(
                    "an earlier --take ended half way. Nothing was changed. First have your old \
                     files back: {}",
                    in_fleet("agent-fleet rules --undo", instance)
                );
            }
            let who = match ctx.me().await {
                Ok(me) => me.id,
                Err(_) => "a person".to_string(),
            };
            let at = chrono::Utc::now().format("%F %R UTC").to_string();
            let by = leave_out.then_some(By { who: &who, at: &at });
            took(
                shipped::take(&dir, crate::cmdline::VERSION, by)?,
                &dir,
                instance,
            )
        }
    } else if let Some(role) = show {
        role_text(instance, &dir, *role, *new, repo.as_deref())?
    } else {
        look(&dir, instance)?
    };
    print!("{said}");
    Ok(())
}

/// `n` of a thing: the words for one, or those for more with the number in place of `{}`.
fn count(n: usize, one: &str, more: &str) -> String {
    match n {
        1 => one.to_string(),
        n => more.replace("{}", &n.to_string()),
    }
}

/// What stands where, and what `--take` would do. It changes nothing.
fn look(dir: &Path, instance: &str) -> Result<String> {
    let mut out = format!("The rules of this fleet's agents, in {}\n\n", dir.display());
    if shipped::unfinished(dir) {
        out.push_str(&format!(
            "  ! an earlier --take ended half way. To have your old files back: {}\n\n",
            in_fleet("agent-fleet rules --undo", instance)
        ));
    }
    let lines = crate::roles::operators_lines(dir)?;
    let yours = match lines {
        0 => "yours: nothing written yet. Write your own rules here".to_string(),
        n => count(
            n,
            "yours: 1 line, given to every agent started from now on",
            "yours: {} lines, given to every agent started from now on",
        ),
    };
    out.push_str(&format!("  {RULES:<16} {yours}\n"));
    let splits = shipped::splits(dir)?;
    for (name, edited) in shipped::copies(dir) {
        let split = splits.iter().find(|s| s.name == name);
        let said = match (split, edited) {
            (Some(split), _) => edited_copy(split),
            (None, None) => "no copy here: the program's text is used\n".to_string(),
            (None, Some(_)) => "never edited: the program renews it by itself\n".to_string(),
        };
        out.push_str(&format!("  {name:<16} {said}"));
        if edited.is_some() {
            out.push_str(&left_out(&shipped::left_out_parts(dir, name)?, dir));
        }
    }
    if !splits.is_empty() {
        // One empty line, also after a list that ended with one.
        out.truncate(out.trim_end().len());
        out.push_str("\n\n");
        let shows: Vec<String> = splits
            .iter()
            .map(|s| {
                let role = match s.name {
                    "coordinator.md" => "coordinator",
                    _ => "implementer",
                };
                in_fleet(&format!("agent-fleet rules --show {role} --new"), instance)
            })
            .collect();
        out.push_str(&format!(
            "Read your own parts against the new text ({}).",
            shows.join(", ")
        ));
    }
    if !splits.is_empty() || lines > 0 {
        out.push_str(
            "\nWhere both speak of one thing, yours counts. Only money, access, customer data \
             and\nthe like are always asked of you, whatever your own rules say.\n",
        );
    }
    if !splits.is_empty() {
        out.push_str(&format!(
            "\nNothing was changed. To do it:      {}\n",
            in_fleet("agent-fleet rules --take", instance)
        ));
        let leavable: usize = splits.iter().map(Split::leavable).sum();
        if leavable > 0 {
            out.push_str(&format!(
                "{:<36}{}\n",
                count(
                    leavable,
                    "To leave that 1 out for good:",
                    "To leave those {} out for good:"
                ),
                in_fleet("agent-fleet rules --take --leave-out", instance)
            ));
        }
    }
    Ok(out)
}

/// The parts of one list, numbered, each with the heading it stands under.
fn list(parts: &[Passage]) -> String {
    let mut out = String::from("\n");
    for (i, part) in parts.iter().enumerate() {
        let n = i + 1;
        let mut lines = Vec::new();
        if let Some(heading) = &part.under {
            let name = heading.trim_start_matches('#').trim();
            lines.push(match part.protects() {
                true => format!("under \"{name}\", which protects you: it always comes back"),
                false => format!("under \"{name}\""),
            });
        }
        lines.extend(part.text.lines().map(String::from));
        for (at, line) in lines.iter().enumerate() {
            let number = if at == 0 {
                n.to_string()
            } else {
                String::new()
            };
            out.push_str(format!("{number:>5}  {line}").trim_end());
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

/// Where the second and later lines on one copy begin.
const GAP: &str = "                   ";

/// What its person left out of one text for good, and what of that is in force all the same.
fn left_out(parts: &LeftOutParts, dir: &Path) -> String {
    let on = parts.on.join(", ");
    let mut out = String::new();
    if !parts.out.is_empty() {
        let said = count(
            parts.out.len(),
            "1 part of the program's text stays out, as you said on",
            "{} parts of the program's text stay out, as you said on",
        );
        out.push_str(&format!("{GAP}{said}\n{GAP}{on}:\n{}", list(&parts.out)));
    }
    if !parts.again.is_empty() {
        let said = count(
            parts.again.len(),
            "1 part that you left out is in force again, as it stands\n@in your edited copy. \
             After --take it stays out again:",
            "{} parts that you left out are in force again, as they stand\n@in your edited \
             copy. After --take they stay out again:",
        );
        out.push_str(&format!(
            "{GAP}{}\n{}",
            said.replace('@', GAP),
            list(&parts.again)
        ));
    }
    if !out.is_empty() {
        out.push_str(&format!(
            "{GAP}To have what you left out back, delete the list of it:\n{GAP}{}\n",
            dir.join("shipped-left-out.json").display()
        ));
    }
    out
}

/// One edited copy: what is the program's, what the person's, and what it lacks.
fn edited_copy(split: &Split) -> String {
    let mut out = format!(
        "edited. {}\n",
        count(
            split.programs,
            "1 part is the program's and is renewed.",
            "{} parts are the program's and are renewed."
        )
    );
    if split.theirs.is_empty() {
        out.push_str(&format!(
            "{GAP}No part that agents are given is yours alone.\n"
        ));
    } else {
        let said = count(
            split.theirs.len(),
            "1 part is yours and moves to rules.md, word for word:",
            "{} parts are yours and move to rules.md, word for word:",
        );
        out.push_str(&format!("{GAP}{said}\n"));
        out.push_str(&list(&split.theirs));
    }
    if split.notes {
        out.push_str(&format!(
            "{GAP}Your notes above the line `--- brief ---` stay in the old\n{GAP}file: no \
             agent was ever given them.\n"
        ));
    }
    if !split.gone.is_empty() {
        let said = count(
            split.gone.len(),
            "1 part of the program's text is not in your copy. It comes\n@back, unless you say \
             that you left it out:",
            "{} parts of the program's text are not in your copy. They come\n@back, unless you \
             say that you left them out:",
        );
        out.push_str(&format!("{GAP}{}\n", said.replace('@', GAP)));
        out.push_str(&list(&split.gone));
    }
    if !split.newer.is_empty() {
        let said = count(
            split.newer.len(),
            "1 part is new since your copy. It comes in any case:",
            "{} parts are new since your copy. They come in any case:",
        );
        out.push_str(&format!("{GAP}{said}\n"));
        out.push_str(&list(&split.newer));
    }
    out
}

/// Who has the rules `which` tells of, and when.
fn from_when(which: &str, instance: &str) -> String {
    format!(
        "  · agents started from now on have {which}; a lead has them after its next\n    \
         handover, the coordinator after `{}`\n",
        in_fleet("agent-fleet coordinator rotate", instance)
    )
}

fn took(took: Option<Took>, dir: &Path, instance: &str) -> String {
    let Some(took) = took else {
        return format!("Nothing to take: no copy in {} is edited.\n", dir.display());
    };
    let mut out = String::new();
    if took.parts > 0 {
        let said = count(
            took.parts,
            "your 1 part is in rules.md",
            "your {} parts are in rules.md",
        );
        out.push_str(&format!("  ✓ {said}\n"));
    }
    for kept in &took.kept {
        out.push_str(&format!("  ✓ the old file is kept: {kept}\n"));
    }
    if took.left_out > 0 {
        let said = count(
            took.left_out,
            "1 part of the program's text stays out",
            "{} parts of the program's text stay out",
        );
        let before = match took.before {
            0 => String::new(),
            n => format!(", {n} of them since an earlier --leave-out"),
        };
        out.push_str(&format!("  ✓ {said}{before}\n"));
    }
    for kept in &took.notes {
        out.push_str(&format!(
            "  · your notes above the line `--- brief ---` stay in {kept}: no agent was\n    \
             ever given them\n"
        ));
    }
    out.push_str(&from_when("the new rules", instance));
    out.push_str(&format!(
        "To go back: {}\nBefore you return to an older version: {}\n",
        in_fleet("agent-fleet rules --undo", instance),
        in_fleet("agent-fleet rules --undo --all", instance)
    ));
    out
}

/// What each undone take gave back, the newest first.
fn undone(undone: &[Undone], instance: &str) -> String {
    let Some(last) = undone.last() else {
        return "Nothing to undo: no --take was done here.\n".to_string();
    };
    let mut out = String::new();
    // Of several, only the oldest file of each name is in use now.
    let back: BTreeSet<&String> = undone.iter().flat_map(|u| &u.back).collect();
    for name in back {
        out.push_str(&format!("  ✓ {name} is your old file again\n"));
    }
    for (name, kept) in undone.iter().flat_map(|u| &u.edited) {
        out.push_str(&format!(
            "  ! what you wrote into {name} after that is not in it. It is kept: {kept}\n"
        ));
    }
    if undone.iter().any(|u| u.rules_stay) {
        out.push_str(
            "  ! your parts in rules.md were changed since, so they stay there too. Take out \
             what\n    is there twice.\n",
        );
    }
    out.push_str(&from_when("the old rules again", instance));
    if last.earlier > 0 {
        let said = count(
            last.earlier,
            "an earlier --take still stands",
            "{} earlier --takes still stand",
        );
        out.push_str(&format!(
            "  ! {said}. To undo it all, as before you return to an older\n    version: {}\n",
            in_fleet("agent-fleet rules --undo --all", instance)
        ));
    }
    out
}

/// The text `role` starts with, its task's `@@` places unfilled. With `new` the program's own
/// text in place of the copy.
fn role_text(
    instance: &str,
    dir: &Path,
    role: RoleName,
    new: bool,
    repo: Option<&str>,
) -> Result<String> {
    let level = match role {
        RoleName::Coordinator if new => return Ok(crate::setup::COORDINATOR.to_string()),
        RoleName::Coordinator => {
            let prompt = crate::setup::coordinator_prompt(dir)?;
            return Ok(format!(
                "{}\n",
                crate::setup::with_rules(dir, prompt)?.trim_end()
            ));
        }
        RoleName::Implementer => Level::Implementer,
        RoleName::GoalLead => Level::ImplementationLead,
        RoleName::ProjectLead => Level::DomainLead,
    };
    let checkout = match repo {
        Some(r) => Some(
            crate::fleet_config::registered(dir)?
                .remove(r)
                .with_context(|| {
                    format!("{r} is not connected: agent-fleet repo ls lists those that are")
                })?,
        ),
        None => None,
    };
    let path = match repo {
        Some(r) => {
            let (cfg, cfg_dir) = crate::fleet_config::find_for(instance, r)?;
            cfg_dir.join(&cfg.brief)
        }
        None => dir.join("brief.md"),
    };
    let brief = match std::fs::read_to_string(&path) {
        _ if new => crate::setup::BRIEF.to_string(),
        Ok(text) => shipped::in_force(&path, text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && repo.is_none() => {
            crate::setup::BRIEF.to_string()
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let brief = crate::setup::with_card_rule(crate::brief::brief_body(&brief).to_string());
    let standing = matches!(role, RoleName::ProjectLead);
    crate::roles::with_role(brief, level, standing, Some(dir), checkout.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of #2823 F and G, with the numbers of a real copy.
    #[test]
    fn the_screens_name_each_part_and_what_becomes_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let copy = dir.join("coordinator.md");
        std::fs::write(&copy, crate::setup::COORDINATOR).unwrap();
        let said = look(dir, "default").unwrap();
        assert!(said.contains("coordinator.md   never edited: the program renews it by itself"));
        assert!(said.contains("brief.md         no copy here"), "{said}");
        assert!(!said.contains("--take"), "nothing to take: {said}");

        let gone = "A hook, guard or classifier that blocks you";
        let text = crate::setup::COORDINATOR
            .replace(
                "\n## Merging\n",
                "\n## Merging\n\nNever merge on a Friday.\n",
            )
            .replace(gone, "It");
        std::fs::write(&copy, text).unwrap();
        let said = look(dir, "default").unwrap();
        for line in [
            "coordinator.md   edited. ",
            "2 parts are yours and move to rules.md, word for word:",
            "    1  under \"Merging\"\n       Never merge on a Friday.\n",
            "1 part of the program's text is not in your copy. It comes\n",
            "    1  under \"Guards\", which protects you: it always comes back\n",
            "To do it:      agent-fleet rules --take\n",
            "(agent-fleet rules --show coordinator --new).\nWhere both",
        ] {
            assert!(said.contains(line), "no {line:?} in:\n{said}");
        }
        assert!(
            !said.contains("--leave-out"),
            "none can be left out: {said}"
        );
        assert!(
            look(dir, "two")
                .unwrap()
                .contains("agent-fleet --instance two rules --take"),
            "another fleet's command names it"
        );

        let done = shipped::take(dir, "0.1.9", None).unwrap();
        let said = took(done, dir, "default");
        assert!(
            said.starts_with(
                "  ✓ your 2 parts are in rules.md\n  \
                 ✓ the old file is kept: coordinator.md.before-0.1.9\n"
            ),
            "{said}"
        );
        assert!(took(None, dir, "default").starts_with("Nothing to take"));
        let said = undone(&shipped::undo(dir, false).unwrap(), "default");
        assert!(
            said.starts_with("  ✓ coordinator.md is your old file again\n"),
            "{said}"
        );
        assert!(undone(&[], "default").starts_with("Nothing to undo"));
    }
}
