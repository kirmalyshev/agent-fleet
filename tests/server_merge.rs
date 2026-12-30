//! `agent-fleet merge` on OneDev and on GitLab refuses, and pushes nothing (#2141). The server is
//! a stand-in that answers from a bare repository and notes every attempt to push to it. A file
//! in its folder changes what it says of the merge request.

#![cfg(unix)]

#[allow(dead_code)]
mod common;

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use common::{HubSocket, Watch, write_script};

fn sh(dir: &Path, script: &str) -> String {
    let mut c = Command::new("sh");
    c.args(["-c", &format!("set -e; {script}")])
        .current_dir(dir);
    for (k, v) in [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ] {
        c.env(k, v);
    }
    let out = c.output().unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The stand-in: what it was asked, one request line each.
fn server(t: &Path) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let asked: Arc<Mutex<Vec<String>>> = Default::default();
    let (seen, t) = (asked.clone(), t.to_path_buf());
    std::thread::spawn(move || {
        for mut c in listener.incoming().flatten() {
            let mut lines = BufReader::new(c.try_clone().unwrap()).lines();
            let first = lines.next().and_then(Result::ok).unwrap_or_default();
            let headers: Vec<String> = lines
                .map_while(Result::ok)
                .take_while(|l| !l.is_empty())
                .filter(|l| {
                    let l = l.to_ascii_lowercase();
                    l.starts_with("authorization:") || l.starts_with("private-token:")
                })
                .collect();
            seen.lock()
                .unwrap()
                .push(format!("{first} | {}", headers.join(" | ")));
            let at = first.split(' ').nth(1).unwrap_or_default();
            let tip = |branch: &str| {
                sh(
                    &t,
                    &format!("git -C origin.git rev-parse refs/heads/{branch}"),
                )
            };
            let (status, body) = if at.contains("git-receive-pack") {
                ("401 Unauthorized", String::new())
            } else if at.starts_with("/api/v4/") && t.join("echo").exists() {
                // A server that says back what it was sent.
                (
                    "403 Forbidden",
                    format!(r#"{{"message":"bad {}"}}"#, headers.join(" ")),
                )
            } else if at.starts_with("/api/v4/") {
                let tried = seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|a| a.contains("git-receive-pack"));
                ("200 OK", gitlab(&t, at, tried))
            } else if at == "/~api/users/me" {
                ("200 OK", r#"{"id":1,"name":"robot"}"#.into())
            } else if at.starts_with("/~api/pulls?") {
                (
                    "200 OK",
                    r#"[{"id":7,"number":2,"status":"OPEN","sourceProjectId":2,"targetProjectId":2,"sourceBranch":"feat","targetBranch":"base","mergeStrategy":"CREATE_MERGE_COMMIT"}]"#.into(),
                )
            } else if at.starts_with("/~api/builds?") {
                (
                    "200 OK",
                    r#"[{"id":1,"number":1,"jobName":"check","status":"SUCCESSFUL"}]"#.into(),
                )
            } else if let Some(branch) = at.strip_prefix("/~api/repositories/2/branches/") {
                ("200 OK", format!(r#"{{"commitHash":"{}"}}"#, tip(branch)))
            } else if at.ends_with("/comments") {
                ("200 OK", "[]".into())
            } else {
                ("200 OK", "5".into())
            };
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, asked)
}

/// One event to the hub, as a host sends it.
fn post(addr: &str, token: &str, event: &str) {
    use std::io::Read as _;
    let mut c = std::net::TcpStream::connect(addr).unwrap();
    write!(
        c,
        "POST /events HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{event}",
        event.len()
    )
    .unwrap();
    let mut said = String::new();
    c.read_to_string(&mut said).unwrap();
    assert!(
        said.lines().next().unwrap_or_default().contains("200"),
        "{said}"
    );
}

/// The hub's whole log, as it answers it.
fn events(addr: &str, token: &str) -> String {
    use std::io::Read as _;
    let mut c = std::net::TcpStream::connect(addr).unwrap();
    write!(
        c,
        "GET /events HTTP/1.1\r\nhost: {addr}\r\nauthorization: Bearer {token}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut said = String::new();
    c.read_to_string(&mut said).unwrap();
    assert!(
        said.lines().next().unwrap_or_default().contains("200"),
        "{said}"
    );
    said.split_once("\r\n\r\n").unwrap().1.to_string()
}

/// What the stand-in answers as a GitLab does.
/// With a file `lands`, a push that was tried reads as arrived, its answer lost, and the branch
/// as one that got another commit meanwhile.
fn gitlab(t: &Path, at: &str, tried: bool) -> String {
    let tip = |branch: &str| {
        sh(
            t,
            &format!("git -C origin.git rev-parse refs/heads/{branch}"),
        )
    };
    let has = |name: &str| t.join(name).exists();
    if at == "/api/v4/user" {
        r#"{"id":1,"username":"robot"}"#.into()
    } else if at == "/api/v4/projects/team%2Fapp" {
        r#"{"id":2,"default_branch":"base","merge_method":"merge"}"#.into()
    } else if at.ends_with("/merge_ref") {
        r#"{"commit_id":"made"}"#.into()
    } else if at == "/api/v4/projects/team%2Fapp/merge_requests/2" {
        let projects = if has("fork") {
            r#""source_project_id":9,"target_project_id":2,"#
        } else if has("unnamed") {
            ""
        } else {
            r#""source_project_id":2,"target_project_id":2,"#
        };
        let status = if has("draft") {
            "draft_status"
        } else {
            "mergeable"
        };
        let state = if has("merged") { "merged" } else { "opened" };
        format!(
            r#"{{"iid":2,"state":"{state}",{projects}"sha":"{}","source_branch":"feat","target_branch":"base","detailed_merge_status":"{status}"}}"#,
            tip("feat")
        )
    } else if let Some(branch) = at
        .strip_prefix("/api/v4/projects/2/repository/branches/")
        .or_else(|| at.strip_prefix("/api/v4/projects/team%2Fapp/repository/branches/"))
    {
        let at = match (tried && has("lands"), branch) {
            (true, "base") => sh(t, "git -C origin.git rev-parse refs/merge-requests/2/merge"),
            (true, _) => "9".repeat(40),
            (false, _) => tip(branch),
        };
        let can_push = !has("nopush");
        format!(r#"{{"commit":{{"id":"{at}"}},"can_push":{can_push}}}"#)
    } else if at.contains("/statuses?") {
        let status = if has("red") { "failed" } else { "success" };
        format!(r#"[{{"name":"check: [a]","status":"{status}"}}]"#)
    } else if at.contains("/notes") {
        "[]".into()
    } else {
        "{}".into()
    }
}

struct Fleet {
    /// Ends the hub and removes the folder: before `home`.
    _watch: Watch,
    home: tempfile::TempDir,
    addr: String,
    asked: Arc<Mutex<Vec<String>>>,
    head: String,
}

impl Fleet {
    fn at(&self) -> PathBuf {
        self.home.path().to_path_buf()
    }

    fn env(&self) -> Vec<(&'static str, String)> {
        let h = self.at();
        let path = |p: &str| h.join(p).display().to_string();
        vec![
            ("HOME", h.display().to_string()),
            ("XDG_DATA_HOME", path("data")),
            ("XDG_CONFIG_HOME", path("config")),
            ("AGENT_FLEET_CONFIG_DIR", path("cfg")),
            ("AGENT_FLEET_TOKEN_FILE", path("token")),
            ("AGENT_FLEET_HUB", format!("http://{}", self.addr)),
            ("AGENT_FLEET_HOST", "h".into()),
            // A preview that stays wrong is read 5 times: the pauses are what this shortens.
            ("AGENT_FLEET_TEST_TICK_MS", "10".into()),
        ]
    }

    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_agent-fleet"));
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .envs(self.env())
            .current_dir(self.at());
        c
    }

    fn run(&self, who: &str, args: &[&str]) -> (bool, String) {
        let who = format!("agent:h/s/{who}");
        let out = self
            .command()
            .args(["--as", &who])
            .args(args)
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), said)
    }

    /// A hub, a stand-in server, and pull request 2 of `team/app`, approved at its head. Its
    /// gate runs `during`, a shell script, when there is one.
    fn start() -> Self {
        Self::on("onedev")
    }

    /// The same on a server of the `kind`.
    fn on(kind: &str) -> Self {
        let home = tempfile::tempdir().unwrap();
        let t = home.path();
        sh(
            t,
            "git init -q --bare -b base origin.git && git clone -q origin.git app 2>/dev/null",
        );
        std::fs::create_dir_all(t.join("app/.agent-fleet")).unwrap();
        std::fs::write(
            t.join("app/.agent-fleet/fleet.toml"),
            // Its own file is a whole one: `brief` too.
            "brief = \"brief.md\"\n[merge]\ngate = \"gate.sh\"\n",
        )
        .unwrap();
        write_script(
            &t.join("app/gate.sh"),
            &format!(
                "#!/bin/sh\n[ ! -f '{0}' ] || sh '{0}'\n",
                t.join("during").display()
            ),
        );
        sh(
            &t.join("app"),
            "git add -A && git commit -qm base && git push -q origin HEAD:refs/heads/base",
        );
        sh(
            &t.join("app"),
            "git commit -q --allow-empty -m feat && git push -q origin HEAD:refs/heads/feat HEAD:refs/pulls/2/head",
        );
        let head = sh(&t.join("app"), "git rev-parse HEAD");
        let merge_at = match kind {
            "gitlab" => "refs/merge-requests/2",
            _ => "refs/pulls/2",
        };
        sh(
            &t.join("app"),
            &format!("git push -q origin HEAD:{merge_at}/head"),
        );
        let merge = sh(
            &t.join("app"),
            "git commit-tree -p HEAD~1 -p HEAD -m merge 'HEAD^{tree}'",
        );
        sh(
            &t.join("app"),
            &format!("git push -q origin {merge}:{merge_at}/merge && git reset -q --hard HEAD~1"),
        );
        let (url, asked) = server(t);
        std::fs::create_dir_all(t.join("cfg")).unwrap();
        std::fs::write(t.join("onedev-token"), "test").unwrap();
        std::fs::write(
            t.join("cfg/fleet.toml"),
            format!(
                "[repos]\n\"team/app\" = \"{0}/app\"\n[forge.\"team/app\"]\nkind = \"{kind}\"\nurl = \"{url}/team/app\"\ntoken_file = \"{0}/onedev-token\"\nrequired_jobs = [\"check\"]\n",
                t.display()
            ),
        )
        .unwrap();
        let sock = HubSocket::new();
        let addr = sock.addr.clone();
        let watch = Watch::new();
        watch.folder(t);
        let fleet = Self {
            _watch: watch,
            home,
            addr: addr.clone(),
            asked,
            head,
        };
        let db = fleet.at().join("hub.db").display().to_string();
        let mut hub = fleet.command();
        hub.args(["hub", "--listen", &addr, "--db", &db])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = sock.spawn(&mut hub, &fleet._watch);
        fleet._watch.keep(child);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !fleet.at().join("token").exists() {
            assert!(std::time::Instant::now() < until, "the hub did not start");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let token = std::fs::read_to_string(fleet.at().join("token")).unwrap();
        for (n, name) in [(1, "me"), (2, "lead")] {
            let id = format!("agent:h/s/{name}");
            let up = format!(
                r#"{{"id":"01J00000000000000000000{n:03}","v":1,"type":"agent.up","ts":"{}","project":"p","actor":{{"kind":"host","id":"host:h"}},"data":{{"agent":"{id}","host":"h","kind":"claude","state":"working"}}}}"#,
                chrono::Utc::now().to_rfc3339()
            );
            post(&fleet.addr, token.trim(), &up);
        }
        // The verdict is a lead's to give.
        let role = format!(
            r#"{{"id":"01J00000000000000000000003","v":1,"type":"agent.role","ts":"{}","project":"p","actor":{{"kind":"host","id":"host:h"}},"data":{{"agent":"agent:h/s/lead","level":"domain-lead"}}}}"#,
            chrono::Utc::now().to_rfc3339()
        );
        post(&fleet.addr, token.trim(), &role);
        let text = format!("done at {}", fleet.head);
        let (ok, said) = fleet.run("me", &["tell", "lead", "READY", "team/app#pr2", &text]);
        assert!(ok, "{said}");
        let head = fleet.head.clone();
        let (ok, said) = fleet.run("lead", &["verdict", "team/app#pr2", "READY", &head]);
        assert!(ok, "{said}");
        fleet
    }

    fn merge(&self) -> (bool, String) {
        self.run("lead", &["merge", "team/app#pr2", &self.head])
    }

    /// A header in the checkout for the very address the fleet pushes to.
    fn own_header_at_the_push_address(&self) {
        let fleet_toml = std::fs::read_to_string(self.at().join("cfg/fleet.toml")).unwrap();
        let url = fleet_toml
            .lines()
            .find_map(|l| l.strip_prefix("url = "))
            .unwrap()
            .trim_matches('"');
        sh(
            &self.at().join("app"),
            &format!("git config 'http.{url}.extraHeader' 'Authorization: Basic cGVyc29u'"),
        );
    }

    /// Whether git came to the server to push.
    fn pushed(&self) -> bool {
        let asked = self.asked.lock().unwrap();
        asked.iter().any(|a| a.contains("git-receive-pack"))
    }
}

/// The control of the other three: all is well, the push is tried, the server refuses the token,
/// and no credential helper of the checkout is asked for another.
#[test]
fn a_refused_push_is_said_and_no_credential_helper_is_asked() {
    let fleet = Fleet::start();
    let asked = fleet.at().join("asked-helper");
    let helper = format!(
        "git config credential.helper '!f() {{ touch {}; echo username=p; echo password=q; }}; f'",
        asked.display()
    );
    sh(&fleet.at().join("app"), &helper);
    // A header of the person's own for this server, which must not go along.
    fleet.own_header_at_the_push_address();
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("the push was refused"), "{said}");
    assert!(fleet.pushed(), "{said}");
    let signed: Vec<String> = fleet
        .asked
        .lock()
        .unwrap()
        .iter()
        .filter(|a| a.contains("git-receive-pack"))
        .cloned()
        .collect();
    for push in signed {
        assert_eq!(push.matches(" | ").count(), 1, "{push}");
        assert!(push.ends_with("Authorization: Bearer test"), "{push}");
    }
    assert!(!asked.exists(), "a credential helper was asked: {said}");
}

#[test]
fn a_preview_of_other_parents_is_not_pushed() {
    let fleet = Fleet::start();
    let app = fleet.at().join("app");
    let other = sh(
        &app,
        "git commit-tree -p origin/base -m other 'origin/base^{tree}'",
    );
    let wrong = sh(
        &app,
        &format!(
            "git commit-tree -p {other} -p {} -m wrong 'HEAD^{{tree}}'",
            fleet.head
        ),
    );
    sh(
        &app,
        &format!("git push -qf origin {wrong}:refs/pulls/2/merge"),
    );
    let (ok, said) = fleet.merge();
    assert!(
        !ok && said.contains("preview of the merge is not of base"),
        "{said}"
    );
    assert!(!fleet.pushed(), "{said}");

    // One parent: a squash, said as that and not as a moved base.
    sh(
        &app,
        &format!("git push -qf origin {other}:refs/pulls/2/merge"),
    );
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("only with a merge commit"), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

#[test]
fn a_base_that_moves_while_the_gate_runs_is_not_pushed_over() {
    let fleet = Fleet::start();
    let t = fleet.at();
    sh(&t, "git clone -q origin.git mover 2>/dev/null");
    let during = format!(
        "cd '{}/mover' && GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid git commit -q --allow-empty -m moved && git push -q origin HEAD:refs/heads/base\n",
        t.display()
    );
    std::fs::write(t.join("during"), during).unwrap();
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("base moved from"), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

#[test]
fn a_hold_that_arrives_while_the_gate_runs_stops_the_push() {
    let fleet = Fleet::start();
    let env: String = fleet
        .env()
        .iter()
        .map(|(k, v)| format!("export {k}='{v}'\n"))
        .collect();
    let during = format!(
        "{env}'{}' --as agent:h/s/me tell lead HOLD team/app#pr2 wait\n",
        env!("CARGO_BIN_EXE_agent-fleet")
    );
    std::fs::write(fleet.at().join("during"), during).unwrap();
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("an unread HOLD"), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

/// The control of the next one: all is well on GitLab too, and the push is tried.
#[test]
fn a_merge_on_gitlab_that_all_is_well_with_is_pushed() {
    let fleet = Fleet::on("gitlab");
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("the push was refused"), "{said}");
    assert!(fleet.pushed(), "{said}");
}

#[test]
fn what_gitlab_alone_refuses_is_not_pushed() {
    for (flag, words) in [
        ("fork", "comes from a fork"),
        ("unnamed", "comes from a fork, or names no project"),
        ("red", "is failure"),
        ("draft", "cannot be merged: draft_status"),
    ] {
        let fleet = Fleet::on("gitlab");
        std::fs::write(fleet.at().join(flag), "").unwrap();
        let (ok, said) = fleet.merge();
        assert!(!ok && said.contains(words), "{flag}: {said}");
        assert!(!fleet.pushed(), "{flag}: {said}");
    }
    // The base has a commit the branch does not hold.
    let fleet = Fleet::on("gitlab");
    let app = fleet.at().join("app");
    let other = sh(
        &app,
        "git commit-tree -p origin/base -m other 'origin/base^{tree}'",
    );
    sh(&app, &format!("git push -q origin {other}:refs/heads/base"));
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("the branch is behind base"), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

#[test]
fn a_merge_request_that_is_merged_is_said_to_be_so() {
    let fleet = Fleet::on("gitlab");
    std::fs::write(fleet.at().join("merged"), "").unwrap();
    let (ok, said) = fleet.merge();
    assert!(ok && said.contains("was already MERGED (head "), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

/// Nothing more is pushed for it: the merge stands, and the commit that missed it is named.
#[test]
fn a_commit_that_came_after_the_last_look_is_said_not_to_have_landed() {
    let fleet = Fleet::on("gitlab");
    std::fs::write(fleet.at().join("lands"), "").unwrap();
    let (ok, said) = fleet.merge();
    assert!(ok && said.contains("MERGED at "), "{said}");
    assert!(
        said.contains("feat has newer commits (it is at 99999999) which did not land"),
        "{said}"
    );
}

/// GitLab builds the head, so its merge has to hold the head's files.
#[test]
fn a_merge_of_another_tree_is_not_pushed() {
    let fleet = Fleet::on("gitlab");
    let app = fleet.at().join("app");
    // A tree with a file, which the head's has not.
    let wrong = sh(
        &app,
        &format!(
            "blob=$(echo x | git hash-object -w --stdin) && tree=$(printf '100644 blob %s\\tx\\n' $blob | git mktree) && git commit-tree -p origin/base -p {} -m m $tree",
            fleet.head
        ),
    );
    sh(
        &app,
        &format!("git push -qf origin {wrong}:refs/merge-requests/2/merge"),
    );
    let (ok, said) = fleet.merge();
    assert!(!ok && said.contains("is not the head's"), "{said}");
    assert!(!fleet.pushed(), "{said}");
}

/// #2830: with one review there, the command says for whom it waits and until when, and goes on
/// or refuses by what that reviewer then says.
#[test]
fn a_merge_waits_for_the_second_reviewer_and_heeds_it() {
    use std::io::{BufRead, BufReader};
    for changes in [false, true] {
        let fleet = Fleet::start();
        let token = std::fs::read_to_string(fleet.at().join("token")).unwrap();
        let (pr, head) = ("team/app#pr2", fleet.head.as_str());
        for (n, name) in [(4, "rv-1"), (5, "rv-2")] {
            let id = format!("agent:h/s/{name}");
            let up = format!(
                r#"{{"id":"01J00000000000000000000{n:03}","v":1,"type":"agent.up","ts":"{}","project":"p","actor":{{"kind":"host","id":"host:h"}},"data":{{"agent":"{id}","host":"h","kind":"claude","state":"working"}}}}"#,
                chrono::Utc::now().to_rfc3339()
            );
            post(&fleet.addr, token.trim(), &up);
            let (ok, said) = fleet.run("lead", &["reviewer", pr, &id]);
            assert!(ok, "{said}");
        }
        let (ok, said) = fleet.run("rv-2", &["review-posted", pr, head, "0"]);
        assert!(ok, "{said}");
        let mut merge = fleet
            .command()
            .args(["--as", "agent:h/s/lead", "merge", pr, head])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(merge.stderr.take().unwrap()).lines();
        let waits = format!(
            "waits for the review of agent:h/s/rv-1 at {}, until ",
            &head[..8]
        );
        // The end of the output, where the command never waits: the assert below says what it said.
        let mut said: Vec<String> = Vec::new();
        for line in lines.by_ref().map_while(Result::ok) {
            said.push(line);
            if said.last().unwrap().contains(&waits) {
                break;
            }
        }
        assert!(said.last().unwrap().contains(&waits), "{said:?}");
        assert!(!fleet.pushed(), "{said:?}");
        let answer = match changes {
            true => ["verdict", pr, "CHANGES", head],
            false => ["review-posted", pr, head, "0"],
        };
        fleet.run("rv-1", &answer);
        said.extend(lines.map_while(Result::ok));
        merge.wait().unwrap();
        let told = said.iter().filter(|l| l.contains(&waits)).count();
        assert_eq!(told, 1, "said once: {said:?}");
        let end = match changes {
            true => "CHANGES at",
            // The stand-in server takes no push: the merge went on to it.
            false => "the push was refused",
        };
        assert!(said.iter().any(|l| l.contains(end)), "{said:?}");
        assert_eq!(fleet.pushed(), !changes, "{said:?}");
    }
}

/// #2830: the same on the host that `[merge] host` names, by a real one: it says in the log and to
/// the asker, once, for whom it waits and until when. The review ends the wait and it merges; a
/// `CHANGES` ends it and it refuses.
#[test]
fn a_merge_on_another_host_waits_for_the_second_reviewer_and_heeds_it() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    std::thread::scope(|both| {
        for changes in [false, true] {
            both.spawn(move || {
                let fleet = Fleet::on("gitlab");
                let at = |p: &str| fleet.at().join(p);
                std::fs::write(at("lands"), "").unwrap();
                let settings = "brief = \"brief.md\"\n[merge]\ngate = \"gate.sh\"\nhost = \"m\"\n";
                std::fs::write(at("app/.agent-fleet/fleet.toml"), settings).unwrap();
                let machine = std::fs::read_to_string(at("cfg/fleet.toml")).unwrap();
                std::fs::write(at("cfg/fleet.toml"), format!("[merge]\nhost = \"m\"\n{machine}"))
                    .unwrap();
                let token = std::fs::read_to_string(at("token")).unwrap();
                let (pr, head) = ("team/app#pr2", fleet.head.as_str());
                for (n, name) in [(4, "rv-1"), (5, "rv-2")] {
                    let id = format!("agent:h/s/{name}");
                    let up = format!(
                        r#"{{"id":"01J00000000000000000000{n:03}","v":1,"type":"agent.up","ts":"{}","project":"p","actor":{{"kind":"host","id":"host:h"}},"data":{{"agent":"{id}","host":"h","kind":"claude","state":"working"}}}}"#,
                        chrono::Utc::now().to_rfc3339()
                    );
                    post(&fleet.addr, token.trim(), &up);
                    let (ok, said) = fleet.run("lead", &["reviewer", pr, &id]);
                    assert!(ok, "{said}");
                }
                let (ok, said) = fleet.run("rv-2", &["review-posted", pr, head, "0"]);
                assert!(ok, "{said}");

                let log = std::fs::File::create(at("host.log")).unwrap();
                let host = fleet
                    .command()
                    .env("AGENT_FLEET_HOME", at("m"))
                    .args(["host", "--session", "s", "--host-name", "m", "--herdr-socket"])
                    .arg(at("none.sock"))
                    .stdout(Stdio::null())
                    .stderr(log)
                    .spawn()
                    .unwrap();
                fleet._watch.keep(host);
                let host_said = || std::fs::read_to_string(at("host.log")).unwrap();
                let merge = fleet
                    .command()
                    .args(["--as", "agent:h/s/lead", "merge", pr, head])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let waits = format!(
                    "waits for the review of agent:h/s/rv-1 at {}, until ",
                    &head[..8]
                );
                let logged = || events(&fleet.addr, token.trim());
                let end = Instant::now() + Duration::from_secs(40);
                while !logged().contains("\"merge.waiting\"") && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let seen = logged();
                assert!(
                    seen.contains("\"merge.waiting\"") && seen.contains(&waits),
                    "never said: {}",
                    host_said()
                );
                assert!(!fleet.pushed(), "{}", host_said());
                let answer = match changes {
                    true => ["verdict", pr, "CHANGES", head],
                    false => ["review-posted", pr, head, "0"],
                };
                // The asker reads the hub every 2 s: it is to see the wait before its end.
                std::thread::sleep(Duration::from_secs(3));
                fleet.run("rv-1", &answer);
                let out = merge.wait_with_output().unwrap();
                let lines = |b: &[u8]| {
                    let lines = BufReader::new(b).lines().map_while(Result::ok);
                    lines.collect::<Vec<_>>()
                };
                let said = [lines(&out.stderr), lines(&out.stdout)].concat();
                let told = said.iter().filter(|l| l.contains(&waits)).count();
                assert_eq!(told, 1, "the asker reads it once: {said:?}");
                let events = logged();
                let waiting = events.matches("\"merge.waiting\"").count();
                assert_eq!(waiting, 1, "said once: {events}");
                let end = match changes {
                    true => "CHANGES at",
                    false => "MERGED at ",
                };
                assert!(said.iter().any(|l| l.contains(end)), "{said:?}");
                assert_eq!(out.status.success(), !changes, "{said:?}");
                assert_eq!(fleet.pushed(), !changes, "{said:?}");
                assert_eq!(events.contains("\"merge.done\""), !changes, "{events}");
            });
        }
    });
}

/// The rewrites a person has for their own pushes, often to SSH, take nothing of the fleet's.
#[test]
fn a_rewrite_of_the_address_in_the_checkout_does_not_move_the_push() {
    // GitLab's push address ends in `.git`.
    for (kind, suffix, exact) in [
        ("onedev", "", false),
        ("onedev", "", true),
        ("gitlab", ".git", false),
        ("gitlab", ".git", true),
    ] {
        let fleet = Fleet::on(kind);
        let mark = fleet.at().join("ssh-ran");
        let ssh = fleet.at().join("ssh.sh");
        std::fs::write(&ssh, format!("touch {}\nexit 1\n", mark.display())).unwrap();
        let toml = std::fs::read_to_string(fleet.at().join("cfg/fleet.toml")).unwrap();
        let url = toml.lines().find_map(|l| l.strip_prefix("url = ")).unwrap();
        let url = url.trim_matches('"');
        let prefix = match exact {
            true => format!("{url}{suffix}"),
            false => url.trim_end_matches("team/app").to_string(),
        };
        sh(
            &fleet.at().join("app"),
            &format!(
                "git config 'url.git@one.invalid:.insteadOf' '{prefix}' && git config 'url.git@two.invalid:.pushInsteadOf' '{prefix}'"
            ),
        );
        let out = fleet
            .command()
            .args([
                "--as",
                "agent:h/s/lead",
                "merge",
                "team/app#pr2",
                &fleet.head,
            ])
            .env("GIT_SSH_COMMAND", format!("sh {}", ssh.display()))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!mark.exists(), "{said}");
        match exact {
            true => assert!(said.contains("git's settings rewrite"), "{said}"),
            false => assert!(said.contains("the push was refused"), "{said}"),
        }
        assert_eq!(fleet.pushed(), !exact, "{said}");
    }
}

#[test]
fn repo_add_connects_a_gitlab_project_and_says_what_is_still_to_do() {
    let fleet = Fleet::on("gitlab");
    let app = fleet.at().join("app");
    let cfg = fleet.at().join("cfg/fleet.toml");
    let read = || std::fs::read_to_string(&cfg).unwrap();
    let before = read();
    let url = before
        .lines()
        .find_map(|l| l.strip_prefix("url = "))
        .unwrap();
    let url = url.trim_matches('"').to_string();
    let add = |url: &str| {
        let app = app.to_str().unwrap();
        let args = [
            "repo",
            "add",
            "team/new",
            app,
            "--forge",
            "gitlab",
            "--url",
            url,
            "--required-job",
            "check",
        ];
        fleet.run("lead", &args)
    };
    let (ok, said) = add(&url);
    assert!(!ok && said.contains("! no token yet in "), "{said}");
    assert!(
        said.contains("bash -c '") && said.contains("Developer"),
        "{said}"
    );
    let written = read();
    assert!(written.contains("[forge.\"team/new\"]"), "{written}");
    let port = url.split(':').nth(2).unwrap().split('/').next().unwrap();
    let file = fleet
        .at()
        .join(format!("cfg/tokens/127.0.0.1@{port}+team+app"));
    assert!(written.contains(file.to_str().unwrap()), "{written}");

    std::fs::write(&file, "glpat-s3cret").unwrap();
    let alone = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    std::fs::set_permissions(&file, alone).unwrap();
    std::fs::write(fleet.at().join("nopush"), "").unwrap();
    let (ok, said) = add(&url);
    assert!(ok && said.contains("already connected"), "{said}");
    assert!(said.contains("may not push"), "{said}");
    assert!(!said.contains("glpat-s3cret"), "{said}");

    std::fs::write(fleet.at().join("echo"), "").unwrap();
    let (ok, said) = add(&url);
    // A reply that holds what was sent is not quoted at all.
    assert!(
        !ok && said.contains("403") && said.contains("bytes not logged"),
        "{said}"
    );
    assert!(!said.contains("glpat-s3cret"), "{said}");

    // Another address is not written over the entry, and the token's file is left as it is.
    let kept = read();
    let (ok, said) = add("https://git.invalid/team/app");
    assert!(!ok && said.contains("is not written over"), "{said}");
    assert_eq!(read(), kept);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "glpat-s3cret");

    let (ok, said) = fleet.run("lead", &["repo", "rm", "team/new"]);
    assert!(ok && said.contains("is still there"), "{said}");
    assert!(!read().contains("team/new"), "{}", read());
}

/// #2906: `--dry-run`, `--max` and `--only` without `--batch` were dropped, and the pull request
/// merged.
#[test]
fn a_flag_of_a_batch_on_one_pull_request_starts_no_merge() {
    let fleet = Fleet::start();
    let gate_ran = fleet.at().join("gate-ran");
    std::fs::write(
        fleet.at().join("during"),
        format!("touch '{}'\n", gate_ran.display()),
    )
    .unwrap();
    let token = std::fs::read_to_string(fleet.at().join("token")).unwrap();
    let log = || events(&fleet.addr, token.trim());
    let logged = log();
    assert!(logged.contains("review.verdict"), "{logged}");
    let asked = fleet.asked.lock().unwrap().len();
    for (flag, more) in [
        ("--dry-run", vec!["--dry-run"]),
        // Typed, though it is the default.
        ("--max", vec!["--max", "4"]),
        ("--only", vec!["--only", "2"]),
        ("--dry-run", vec!["--only", "2", "--max", "1", "--dry-run"]),
    ] {
        let mut args = vec!["merge", "team/app#pr2", &fleet.head];
        args.extend(more);
        let (ok, said) = fleet.run("lead", &args);
        assert!(!ok, "{args:?}: {said}");
        assert!(
            said.contains(&format!("{flag} goes with --batch only")),
            "{args:?}: {said}"
        );
        assert!(said.contains("--batch"), "{args:?}: {said}");
        assert!(!gate_ran.exists(), "{args:?} ran the gate: {said}");
    }
    assert_eq!(log(), logged, "an event was written");
    let since = fleet.asked.lock().unwrap().split_off(asked);
    assert!(since.is_empty(), "the server was asked: {since:?}");
    // The control: without them the same merge runs the gate and comes to push.
    let (_, said) = fleet.merge();
    assert!(gate_ran.exists() && fleet.pushed(), "{said}");
}
