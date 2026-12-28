//! `agent-fleet rules` (#2823): what of the copies in the settings folder is the person's and
//! what the program's, the finished text of a role, and `--take`, `--leave-out` and `--undo`.
//! `src/shipped/take.rs` does the work; here are its words.

use std::path::Path;

use anyhow::{Context, Result, bail};

use super::ctx::Ctx;
use super::{Cmd, RoleName, remote_board};
use crate::event::Level;
use crate::roles::RULES;
use crate::shipped::{self, By, Split, Took, Undone, in_fleet};

pub(crate) async fn run(ctx: &Ctx) -> Result<()> {
    let Cmd::Rules {
        show,
        new,
        repo,
        take,
        leave_out,
        undo,
    } = &ctx.cli.cmd
    else {
        unreachable!("only for `rules`")
    };
    let instance = ctx.cli.instance.as_str();
    let dir = crate::fleet_config::machine_dir(instance)
        .context("no user config dir; set AGENT_FLEET_CONFIG_DIR")?;
    let said = if *take || *undo {
        if remote_board::fleet_agent_here(ctx).await? {
            bail!(
                "only a person or the coordinator changes the rules of this fleet's agents, ask them"
            );
        }
        if *undo {
            undone(shipped::undo(&dir)?, instance)
        } else {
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

/// One edited copy: what is the program's, what the person's, and what it lacks.
fn edited_copy(split: &Split) -> String {
    let gap = " ".repeat(19);
    let mut out = format!(
        "edited. {}\n",
        count(
            split.programs,
            "1 part is the program's and is renewed.",
            "{} parts are the program's and are renewed."
        )
    );
    let list = |out: &mut String, parts: &[shipped::Passage]| {
        out.push('\n');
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
    };
    if split.theirs.is_empty() {
        out.push_str(&format!("{gap}No part of it is yours alone.\n"));
    } else {
        let said = count(
            split.theirs.len(),
            "1 part is yours and moves to rules.md, word for word:",
            "{} parts are yours and move to rules.md, word for word:",
        );
        out.push_str(&format!("{gap}{said}\n"));
        list(&mut out, &split.theirs);
    }
    if !split.lacks.is_empty() {
        let said = count(
            split.lacks.len(),
            "1 part of the program's text is not in your copy. It comes\n@back, unless you say \
             that you left it out:",
            "{} parts of the program's text are not in your copy. They come\n@back, unless you say \
             that you left them out:",
        );
        out.push_str(&format!("{gap}{}\n", said.replace('@', &gap)));
        list(&mut out, &split.lacks);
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
        out.push_str(&format!("  ✓ {said}\n"));
    }
    out.push_str(&from_when("the new rules", instance));
    out.push_str(&format!(
        "To go back, also before you return to an older version: {}\n",
        in_fleet("agent-fleet rules --undo", instance)
    ));
    out
}

fn undone(undone: Option<Undone>, instance: &str) -> String {
    let Some(undone) = undone else {
        return "Nothing to undo: no --take was done here.\n".to_string();
    };
    let mut out = String::new();
    for name in &undone.back {
        out.push_str(&format!("  ✓ {name} is your old file again\n"));
    }
    for (name, kept) in &undone.edited {
        out.push_str(&format!(
            "  ✓ what you changed in {name} since is kept: {kept}\n"
        ));
    }
    if undone.rules_stay {
        out.push_str(
            "  ! your parts in rules.md were changed since, so they stay there too. Take out \
             what\n    is there twice.\n",
        );
    }
    out.push_str(&from_when("the old rules again", instance));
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
        let said = undone(shipped::undo(dir).unwrap(), "default");
        assert!(
            said.starts_with("  ✓ coordinator.md is your old file again\n"),
            "{said}"
        );
        assert!(undone(None, "default").starts_with("Nothing to undo"));
    }
}
