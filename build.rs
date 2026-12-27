//! Embeds the commit this binary is built from as `AGENT_FLEET_COMMIT`; outside a git checkout
//! it is left unset and the binary reports no commit. `AGENT_FLEET_VERSION_NAME` is the version
//! (`version::named`); `AGENT_FLEET_VERSION` is what `--version` prints: that, then the commit
//! when there is one.

use std::process::Command;

#[path = "src/page_source.rs"]
mod page_source;
#[path = "src/version.rs"]
mod version;

/// Says where the board page is embedded from (#2006): `web/.page` when it is current, else the
/// copy git holds under `src/`. `AGENT_FLEET_PAGE=built`, which the builds that ship set, refuses
/// the copy in git.
fn page() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let web = root.join("web");
    println!("cargo:rerun-if-env-changed=AGENT_FLEET_PAGE");
    // Only what exists: cargo runs this again, and compiles the crate, for a path that is missing.
    for source in std::iter::once(".page").chain(page_source::SOURCES) {
        if web.join(source).exists() {
            println!("cargo:rerun-if-changed=web/{source}");
        }
    }
    let (dir, from) = match page_source::current(&web) {
        Ok(()) => (web.join(".page"), "built"),
        Err(why) => {
            if std::env::var("AGENT_FLEET_PAGE").is_ok_and(|v| v == "built") {
                panic!("AGENT_FLEET_PAGE=built, but {why}: run `bun run build` in web/ first");
            }
            println!(
                "cargo:warning=the board page is the copy in git ({why}); `bun run build` in web/ makes yours"
            );
            (root.join("src"), "spare")
        }
    };
    println!("cargo:rustc-env=AGENT_FLEET_PAGE_DIR={}", dir.display());
    println!("cargo:rustc-env=AGENT_FLEET_PAGE_FROM={from}");
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    page();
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
