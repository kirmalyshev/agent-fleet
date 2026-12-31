//! #2882: the containers of a tree whose removal does not go through the retire hook of the clone
//! it stands in. That hook would have taken away what the clone's `ready` made; the fleet only
//! looks: a running container that has a folder of the tree mounted works in it, and the tree
//! stays. Any other is named in the answer. None is stopped or deleted here.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::sweep::Keep;

/// How long docker may take for all the trees of one pass.
const LIMIT: Duration = Duration::from_secs(30);
/// The folder compose ran in, and the project it made.
const DIR: &str = "com.docker.compose.project.working_dir";
const PROJECT: &str = "com.docker.compose.project";
/// One container a line: its name, its state, its labels and its mounts.
const FORMAT: &str =
    "[{{json .Name}},{{json .State.Status}},{{json .Config.Labels}},{{json .Mounts}}]";

/// What a retire says beside the containers it found: no look finds these.
const UNSEEN: &str = "a database on a shared server, or a volume, may remain";

/// The looks of one pass, which share `LIMIT`: a docker that hangs holds the pass up once, not
/// once a tree.
#[derive(Debug, Default)]
pub struct Looks {
    spent_ms: AtomicU64,
}

impl Looks {
    /// A new pass begins, with the whole limit.
    pub(crate) fn begin(&self) {
        self.spent_ms.store(0, Ordering::Relaxed);
    }

    /// What of `tree` stays behind, for the answer. `Err`: a container works in the tree, or
    /// docker is here and did not say.
    pub(crate) async fn look(&self, tree: &Path) -> Result<String, Keep> {
        let silent = |e: String| {
            Keep::unproven("docker did not answer, so a container may work in it").seen_now(&e)
        };
        let all = self.all().await.map_err(silent)?;
        judge(tree, &all)
    }

    /// Every container of this machine's docker; none where there is no docker, or where it is
    /// another machine's, whose containers mount that machine's folders.
    async fn all(&self) -> Result<Vec<Container>, String> {
        let Some(docker) = program() else {
            return Ok(Vec::new());
        };
        let host = std::env::var("DOCKER_HOST").unwrap_or_default();
        let endpoint = if cfg!(test) || host.is_empty() {
            let of = [
                "context",
                "inspect",
                "--format",
                "{{.Endpoints.docker.Host}}",
            ];
            match self.ask(&docker, &of).await? {
                Some(said) => said,
                None if socket_without_program(&docker) => {
                    return Err("it runs here, and its command is not on the PATH".into());
                }
                None => return Ok(Vec::new()),
            }
        } else {
            host
        };
        if !of_this_machine(&endpoint) {
            return Ok(Vec::new());
        }
        // One removed between the two commands fails the second: both are asked again.
        let mut last = String::new();
        for _ in 0..3 {
            let ids = self.ask(&docker, &["ps", "-aq", "--no-trunc"]).await?;
            let ids = ids.unwrap_or_default();
            if ids.trim().is_empty() {
                return Ok(Vec::new());
            }
            let mut args = vec!["container", "inspect", "--format", FORMAT];
            args.extend(ids.split_whitespace());
            match self.ask(&docker, &args).await {
                Ok(said) => return said.unwrap_or_default().lines().map(parse).collect(),
                Err(e) if e.to_lowercase().contains("no such") => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// `docker` with `args`, in what is left of the pass's limit: what it printed. `None`: it is
    /// not installed.
    async fn ask(&self, docker: &str, args: &[&str]) -> Result<Option<String>, String> {
        let late = || format!("no answer within {} s of this pass", LIMIT.as_secs());
        let spent = Duration::from_millis(self.spent_ms.load(Ordering::Relaxed));
        let left = limit().saturating_sub(spent);
        if left.is_zero() {
            return Err(late());
        }
        let from = Instant::now();
        let out = crate::sweep::docker_within(docker, args, left).await;
        let took = from.elapsed();
        let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
        self.spent_ms.fetch_add(ms, Ordering::Relaxed);
        match out {
            None => Ok(None),
            Some(Err(_)) if took >= left => Err(late()),
            Some(Err(e)) => Err(e),
            Some(Ok(o)) if o.status.success() => {
                Ok(Some(String::from_utf8_lossy(&o.stdout).into_owned()))
            }
            Some(Ok(o)) => {
                let said = String::from_utf8_lossy(&o.stderr);
                let first = said.lines().find(|l| !l.trim().is_empty());
                Err(first.unwrap_or("it failed and said nothing").to_string())
            }
        }
    }
}

fn limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = tests::LIMIT_HERE.get() {
        return limit;
    }
    LIMIT
}

/// The command to ask. A test asks only its own fake, never the machine's docker.
fn program() -> Option<String> {
    #[cfg(test)]
    return tests::DOCKER.with_borrow(Clone::clone);
    #[cfg(not(test))]
    Some("docker".into())
}

/// Whether the docker at `endpoint` may be this machine's: a socket, or an address that leads back
/// here. One behind a tunnel looks the same and is asked too: that keeps a tree, and loses none.
fn of_this_machine(endpoint: &str) -> bool {
    let Some((scheme, rest)) = endpoint.trim().split_once("://") else {
        return true;
    };
    if scheme == "unix" {
        return true;
    }
    let at = rest.split('/').next().unwrap_or_default();
    let at = at.rsplit_once('@').map_or(at, |(_, host)| host);
    let host = match at.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => at.split(':').next().unwrap_or_default(),
    };
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.to_canonical().is_loopback() || ip.is_unspecified(),
        // Docker reads an address without a host as this machine's.
        Err(_) => host.is_empty() || host.eq_ignore_ascii_case("localhost"),
    }
}

