//! `agent-fleet coordinator <program> --pane` for a program that is asked about its guard before the
//! start (#3246). The question and the start must see one environment, and nobody outside a shell
//! can read what its start-up files set. So the pane's own shell runs the command, which asks and
//! then becomes the program; here it is typed and waited for. First the program's word is made to
//! mean one file in that shell, as at a spawn (`Checked`): that file is asked and started, and a
//! restart, which types the word, starts it again.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::mux::{Mux, herdr_call};
use crate::pane_setup::Checked;
use crate::pane_shell::{not_started, pane_input};

pub(super) struct Wait {
    pub between: Duration,
    /// For the program to run: the question to it has 20 s of its own.
    pub up: Duration,
    /// For the typed command to leave the prompt.
    pub begun: Duration,
    /// For the shell to get to the folder.
    pub folder: Duration,
}

pub(super) const WAIT: Wait = Wait {
    between: Duration::from_millis(250),
    up: Duration::from_secs(60),
    begun: Duration::from_secs(10),
    folder: crate::rotate::CD_WAIT,
};

#[derive(Debug, PartialEq)]
enum Shows {
    Prompt,
    Program,
    Other,
}

fn shows(info: &Value, kind: &str) -> Shows {
    let info = &info["process_info"];
    let group = info["foreground_process_group_id"].as_u64();
    let running = info["foreground_processes"].as_array();
    let is_program = |p: &Value| {
        serde_json::from_value::<Vec<String>>(p["argv"].clone())
            .is_ok_and(|argv| crate::restart::program_args(kind, &argv).is_some())
    };
    if running.is_some_and(|all| all.iter().any(is_program)) {
        return Shows::Program;
    }
    match group.is_some() && group == info["shell_pid"].as_u64() {
        true => Shows::Prompt,
        false => Shows::Other,
    }
}

