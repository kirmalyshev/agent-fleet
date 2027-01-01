//! The fleet's guard for codex, for one run only: nothing is written into a checkout or the
//! person's config. Codex is asked before the start whether it takes the guard; any answer but a
//! plain yes keeps it from starting, since it would skip the guard and run on.

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::program::start::{At, Final};

/// The start of each value the guard adds after a `-c`.
pub(crate) const GUARD: [&str; 2] = [
    "hooks.PreToolUse=[{matcher=\"Bash\",hooks=[{type=\"command\",command=",
    "hooks.state={\"/<session-flags>/config.toml:pre_tool_use:0:0\"=",
];
/// Codex passes a call whose hook runs longer than this, so the guard refuses by itself before.
const SECS: u64 = 60;
const OWN_SECS: u64 = 20;
/// What picks codex's config, by its source: `CODEX_HOME`, or `.codex` in `HOME` where that is
/// unset or empty. `PATH` too, for a wrapper that looks for what it starts.
pub(super) const ENV: [&str; 3] = ["CODEX_HOME", "HOME", "PATH"];
/// How long codex may take to answer before the start.
const ASKED: Duration = Duration::from_secs(20);

/// The guard's arguments. None where they would not reach codex.
pub(super) fn start(at: &At<'_>) -> Result<Vec<String>> {
    if !at.given {
        return Ok(Vec::new());
    }
    for v in config_values(&carried(at.args)?) {
        if v.trim_start().starts_with("hooks") {
            bail!(
                "the profile gives codex hooks of its own ({v:?}), and the fleet's would replace \
                 them: put them in codex's config.toml"
            );
        }
    }
    Ok(args(&command(&crate::tree_hook::guard_program()?)))
}

