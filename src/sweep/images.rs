//! Old untagged Docker images that a build left (#2473), on every host with Docker. Untagged is
//! no proof that an image can be made again (`docker commit` leaves no tag either), so each one
//! that goes is proved on its own; the rest stay and are reported with their size.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};

use super::{Keep, Report, docker_run, docker_size, local_daemon};

/// How long an image must have been seen untagged, and have been made, before it goes.
const YOUNG: TimeDelta = TimeDelta::hours(24);

/// How often the line about images the key would remove is added to a report.
const SAID_EVERY: TimeDelta = TimeDelta::hours(24);

/// Since when each untagged image was seen, in the host's data dir. An image's own `Created`
/// does not say when it came to be: a build wholly from the cache makes a new image with the
/// old one's.
const SEEN: &str = "docker-untagged.json";

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Seen {
    /// When the last look was.
    looked: DateTime<Utc>,
    since: BTreeMap<String, DateTime<Utc>>,
    /// When the line about images the key would remove was last added.
    #[serde(default)]
    said: Option<DateTime<Utc>>,
}

/// Notes that `listed` are untagged at `now`, and answers since when each was; an image not
/// listed leaves the record. `Err`: what the record says cannot be relied on, so none goes; the
/// next look starts from `now`.
fn note(dir: &Path, listed: &[String], now: DateTime<Utc>) -> Result<Seen, String> {
    let at = dir.join(SEEN);
    let had = match std::fs::read(&at) {
        Ok(b) => serde_json::from_slice::<Seen>(&b).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Seen::default()),
        Err(e) => Err(e.to_string()),
    };
    let had = had.and_then(|s| {
        let back = s.looked > now || s.since.values().any(|&t| t > now);
        (!back).then_some(s).ok_or("the clock went back".into())
    });
    let since = |id: &String| {
        let first = had.as_ref().ok().and_then(|s| s.since.get(id));
        (id.clone(), first.copied().unwrap_or(now))
    };
    let seen = Seen {
        looked: now,
        since: listed.iter().map(since).collect(),
        said: had.as_ref().ok().and_then(|s| s.said),
    };
    write(dir, &seen)?;
    had.map_err(|e| format!("{SEEN}: {e}"))?;
    Ok(seen)
}

fn write(dir: &Path, seen: &Seen) -> Result<(), String> {
    serde_json::to_vec(seen)
        .map_err(std::io::Error::from)
        .and_then(|b| std::fs::write(dir.join(SEEN), b))
        .map_err(|e| format!("{SEEN}: {e}"))
}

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

