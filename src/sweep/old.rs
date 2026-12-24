//! Temporary: the classifiers as they were, asked beside the value on every keep a test's sweep
//! reports (`Report::keep`). Gone in the next commit.

use super::{Class, Keep, Phrase, UV_IN_USE};

pub(super) fn class(path: &str, why: &str) -> Class {
    if quiet_keep(why) {
        Class::Quiet
    } else if unreadable_keep(why) {
        Class::Unreadable
    } else if problem_keep(path, why) {
        Class::Problem
    } else if unique_work_keep(why) {
        Class::Work
    } else {
        Class::Plain
    }
}

pub(super) fn same(path: &str, why: &Keep) {
    let text = why.to_string();
    assert_eq!(why.class(), class(path, &text), "{path}: {text}");
    assert_eq!(why.reason(), stable_reason(path, &text), "{path}: {text}");
    assert_eq!(super::kept_code(why), kept_code(path, &text));
    assert_eq!(super::kept_key(path, why), kept_key(path, &text));
    if let Ok(log) = std::env::var("KEEP_SEEN") {
        use std::io::Write;
        let mut f = std::fs::File::options()
            .append(true)
            .create(true)
            .open(log)
            .unwrap();
        writeln!(f, "{:?}\t{}", why.class(), super::kept_code(why)).unwrap();
    }
}

fn quiet_keep(why: &str) -> bool {
    why.starts_with(Phrase::UpOrUnproven.text())
        || why.starts_with(Phrase::DownOnly.text())
        || why.starts_with(Phrase::LiveUses.text())
        || why.starts_with(Phrase::NotIdle.text())
        || why.starts_with(Phrase::FleetNeeds.text())
        || why == Phrase::SessionLive.text()
        || why == Phrase::FreshLeftovers.text()
        || why == Phrase::KeptByName.text()
        || why
            .split("; its work is in ")
            .next()
            .unwrap_or(why)
            .ends_with(Phrase::UpInIt.text())
}

fn unique_work_keep(why: &str) -> bool {
    let core = why.split("; its work is in ").next().unwrap_or(why);
    let core = core.strip_prefix("remove failed: ").unwrap_or(core);
    core == Phrase::Dirty.text()
        || core.contains(Phrase::Uncommitted.text())
        || core == Phrase::Rebase.text()
        || core.contains(Phrase::Unpushed.text())
        || core.contains(Phrase::Reflog.text())
        || core.contains(Phrase::CannotPatch.text())
        || core.starts_with(Phrase::PrsUnreadable.text())
        || (core.contains("commit") && core.contains(Phrase::NoBranch.text()))
        || (core.contains("commit") && core.contains(Phrase::NoRemote.text()))
}

fn problem_keep(path: &str, why: &str) -> bool {
    matches!(
        path,
        "docker" | "uv cache" | "target caches" | "dead worktrees" | "transcripts" | "scratchpads"
    ) || path.starts_with("clean ")
        || why.starts_with(Phrase::CachesSkipped.text())
        || why.starts_with(Phrase::ScratchSkipped.text())
        || why == Phrase::FreeSpace.text()
}

fn unreadable_keep(why: &str) -> bool {
    unreadable_detail(why).is_some()
}

fn unreadable_detail(why: &str) -> Option<&str> {
    let at = why.find(Phrase::Unreadable.text())?;
    let detail = &why[at..];
    Some(detail.split("; its work is in ").next().unwrap_or(detail))
}

fn stable_reason(path: &str, why: &str) -> String {
    let core = why.split("; its work is in ").next().unwrap_or(why);
    if core.starts_with("in use by pid ") {
        return "in use by pid".into();
    }
    if core.starts_with("in use; leaked pids ") {
        return "in use; leaked pids not stopped".into();
    }
    if let Some(rest) = core.strip_prefix("pid ")
        && let Some((pid, rest)) = rest.split_once(' ')
        && !pid.is_empty()
        && pid.chars().all(|c| c.is_ascii_digit())
        && rest.ends_with(" in it is no idle shell")
    {
        return format!("pid <pid> {rest}");
    }
    for prefix in ["unpushed; PR lookup failed", Phrase::PrsUnreadable.text()] {
        if core.starts_with(prefix) {
            return prefix.into();
        }
    }
    if path.starts_with("clean ") && core.starts_with("skipped: modified/untracked: ") {
        return "skipped: modified/untracked".into();
    }
    if let Some(rest) = core.strip_prefix("remove failed: git ")
        && let Some((head, _)) = rest.split_once(": ")
    {
        return format!("remove failed: git {head}");
    }
    if path.starts_with("clean ") {
        if core.starts_with("timed out after ") {
            return "timed out".into();
        }
        if core.starts_with("spawn") {
            return "spawn error".into();
        }
    }
    if path == "uv cache" && core.starts_with(UV_IN_USE) {
        return UV_IN_USE.into();
    }
    let command_output = path == "docker"
        || (path == "uv cache" && core.starts_with("prune "))
        || (path.starts_with("clean ")
            && (core.starts_with("exit ") || core.starts_with("killed")));
    if command_output && let Some((head, _)) = core.split_once(": ") {
        return head.into();
    }
    core.into()
}

