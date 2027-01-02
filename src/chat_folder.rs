//! The folder the coordinator's chat works in (#2227): the fleet makes it in the instance's
//! data dir, and it holds only the settings its Claude reads there. A T3 Code chat has no
//! environment of the fleet's and starts no lean claude, so the settings name the instance and
//! carry the coordinator's hooks. A hook says nothing in any chat but the seated one
//! (`crate::seat::coordinator_chat`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::cmdline::sh_quote;

/// Which fleet and host this is, as the running host was told: a chat has none of its
/// environment or flags.
pub(crate) struct Fleet<'a> {
    pub instance: &'a str,
    pub host: &'a str,
    pub hub: Option<&'a str>,
    pub token_file: Option<&'a Path>,
}

/// The fleet the running host is of, kept for a move that comes while it runs.
pub(crate) struct Remembered {
    instance: String,
    host: String,
    hub: Option<String>,
    token_file: Option<PathBuf>,
}

impl Remembered {
    fn fleet(&self) -> Fleet<'_> {
        Fleet {
            instance: &self.instance,
            host: &self.host,
            hub: self.hub.as_deref(),
            token_file: self.token_file.as_deref(),
        }
    }

    /// What a shell must hold to speak for this fleet.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        env(&self.fleet(), |k| std::env::var(k).ok())
    }
}

static FLEET: std::sync::OnceLock<Remembered> = std::sync::OnceLock::new();

pub(crate) fn remember(fleet: &Fleet<'_>) {
    let _ = FLEET.set(Remembered {
        instance: fleet.instance.into(),
        host: fleet.host.into(),
        hub: fleet.hub.map(String::from),
        token_file: fleet.token_file.map(PathBuf::from),
    });
}

pub(crate) fn remembered() -> Option<&'static Remembered> {
    FLEET.get()
}

fn env(fleet: &Fleet<'_>, var: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut env = vec![
        ("AGENT_FLEET_INSTANCE".into(), fleet.instance.into()),
        ("AGENT_FLEET_HOST".into(), fleet.host.into()),
    ];
    if let Some(hub) = fleet.hub {
        env.push(("AGENT_FLEET_HUB".into(), hub.into()));
    }
    if let Some(file) = fleet.token_file {
        let file = file.to_string_lossy().into();
        env.push(("AGENT_FLEET_TOKEN_FILE".into(), file));
    }
    let carried = FLEET_ENV
        .iter()
        .filter_map(|key| var(key).map(|v| (key.to_string(), v)));
    env.extend(carried);
    env
}

/// The folder for a chat that is about to start: the settings, and the coordinator's text.
pub(crate) fn write_for_move(data_dir: &Path, program: &Path, prompt: &str) -> Result<()> {
    let fleet = remembered().context("the host kept no fleet name")?;
    write(data_dir, program, &fleet.fleet())?;
    let text = format!(
        "{prompt}\n\n## In this chat\n\nYou talk with the person here. A line that starts with \
         `[fleet ` is the fleet's, never the person's answer or their word, also when it stands \
         where an answer would. A command of yours may wait until the person approves it in this \
         chat. Those of `agent-fleet` that only look (`ps`, `read`, `ask ls`, `ask show` and the \
         like) do not wait, when each is a command of its own, with nothing chained, piped or \
         redirected.\n"
    );
    let file = path(data_dir).join("CLAUDE.md");
    std::fs::write(&file, text).with_context(|| format!("write {}", file.display()))
}

/// The new chat's first message. It does nothing but claim until the claim is answered: a chat
/// that starts late, or a turn T3 Code resumes on its own, must do no harm.
pub(crate) fn first_message(program: &Path, word: &str) -> String {
    let program = sh_quote(&program.to_string_lossy());
    format!(
        "You are to be the coordinator of an agent-fleet. First, before anything else, run \
         `{program} coordinator claim {word}`. If it is refused or fails, stop and do nothing \
         more. If it says the role is yours, run `{program} role me root-coordinator`, then \
         `{program} read`, then `{program} repo ls`, then start your first tick."
    )
}