/// Removes this machine's untagged images that a build made, that no container, running or
/// stopped, uses, and that have been seen untagged for a day (`dir` holds since when). Without
/// `remove` (`[sweep] docker_untagged`) none goes: once a day a line says what would.
pub async fn sweep(dir: &Path, remove: bool, rep: &mut Report) {
    // A test's sweep never removes a real image.
    if cfg!(test) {
        return;
    }
    let host = std::env::var("DOCKER_HOST").ok();
    sweep_with("docker", host.as_deref(), Utc::now(), dir, remove, rep).await;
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
async fn sweep_with(
    docker: &str,
    docker_host: Option<&str>,
    now: DateTime<Utc>,
    dir: &Path,
    remove: bool,
    rep: &mut Report,
) {
    if !local_daemon(docker, docker_host).await {
        return;
    }
    // Without the key nobody asked for any of this: what cannot be read or written is no news,
    // as on a machine where this user may not talk to Docker. Nothing goes either way.
    let failed = |why: String, rep: &mut Report| {
        if remove {
            rep.keep("docker images", 0, Keep::output(why));
        }
    };
    let (images, used) = match listed(docker).await {
        Ok(l) => l,
        // Which images a container uses is not known: none goes.
        Err(why) => return failed(why, rep),
    };
    let mut seen = match note(dir, &images, now) {
        Ok(s) => s,
        Err(why) => return failed(why, rep),
    };
    let name = |id: &str| {
        let hex = id.trim_start_matches("sha256:");
        format!("docker image {}", hex.get(..12).unwrap_or(hex))
    };
    let mut go = Vec::new();
    let mut size = 0;
    let waited = |id: &&String| seen.since.get(*id).is_some_and(|&t| now - t >= YOUNG);
    for id in images.iter().filter(|i| !used.contains(i)).filter(waited) {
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
            size += image.size;
        } else if remove {
            let why = "untagged, not proved a build's output";
            rep.keep(name(id), image.size, Keep::plain(why));
        }
    }
    if go.is_empty() {
        return;
    }
    if !remove {
        // The one line, at most once a day.
        if seen.said.is_none_or(|t| now - t >= SAID_EVERY) {
            seen.said = Some(now);
            // Not written down, not said: it would be said again at the next sweep.
            if write(dir, &seen).is_err() {
                return;
            }
            let why = format!(
                "{} untagged images a build left would go, up to {:.1} GB (they share layers); \
                 [sweep] docker_untagged = true in the machine's fleet.toml lets them",
                go.len(),
                size as f64 / 1e9
            );
            rep.keep("docker images", size, Keep::plain(why));
        }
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
        std::fs::write(root.join("listed"), "a\nb\nc\nd\ne\nf\n").unwrap();
        let bin = root.join("docker");
        let r = root.display();
        crate::write_script(
            &bin,
            &format!(
                "#!/bin/sh\ncase \"$1 $2\" in\n\
                 'context inspect') echo unix:///var/run/docker.sock ;;\n\
                 'image ls') command cat '{r}/listed' ;;\n\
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

    /// All of the fake's images, seen untagged a week before `now`.
    fn seen_long_ago(dir: &Path) {
        let all = ["a", "b", "c", "d", "e", "f"].map(str::to_string);
        note(dir, &all, now() - TimeDelta::days(7)).unwrap();
    }

    fn calls(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("calls")).unwrap_or_default()
    }

    #[tokio::test]
    async fn only_an_old_unused_build_output_goes_and_never_with_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut rep = Report::default();
        let bin = fake(dir.path());
        seen_long_ago(dir.path());
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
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
        sweep_with(
            &bin,
            Some("tcp://build-box:2375"),
            now(),
            dir.path(),
            true,
            &mut rep,
        )
        .await;
        assert!(rep.empty(), "{rep:?}");
        std::fs::write(dir.path().join("no-ps"), "").unwrap();
        seen_long_ago(dir.path());
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
        assert!(!dir.path().join("calls").exists());
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
        assert!(rep.kept[0].2.to_string().contains("boom"), "{rep:?}");
    }

    /// An image's own age says nothing: a build from the cache makes a new one with an old one.
    #[tokio::test]
    async fn an_image_goes_a_day_after_it_was_first_seen_untagged() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        let mut rep = Report::default();
        let sweep = async |at: DateTime<Utc>, rep: &mut Report| {
            sweep_with(&bin, None, at, dir.path(), true, rep).await
        };
        sweep(now(), &mut rep).await;
        sweep(now() + TimeDelta::hours(23), &mut rep).await;
        assert_eq!(calls(dir.path()), "", "{rep:?}");
        sweep(now() + TimeDelta::hours(24), &mut rep).await;
        // `c`, made an hour before the first look, is a day old by then too.
        assert_eq!(
            calls(dir.path()),
            "image rm --no-prune a\nimage rm --no-prune c\n"
        );
    }

    #[tokio::test]
    async fn one_that_was_gone_in_between_starts_anew() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        let listed = dir.path().join("listed");
        let mut rep = Report::default();
        let sweep = async |hours, rep: &mut Report| {
            let at = now() + TimeDelta::hours(hours);
            sweep_with(&bin, None, at, dir.path(), true, rep).await
        };
        sweep(0, &mut rep).await;
        std::fs::write(&listed, "").unwrap();
        sweep(3, &mut rep).await;
        std::fs::write(&listed, "a\n").unwrap();
        sweep(25, &mut rep).await;
        assert_eq!(calls(dir.path()), "", "{rep:?}");
        sweep(49, &mut rep).await;
        assert_eq!(calls(dir.path()), "image rm --no-prune a\n");
    }

    #[tokio::test]
    async fn without_a_record_to_rely_on_nothing_goes() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        let record = dir.path().join(SEEN);
        let mut rep = Report::default();
        // Damaged; then written by a clock ahead of this one.
        std::fs::write(&record, "{").unwrap();
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
        std::fs::remove_file(&record).unwrap();
        seen_long_ago(dir.path());
        let all = ["a".to_string()];
        note(dir.path(), &all, now() + TimeDelta::hours(1)).unwrap();
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
        // Cannot be written.
        std::fs::remove_file(&record).unwrap();
        std::fs::create_dir(&record).unwrap();
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
        assert_eq!(calls(dir.path()), "");
        assert_eq!(rep.kept.len(), 3, "{rep:?}");
    }

    #[tokio::test]
    async fn without_the_key_nothing_goes_and_one_line_a_day_says_what_would() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        let sweep = async |hours, on| {
            let mut rep = Report::default();
            let at = now() + TimeDelta::hours(hours);
            sweep_with(&bin, None, at, dir.path(), on, &mut rep).await;
            rep.kept
        };
        // The day of each is counted without the key too.
        assert!(sweep(0, false).await.is_empty());
        let line = sweep(24, false).await;
        assert_eq!(line.len(), 1, "{line:?}");
        // `a` and `c`: the two that are proved and no container uses.
        assert_eq!(
            (line[0].0.as_str(), line[0].1),
            ("docker images", 400_000_000)
        );
        let said = line[0].2.to_string();
        assert!(
            said.starts_with("2 untagged") && said.contains("up to 0.4 GB"),
            "{line:?}"
        );
        assert!(
            line[0].2.to_string().contains("docker_untagged"),
            "{line:?}"
        );
        assert!(sweep(27, false).await.is_empty(), "not at each sweep");
        assert_eq!(sweep(48, false).await.len(), 1);
        assert_eq!(calls(dir.path()), "");
        // Switched on, what already waited goes at once.
        sweep(49, true).await;
        assert_eq!(
            calls(dir.path()),
            "image rm --no-prune a\nimage rm --no-prune c\n"
        );
    }

    /// A machine where this user may not talk to Docker, with the key off.
    #[tokio::test]
    async fn without_the_key_a_failure_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake(dir.path());
        std::fs::remove_file(dir.path().join("listed")).unwrap();
        let mut rep = Report::default();
        sweep_with(&bin, None, now(), dir.path(), false, &mut rep).await;
        assert!(rep.empty(), "{rep:?}");
        // With the key on, the same is said.
        sweep_with(&bin, None, now(), dir.path(), true, &mut rep).await;
        assert_eq!(rep.kept.len(), 1, "{rep:?}");
    }
}
