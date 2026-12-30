//! The bare panes a retire closes with a tree: shells nobody sits in, with no agent. Each is
//! listed with the proof that let it onto the list, and that proof is asked again right before
//! its own close (#2864): the list can be minutes old, and a person who started a program in the
//! pane meanwhile would lose it.

use super::{at_empty_prompt, pane_rows, shell_of, table_or_why};
use crate::mux::Mux;
use anyhow::{Result, bail};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// The names the host remembers for its panes, read when asked: pane → agent name.
pub(crate) type PaneNames<'a> = &'a (dyn Fn() -> HashMap<String, String> + Send + Sync);

/// A bare pane to close: where it was, which shell it held, and why it may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BarePane {
    pub(crate) pane: String,
    pub(crate) workspace: String,
    pub(crate) shell: u32,
    pub(crate) proof: Proof,
}

/// What let a pane onto the list, beyond what every one of them shows: no agent in it, the same
/// shell, idle, standing in the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Proof {
    /// `bare_holders`: nothing stands after its prompt.
    EmptyPrompt,
    /// Nothing typed into it since then.
    Untyped(chrono::DateTime<chrono::Utc>),
    /// The same, and the pane is still tied to an owner of the tree: the window it is in is
    /// open on the tree and named for one or for the tree, or the host remembers an owner's
    /// name for it. The dead owner's proof and the sweep's.
    Owned {
        since: chrono::DateTime<chrono::Utc>,
        checkout: PathBuf,
        owners: Vec<String>,
    },
}

/// The workspace `checkout`'s `tree` is open in, and whether it is named for one of `owners` or
/// for the tree. `None` when the mux lists no such window.
pub(super) async fn open_window(
    mux: &Mux,
    checkout: &Path,
    tree: &Path,
    owners: &[String],
) -> Option<(String, bool)> {
    let real = crate::scan::real(&tree.to_string_lossy());
    let repo = serde_json::json!({ "cwd": checkout });
    let list = crate::mux::herdr_call(mux, "worktree.list", repo)
        .await
        .ok()?;
    let row = list["worktrees"].as_array()?.iter().find(|w| {
        w["path"]
            .as_str()
            .is_some_and(|p| crate::scan::real(p) == real)
    })?;
    let window = row["open_workspace_id"].as_str()?;
    let windows = crate::mux::herdr_call(mux, "workspace.list", serde_json::json!({})).await;
    let label = windows.ok().and_then(|l| {
        l["workspaces"]
            .as_array()?
            .iter()
            .find(|w| w["workspace_id"].as_str() == Some(window))?["label"]
            .as_str()
            .map(str::to_string)
    });
    let owners = owners.iter().map(String::as_str).collect();
    let named = [row["label"].as_str(), label.as_deref()]
        .into_iter()
        .flatten()
        .any(|l| crate::sweep::owner_window(l, &owners, tree));
    Some((window.to_string(), named))
}

/// Asks everything again about `p`, the process table last, so that what is asked last is the
/// freshest. `Err` says what is no longer proved; no answer is that too.
async fn still_bare(
    mux: &Mux,
    p: &BarePane,
    tree: &Path,
    names: Option<PaneNames<'_>>,
) -> std::result::Result<(), String> {
    let rows = pane_rows(mux)
        .await
        .ok_or("the multiplexer did not list its panes")?;
    let row = rows
        .iter()
        .find(|r| r["pane_id"].as_str() == Some(&p.pane))
        .ok_or("the multiplexer no longer lists it")?;
    if !row["agent"].is_null() {
        return Err("an agent is in it".into());
    }
    if row["workspace_id"].as_str().unwrap_or_default() != p.workspace {
        return Err("it is in another window now".into());
    }
    if let Proof::Owned {
        checkout, owners, ..
    } = &p.proof
    {
        let window = open_window(mux, checkout, tree, owners).await;
        let remembered = || {
            names
                .and_then(|n| n().remove(&p.pane))
                .is_some_and(|n| owners.contains(&n))
        };
        if !window.is_some_and(|(w, named)| named && w == p.workspace) && !remembered() {
            return Err("its window is no longer proved to be the tree owner's".into());
        }
    }
    match shell_of(mux, &p.pane).await {
        Some(pid) if pid == p.shell => {}
        Some(_) => return Err("it holds another shell".into()),
        None => return Err("the multiplexer did not say which shell it holds".into()),
    }
    if matches!(p.proof, Proof::EmptyPrompt) && !at_empty_prompt(mux, &p.pane).await {
        return Err("it is not at an empty prompt".into());
    }
    let procs = table_or_why(crate::scan::table_wait().await)?;
    let dir = crate::scan::real(&tree.to_string_lossy());
    let in_tree = procs.0.get(&p.shell).is_some_and(|s| {
        !s.zombie
            && s.cwd
                .as_deref()
                .is_some_and(|c| crate::scan::inside(c, &dir))
    });
    if !in_tree {
        return Err("its shell is no longer proved to stand in the tree".into());
    }
    if !crate::sweep::idle_shell(&procs, p.shell, &BTreeSet::from([p.shell])) {
        return Err("its shell is not idle".into());
    }
    if let Proof::Untyped(since) | Proof::Owned { since, .. } = p.proof
        && !crate::sweep::untyped_since(crate::platform::terminal_input(p.shell), since)
    {
        return Err("something was typed into it".into());
    }
    Ok(())
}