/// Codex's own word that it runs the guard `start`'s arguments hold, and what the start needs
/// beside them. One that has no guard is an agent from before it, or one on T3 Code.
pub(super) fn proof(start: &Final) -> Result<Vec<String>> {
    let [hook, _] = GUARD;
    let Some(ours) = start.args.iter().find(|a| a.starts_with(hook)) else {
        return Ok(Vec::new());
    };
    let ours: toml::Table = toml::from_str(ours).context("read the guard's argument")?;
    let command = ours["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str();
    let command = command.context("the guard's argument names no command")?;
    file(start)?;
    if start.told.is_none() {
        bail!(
            "the environment codex runs in cannot be read, so nobody knows which config it would \
             start with, and it is not started: start a fresh agent in its place"
        );
    }
    let more = alone(start)?;
    taken(&ask(start, ASKED)?, command)?;
    Ok(more)
}

/// Keeps codex's screen off a server of its own that runs in the background: the hooks would be
/// that server's, not those of this start.
const ALONE: &str = "--no-daemon";

/// `ALONE`, unless the start has it. Whether this codex knows the switch is read in its own help,
/// never told by a version: one that does not name it is not started.
fn alone(start: &Final) -> Result<Vec<String>> {
    let help = words(start, "--help").unwrap_or_default();
    let names = |w: &str| w.trim_end_matches(',') == ALONE;
    if !help.split_whitespace().any(names) {
        let version = words(start, "--version").ok();
        let version = version.as_deref().and_then(|v| v.split_whitespace().last());
        bail!(
            "this codex (version {}) does not name {ALONE} in its help, so the fleet's guard is \
             not certain to run in it, and it is not started. An agent needs a codex with \
             {ALONE}, 0.156 or newer: run `codex update`",
            version.unwrap_or("unknown")
        );
    }
    let has = start.args.iter().any(|a| a == ALONE);
    Ok(if has { Vec::new() } else { vec![ALONE.into()] })
}

/// Codex's switches that touch no hook: with a value, and without.
const VALUED: [&str; 8] = [
    "--model",
    "-m",
    "--sandbox",
    "-s",
    "--ask-for-approval",
    "-a",
    "--add-dir",
    "--local-provider",
];
const PLAIN: [&str; 9] = [
    "--dangerously-bypass-approvals-and-sandbox",
    "--yolo",
    "--approve-for-me",
    "--full-auto",
    "--search",
    "--oss",
    "--no-alt-screen",
    "--no-daemon",
    "--strict-config",
];
/// Those that decide which hooks run: they go with the question.
const CARRIED: [&str; 4] = ["-c", "--config", "--enable", "--disable"];

/// What of a start's `args` goes with the question, in its order. A switch the question cannot
/// carry, and one not known to leave hooks alone, is refused: the answer would be to another start.
fn carried(args: &[String]) -> Result<Vec<String>> {
    let mut rest = args.iter().map(String::as_str).peekable();
    // A session taken up again: the word, and its id.
    if rest.next_if_eq(&"resume").is_some() {
        rest.next();
    }
    let mut out = Vec::new();
    while let Some(a) = rest.next() {
        let (name, joined) = match a.split_once('=') {
            Some((name, _)) if name.starts_with("--") => (name, true),
            _ if a.starts_with('-') && !a.starts_with("--") && a.is_char_boundary(2) => {
                (&a[..2], a.len() > 2)
            }
            _ => (a, false),
        };
        let carries = CARRIED.contains(&name);
        if !carries && !VALUED.contains(&name) && !(PLAIN.contains(&name) && !joined) {
            bail!(
                "codex is asked before its start whether it runs the fleet's guard, and {a:?} \
                 cannot be asked with it: take it out of the profile's args, or say the same \
                 with `-c key=value`"
            );
        }
        let value = (!joined && !PLAIN.contains(&name))
            .then(|| rest.next())
            .flatten();
        if carries {
            out.extend([a].into_iter().chain(value).map(String::from));
        }
    }
    Ok(out)
}

/// The values of `-c` in `args`, in each spelling codex reads.
fn config_values(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(a) = rest.next() {
        if a == "-c" || a == "--config" {
            out.extend(rest.next());
        } else if let Some(v) = a.strip_prefix("--config=").or(a.strip_prefix("-c")) {
            out.push(v.strip_prefix('=').unwrap_or(v));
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
             guard: run `codex update`"
        )
    })?;
    let mut hooks = folders
        .iter()
        .flat_map(|f| f["hooks"].as_array().into_iter().flatten());
    // One of a config with the same command may have another matcher.
    let ours = |h: &&Value| h["command"] == command && h["source"] == "sessionFlags";
    let Some(ours) = hooks.find(ours) else {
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

/// The codex the pane will start.
fn file(start: &Final) -> Result<&Path> {
    let program = start.program.as_deref();
    let program = program.context("codex is not found on the PATH it would be started with")?;
    if !program.exists() {
        let to = std::fs::read_link(program).unwrap_or_else(|_| program.into());
        bail!(
            "the agent's codex was {}, and there is none any more: install codex there again, or \
             start a new agent in this one's place",
            to.display()
        );
    }
    Ok(program)
}

/// The codex the pane will start, in its folder and environment, with `args`.
fn child(start: &Final, args: &[String]) -> Result<Child> {
    use std::os::unix::process::CommandExt;
    let mut codex = Command::new(file(start)?);
    for name in &start.unset {
        codex.env_remove(name);
    }
    codex.envs(&start.env);
    for (name, value) in start.told.iter().flatten() {
        match value {
            Some(v) => codex.env(name, v),
            None => codex.env_remove(name),
        };
    }
    codex
        .args(args)
        .current_dir(&start.folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // npm's codex is a wrapper: a hung one is ended with its child.
        .process_group(0)
        .spawn()
        .context("ask codex before its start")
}

/// Waits a moment for `child`, whose input has ended; a hung one is ended.
fn end(mut child: Child) {
    let until = std::time::Instant::now() + Duration::from_secs(2);
    while matches!(child.try_wait(), Ok(None)) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    if matches!(child.try_wait(), Ok(None)) {
        // SAFETY: kill(2) only sends a signal, to the group this child was started as the leader of.
        // lint-allow(proof): that group alone: just above the child was neither over nor reaped,
        // so its number is still its own.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
    }
}

/// What codex prints for `switch`, which starts no screen, no server and no model.
fn words(start: &Final, switch: &str) -> Result<String> {
    let mut child = child(start, &[switch.to_string()])?;
    drop(child.stdin.take());
    let mut from = child.stdout.take().context("codex's output")?;
    let (said, hear) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let read = from.read_to_end(&mut text);
        let _ = said.send(read.map(|_| String::from_utf8_lossy(&text).trim().to_string()));
    });
    let answer = hear.recv_timeout(ASKED);
    end(child);
    answer
        .ok()
        .and_then(Result::ok)
        .filter(|text| !text.is_empty())
        .with_context(|| {
            format!("codex did not say `{switch}`, so it is not started without the guard")
        })
}

/// Asks codex as it will start for its hooks. No model runs. The question is a server of its own:
/// it joins none in the background.
fn ask(start: &Final, limit: Duration) -> Result<Value> {
    let mut args = carried(&start.args)?;
    args.push("app-server".into());
    let mut child = child(start, &args)?;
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
        json!({"id": 2, "method": "hooks/list", "params": {"cwds": [crate::scan::real(&start.folder)]}}),
    ];
    // One that ends at once has read nothing: what it did not say is the error.
    let _ = asked.iter().try_for_each(|m| writeln!(to, "{m}"));
    let answer = hear.recv_timeout(limit);
    // Its input ends, and so does it.
    drop(to);
    end(child);
    answer.context("codex did not say which hooks it runs, so it is not started without the guard")
}

