//! Old untagged Docker images that a build left (#2473), on every host with Docker. Untagged is
//! no proof that an image can be made again (`docker commit` leaves no tag either), so each one
//! that goes is proved on its own; the rest stay and are reported with their size.

use chrono::{DateTime, TimeDelta, Utc};

use super::{Keep, Report, docker_run, docker_size, local_daemon};

/// The age under which an image stays: one that a build of this moment is still making is
/// younger than this.
const YOUNG: TimeDelta = TimeDelta::hours(24);

/// The comment BuildKit writes on an image it builds. `docker commit` does not carry it over.
const BUILT: &str = "buildkit.dockerfile.v0";

/// What `docker image inspect` says of one image, as far as the proof reads it.
#[derive(serde::Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Image {
    comment: Option<String>,
    created: Option<DateTime<Utc>>,
    size: u64,
    repo_tags: Option<Vec<String>>,
    repo_digests: Option<Vec<String>>,
}

impl Image {
    /// A build's output that nothing names: a digest is how a pulled image is named.
    fn built(&self) -> bool {
        let none = |v: &Option<Vec<String>>| v.as_ref().is_none_or(Vec::is_empty);
        self.comment.as_deref() == Some(BUILT) && none(&self.repo_tags) && none(&self.repo_digests)
    }
}

/// Removes this machine's untagged images that a build made over a day ago and that no
/// container, running or stopped, uses.
pub async fn sweep(rep: &mut Report) {
    // A test's sweep never removes a real image.
    if cfg!(test) {
        return;
    }
    let host = std::env::var("DOCKER_HOST").ok();
    sweep_with("docker", host.as_deref(), Utc::now(), rep).await;
}

/// `docker` with `args`: what it printed. `Ok(None)`: no docker, or no daemon that runs.
async fn said(docker: &str, args: &[&str]) -> Result<Option<String>, String> {
    let out = match docker_run(docker, args).await {
        None => return Ok(None),
        Some(out) => out?,
    };
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned()));
    }
    let err = String::from_utf8_lossy(&out.stderr);
    if err.contains("Cannot connect to the Docker daemon") {
        return Ok(None);
    }
    let verb = args[..args.len().min(2)].join(" ");
    Err(format!(
        "{verb} failed: {}",
        err.lines().next().unwrap_or("")
    ))
}

/// The untagged images, and those that some container was made from.
async fn listed(docker: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let lines = |s: Option<String>| -> Vec<String> {
        s.unwrap_or_default()
            .split_whitespace()
            .map(str::to_string)
            .collect()
    };
    let ls = [
        "image",
        "ls",
        "-q",
        "--no-trunc",
        "--filter",
        "dangling=true",
    ];
    let images = lines(said(docker, &ls).await?);
    if images.is_empty() {
        return Ok((images, Vec::new()));
    }
    let containers = lines(said(docker, &["ps", "-aq", "--no-trunc"]).await?);
    let mut used = Vec::new();
    if !containers.is_empty() {
        let mut args = vec!["container", "inspect", "--format", "{{.Image}}"];
        args.extend(containers.iter().map(String::as_str));
        used = lines(said(docker, &args).await?);
    }
    Ok((images, used))
}

/// What the images of this machine take, as `docker system df` says it.
async fn taken(docker: &str) -> Option<u64> {
    let args = ["system", "df", "--format", "{{.Type}}\t{{.Size}}"];
    let out = said(docker, &args).await.ok()??;
    let size = out.lines().find_map(|l| l.strip_prefix("Images\t"))?;
    docker_size(size)
}

