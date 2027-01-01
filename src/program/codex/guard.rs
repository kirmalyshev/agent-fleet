//! The fleet's guard for codex, for one run only: nothing is written into a checkout or the
//! person's config. Codex is asked before the start whether it takes the guard; any answer but a
//! plain yes keeps it from starting, since it would skip the guard and run on.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::program::start::At;

/// The start of each value the guard adds after a `-c`.
pub(crate) const GUARD: [&str; 2] = [
    "hooks.PreToolUse=[{matcher=\"Bash\",hooks=[{type=\"command\",command=",
    "hooks.state={\"/<session-flags>/config.toml:pre_tool_use:0:0\"=",
];
/// Codex passes a call whose hook runs longer than this, so the guard refuses by itself before.
const SECS: u64 = 60;
const OWN_SECS: u64 = 20;
/// How long codex may take to answer before the start.
const ASKED: Duration = Duration::from_secs(20);

/// The guard's arguments, once codex said that it runs with them. None where they would not reach
/// codex: its yes would be to another start.
pub(super) fn start(at: &At<'_>) -> Result<Vec<String>> {
    if !at.given {
        return Ok(Vec::new());
    }
    let given = config_values(at.args);
    if let Some(own) = given.iter().find(|v| v.trim_start().starts_with("hooks")) {
        bail!(
            "the profile gives codex hooks of its own ({own:?}), and the fleet's would replace \
             them: put them in codex's config.toml"
        );
    }
    let command = command(&crate::tree_hook::guard_program()?);
    let added = args(&command);
    let values = given.into_iter().chain(config_values(&added));
    taken(&ask(at, values)?, &command)?;
    Ok(added)
}

/// The values of `-c` in `args`, in each spelling codex reads.
fn config_values(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(a) = rest.next() {
        match a {
            "--" => break,
            "-c" | "--config" => out.extend(rest.next()),
            _ => {
                let joined = a.strip_prefix("--config=").or_else(|| {
                    let short = a.strip_prefix("-c")?;
                    Some(short.strip_prefix('=').unwrap_or(short))
                });
                out.extend(joined);
            }
        }
    }
    out
}

/// Codex refuses a call only by exit 2, so a guard that is missing or fails ends with that too.
fn command(program: &Path) -> String {
    let program = crate::cmdline::sh_quote(&program.to_string_lossy());
    format!(
        "{}={OWN_SECS} {program} hook bash || exit 2",
        crate::program::start::HOOK_SECS
    )
}

/// Codex runs a hook only when the hash of its definition is trusted: the hash of exactly this
/// one goes with it, so another unreviewed hook still waits for the person. `hooks.state` is
/// keyed by the layer `-c` makes, and is merged with the person's own.
fn args(command: &str) -> Vec<String> {
    let [hook, state] = GUARD;
    let text = toml::Value::String(command.into());
    let hash = trusted_hash(command);
    [
        format!("{hook}{text},timeout={SECS}}}]}}]"),
        format!("{state}{{trusted_hash=\"{hash}\"}}}}"),
    ]
    .into_iter()
    .flat_map(|v| ["-c".into(), v])
    .collect()
}