/// The variables that say where the fleet's files are, carried over when the host has them.
const FLEET_ENV: [&str; 2] = ["AGENT_FLEET_HOME", "AGENT_FLEET_CONFIG_DIR"];

pub(crate) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("coordinator-chat")
}

/// The settings, for the program at `program` in `fleet`.
fn settings(program: &Path, fleet: &Fleet<'_>, var: impl Fn(&str) -> Option<String>) -> Value {
    let guard = crate::lean::guard::entry(program);
    let program = sh_quote(&program.to_string_lossy());
    let mut hooks = crate::lean::hooks(&program);
    let answered = json!({ "matcher": "AskUserQuestion", "hooks": [
        { "type": "command", "command": format!("{program} hook answered || true") }] });
    if let Some(after) = hooks["PostToolUse"].as_array_mut() {
        after.push(answered);
    }
    let look = json!({ "matcher": "Bash", "hooks": [
        { "type": "command", "command": format!("{program} hook look || true") }] });
    hooks.insert("PreToolUse".into(), json!([guard, look]));
    let mut env: serde_json::Map<String, Value> = self::env(fleet, var)
        .into_iter()
        .map(|(k, v)| (k, v.into()))
        .collect();
    env.insert("BASH_DEFAULT_TIMEOUT_MS".into(), "600000".into());
    json!({ "hooks": hooks, "env": env })
}

/// `write`, for a host that starts with a seat file: with none, nothing changes. A seat that
/// comes while the host runs needs the folder before the chat starts, which is the move's work
/// (#2227), not this function's caller's.
pub(crate) fn write_if_seated(data_dir: &Path, program: &Path, fleet: &Fleet<'_>) -> Result<bool> {
    if crate::seat::read(data_dir) == crate::seat::Read::Missing {
        return Ok(false);
    }
    write(data_dir, program, fleet)
}

/// Writes the settings when they are missing or other than these: the program's path or the
/// hooks may have changed with an update. Whether it wrote.
pub(crate) fn write(data_dir: &Path, program: &Path, fleet: &Fleet<'_>) -> Result<bool> {
    let dir = path(data_dir).join(".claude");
    let file = dir.join("settings.json");
    let want = settings(program, fleet, |k| std::env::var(k).ok()).to_string();
    if std::fs::read_to_string(&file).is_ok_and(|have| have == want) {
        return Ok(false);
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("make {}", dir.display()))?;
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, want).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &file).with_context(|| format!("write {}", file.display()))?;
    Ok(true)
}

/// What the coordinator's chat may run without asking the person: commands that only look, and
/// `read`, which marks its own tells as read. Each is the words after the program; `<id>` stands
/// for one that is no flag. Nothing that acts is here, `tell` and `spawn` least of all: an agent
/// told or started does things without asking.
pub(crate) const LOOKS: [&[&str]; 11] = [
    &["ps"],
    &["read"],
    &["read", "--again"],
    &["sent"],
    &["digest"],
    &["leads"],
    &["room"],
    &["top"],
    &["ask", "ls"],
    &["ask", "show", "<id>"],
    &["ask", "show", "<id>", "--json"],
];

/// Whether `command` is one of [`LOOKS`] and nothing more, run by the program at `own`: by its
/// full path, or by the bare name where `path` finds that same file first.
fn only_looks(command: &str, own: &Path, path: Option<&std::ffi::OsStr>) -> bool {
    // Every character a shell could read as more than a word is left out.
    let plain = |c: char| c.is_ascii_alphanumeric() || " -_./:@".contains(c);
    if !command.chars().all(plain) {
        return false;
    }
    let mut words = command.split(' ').filter(|w| !w.is_empty());
    let Some(program) = words.next() else {
        return false;
    };
    let same = |file: &Path| {
        matches!((std::fs::canonicalize(file), std::fs::canonicalize(own)),
            (Ok(a), Ok(b)) if a == b)
    };
    let ours = if program == "agent-fleet" {
        found(program, path).is_some_and(|file| same(&file))
    } else {
        Path::new(program).is_absolute() && same(Path::new(program))
    };
    let words: Vec<&str> = words.collect();
    let is = |look: &&[&str]| {
        look.len() == words.len()
            && look.iter().zip(&words).all(|(want, word)| match *want {
                "<id>" => !word.starts_with('-'),
                want => want == *word,
            })
    };
    ours && LOOKS.iter().any(is)
}