#[cfg(test)]
pub(crate) fn test_args() -> Vec<String> {
    args(&command(&crate::tree_hook::guard_program().unwrap()))
}

/// Stands in for codex in a test: its answer to `hooks/list`, in the shape 0.161.0 and 0.180.0
/// gave. `None`: one that runs the guard, unless it is told to trust its folder and a config of
/// the repository's there switches hooks off.
#[cfg(test)]
pub(crate) fn stand_in(answer: Option<Value>) {
    stand_in_of(answer, "0.161.0", true);
}

/// [`stand_in`] of a `version`, which knows `ALONE` or does not.
#[cfg(test)]
fn stand_in_of(answer: Option<Value>, version: &str, knows: bool) {
    let ours = command(&crate::tree_hook::guard_program().unwrap());
    let answer = answer.unwrap_or_else(|| tests::list(&ours, true, "trusted"));
    let bin = crate::tmpdir::base().unwrap().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let answer = crate::cmdline::sh_quote(&answer.to_string());
    let (asked, body) = (bin.join("codex.args"), bin.join("codex"));
    let asked = asked.display();
    let switch = if knows { "      --no-daemon" } else { "" };
    let off = r#"echo '{"id":2,"result":{"data":[{"cwd":"/w","hooks":[]}]}}'"#;
    let script = format!(
        "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'codex-cli {version}'; exit; }}\n\
         [ \"$1\" = --help ] && {{ echo '  -m, --model <MODEL>'; echo '{switch}'; exit; }}\n\
         printf '%s\\n' \"$@\" > '{asked}'\nread a; read b; read c\n\
         echo '{{\"id\":1,\"result\":{{}}}}'\n\
         home=\"${{CODEX_HOME:-$HOME/.codex}}\"\n\
         grep -qs 'hooks = false' \"$home/config.toml\" && {{ {off}; cat > /dev/null; exit; }}\n\
         case \"$*\" in *'projects={{'*) grep -qs 'hooks = false' .codex/config.toml && {{ {off}; cat > /dev/null; exit; }};; esac\n\
         printf '%s\\n' {answer}\ncat > /dev/null\n"
    );
    crate::write_script(&body, &script);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::start::on;

    pub(super) fn list(command: &str, enabled: bool, trust: &str) -> Value {
        // A hook of the person's beside it.
        let own = json!({"source": "user", "enabled": true, "trustStatus": "trusted",
            "command": "/home/u/own.sh"});
        let ours = json!({"source": "sessionFlags", "enabled": enabled, "trustStatus": trust,
            "command": command});
        json!({"id": 2, "result": {"data": [{"cwd": "/w", "hooks": [own, ours]}]}})
    }

    fn words(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn at(args: &[String], given: bool) -> At<'_> {
        At {
            tree: "/",
            real: "/".into(),
            home: None,
            level: None,
            scratch: None,
            args,
            given,
        }
    }

    fn bin() -> std::path::PathBuf {
        crate::tmpdir::base().unwrap().join("bin")
    }

    /// A start with the guard, as its profile's `args` make it, and what codex's stand-in says.
    fn started(answer: Option<Value>, profile: &[&str]) -> Result<Vec<String>> {
        stand_in(answer);
        let mut args = words(profile);
        args.extend(start(&at(&args, true))?);
        args.extend(proof(&made(&args))?);
        Ok(args)
    }

    fn made(args: &[String]) -> Final {
        Final {
            args: args.to_vec(),
            folder: "/".into(),
            env: Default::default(),
            unset: Vec::new(),
            told: Some(Default::default()),
            program: on(bin().as_os_str(), "codex"),
        }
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
        // Asked with what it will start with, in that order.
        let all = [
            "-c",
            "projects={}",
            "-m",
            "x",
            "--disable",
            "hooks",
            "--yolo",
            "-cb=1",
        ];
        let got = started(None, &all).unwrap();
        let (guard, more) = got[all.len()..].split_at(4);
        assert_eq!(
            (guard, more),
            (args(&ours).as_slice(), &words(&[ALONE])[..])
        );
        let asked = std::fs::read_to_string(bin().join("codex.args")).unwrap();
        let mut want = words(&["-c", "projects={}", "--disable", "hooks", "-cb=1"]);
        want.extend(args(&ours));
        want.push("app-server".into());
        assert_eq!(asked.lines().collect::<Vec<_>>(), want);

        // The same command in a config of the person's, with a matcher of its own.
        let mut theirs = list(&ours, true, "trusted");
        theirs["result"]["data"][0]["hooks"][1]["source"] = "user".into();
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
            (theirs, "does not run the fleet's guard"),
            (off, "does not run the fleet's guard"),
            (old, "run `codex update`"),
        ] {
            let e = started(Some(answer), &[]).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn a_codex_that_is_missing_or_says_nothing_is_not_started() {
        let mut given = made(&args("x"));
        let e = proof(&given).unwrap_err().to_string();
        assert!(e.contains("not found"), "{e}");
        std::fs::create_dir_all(bin()).unwrap();
        given.program = Some(bin().join("codex"));
        // No help, a strange one, and no answer to the question after it.
        for (silent, why) in [
            ("exit 1", "version unknown"),
            ("echo x--no-daemon", "0.156 or newer"),
            ("[ \"$1\" = --help ] && echo ' --no-daemon'", "did not say"),
        ] {
            crate::write_script(
                &bin().join("codex"),
                &format!("#!/bin/sh\n{silent}\nexit 0\n"),
            );
            let e = proof(&given).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        // Nobody knows with which config it would start.
        let told = given.told.take();
        let e = proof(&given).unwrap_err().to_string();
        assert!(e.contains("a fresh agent in its place"), "{e}");
        given.told = told;
        // An update took away what the agent's link leads to.
        let link = bin().join("link");
        std::os::unix::fs::symlink("/nonexistent/codex", &link).unwrap();
        given.program = Some(link);
        let e = proof(&given).unwrap_err().to_string();
        assert!(e.contains("/nonexistent/codex, and there is none"), "{e}");
    }

    /// npm's codex is a wrapper around the program.
    #[test]
    fn a_codex_that_hangs_is_ended_with_its_child() {
        std::fs::create_dir_all(bin()).unwrap();
        let pid = bin().join("pid");
        let hangs = format!(
            "#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n",
            pid.display()
        );
        crate::write_script(&bin().join("codex"), &hangs);
        let began = std::time::Instant::now();
        assert!(ask(&made(&[]), Duration::from_secs(1)).is_err());
        assert!(began.elapsed() < Duration::from_secs(20));
        let child: i32 = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Ended, and reaped by whoever took it over.
        let gone = || {
            // SAFETY: signal 0 only asks.
            unsafe { libc::kill(child, 0) != 0 }
        };
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !gone() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(gone());
    }

    /// The switch is given once, and a codex that does not name it in its help is not started,
    /// whatever its version.
    #[test]
    fn codex_is_kept_off_a_server_in_the_background_or_not_started() {
        let more = |version: &str, knows: bool, profile: &[&str]| {
            stand_in_of(None, version, knows);
            let mut given = made(&self::words(profile));
            given.args.extend(start(&at(&given.args, true)).unwrap());
            proof(&given).map_err(|e| e.to_string())
        };
        assert_eq!(more("0.161.0", true, &[]), Ok(self::words(&[ALONE])));
        assert_eq!(more("0.161.0", true, &[ALONE]), Ok(Vec::new()));
        for (version, named) in [
            ("0.155.0", "0.155.0"),
            ("0.999.0", "0.999.0"),
            ("", "codex-cli"),
        ] {
            for profile in [&[][..], &[ALONE]] {
                let e = more(version, false, profile).unwrap_err();
                for said in [named, "0.156 or newer", "`codex update`"] {
                    assert!(e.contains(said), "{said}: {e}");
                }
            }
        }
    }

    /// A version manager's shim puts the folder of the version it picked before the agent's link,
    /// and the running codex has that `PATH`. What starts again is the link.
    #[test]
    fn a_wrapper_that_changes_path_does_not_change_who_is_asked() {
        let d = tempfile::tempdir().unwrap();
        let (own, inner) = (d.path().join("own"), d.path().join("inner"));
        for dir in [&own, &inner] {
            std::fs::create_dir(dir).unwrap();
        }
        // What the running codex has, as a restart reads it.
        let has = d.path().join("has");
        let running = format!("#!/bin/sh\necho \"$PATH\" > '{}'\n", has.display());
        crate::write_script(&inner.join("codex"), &running);
        let wrapper = d.path().join("wrapper");
        let script = format!(
            "#!/bin/sh\nPATH='{}':\"$PATH\" exec codex\n",
            inner.display()
        );
        crate::write_script(&wrapper, &script);
        let link = own.join("codex");
        std::os::unix::fs::symlink(&wrapper, &link).unwrap();
        let path = format!("{}:/usr/bin:/bin", own.display());
        let run = Command::new(&link).env("PATH", path).status().unwrap();
        assert!(run.success());
        let path = std::fs::read_to_string(has).unwrap().trim().to_string();
        assert!(path.starts_with(&*inner.to_string_lossy()), "{path}");
        let env = [("PATH".to_string(), path)].into();
        let found = |bin| crate::program::start::found("codex", &env, bin);
        assert_eq!(found(Some(&*own)), Some(link));
        // An agent from before the link: the first on its PATH.
        assert_eq!(found(None), Some(inner.join("codex")));
        let other = d.path().join("other");
        assert_eq!(found(Some(&*other)), Some(inner.join("codex")));
    }

    /// T3 Code starts codex with a model alone: no guard is claimed there. Nor is one for an
    /// agent from before the guard, which is resumed as it was.
    #[test]
    fn no_guard_is_claimed_where_none_is() {
        assert!(start(&at(&[], false)).unwrap().is_empty());
        assert!(proof(&made(&words(&["resume", "s1", "-c", "a=b"]))).is_ok());
    }

    #[test]
    fn a_switch_the_question_cannot_carry_is_refused() {
        for bad in [
            vec!["--profile", "work"],
            vec!["-p", "work"],
            vec!["--profile=work"],
            vec!["-pwork"],
            vec!["--cd", "/x"],
            vec!["--dangerously-bypass-hook-trust"],
            vec!["--remote", "ws://x"],
            vec!["--new-switch"],
            vec!["a prompt"],
        ] {
            let e = started(None, &bad).unwrap_err().to_string();
            assert!(e.contains("cannot be asked") && e.contains(bad[0]), "{e}");
        }
        let fine = [
            "--model=x",
            "-sworkspace-write",
            "-a",
            "never",
            "--add-dir",
            "/p",
        ];
        assert!(carried(&words(&fine)).unwrap().is_empty());
        let resumed = ["resume", "s1", "--enable", "x"];
        assert_eq!(carried(&words(&resumed)).unwrap(), ["--enable", "x"]);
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