/// Closes the listed panes, each proved again right before its own close; a gap of milliseconds
/// stays between the two. The first that is not proved, or does not close, ends it: what was
/// closed before is said, and the caller removes nothing.
pub(super) async fn close_bare(
    panes: &[BarePane],
    sock: Option<&Mux>,
    wt: &str,
    names: Option<PaneNames<'_>>,
) -> Result<()> {
    let Some(mux) = sock else { return Ok(()) };
    let mut closed = String::new();
    for p in panes {
        let why = match still_bare(mux, p, Path::new(wt), names).await {
            Err(why) => Some(why),
            Ok(()) => {
                let target = serde_json::json!({ "pane_id": p.pane });
                crate::mux::herdr_call(mux, "pane.close", target)
                    .await
                    .err()
                    .map(|e| format!("it did not close: {e:#}"))
            }
        };
        if let Some(why) = why {
            bail!(
                "refusing to retire {wt}: {closed}pane {} stays: {why}; the tree is not removed",
                p.pane
            );
        }
        closed += &format!("pane {} closed; ", p.pane);
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::sync::{Arc, Mutex};

    /// What the mux of a test says of one bare pane.
    pub(crate) struct Held {
        pub(crate) child: std::process::Child,
        pub(crate) workspace: &'static str,
        pub(crate) agent: Option<&'static str>,
        /// It answers nothing about its process.
        pub(crate) silent: bool,
        pub(crate) screen: &'static str,
    }

    impl Drop for Held {
        fn drop(&mut self) {
            // What the test made the shell start ends with it.
            let procs = crate::scan::Procs::read();
            for pid in procs.tree(self.child.id()) {
                if pid != self.child.id() {
                    // SAFETY: a process under a shell this test started.
                    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                }
            }
            drop(self.child.stdin.take());
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    pub(crate) type Panes = Arc<Mutex<std::collections::BTreeMap<&'static str, Held>>>;
    type Calls = Arc<Mutex<Vec<String>>>;

    pub(crate) fn held(dir: &Path) -> Held {
        let child = std::process::Command::new("sh")
            .current_dir(dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        Held {
            child,
            workspace: "w1",
            agent: None,
            silent: false,
            screen: "$ ",
        }
    }

    pub(crate) fn mux(dir: &Path, panes: Panes) -> (Mux, Calls) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let sock = dir.join("bare.sock");
        let l = tokio::net::UnixListener::bind(&sock).unwrap();
        let calls = Calls::default();
        let log = calls.clone();
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let (rd, mut wr) = c.into_split();
                let mut lines = BufReader::new(rd).lines();
                let Ok(Some(line)) = lines.next_line().await else {
                    continue;
                };
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                let m = v["method"].as_str().unwrap().to_string();
                let pane = v["params"]["pane_id"].as_str().unwrap_or_default();
                log.lock()
                    .unwrap()
                    .push(format!("{m} {pane}").trim().to_string());
                let result = {
                    let mut panes = panes.lock().unwrap();
                    // Closing a pane ends its shell.
                    if m == "pane.close" {
                        panes.remove(pane);
                    }
                    let at = panes.get(pane);
                    match m.as_str() {
                        "pane.list" => Some(serde_json::json!({ "panes": panes
                            .iter()
                            .map(|(id, h)| serde_json::json!({
                                "pane_id": id, "workspace_id": h.workspace, "agent": h.agent,
                            }))
                            .collect::<Vec<_>>() })),
                        "pane.process_info" => at.filter(|h| !h.silent).map(|h| {
                            serde_json::json!({ "process_info": { "shell_pid": h.child.id() } })
                        }),
                        "pane.read" => {
                            at.map(|h| serde_json::json!({ "read": { "text": h.screen } }))
                        }
                        _ => Some(serde_json::json!({})),
                    }
                };
                let Some(result) = result else { continue };
                let reply = serde_json::json!({ "id": "fleet", "result": result });
                let _ = wr.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        (Mux::herdr(sock), calls)
    }

    /// Writes `line` to the shell of `h` and waits until `seen` holds of it.
    pub(crate) fn tell(h: &mut Held, line: &str, seen: impl Fn(&crate::scan::Procs, u32) -> bool) {
        writeln!(h.child.stdin.as_mut().unwrap(), "{line}").unwrap();
        // Bounded by time: one read of the process table takes long on some systems.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < end {
            if seen(&crate::scan::Procs::read(), h.child.id()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the shell never did {line}");
    }

    pub(crate) fn start_a_program(h: &mut Held) {
        tell(h, "sleep 30", |p, shell| {
            p.0.values().any(|c| c.ppid == shell)
        });
    }

    pub(crate) fn leave_the_tree(h: &mut Held) {
        // Asked of the one process: the table of `Procs::read` holds no folder on macOS.
        let was = crate::platform::cwd(h.child.id()).expect("the folder of the shell is readable");
        tell(h, "cd /", move |_, shell| {
            crate::platform::cwd(shell).is_some_and(|now| now != was)
        });
    }

    fn listed(pane: &str, h: &Held, proof: Proof) -> BarePane {
        BarePane {
            pane: pane.into(),
            workspace: h.workspace.into(),
            shell: h.child.id(),
            proof,
        }
    }

    type Change = fn(&mut Held);

    /// #2864: what changed in a pane between its listing and its close keeps it, and says why.
    #[tokio::test]
    async fn a_pane_that_is_not_proved_again_stays() {
        let cases: [(&str, Change, &str); 6] = [
            ("a program", start_a_program, "its shell is not idle"),
            (
                "an agent",
                |h| h.agent = Some("claude"),
                "an agent is in it",
            ),
            ("left", leave_the_tree, "stand in the tree"),
            ("silent", |h| h.silent = true, "did not say which shell"),
            ("moved", |h| h.workspace = "w2", "another window"),
            ("typed", |h| h.screen = "$ make", "not at an empty prompt"),
        ];
        for (case, change, why) in cases {
            let d = tempfile::tempdir().unwrap();
            let h = held(d.path());
            let p = listed("p2", &h, Proof::EmptyPrompt);
            let panes = Panes::default();
            panes.lock().unwrap().insert("p2", h);
            let (mux, calls) = mux(d.path(), panes.clone());
            change(panes.lock().unwrap().get_mut("p2").unwrap());
            let wt = d.path().to_str().unwrap();
            let e = close_bare(&[p], Some(&mux), wt, None).await.unwrap_err();
            let e = format!("{e:#}");
            assert!(e.contains(why), "{case}: {e}");
            assert!(e.contains("pane p2 stays"), "{case}: {e}");
            assert!(
                !calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|c| c.starts_with("pane.close")),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn a_refusal_after_one_close_says_which_pane_closed() {
        let d = tempfile::tempdir().unwrap();
        let (one, two) = (held(d.path()), held(d.path()));
        let listed = [
            listed("p2", &one, Proof::EmptyPrompt),
            listed("p3", &two, Proof::EmptyPrompt),
        ];
        let panes = Panes::default();
        panes.lock().unwrap().extend([("p2", one), ("p3", two)]);
        let (mux, calls) = mux(d.path(), panes.clone());
        start_a_program(panes.lock().unwrap().get_mut("p3").unwrap());
        let wt = d.path().to_str().unwrap();
        let e = close_bare(&listed, Some(&mux), wt, None).await.unwrap_err();
        assert_eq!(
            format!("{e:#}"),
            format!(
                "refusing to retire {wt}: pane p2 closed; pane p3 stays: its shell is not idle; \
                 the tree is not removed"
            )
        );
        let closes: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("pane.close"))
            .cloned()
            .collect();
        assert_eq!(closes, ["pane.close p2"]);
    }

    /// The dead owner's and the sweep's proof: the tie to an owner, and nothing typed.
    #[tokio::test]
    async fn an_owned_pane_wants_its_tie_and_no_typing() {
        let d = tempfile::tempdir().unwrap();
        let pty = crate::platform::pty::Pty::open();
        let mut h = held(d.path());
        drop(h.child.stdin.take());
        let _ = h.child.kill();
        let _ = h.child.wait();
        h.child = std::process::Command::new("bash")
            .arg0("-bash")
            .args(["--noprofile", "--norc"])
            .current_dir(d.path())
            .stdin(pty.side())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let since = chrono::Utc::now();
        let p = listed(
            "p2",
            &h,
            Proof::Owned {
                since,
                checkout: d.path().into(),
                owners: vec!["t-1".into()],
            },
        );
        let panes = Panes::default();
        panes.lock().unwrap().insert("p2", h);
        let (mux, calls) = mux(d.path(), panes);
        let wt = d.path().to_str().unwrap();
        let none = || HashMap::new();
        let ours = || HashMap::from([("p2".to_string(), "t-1".to_string())]);
        let hour = std::time::Duration::from_secs(3600);
        let now = std::time::SystemTime::now();
        for (names, read, why) in [
            (&none as PaneNames<'_>, now - hour, Some("the tree owner's")),
            (&ours as PaneNames<'_>, now + hour, Some("was typed into")),
            (&ours as PaneNames<'_>, now - hour, None),
        ] {
            pty.read_at(read);
            let got = close_bare(std::slice::from_ref(&p), Some(&mux), wt, Some(names)).await;
            match why {
                Some(why) => {
                    let e = format!("{:#}", got.unwrap_err());
                    assert!(e.contains(why), "{e}");
                }
                None => got.unwrap(),
            }
        }
        let calls = calls.lock().unwrap();
        assert_eq!(calls.iter().filter(|c| *c == "pane.close p2").count(), 1);
    }
}