/// Docker's own socket with no command to ask it by: a service's PATH may lack the command.
fn socket_without_program(docker: &str) -> bool {
    docker == "docker" && Path::new("/var/run/docker.sock").exists()
}

#[derive(Debug)]
struct Container {
    name: String,
    state: String,
    dir: Option<String>,
    project: Option<String>,
    /// The folders of this machine it has mounted.
    mounts: Vec<String>,
}

fn parse(line: &str) -> Result<Container, String> {
    let read = |e: &str| format!("its answer about a container cannot be read: {e}");
    let v: Value = serde_json::from_str(line).map_err(|e| read(&e.to_string()))?;
    let text = |v: &Value| v.as_str().map(str::to_string);
    let mounts = match &v[3] {
        Value::Null => Vec::new(),
        Value::Array(all) => (all.iter())
            .filter(|m| m["Type"] == "bind")
            .map(|m| text(&m["Source"]).ok_or_else(|| read("a mount without its folder")))
            .collect::<Result<_, _>>()?,
        _ => return Err(read("its mounts")),
    };
    Ok(Container {
        name: text(&v[0])
            .ok_or_else(|| read("no name"))?
            .trim_start_matches('/')
            .to_string(),
        state: text(&v[1]).ok_or_else(|| read("no state"))?,
        dir: text(&v[2][DIR]),
        project: text(&v[2][PROJECT]),
        mounts,
    })
}