fn kept_code(path: &str, why: &str) -> String {
    let code: String = stable_reason(path, why)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let code = code
        .split('_')
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("_");
    code.chars().take(48).collect()
}

fn kept_key(path: &str, why: &str) -> String {
    let reason = unreadable_detail(why).map_or_else(|| stable_reason(path, why), str::to_string);
    format!("kept {path} {reason}")
}

/// Every reason the sweep makes, as its producer makes it, under each wrapper it can get.
fn every_reason() -> Vec<(&'static str, Keep)> {
    let text = |p: Phrase| p.text();
    let git = ["rev-parse", "HEAD"];
    let mut out: Vec<(&'static str, Keep)> = vec![
        (
            "docker",
            Keep::output("container prune failed: denied: x".into()),
        ),
        ("docker", Keep::output("builder prune failed: exit".into())),
        (
            "uv cache",
            Keep::output("prune exit status: 1: broken: x".into()),
        ),
        (
            "uv cache",
            Keep::output("prune signal: 9 (SIGKILL): ".into()),
        ),
        ("uv cache", Keep::problem("skipped: timed out after 60s")),
        (
            "uv cache",
            Keep::problem(format!(
                "{UV_IN_USE}: pid 4 agent:h/s/a; not pruned, the next sweep tries again"
            ))
            .stable(UV_IN_USE),
        ),
        (
            "target caches",
            Keep::problem("skipped, [sweep] config: broken: x"),
        ),
        (
            "dead worktrees",
            Keep::problem("skipped, [sweep] dead_tree_after: bad"),
        ),
        ("transcripts", Keep::problem("skipped, [retire]: bad")),
        ("scratchpads", Keep::problem("unproven: no sessions: x")),
        (
            "clean o/r",
            Keep::output("exit 3: tail: more, freed 0.0 GB".into()),
        ),
        ("clean o/r", Keep::output("exit 3: , delta unproven".into())),
        ("clean o/r", Keep::output("killed: , used 1.0 GB".into())),
        (
            "clean o/r",
            Keep::problem("skipped: git show x: fatal: bad"),
        ),
        ("clean o/r", Keep::problem("skipped: checkout: gone")),
        (
            "clean o/r",
            Keep::problem("skipped: ./c.sh: not a file inside the checkout"),
        ),
        (
            "clean o/r",
            Keep::problem("skipped: ./c.sh: differs from default branch"),
        ),
        (
            "clean o/r",
            Keep::problem(format!("{}: c.sh, d", super::CLEAN_TOUCHED))
                .stable(super::CLEAN_TOUCHED),
        ),
        (
            "/c",
            Keep::problem(format!("{} not private", text(Phrase::CachesSkipped))),
        ),
        (
            "/s",
            Keep::problem(format!("{} not private", text(Phrase::ScratchSkipped))),
        ),
        ("/", Keep::problem(text(Phrase::FreeSpace))),
    ];
    for what in [
        "timed out after 5s, killed",
        "spawn: no such file: x",
        "wait: broken: x",
    ] {
        out.push((
            "clean o/r",
            super::clean_error(what)(format!("{what}, freed 0.1 GB")),
        ));
    }
    // What a judge of a tree, a clone or a temp entry says.
    let judged = || -> Vec<Keep> {
        vec![
            Keep::quiet(text(Phrase::KeptByName)),
            Keep::quiet(text(Phrase::SessionLive)),
            Keep::quiet(text(Phrase::FreshLeftovers)),
            Keep::plain("in use"),
            Keep::unproven("no mtime"),
            Keep::unproven("Permission denied (os error 13)"),
            Keep::unproven("a bare repository"),
            Keep::unproven("not plain ASCII"),
            Keep::plain("another clone borrows its objects"),
            Keep::plain("written in the last 4 days"),
            Keep::plain("nothing marks it as an agent's work"),
            Keep::plain("changed since the proof"),
            Keep::plain("HEAD moved since the proof"),
            Keep::plain("no main checkout for it"),
            Keep::plain("age unproven"),
            Keep::plain("has ignored files"),
            Keep::plain("has a stash"),
            Keep::plain("has linked worktrees"),
            Keep::plain("module m is not checked out"),
            Keep::plain("a rebase, merge, cherry-pick, revert or bisect in progress"),
            Keep::work(text(Phrase::Dirty)),
            Keep::work(text(Phrase::Rebase)),
            Keep::work(text(Phrase::Unpushed)),
            Keep::work(text(Phrase::Reflog)),
            Keep::pr_lookup_failed("gh: offline: x"),
            super::submodule_work(),
            Keep::git(&git, "git rev-parse HEAD: fatal: x: y".into()),
            Keep::git(&git, "git: no such file: x".into()),
        ]
    };
    for k in judged() {
        out.push(("/t", k));
    }
    for k in judged() {
        out.push(("/t", k.remove_failed()));
    }
    let submodule = |k: Keep| k.within("submodule s: ");
    for k in [
        Keep::plain("keeps its git dir in its checkout"),
        Keep::plain("not checked out"),
        Keep::unproven("its .git is no file"),
        Keep::plain("its git dir is not under the clone's modules"),
        Keep::plain(text(Phrase::Rebase)),
        Keep::plain("has ignored files"),
        Keep::work(text(Phrase::Uncommitted)),
        Keep::work(text(Phrase::Unpushed)),
        Keep::work(text(Phrase::Reflog)),
        Keep::plain("has a stash"),
        Keep::git(&git, "git rev-parse HEAD: fatal: x: y".into()),
    ] {
        out.push(("/t", submodule(k)));
    }
    // What the idle pass and a dead tree's retire say.
    let refused = [
        "/w has 2 uncommitted changes; nothing removed.\n  M a — edited\ndecide: x",
        "/w has a submodule with uncommitted or unpushed work, which `git worktree remove --force` would delete; push it, or add a `retire` hook; nothing removed",
        "/w has commits on no branch (a detached HEAD or a rebase in progress), which `git worktree remove` would lose; branch them, or add a `retire` hook; nothing removed",
        "2 commits of /w/.git only a reflog holds (made on a detached HEAD, or reset away): a b; check them",
        "1 commit of /w/n on no remote: a b (all: `git log`); push it",
        "could not stash /w: s holds work inside the submodule, which a patch cannot carry; nothing removed",
        "unproven: unreadable /w/db (owner uid 999): Permission denied",
        "`git worktree remove` would delete work in /w: unproven: unreadable /w/db (owner uid 9): x; nothing removed",
        "unproven: git could not name its modules dir",
        "unproven: /w/x: No such file or directory",
        "/w still has processes in it ([4]), and no `retire` hook judges them; nothing removed",
        "/w is a locked worktree (`git worktree unlock`); nothing closed or removed",
        "retire script \"x\" is not in /r",
    ];
    // The only refusal of a retire that a removal here can meet too (`repos_pushed`).
    for why in &refused[3..9] {
        out.push(("/w", Keep::refused(*why).remove_failed()));
    }
    let mut tree: Vec<Keep> = refused.map(Keep::refused).into();
    tree.extend([
        Keep::unproven("its HEAD is unreadable"),
        Keep::unproven("its fleet.toml: bad"),
        Keep::unproven("2 unreadable processes of this uid"),
        Keep::unproven("worktrees unreadable"),
        Keep::unproven("index unreadable"),
        Keep::unproven("the index hides changes (assume-unchanged or skip-worktree)"),
        Keep::unproven("the connected repositories are unreadable: x"),
        Keep::work(format!(
            "unproven: commits {} and its repo's slug is unknown",
            Phrase::NoRemote
        )),
        Keep::prs_unreadable("gh: offline"),
        Keep::quiet(text(Phrase::UpOrUnproven)),
        Keep::quiet(format!("{}4m", Phrase::DownOnly)),
        Keep::quiet(text(Phrase::LiveUses)),
        Keep::quiet(format!("agent:h/s/a{}", Phrase::UpInIt)),
        Keep::quiet(format!("{}: goes at 2026-01-01 00:00 UTC", Phrase::NotIdle)),
        Keep::quiet(format!(
            "{}: a connected repository's checkout",
            Phrase::FleetNeeds
        )),
        Keep::plain("its spawn is claimed but unanswered"),
        Keep::plain("its agent is booting or never came up"),
        Keep::plain("a retire still owns it"),
        Keep::plain("its owner is not dead, or a retire owns it"),
        Keep::plain("main checkout"),
        Keep::plain("worktree /w/i lies below it"),
        Keep::plain("locked: by hand"),
        Keep::plain("marked for a, which the fleet state does not know, too recently to be gone"),
        Keep::plain("could not release its dev slot: x"),
        Keep::plain("unproven: outside the scratch roots and unmarked"),
        Keep::work("2 commits on no branch"),
        Keep::work("1 commit on no remote and no merged or closed PR"),
        Keep::no_idle_shell(7, "cargo"),
        Keep::in_use_by(7, " (zsh)"),
        Keep::leaked(&[7, 8]),
    ]);
    for k in tree {
        out.push(("/w", k.clone()));
        out.push(("/w", k.saved_in("/p: q")));
    }
    out
}

#[test]
fn every_reason_keeps_its_class_code_and_key() {
    for (path, why) in every_reason() {
        same(path, &why);
        println!(
            "ROW\t{:?}\t{path}\t{}",
            why.class(),
            why.to_string().replace('\n', " ")
        );
    }
}
