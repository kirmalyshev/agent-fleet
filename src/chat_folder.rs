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
         chat.\n"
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
    let program = sh_quote(&program.to_string_lossy());
    let mut hooks = crate::lean::hooks(&program);
    let answered = json!({ "matcher": "AskUserQuestion", "hooks": [
        { "type": "command", "command": format!("{program} hook answered || true") }] });
    if let Some(after) = hooks["PostToolUse"].as_array_mut() {
        after.push(answered);
    }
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
        for hook in ["signal", "unread", "bash", "answered"] {
            assert!(
                text.contains(&format!("'/opt/a b/agent-fleet' hook {hook}")),
                "{hook}: {text}"
            );
        }
        assert!(write(dir.path(), Path::new("/new/agent-fleet"), &fleet).unwrap());
    }
}
