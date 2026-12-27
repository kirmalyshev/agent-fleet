//! The request `agent-fleet hand-over` sends this computer's host (#2473), over a socket in the
//! data folder: who asks, and which session, are read from the connection's process, never from
//! what it says. The proofs and the removal are `sweep::handover`'s.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use super::Host;
use crate::mux::herdr_call;
use crate::sweep::Prober;
use crate::sweep::handover::SOCKET;

/// Where a request is judged.
#[derive(Clone)]
struct Looks {
    /// The folder every agent's scratch folder is under.
    scratch: Option<PathBuf>,
    /// Claude's scratch root.
    root: PathBuf,
    /// The configs whose session records are read; `None`: every one this host knows of.
    configs: Option<Vec<PathBuf>>,
    probe: Prober,
    /// The agent program's process that the asking one runs under.
    session: fn(u32) -> Option<u32>,
}

/// The nearest agent program above `pid`, as `kill` finds the caller's.
fn program_above(pid: u32) -> Option<u32> {
    crate::kill::agent_of(&crate::kill::table().ok()?, pid)
}

impl Host {
    /// Serves hand-overs for as long as the host runs. A socket that cannot be made ends this
    /// feature, not the host.
    pub(crate) async fn handover_loop(self: Arc<Self>) {
        match listen(&self.cfg.data_dir.join(SOCKET)) {
            Ok(listener) => {
                let looks = Looks {
                    scratch: crate::tmpdir::base(),
                    root: crate::transcripts::scratch_root(),
                    configs: None,
                    probe: crate::sweep::real_probe,
                    session: program_above,
                };
                self.serve_handovers(listener, looks).await
            }
            Err(e) => {
                eprintln!("agent-fleet host: no hand-overs: {e:#}");
                std::future::pending().await
            }
        }
    }

