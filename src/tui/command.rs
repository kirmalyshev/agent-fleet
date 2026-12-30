//! The command line of the screen (`:`): how a typed line is read, run and completed.

use super::*;

/// How the command line runs a command.
#[derive(Debug, PartialEq)]
pub(super) enum Plan {
    /// It only reads: run it now.
    Read(Vec<String>),
    /// It writes: ask first.
    Write(Vec<String>),
    /// A spawn: its dry run first, then the spawn on `y`.
    DryRun(Vec<String>, Vec<String>),
}

pub(super) fn plan(args: Vec<String>) -> Result<Plan, String> {
    let w = |i: usize| args.get(i).map_or("", String::as_str);
    let has = |f: &str| args.iter().any(|a| a == f);
    Ok(match w(0) {
        "" => return Err("type a command, e.g. task add <task> --title <title>".into()),
        "hub" | "host" | "tui" | "hook" | "mint-token" | "bench" => {
            return Err(format!("{} runs outside the screen", w(0)));
        }
        "spawn" if !has("--dry-run") => {
            let mut dry = args.clone();
            dry.push("--dry-run".into());
            Plan::DryRun(dry, args)
        }
        "ps" | "stats" | "proc" | "instances" | "state" | "ui" | "spawn" | "help" | "api"
        | "goals" => Plan::Read(args),
        _ if has("--help") || has("-h") => Plan::Read(args),
        "doctor" if !has("--apply") => Plan::Read(args),
        "handoff" if has("--dry-run") => Plan::Read(args),
        "task" if matches!(w(1), "ls" | "show") => Plan::Read(args),
        "ask" if w(1) == "ls" => Plan::Read(args),
        "repo" if w(1) == "ls" => Plan::Read(args),
        "dev" if w(1) == "ls" => Plan::Read(args),
        "role" if args.len() == 2 => Plan::Read(args),
        _ => Plan::Write(args),
    })
}

/// Shell-like words: whitespace splits, single or double quotes keep spaces.
pub(super) fn words(s: &str) -> Result<Vec<String>, String> {
    let (mut out, mut cur, mut quote) = (Vec::new(), None::<String>, None);
    for c in s.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.get_or_insert_default().push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                cur.get_or_insert_default();
            }
            None if c.is_whitespace() => out.extend(cur.take()),
            None => cur.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".into());
    }
    out.extend(cur);
    Ok(out)
}

/// Runs the CLI in the background; `finished` takes the result.
pub(super) fn start(
    app: &mut App,
    fleet: &impl Fleet,
    args: Vec<String>,
    then: Option<Vec<String>>,
) {
    let argv = fleet.cli();
    let tx = app.tx.clone();
    let (on, at) = (app.multi().then(|| fleet.instance().to_string()), app.on);
    let label = format!("{}{}", app.label(fleet.instance()), args.join(" "));
    app.jobs.push(label.clone());
    app.say(format!("running {label}"));
    std::thread::spawn(move || {
        let mut cmd = std::process::Command::new(&argv[0]);
        crate::seat::hand_on(&mut cmd);
        let out = cmd
            .args(&argv[1..])
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output();
        let (ok, out) = match out {
            Ok(o) => (
                o.status.success(),
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ),
            ),
            Err(e) => (false, format!("could not run {}: {e}", argv[0])),
        };
        let _ = tx.send(Done {
            args,
            ok,
            out,
            then,
            on,
            at,
        });
    });
}

/// A background command ended: its last line is the outcome; a failure, a longer output or a
/// dry run opens the whole output (`O` opens it again).
pub(super) fn finished(app: &mut App, d: Done) {
    let cmd = d.args.join(" ");
    let (label, flag) = match &d.on {
        Some(on) => (format!("{on}: "), format!("--instance {on} ")),
        None => Default::default(),
    };
    if let Some(i) = app.jobs.iter().position(|j| *j == format!("{label}{cmd}")) {
        app.jobs.remove(i);
    }
    app.loaded = None;
    let last = d.out.lines().rev().find(|l| !l.trim().is_empty());
    let last = last.unwrap_or(if d.ok { "done" } else { "failed" });
    let verb: Vec<&str> = d.args.iter().take(2).map(String::as_str).collect();
    app.say(format!("{label}{}: {last}", verb.join(" ")));
    let out = Output {
        title: format!(
            "agent-fleet {flag}{cmd}{}",
            if d.ok { "" } else { " (failed)" }
        ),
        text: d.out.clone(),
        then: d.then.filter(|_| d.ok && d.at == app.on),
    };
    let open = !d.ok || d.out.trim().lines().count() > 1 || out.then.is_some();
    app.last = Some(out.clone());
    // Nothing comes between an open question and the `y` that answers it.
    if open && app.is_free() {
        app.mode = Mode::Output(out, 0);
    }
}

/// Completes the last word of the command line from the commands, the agents that are up, tasks,
/// blockers, levels and the profiles of fleet.toml. Several matches: the common part, and the
/// matches in the note line.
pub(super) fn complete(app: &mut App, buf: &mut String, instance: &str) {
    let word = buf.rsplit(' ').next().unwrap_or("").to_string();
    let to_lead = to_lead(app, buf).map(|g| who_can_lead(app, g));
    let is_to_lead = to_lead.is_some();
    let mut all: Vec<String> = if let Some(leads) = to_lead {
        leads
    } else if buf.contains(' ') {
        let s = &app.state;
        let profiles: Vec<String> = crate::fleet_config::find(instance)
            .map(|(c, _)| c.profiles.into_keys().collect())
            .unwrap_or_default();
        (s.agents.keys().map(|a| short(a).to_string()))
            .chain([crate::event::COORDINATOR.to_string()])
            .chain(s.tasks.keys().cloned())
            .chain(app.goals.rows.iter().map(|g| g.id.clone()))
            .chain(s.blockers.keys().cloned())
            .chain(s.limits.values().map(|l| l.name.clone()))
            .chain(
                [
                    "root-coordinator",
                    "domain-lead",
                    "implementation-lead",
                    "implementer",
                ]
                .map(str::to_string),
            )
            .chain(profiles)
            .collect()
    } else {
        COMMANDS.map(str::to_string).to_vec()
    };
    all.retain(|c| c.starts_with(&word));
    all.sort();
    all.dedup();
    let Some(first) = all.first() else {
        return app.say("no match");
    };
    let common = all.iter().fold(first.clone(), |acc, c| {
        acc.chars()
            .zip(c.chars())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect()
    });
    buf.truncate(buf.len() - word.len());
    buf.push_str(&common);
    if all.len() == 1 {
        buf.push(' ');
    } else if !is_to_lead {
        // The leads stand there already.
        app.say(all.iter().take(12).cloned().collect::<Vec<_>>().join("  "));
    }
}

pub(super) const COMMANDS: [&str; 23] = [
    "goal",
    "goals",
    "read",
    "task",
    "dep",
    "block",
    "unblock",
    "ask",
    "role",
    "spawn",
    "handoff",
    "tell",
    "kill",
    "resource",
    "self-update",
    "doctor",
    "stats",
    "ui",
    "ps",
    "proc",
    "repo",
    "init",
    "instances",
];

/// Opens the command line with `line` typed.
pub(super) fn command(app: &mut App, line: &str) {
    app.note = None;
    app.mode = Mode::Input(Input::Command, line.to_string());
}
