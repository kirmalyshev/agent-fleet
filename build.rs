//! Embeds the commit this binary is built from as `AGENT_FLEET_COMMIT`; outside a git checkout
//! it is left unset and the binary reports no commit. `AGENT_FLEET_VERSION_NAME` is the version
//! (`version::named`); `AGENT_FLEET_VERSION` is what `--version` prints: that, then the commit
//! when there is one.

use std::process::Command;

#[path = "src/version.rs"]
mod version;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    let given = std::env::var("AGENT_FLEET_RELEASE").ok();
    println!("cargo:rerun-if-env-changed=AGENT_FLEET_RELEASE");
    let tags = git(&["tag", "--points-at", "HEAD"]).unwrap_or_default();
    let cargo = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    // A shallow clone or an archive has none to show.
    let before = git(&["tag", "--merged", "HEAD"]).unwrap_or_default();
    let version =
        version::named(given.as_deref(), &tags, &before, &cargo).unwrap_or_else(|e| panic!("{e}"));
    println!("cargo:rustc-env=AGENT_FLEET_VERSION_NAME={version}");
    let Some(sha) = git(&["rev-parse", "HEAD"]) else {
        println!("cargo:rustc-env=AGENT_FLEET_VERSION={version}");
        return;
    };
    println!("cargo:rustc-env=AGENT_FLEET_COMMIT={sha}");
    println!("cargo:rustc-env=AGENT_FLEET_VERSION={version} {sha}");
    // HEAD moves on checkout; logs/HEAD on every commit, pull and reset.
    // Not the tags: all worktrees of a clone share them, and each published build adds one, which
    // would compile the crate again in every tree. A release's number is passed in instead.
    for p in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", p]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}