    async fn serve_handovers(self: Arc<Self>, listener: UnixListener, looks: Looks) {
        loop {
            let Ok((conn, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            let (host, looks) = (self.clone(), looks.clone());
            tokio::spawn(async move {
                if let Err(e) = host.hand_over(conn, looks).await {
                    eprintln!("agent-fleet host: hand-over: {e:#}");
                }
            });
        }
    }

    async fn hand_over(&self, mut conn: UnixStream, looks: Looks) -> Result<()> {
        let mut folder = String::new();
        let mut limited = (&mut conn).take(8192);
        let read = limited.read_to_string(&mut folder);
        tokio::time::timeout(Duration::from_secs(10), read).await??;
        let answer = match self.remove_for(&conn, looks, &folder).await {
            Ok((agent, bytes)) => {
                eprintln!("agent-fleet host: {agent} handed over {folder} ({bytes} bytes)");
                format!("ok {bytes}")
            }
            Err(why) => format!("no {why:#}"),
        };
        conn.write_all(answer.as_bytes()).await?;
        Ok(())
    }

    async fn remove_for(
        &self,
        conn: &UnixStream,
        looks: Looks,
        folder: &str,
    ) -> Result<(String, u64)> {
        let pid = conn.peer_cred()?.pid().and_then(|p| u32::try_from(p).ok());
        let pid = pid.ok_or_else(|| anyhow!("the system does not say which process asks"))?;
        let (agent, shell) = self.asker(pid).await?;
        let mine = looks
            .scratch
            .as_deref()
            .and_then(|base| crate::tmpdir::dir_in(base, &agent))
            .ok_or_else(|| anyhow!("{agent} has no scratch folder of the fleet's"))?;
        let folder = PathBuf::from(folder);
        if !folder.is_absolute() {
            bail!("name the folder by its whole path");
        }
        let configs = looks.configs.unwrap_or_else(|| self.claude_configs());
        let (root, probe, session) = (looks.root, looks.probe, looks.session);
        // Walks and removes a tree that can be gigabytes: off the runtime's workers.
        let runtime = tokio::runtime::Handle::current();
        let bytes = tokio::task::spawn_blocking(move || {
            // The session that asks: of the agent program above the asking process, in the
            // pane. Its record and transcript name its scratchpads.
            let procs = crate::scan::Procs::read();
            let program = session(pid).filter(|&p| procs.under_any(p, &[shell].into()));
            let pads = program.map_or_else(Vec::new, |p| {
                crate::transcripts::scratchpads_of(&configs, p)
            });
            let scratch = crate::sweep::handover::place(&mine, &root, &pads, &folder)?;
            runtime.block_on(crate::sweep::handover::hand_over(&scratch, &folder, probe))
        })
        .await?
        .map_err(|why| anyhow!(why))?;
        Ok((agent, bytes))
    }

    fn claude_configs(&self) -> Vec<PathBuf> {
        let checkouts = self.cfg.checkouts_now();
        let checkouts = checkouts
            .map(|c| c.into_values().collect())
            .map_err(|e| format!("connected repos: {e:#}"));
        crate::transcripts::config_dirs_here(checkouts, self.cfg.config_dir.as_deref())
            .unwrap_or_default()
    }

    /// The one agent in whose pane `pid` runs, and that pane's shell: under the pane's shell by parentage, which no
    /// process can claim. A job that left its pane is nobody's here.
    async fn asker(&self, pid: u32) -> Result<(String, u32)> {
        let procs = crate::scan::Procs::read();
        let panes: Vec<(String, String)> = self
            .panes
            .read()
            .agents()
            .map(|(pane, life)| (pane.clone(), life.agent.clone()))
            .collect();
        let (mut found, mut unread) = (Vec::new(), 0);
        for (pane, agent) in panes {
            if self.panes.read().running(&pane).is_none() || !self.cfg.mux.has_processes(&pane) {
                continue;
            }
            let target = json!({ "pane_id": pane });
            let Ok(info) = herdr_call(&self.cfg.mux, "pane.process_info", target).await else {
                unread += 1;
                continue;
            };
            let shell = info["process_info"]["shell_pid"].as_u64();
            let Some(shell) = shell.and_then(|s| u32::try_from(s).ok()) else {
                continue;
            };
            if procs.under_any(pid, &[shell].into()) && !found.iter().any(|(a, _)| *a == agent) {
                found.push((agent, shell));
            }
        }
        match &found[..] {
            [one] => Ok(one.clone()),
            [] if unread > 0 => bail!(
                "not proved who asks: the processes of {unread} agent pane(s) could not be read"
            ),
            [] => bail!("not proved who asks: this process runs in no agent's pane on this host"),
            _ => bail!("not proved who asks: this process is under more than one agent's pane"),
        }
    }
}

/// The socket, this user's only. One left by a host that ended is replaced.
fn listen(at: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::remove_file(at) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => bail!("{}: {e}", at.display()),
        _ => {}
    }
    let listener = UnixListener::bind(at).map_err(|e| anyhow!("{}: {e}", at.display()))?;
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::tests::fake_host;
    use std::sync::Arc;

    /// Sends `folder` to the socket as the command does, from this process.
    async fn ask(socket: &Path, folder: &Path) -> String {
        let mut conn = UnixStream::connect(socket).await.unwrap();
        let folder = folder.to_str().unwrap();
        conn.write_all(folder.as_bytes()).await.unwrap();
        conn.shutdown().await.unwrap();
        let mut said = String::new();
        conn.read_to_string(&mut said).await.unwrap();
        said
    }

    #[tokio::test]
    async fn only_the_agent_whose_pane_asks_hands_over_and_only_its_own_scratch() {
        let t = tempfile::tempdir().unwrap();
        let (host, fake, _) = fake_host(t.path(), "idle", "claude", ("> ", true)).await;
        let agent = host.panes.read().agents().next().unwrap().1.agent.clone();
        let scratch = t.path().join("tmp");
        let mine = crate::tmpdir::dir_in(&scratch, &agent).unwrap();
        let theirs = mine.with_file_name("other");
        for at in [mine.join("t"), theirs.join("t")] {
            std::fs::create_dir_all(&at).unwrap();
            let tag = "# This file is a cache directory tag created by cargo.\n";
            std::fs::write(at.join("CACHEDIR.TAG"), tag).unwrap();
            let info = "{\"rustc_fingerprint\":1}";
            std::fs::write(at.join(".rustc_info.json"), info).unwrap();
        }
        let socket = t.path().join(SOCKET);
        let listener = listen(&socket).unwrap();
        // A session of the stand-in: the record of the process above this one, and its
        // transcript, which names one scratchpad.
        let (config, root) = (t.path().join("config"), t.path().join("claude-1"));
        let pad = root.join("s/mine/scratchpad");
        let other = root.join("s/other/scratchpad");
        for at in [pad.join("t"), other.join("t")] {
            std::fs::create_dir_all(&at).unwrap();
            let tag = "# This file is a cache directory tag created by cargo.\n";
            std::fs::write(at.join("CACHEDIR.TAG"), tag).unwrap();
            let info = "{\"rustc_fingerprint\":1}";
            std::fs::write(at.join(".rustc_info.json"), info).unwrap();
        }
        for dir in [
            "",
            "s",
            "s/mine",
            "s/mine/scratchpad",
            "s/mine/scratchpad/t",
        ] {
            use std::os::unix::fs::PermissionsExt;
            let alone = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(root.join(dir), alone).unwrap();
        }
        std::fs::create_dir_all(config.join("sessions")).unwrap();
        std::fs::create_dir_all(config.join("projects/p")).unwrap();
        let record = format!("sessions/{}.json", std::os::unix::process::parent_id());
        std::fs::write(config.join(record), "{\"sessionId\":\"mine\"}").unwrap();
        let line = serde_json::json!({ "scratchpadDirectory": pad }).to_string();
        std::fs::write(config.join("projects/p/mine.jsonl"), line).unwrap();
        let looks = Looks {
            scratch: Some(scratch),
            root: root.clone(),
            configs: Some(vec![config]),
            // Holders only, as the sweep's own host tests probe (#1121).
            probe: crate::sweep::holders_only_probe,
            session: |_| Some(std::os::unix::process::parent_id()),
        };
        tokio::spawn(Arc::clone(&host).serve_handovers(listener, looks));

        // No refusal and no removal writes an event: nothing for a person to see.
        let logged = host.view().unwrap().events.len();
        // A pane whose shell is no parent of this process: nothing says who asks.
        let shell = |pid: u32| {
            fake.shell_pids
                .lock()
                .unwrap()
                .insert("w:1".into(), pid.into());
        };
        shell(u32::MAX);
        let said = ask(&socket, &mine.join("t")).await;
        assert!(said.starts_with("no not proved who asks"), "{said}");
        assert!(mine.join("t").exists());

        *fake.info_fails.lock().unwrap() = true;
        let said = ask(&socket, &mine.join("t")).await;
        assert!(said.contains("1 agent pane(s) could not be read"), "{said}");
        *fake.info_fails.lock().unwrap() = false;

        shell(std::os::unix::process::parent_id());
        let said = ask(&socket, &theirs.join("t")).await;
        assert!(said.contains("not inside your scratch"), "{said}");
        assert!(theirs.join("t").exists());

        let said = ask(&socket, &mine.join("t")).await;
        assert!(said.starts_with("ok "), "{said}");
        assert!(!mine.join("t").exists());

        let said = ask(&socket, &other.join("t")).await;
        assert!(said.contains("below the scratchpad"), "{said}");
        assert!(other.join("t").exists());
        let said = ask(&socket, &pad.join("t")).await;
        assert!(said.starts_with("ok "), "{said}");
        assert!(!pad.join("t").exists() && pad.exists());
        assert_eq!(host.view().unwrap().events.len(), logged);
    }
}