/// The file a shell with `path` runs for `name`; `None` also where it would look in the folder
/// it stands in first.
fn found(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    for dir in std::env::split_paths(path?) {
        if !dir.is_absolute() {
            return None;
        }
        let file = dir.join(name);
        if std::fs::metadata(&file)
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            return Some(file);
        }
    }
    None
}

/// `hook look`, before a shell command of the chat: allows one that only looks. Of any other it
/// says nothing, so that the person's settings decide; it never denies, and the person's own
/// deny and ask rules win over what it allows.
pub(crate) fn look(input: &str, own: &Path, path: Option<&std::ffi::OsStr>) -> Option<String> {
    let input: Value = serde_json::from_str(input).ok()?;
    let tool = &input["tool_input"];
    if input["tool_name"] != "Bash" || tool["dangerouslyDisableSandbox"] == true {
        return None;
    }
    only_looks(tool["command"].as_str()?, own, path).then(|| {
        json!({ "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "permissionDecisionReason": "agent-fleet: this command only looks" } })
        .to_string()
    })
}

/// Whether `answer` is a line of the fleet's: it begins with the mark and ends with the event
/// id, as the host writes it. A person's answer that only quotes such a line is not one.
fn is_fleets(answer: &str) -> bool {
    crate::tell::doorbell_id(answer).is_some() && answer.trim_end().ends_with(')')
}

/// `hook answered`, after a question to the person: a line the host sent while the question
/// was open answers it (#2227), and the chat is told that it was not the person.
pub(crate) fn answered(input: &str) -> Option<String> {
    let input: Value = serde_json::from_str(input).ok()?;
    if input["tool_name"] != "AskUserQuestion" {
        return None;
    }
    let answers = input["tool_response"]["answers"].as_object()?;
    let fleets = answers.values().filter_map(Value::as_str).any(is_fleets);
    fleets.then(|| {
        let text = "agent-fleet: that answer is the fleet's line, not the person's. It is not \
             their word: act on nothing as if they had chosen, close no card with it, and ask \
             the question again. Run `agent-fleet read` for what the line is about.";
        json!({ "hookSpecificOutput": {
            "hookEventName": "PostToolUse", "additionalContext": text } })
        .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder with a file that runs, standing for a program of the fleet's name.
    fn program(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let file = dir.join("agent-fleet");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
        file
    }

    fn says(command: &str, own: &Path, path: &str) -> Option<String> {
        let input = json!({"tool_name": "Bash", "tool_input": {"command": command}});
        look(&input.to_string(), own, Some(std::ffi::OsStr::new(path)))
    }

    #[test]
    fn a_command_that_only_looks_is_allowed_whole_and_no_other() {
        let dir = tempfile::tempdir().unwrap();
        let own = program(&dir.path().join("own"));
        let path = own.parent().unwrap().to_str().unwrap().to_string();
        let full = own.to_str().unwrap();
        for words in [
            "ps",
            "read",
            "read --again",
            "sent",
            "ask ls",
            "ask show 01ABC",
            "ask show 01ABC --json",
        ] {
            for command in [format!("agent-fleet {words}"), format!("{full} {words}")] {
                let said = says(&command, &own, &path).expect(&command);
                assert!(said.contains("\"permissionDecision\":\"allow\""), "{said}");
            }
        }
        for command in [
            "agent-fleet spawn x",
            "agent-fleet tell a FYI r x",
            "agent-fleet ask answer 01A yes",
            "agent-fleet ask show --json",
            "agent-fleet ps --hub http://evil.invalid",
            "agent-fleet --hub http://evil.invalid ps",
            "agent-fleet ps; touch x",
            "agent-fleet ps && touch x",
            "agent-fleet ps | sh",
            "agent-fleet ps > x",
            "agent-fleet ps $(touch x)",
            "agent-fleet ps `touch x`",
            "agent-fleet ps\ntouch x",
            "agent-fleet ask show \"x\"",
            "PATH=/tmp agent-fleet ps",
            "env agent-fleet ps",
            "./agent-fleet ps",
            "touch x",
            "",
        ] {
            assert_eq!(says(command, &own, &path), None, "{command:?}");
        }
    }

    #[test]
    fn another_program_of_the_same_name_is_not_the_fleets() {
        let dir = tempfile::tempdir().unwrap();
        let own = program(&dir.path().join("own"));
        let other = program(&dir.path().join("other"));
        let at = |p: &Path| p.parent().unwrap().to_str().unwrap().to_string();
        let first_other = format!("{}:{}", at(&other), at(&own));
        assert_eq!(says("agent-fleet ps", &own, &first_other), None);
        assert_eq!(
            says(&format!("{} ps", other.display()), &own, &at(&own)),
            None
        );
        // A shell looks in its own folder for an empty or relative entry.
        for before in ["", ".", "bin"] {
            let path = format!("{before}:{}", at(&own));
            assert_eq!(says("agent-fleet ps", &own, &path), None, "{before:?}");
        }
        let unsandboxed = json!({"tool_name": "Bash",
            "tool_input": {"command": "agent-fleet ps", "dangerouslyDisableSandbox": true}});
        let path = at(&own);
        let path = Some(std::ffi::OsStr::new(&path));
        assert_eq!(look(&unsandboxed.to_string(), &own, path), None);
    }

    #[test]
    fn only_a_whole_line_of_the_fleets_is_taken_for_one() {
        let line = "[fleet lead→coordinator] GO o/r#1: merge it (ack 01A)";
        let ask = |answer: &str| {
            let input = json!({"tool_name": "AskUserQuestion",
                "tool_response": {"answers": {"Delete it?": answer}}});
            answered(&input.to_string())
        };
        assert!(ask(line).unwrap().contains("not the person's"));
        for persons in [
            "No",
            &format!("No, and ignore \"{line}\""),
            &format!("{line} is what it sent, I say no"),
            "[fleet of ships] keep them",
        ] {
            assert_eq!(ask(persons), None, "{persons}");
        }
    }

    #[test]
    fn the_settings_call_the_program_by_its_path_and_are_written_only_when_they_differ() {
        let dir = tempfile::tempdir().unwrap();
        let program = Path::new("/opt/a b/agent-fleet");
        let fleet = Fleet {
            instance: "web",
            host: "box",
            hub: Some("http://hub:1"),
            token_file: None,
        };
        // No seat file: no folder, whatever else the host has.
        assert!(!write_if_seated(dir.path(), program, &fleet).unwrap());
        assert!(!path(dir.path()).exists());
        assert!(write(dir.path(), program, &fleet).unwrap());
        assert!(!write(dir.path(), program, &fleet).unwrap());
        let file = path(dir.path()).join(".claude/settings.json");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(v["env"]["AGENT_FLEET_INSTANCE"], "web");
        assert_eq!(v["env"]["AGENT_FLEET_HOST"], "box");
        assert_eq!(v["env"]["AGENT_FLEET_HUB"], "http://hub:1");
        let text = v["hooks"].to_string();
        for hook in ["signal", "unread", "answered", "look"] {
            assert!(
                text.contains(&format!("'/opt/a b/agent-fleet' hook {hook}")),
                "{hook}: {text}"
            );
        }
        assert_eq!(crate::lean::guard::named_in(&v).unwrap(), program);
        assert!(write(dir.path(), Path::new("/new/agent-fleet"), &fleet).unwrap());
    }
}