/// Types `line`, which starts a `kind`, at the prompt of `pane`, waits for it and names it `name`.
/// `checked` is the program. The shell itself goes to `folder` first, as for claude: a later start
/// from the record is refused where it stands elsewhere.
#[allow(clippy::too_many_arguments)]
pub(super) async fn start(
    mux: &Mux,
    pane: &str,
    kind: &str,
    line: &str,
    name: &str,
    folder: Option<&Path>,
    checked: &Checked,
    wait: &Wait,
) -> Result<()> {
    let look = async || {
        let info = herdr_call(mux, "pane.process_info", json!({ "pane_id": pane })).await?;
        anyhow::Ok(shows(&info, kind))
    };
    if look().await? != Shows::Prompt {
        bail!("{pane} is not at a shell prompt; nothing was typed there");
    }
    if let Some(folder) = folder {
        crate::rotate::folder_reachable(mux, pane, folder, kind).await?;
        crate::rotate::enter_folder(mux, pane, folder, wait.folder).await?;
    }
    checked.first(mux, pane, name).await?;
    pane_input(mux, pane, line)
        .await
        .with_context(|| format!("type `{line}` into {pane}"))?;
    let typed = tokio::time::Instant::now();
    let mut began = false;
    loop {
        tokio::time::sleep(wait.between).await;
        match look().await? {
            Shows::Program => break,
            Shows::Other => began = true,
            Shows::Prompt if began || typed.elapsed() >= wait.begun => {
                bail!("{}", not_started(mux, pane).await)
            }
            Shows::Prompt => {}
        }
        if typed.elapsed() >= wait.up {
            bail!(
                "{kind} does not run in {pane} after {} s; look there",
                wait.up.as_secs()
            );
        }
    }
    // herdr starts it unnamed (#402), and knows it as an agent a moment after it runs.
    loop {
        let named = json!({ "target": pane, "name": name });
        match herdr_call(mux, "agent.rename", named).await {
            Ok(_) => return Ok(()),
            Err(e) if typed.elapsed() >= wait.up => {
                return Err(e.context(format!(
                    "started, but not named: herdr agent rename {pane} {name}"
                )));
            }
            Err(_) => tokio::time::sleep(wait.between).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    const QUICK: Wait = Wait {
        between: Duration::from_millis(1),
        up: Duration::from_millis(500),
        begun: Duration::from_millis(50),
        folder: Duration::from_secs(20),
    };

    fn at(group: u64, argv: &[&str]) -> Value {
        json!({ "process_info": { "shell_pid": 7, "foreground_process_group_id": group,
            "foreground_processes": [{ "pid": group, "argv": argv }] } })
    }

    async fn tried(looks: Vec<Value>) -> (Result<()>, Vec<(String, Value)>) {
        tried_in(looks, None).await
    }

    /// A herdr that shows the first of `looks` until the command is typed, then one after the
    /// other, the last one for good. With a `folder` the pane's shell is a real one.
    async fn tried_in(
        looks: Vec<Value>,
        folder: Option<&Path>,
    ) -> (Result<()>, Vec<(String, Value)>) {
        let mut shell = folder.map(|_| {
            let mut sh = std::process::Command::new("/bin/sh");
            sh.stdin(std::process::Stdio::piped()).spawn().unwrap()
        });
        let pid = shell.as_ref().map(|sh| sh.id());
        let stdin = shell.as_mut().and_then(|sh| sh.stdin.take());
        let stdin = Arc::new(Mutex::new(stdin));
        let keys = stdin.clone();
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("s");
        let listener = UnixListener::bind(&sock).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        let looks = Arc::new(Mutex::new(looks));
        let checked = Checked {
            word: "codex",
            file: d.path().join("found"),
            bin: d.path().join("bin"),
            vars: &[],
        };
        crate::write_script(&checked.file, "#!/bin/sh\n");
        let path = checked.bin.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, looks, path) = (seen.clone(), looks.clone(), path.clone());
                let keys = keys.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let call: Value = serde_json::from_str(&line).unwrap();
                        let method = call["method"].as_str().unwrap().to_string();
                        let result = match method.as_str() {
                            "pane.process_info" => {
                                let started = |(_, p): &(String, Value)| {
                                    p["text"] == "agent-fleet coordinator codex"
                                };
                                let started = seen.lock().unwrap().iter().any(started);
                                let mut looks = looks.lock().unwrap();
                                let mut look = match started && looks.len() > 1 {
                                    true => looks.remove(0),
                                    false => looks[0].clone(),
                                };
                                let info = &mut look["process_info"];
                                if let Some(pid) = pid {
                                    if info["foreground_process_group_id"] == 7 {
                                        info["foreground_process_group_id"] = pid.into();
                                    }
                                    info["shell_pid"] = pid.into();
                                }
                                look
                            }
                            "pane.read" => json!({ "read": { "text": "codex is not started" } }),
                            _ => json!({}),
                        };
                        if let Some(text) = call["params"]["text"].as_str()
                            && text.starts_with("cd ")
                            && let Some(keys) = keys.lock().unwrap().as_mut()
                        {
                            std::io::Write::write_all(keys, format!("{text}\n").as_bytes())
                                .unwrap();
                        }
                        // The pane's shell, which has the link first on its `PATH`.
                        if let Some(text) = call["params"]["text"].as_str()
                            && text.contains("-told")
                        {
                            let mut sh = std::process::Command::new("/bin/sh");
                            sh.args(["-c", text]).env("PATH", &path).output().unwrap();
                        }
                        seen.lock().unwrap().push((method, call["params"].clone()));
                        let answer = json!({ "id": call["id"], "result": result });
                        let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                    }
                });
            }
        });
        let mux = Mux::herdr(sock);
        let line = "agent-fleet coordinator codex";
        let name = "coordinator";
        let done = start(&mux, "w:1", "codex", line, name, folder, &checked, &QUICK).await;
        // At the end of its input the shell ends.
        drop(stdin.lock().unwrap().take());
        if let Some(mut sh) = shell {
            sh.wait().unwrap();
        }
        let calls = calls.lock().unwrap().clone();
        (done, calls)
    }

    #[tokio::test]
    async fn the_panes_own_shell_asks_and_starts_and_the_program_is_named() {
        let fleet = at(8, &["agent-fleet", "coordinator", "codex"]);
        let codex = at(8, &["/usr/bin/codex", "-c", "x=1"]);
        let (done, calls) = tried(vec![at(7, &["zsh"]), at(7, &["zsh"]), fleet, codex]).await;
        done.unwrap();
        let of = |name: &str| -> Vec<&Value> {
            let of = calls.iter().filter(|(m, _)| m == name);
            of.map(|(_, p)| p).collect()
        };
        // The word is proven before the command is typed.
        let typed: Vec<&str> = of("pane.send_input")
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect();
        assert_eq!(typed.len(), 3, "{typed:?}");
        assert!(typed[0].starts_with("export PATH="), "{typed:?}");
        assert!(typed[1].contains("command -v codex"), "{typed:?}");
        assert_eq!(typed[2], "agent-fleet coordinator codex");
        assert_eq!(of("agent.rename")[0]["name"], "coordinator");
    }

    /// `[coordinator] cwd`: the shell stands there before the program is proven and started, and
    /// so does the one a later start from the record finds.
    #[tokio::test]
    async fn the_panes_shell_goes_to_the_folder_first() {
        let d = tempfile::tempdir().unwrap();
        let folder = d.path().canonicalize().unwrap();
        let codex = at(8, &["/usr/bin/codex"]);
        let (done, calls) = tried_in(vec![at(7, &["zsh"]), codex], Some(&folder)).await;
        done.unwrap();
        let typed = calls.iter().filter_map(|(_, p)| p["text"].as_str());
        let typed: Vec<&str> = typed.collect();
        assert_eq!(typed.len(), 4, "{typed:?}");
        assert!(typed[0].starts_with("cd -- "), "{typed:?}");
        assert!(typed[0].contains(folder.to_str().unwrap()), "{typed:?}");
        assert_eq!(typed[3], "agent-fleet coordinator codex");
    }

    #[tokio::test]
    async fn a_folder_out_of_reach_types_nothing() {
        let gone = tempfile::tempdir().unwrap().path().join("gone");
        let (done, calls) = tried_in(vec![at(7, &["zsh"])], Some(&gone)).await;
        let why = done.unwrap_err().to_string();
        assert!(why.contains("is no folder any more"), "{why}");
        assert!(calls.iter().all(|(m, _)| m == "pane.process_info"));
    }

    #[tokio::test]
    async fn a_refused_start_is_told_with_what_the_pane_shows() {
        let fleet = at(8, &["agent-fleet", "coordinator", "codex"]);
        let prompt = || at(7, &["zsh"]);
        for looks in [vec![prompt(), fleet, prompt()], vec![prompt()]] {
            let (done, calls) = tried(looks).await;
            let why = done.unwrap_err().to_string();
            assert!(why.contains("codex is not started"), "{why}");
            assert!(!calls.iter().any(|(m, _)| m == "agent.rename"));
        }
    }

    #[tokio::test]
    async fn nothing_is_typed_where_something_runs() {
        let (done, calls) = tried(vec![at(9, &["vim"])]).await;
        assert!(done.unwrap_err().to_string().contains("not at a shell"));
        assert!(calls.iter().all(|(m, _)| m == "pane.process_info"));
    }
}