/// `sweep` with the `docker` to run, its `DOCKER_HOST` and the time.
async fn sweep_with(docker: &str, docker_host: Option<&str>, now: DateTime<Utc>, rep: &mut Report) {
    if !local_daemon(docker, docker_host).await {
        return;
    }
    let (images, used) = match listed(docker).await {
        Ok(l) => l,
        // Which images a container uses is not known: none goes.
        Err(why) => return rep.keep("docker images", 0, Keep::output(why)),
    };
    let name = |id: &str| {
        let hex = id.trim_start_matches("sha256:");
        format!("docker image {}", hex.get(..12).unwrap_or(hex))
    };
    let mut go = Vec::new();
    for id in images.iter().filter(|i| !used.contains(i)) {
        // One that cannot be read, or is gone by now, stays.
        let Ok(Some(json)) = said(docker, &["image", "inspect", id]).await else {
            continue;
        };
        let Some(image) = serde_json::from_str::<Vec<Image>>(&json)
            .ok()
            .and_then(|v| v.into_iter().next())
        else {
            continue;
        };
        if image.created.is_none_or(|c| now - c < YOUNG) {
            continue;
        }
        if image.built() {
            go.push(id);
        } else {
            let why = "untagged, not proved a build's output";
            rep.keep(name(id), image.size, Keep::plain(why));
        }
    }
    if go.is_empty() {
        return;
    }
    let before = taken(docker).await;
    let mut removed = 0;
    for id in go {
        // `--no-prune`: an untagged parent goes only by its own proof. No `-f`: docker refuses
        // one that a container came to use since.
        match said(docker, &["image", "rm", "--no-prune", id]).await {
            Ok(Some(_)) => removed += 1,
            Ok(None) => return,
            Err(why) => rep.keep(name(id), 0, Keep::output(why)),
        }
    }
    if removed == 0 {
        return;
    }
    // Images share layers, so their own sizes would add up to more than was freed.
    let freed = match (before, taken(docker).await) {
        (Some(b), Some(a)) => b.saturating_sub(a),
        _ => 0,
    };
    rep.freed += freed;
    rep.cleared.add(None, crate::cleared::BUILD_OUTPUT, freed);
    rep.removed.push(format!(
        "{removed} untagged docker images a build left ({:.1} GB)",
        freed as f64 / 1e9
    ));
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    /// A fake `docker` with the untagged images `a` to `f`, `b` used by a container. Each
    /// removal is logged to `<root>/calls`; `ps` fails when `<root>/no-ps` is there.
    fn fake(root: &Path) -> String {
        std::fs::create_dir_all(root).unwrap();
        let old = "2026-01-01T00:00:00Z";
        let image = |name: &str, comment: &str, created: &str, digests: &str| {
            let json = format!(
                "[{{{comment}\"Created\":\"{created}\",\"Size\":200000000,\
                 \"RepoTags\":[],\"RepoDigests\":{digests}}}]"
            );
            std::fs::write(root.join(name), json).unwrap();
        };
        let built = format!("\"Comment\":\"{BUILT}\",");
        image("a", &built, old, "[]");
        image("b", &built, old, "[]");
        // Built an hour before `now`.
        image("c", &built, "2026-02-01T11:00:00Z", "[]");
        // A commit: docker names no comment at all.
        image("d", "", old, "[]");
        image("e", &built, old, "[\"x@sha256:00\"]");
        image("f", "\"Comment\":\"a person's note\",", old, "[]");
        let bin = root.join("docker");
        let r = root.display();
        crate::write_script(
            &bin,
            &format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n\
                 'context inspect') echo unix:///var/run/docker.sock ;;\n\
                 'image ls') printf 'a\\nb\\nc\\nd\\ne\\nf\\n' ;;\n\
                 'ps -aq') [ -e '{r}/no-ps' ] && {{ echo boom >&2; exit 1; }}; echo box ;;\n\
                 'container inspect') echo b ;;\n\
                 'image inspect') command cat '{r}'/\"$3\" ;;\n\
                 'system df') if [ -e '{r}/calls' ]; then s=1GB; else s=1.5GB; fi\n\
                 printf 'Images\\t%s\\nContainers\\t9GB\\n' $s ;;\n\
                 'image rm') echo \"$@\" >> '{r}/calls' ;;\n\
                 *) echo \"unexpected $*\" >&2; exit 1 ;;\nesac\n"
            ),
        );
        bin.to_string_lossy().into_owned()
    }

    fn now() -> DateTime<Utc> {
        "2026-02-01T12:00:00Z".parse().unwrap()
    }

    #[tokio::test]
    async fn only_an_old_unused_build_output_goes_and_never_with_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut rep = Report::default();
        sweep_with(&fake(dir.path()), None, now(), &mut rep).await;
        assert_eq!(
            std::fs::read_to_string(dir.path().join("calls")).unwrap(),
            "image rm --no-prune a\n"
        );
        assert_eq!(rep.freed, 500_000_000, "{rep:?}");
        let kept: Vec<_> = rep.kept.iter().map(|k| (k.0.as_str(), k.1)).collect();
        assert_eq!(
            kept,
            [
                ("docker image d", 200_000_000),
                ("docker image e", 200_000_000),
                ("docker image f", 200_000_000),
            ]
        );
    }

    #[tokio::test]
    async fn nothing_goes_while_the_containers_cannot_be_read_or_the_daemon_is_remote() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        let mut rep = Report::default();
        sweep_with(&bin, Some("tcp://build-box:2375"), now(), &mut rep).await;
        assert!(rep.empty(), "{rep:?}");
        std::fs::write(dir.path().join("no-ps"), "").unwrap();
        sweep_with(&bin, None, now(), &mut rep).await;
        assert!(!dir.path().join("calls").exists());
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        assert!(rep.kept[0].2.to_string().contains("boom"), "{rep:?}");
    }
}