fn judge(tree: &Path, all: &[Container]) -> Result<String, Keep> {
    let wt = tree.to_string_lossy();
    let real = crate::scan::real(&wt);
    let of_tree = |p: &String| {
        // Docker Desktop names a folder of the Mac by its place in its own machine.
        let p = p.strip_prefix("/host_mnt").unwrap_or(p);
        crate::scan::inside(p, &wt) || crate::scan::inside(&crate::scan::real(p), &real)
    };
    let (mut works, mut left) = (Vec::new(), Vec::new());
    for c in all {
        let mounted = c.mounts.iter().any(of_tree);
        if mounted && !matches!(c.state.as_str(), "created" | "exited" | "dead") {
            works.push(c.name.as_str());
        } else if mounted || c.dir.as_ref().is_some_and(of_tree) {
            let project = c.project.as_ref();
            let of = project.map_or_else(String::new, |p| format!(" of compose project {p}"));
            left.push(format!("container {}{of} ({})", c.name, c.state));
        }
    }
    if !works.is_empty() {
        let names = works.join(" ");
        return Err(Keep::plain(format!(
            "a container that runs has a folder of {wt} mounted: {}; `docker stop {names}` ends that",
            works.join(", ")
        ))
        .stable("a container that runs has a folder of it mounted"));
    }
    let found = match left.is_empty() {
        true => String::new(),
        false => format!("left as they are: {}; ", left.join(", ")),
    };
    Ok(format!(
        "the retire hook of the repository it stood in did not run, as it reviewed another one: {found}{UNSEEN}"
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    thread_local! {
        /// The docker this test's looks ask; none is a machine without docker.
        pub(crate) static DOCKER: std::cell::RefCell<Option<String>> =
            const { std::cell::RefCell::new(None) };
        pub(crate) static LIMIT_HERE: std::cell::Cell<Option<Duration>> =
            const { std::cell::Cell::new(None) };
    }

    /// A docker for this test's looks, whose containers are `lines`. It notes each call in
    /// `<dir>/docker-calls` and refuses every command that is no question.
    pub(crate) fn fake(dir: &Path, lines: &[String]) {
        std::fs::write(dir.join("containers"), lines.join("\n")).unwrap();
        let d = dir.display();
        install(
            dir,
            &format!(
                "echo \"$1 $2\" >> '{d}/docker-calls'\ncase \"$1 $2\" in\n\
                 'context inspect') echo unix:///var/run/docker.sock ;;\n\
                 'ps -aq') sed 's/.*/id/' '{d}/containers' ;;\n\
                 'container inspect') command cat '{d}/containers' ;;\n\
                 *) echo \"unexpected $*\" >&2; exit 1 ;;\nesac"
            ),
        );
    }

    pub(crate) fn install(dir: &Path, body: &str) {
        let bin = dir.join("docker");
        crate::write_script(&bin, &format!("#!/bin/sh\n{body}\n"));
        DOCKER.set(Some(bin.to_string_lossy().into_owned()));
    }

    /// A container with `mount` mounted and `dir` as compose's folder.
    pub(crate) fn container(name: &str, state: &str, mount: &str, dir: &str) -> String {
        let mut labels = serde_json::Map::new();
        if !dir.is_empty() {
            labels.insert(DIR.into(), dir.into());
            labels.insert(PROJECT.into(), "shop".into());
        }
        let mut mounts = vec![serde_json::json!({"Type": "volume", "Source": "/var/lib/v"})];
        if !mount.is_empty() {
            mounts.push(serde_json::json!({"Type": "bind", "Source": mount}));
        }
        serde_json::json!([format!("/{name}"), state, labels, mounts]).to_string()
    }

    fn calls(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("docker-calls")).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_running_container_with_a_folder_of_the_tree_keeps_it_and_the_reason_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("wt");
        let inner = tree.join("data");
        std::fs::create_dir_all(&inner).unwrap();
        for state in ["running", "paused", "restarting"] {
            fake(
                dir.path(),
                &[container("db-1", state, inner.to_str().unwrap(), "")],
            );
            let why = Looks::default().look(&tree).await.unwrap_err();
            assert!(why.contains("db-1") && why.contains("`docker stop db-1`"));
            assert_eq!(why.class(), crate::sweep::Class::Plain);
        }
    }

    #[tokio::test]
    async fn a_stopped_one_and_one_only_labelled_are_named_and_keep_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("wt");
        std::fs::create_dir(&tree).unwrap();
        let wt = tree.to_str().unwrap();
        let beside = format!("{wt}-2");
        let lines = [
            container("old", "exited", wt, ""),
            container("web", "running", "", wt),
            container("theirs", "running", &beside, &beside),
            container("above", "running", dir.path().to_str().unwrap(), ""),
        ];
        fake(dir.path(), &lines);
        let said = Looks::default().look(&tree).await.unwrap();
        assert!(said.contains("container old (exited)"), "{said}");
        assert!(
            said.contains("container web of compose project shop (running)"),
            "{said}"
        );
        assert!(
            !said.contains("theirs") && !said.contains("above"),
            "{said}"
        );
        assert!(said.ends_with(UNSEEN), "{said}");
        assert!(!calls(dir.path()).contains("unexpected"));
    }

    #[tokio::test]
    async fn without_docker_there_is_nothing_to_look_for() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-docker");
        for docker in [None, Some(missing.to_string_lossy().into_owned())] {
            DOCKER.set(docker);
            let said = Looks::default().look(dir.path()).await.unwrap();
            assert!(
                said.ends_with(UNSEEN) && !said.contains("left as"),
                "{said}"
            );
        }
    }

    #[tokio::test]
    async fn a_docker_that_fails_or_cannot_be_read_keeps_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        install(
            dir.path(),
            "[ \"$1\" = context ] && echo unix:///x && exit 0\necho 'Cannot connect' >&2; exit 1",
        );
        let why = Looks::default().look(dir.path()).await.unwrap_err();
        assert!(why.contains("docker did not answer"), "{why}");
        assert!(why.contains("Cannot connect"), "{why}");
        fake(dir.path(), &["not json".into()]);
        let why = Looks::default().look(dir.path()).await.unwrap_err();
        assert!(why.contains("cannot be read"), "{why}");
    }

    /// Another machine's docker mounts that machine's folders.
    #[tokio::test]
    async fn a_docker_of_another_machine_is_not_asked_for_containers() {
        let dir = tempfile::tempdir().unwrap();
        install(
            dir.path(),
            "[ \"$1\" = context ] && echo ssh://box && exit 0\nexit 1",
        );
        assert!(Looks::default().look(dir.path()).await.is_ok());
    }

    #[tokio::test]
    async fn a_docker_at_a_loopback_address_is_this_machines_and_keeps_the_tree() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().to_str().unwrap();
        for (at, ours) in [
            ("tcp://127.0.0.1:2375", true),
            ("tcp://127.0.1.1:2375", true),
            ("tcp://localhost:2375", true),
            ("tcp://LOCALHOST", true),
            ("tcp://[::1]:2376", true),
            ("tcp://[::ffff:127.0.0.1]:2376", true),
            ("tcp://0.0.0.0:2375", true),
            ("tcp://:2375", true),
            ("ssh://me@localhost", true),
            ("tcp://10.0.0.7:2375", false),
            ("tcp://[fd00::7]:2375", false),
            ("ssh://me@box:22", false),
            ("tcp://localhost.example.org:2375", false),
        ] {
            fake(dir.path(), &[container("db-1", "running", wt, "")]);
            let bin = dir.path().join("docker");
            let body = std::fs::read_to_string(&bin).unwrap();
            crate::write_script(&bin, &body.replace("unix:///var/run/docker.sock", at));
            let got = Looks::default().look(dir.path()).await;
            assert_eq!(got.is_err(), ours, "{at}: {got:?}");
        }
    }

    /// The limit is the pass's: the trees after the first hear at once that docker is silent.
    #[tokio::test]
    async fn a_docker_that_hangs_holds_a_pass_up_once_not_once_a_tree() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        install(
            dir.path(),
            &format!("echo call >> '{d}/docker-calls'\nexec sleep 60"),
        );
        let limit = Duration::from_secs(1);
        LIMIT_HERE.set(Some(limit));
        let looks = Looks::default();
        for _ in 0..5 {
            let why = looks.look(dir.path()).await.unwrap_err();
            assert!(why.contains("docker did not answer"), "{why}");
        }
        assert_eq!(calls(dir.path()).lines().count(), 1, "asked once");
        looks.begin();
        assert!(looks.look(dir.path()).await.is_err());
        assert_eq!(calls(dir.path()).lines().count(), 2, "a new pass asks");
    }
}