/// Codex's own hash of the guard's definition: SHA-256 of its JSON, keys sorted, no spaces. No
/// document of codex's names it, so `start` never counts on it unasked.
fn trusted_hash(command: &str) -> String {
    let command = Value::from(command);
    let json = format!(
        r#"{{"event_name":"pre_tool_use","hooks":[{{"async":false,"command":{command},"timeout":{SECS},"type":"command"}}],"matcher":"Bash"}}"#
    );
    let sum = ring::digest::digest(&ring::digest::SHA256, json.as_bytes());
    let hex: String = sum.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Whether codex's `answer` to `hooks/list` says that it runs the guard.
fn taken(answer: &Value, command: &str) -> Result<()> {
    let folders = answer["result"]["data"].as_array().with_context(|| {
        let why = answer["error"]["message"].as_str().unwrap_or("no list");
        let why: String = why.chars().take(120).collect();
        format!(
            "codex does not say which hooks it runs ({why}), so it is not started without the \
             guard: 0.130 was seen to, update an older one"
        )
    })?;
    let mut hooks = folders
        .iter()
        .flat_map(|f| f["hooks"].as_array().into_iter().flatten());
    let Some(ours) = hooks.find(|h| h["command"] == command) else {
        bail!(
            "codex does not run the fleet's guard, so it is not started: are hooks switched off \
             in its config (`[features] hooks = false`)?"
        );
    };
    if ours["enabled"] != true {
        bail!("the fleet's guard is switched off in codex's config, so codex is not started");
    }
    if ours["trustStatus"] != "trusted" {
        bail!(
            "codex does not trust the fleet's guard as it was given ({}), and would run without \
             it, so it is not started: this version of codex needs a newer agent-fleet",
            ours["trustStatus"]
        );
    }
    Ok(())
}

/// Asks the codex the pane will start, with the same config, for its hooks. No model runs.
fn ask<'a>(at: &At<'_>, values: impl Iterator<Item = &'a str>) -> Result<Value> {
    // A test's spawn asks its own stand-in, never the machine's program.
    let path = if cfg!(test) {
        crate::tmpdir::base().map(|b| b.join("bin").into_os_string())
    } else {
        std::env::var_os("PATH")
    };
    let program = std::env::split_paths(&path.unwrap_or_default())
        .map(|d| d.join(super::CODEX.process))
        .find(|p| p.is_file())
        .context("codex is not found on the PATH of the host")?;
    let mut codex = Command::new(program);
    for v in values {
        codex.args(["-c", v]);
    }
    for name in at.unset {
        codex.env_remove(name);
    }
    for (name, value) in at.env {
        match (value.strip_prefix("~/"), at.home) {
            (Some(rest), Some(home)) => codex.env(name, home.join(rest)),
            _ => codex.env(name, value),
        };
    }
    let mut child = codex
        .arg("app-server")
        .current_dir(&at.real)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("ask codex for its hooks")?;
    let mut to = child.stdin.take().context("codex's input")?;
    let from = child.stdout.take().context("codex's output")?;
    let (said, hear) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let lines = std::io::BufReader::new(from).lines().map_while(Result::ok);
        for line in lines {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v["id"] == 2
            {
                let _ = said.send(v);
                break;
            }
        }
    });
    let about =
        json!({"clientInfo": {"name": "agent-fleet", "version": env!("CARGO_PKG_VERSION")}});
    let asked = [
        json!({"id": 1, "method": "initialize", "params": about}),
        json!({"method": "initialized"}),
        json!({"id": 2, "method": "hooks/list", "params": {"cwds": [at.real]}}),
    ];
    // One that ends at once has read nothing: what it did not say is the error.
    let _ = asked.iter().try_for_each(|m| writeln!(to, "{m}"));
    let answer = hear.recv_timeout(ASKED);
    // Its input ends, and so does it; a hung one is ended.
    drop(to);
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    answer.context("codex did not say which hooks it runs, so it is not started without the guard")
}

/// Stands in for codex in a test: its answer to `hooks/list`, in the shape 0.161.0 and 0.180.0
/// gave. `None`: one that runs the guard.
#[cfg(test)]
pub(crate) fn stand_in(answer: Option<Value>) {
    let ours = command(&crate::tree_hook::guard_program().unwrap());
    let answer = answer.unwrap_or_else(|| tests::list(&ours, true, "trusted"));
    let bin = crate::tmpdir::base().unwrap().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let answer = crate::cmdline::sh_quote(&answer.to_string());
    let (asked, body) = (bin.join("codex.args"), bin.join("codex"));
    let asked = asked.display();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{asked}'\nread a; read b; read c\n\
         echo '{{\"id\":1,\"result\":{{}}}}'\nprintf '%s\\n' {answer}\ncat > /dev/null\n"
    );
    crate::write_script(&body, &script);
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn list(command: &str, enabled: bool, trust: &str) -> Value {
        // A hook of the person's beside it.
        let own = json!({"source": "user", "enabled": true, "trustStatus": "trusted",
            "command": "/home/u/own.sh"});
        let ours = json!({"source": "sessionFlags", "enabled": enabled, "trustStatus": trust,
            "command": command});
        json!({"id": 2, "result": {"data": [{"cwd": "/w", "hooks": [own, ours]}]}})
    }

    fn started(answer: Option<Value>, profile: &[&str]) -> Result<Vec<String>> {
        stand_in(answer);
        let args: Vec<String> = profile.iter().map(|a| a.to_string()).collect();
        start(&At {
            tree: "/",
            real: "/".into(),
            home: None,
            level: None,
            scratch: None,
            args: &args,
            env: &Default::default(),
            unset: &[],
            given: true,
        })
    }

    /// The hash is codex's own: taken by 0.130 to 0.180, which skip a hook with any other.
    #[test]
    fn the_guard_goes_on_the_command_line_with_its_own_trust() {
        let said = command(Path::new("/opt/it's/agent-fleet"));
        let got = args(&said);
        let values = config_values(&got);
        assert!(values.iter().zip(GUARD).all(|(v, g)| v.starts_with(g)));
        let read = |v: &str| toml::from_str::<toml::Table>(v).unwrap();
        let hook = &read(values[0])["hooks"]["PreToolUse"][0];
        assert_eq!(hook["matcher"].as_str(), Some("Bash"));
        assert_eq!(hook["hooks"][0]["command"].as_str(), Some(said.as_str()));
        let state = &read(values[1])["hooks"]["state"];
        let state = &state["/<session-flags>/config.toml:pre_tool_use:0:0"];
        assert_eq!(state["trusted_hash"].as_str(), Some(&*trusted_hash(&said)));
        assert_eq!(
            trusted_hash("/usr/bin/env agent-fleet hook bash || exit 2"),
            // As codex 0.161.0 itself said it.
            "sha256:1e5b09ada3cb6a38073406c8ce2a936db4e987123be6964498fb8111b64a3e45"
        );
    }

    #[test]
    fn codex_starts_only_when_it_says_it_runs_the_guard() {
        let ours = command(&crate::tree_hook::guard_program().unwrap());
        let got = started(None, &["-c", "model_provider=p"]).unwrap();
        assert_eq!(got, args(&ours));
        // Asked with the config it will run with.
        let asked = crate::tmpdir::base().unwrap().join("bin/codex.args");
        let asked = std::fs::read_to_string(asked).unwrap();
        let want = format!("-c\nmodel_provider=p\n{}\napp-server\n", got.join("\n"));
        assert_eq!(asked, want);

        let old = json!({"id": 2, "error": {"message": "unknown variant `hooks/list`"}});
        let off = json!({"id": 2, "result": {"data": [{"cwd": "/w", "hooks": []}]}});
        for (answer, why) in [
            // A wrong hash, or a new form of it.
            (list(&ours, true, "modified"), "does not trust"),
            (list(&ours, true, "untrusted"), "does not trust"),
            (list(&ours, false, "trusted"), "switched off"),
            (
                list("another", true, "trusted"),
                "does not run the fleet's guard",
            ),
            (off, "does not run the fleet's guard"),
            (old, "update an older one"),
        ] {
            let e = started(Some(answer), &[]).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn a_codex_that_is_missing_or_says_nothing_is_not_started() {
        let bin = crate::tmpdir::base().unwrap().join("bin");
        let e = start_with_nothing();
        assert!(e.contains("not found"), "{e}");
        std::fs::create_dir_all(&bin).unwrap();
        crate::write_script(&bin.join("codex"), "#!/bin/sh\nexit 1\n");
        let e = start_with_nothing();
        assert!(e.contains("did not say"), "{e}");
    }

    /// T3 Code starts codex with a model alone: no guard is claimed there.
    #[test]
    fn no_guard_is_claimed_where_the_arguments_do_not_arrive() {
        let at = At {
            tree: "/",
            real: "/".into(),
            home: None,
            level: None,
            scratch: None,
            args: &[],
            env: &Default::default(),
            unset: &[],
            given: false,
        };
        assert!(start(&at).unwrap().is_empty());
    }

    fn start_with_nothing() -> String {
        let at = At {
            tree: "/",
            real: "/".into(),
            home: None,
            level: None,
            scratch: None,
            args: &[],
            env: &Default::default(),
            unset: &[],
            given: true,
        };
        start(&at).unwrap_err().to_string()
    }

    /// A profile's own hooks are not replaced in silence.
    #[test]
    fn a_profile_with_hooks_of_its_own_is_refused() {
        for own in [
            vec!["-c", "hooks.PreToolUse=[]"],
            vec!["--config", "hooks={}"],
            vec!["--config=hooks.state={}"],
            vec!["-chooks.PreToolUse=[]"],
        ] {
            let e = started(None, &own).unwrap_err().to_string();
            assert!(e.contains("hooks of its own"), "{e}");
        }
        assert!(started(None, &["-c", "model=x", "--", "-c", "hooks={}"]).is_ok());
    }

    #[test]
    fn the_guard_answers_well_before_codex_gives_up() {
        const { assert!(OWN_SECS * 2 < SECS) };
        let said = command(Path::new("/p"));
        assert_eq!(said, "AGENT_FLEET_HOOK_SECS=20 /p hook bash || exit 2");
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_that_cannot_run_refuses() {
        for program in ["/nonexistent/agent-fleet", "false"] {
            let out = Command::new("sh")
                .args(["-c", &command(Path::new(program))])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2), "{program}");
        }
    }

    #[test]
    fn a_resumed_codex_keeps_the_guard() {
        let had = args("x");
        let got = crate::program::start::resume_args("codex", "s1", &had).unwrap();
        assert_eq!(got[..2], ["resume", "s1"]);
        assert_eq!(got[2..], had[..]);
    }
}
