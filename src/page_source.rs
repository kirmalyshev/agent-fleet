//! Which copy of the board page a build embeds (#2006): the one `bun run build` left in
//! `web/.page`, else the one git holds under `src/`. All of its files from one of the two.
//! `build.rs` includes this file, so it uses std alone.

use std::path::Path;
use std::time::SystemTime;

/// The files of the page, as `web/page-copy.ts` copies them. The first is written last: its time
/// says how new the copy is.
pub const FILES: [&str; 9] = [
    "board-next.html",
    "board-csp.txt",
    "board-app/main.js",
    "board-app/tabs.js",
    "board-app/term.js",
    "board-app/rolldown-runtime.js",
    "board-font-figtree.woff2",
    "board-font-mono.woff2",
    "board-font-mono-cyrillic.woff2",
];

/// What of `web/` the page is built from.
pub const SOURCES: [&str; 6] = [
    "src",
    "index.html",
    "unsent.js",
    "vite.config.ts",
    "package.json",
    "bun.lock",
];

fn changed(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

/// The newest change of `path`, a folder's own and of what is in it.
fn newest(path: &Path) -> Option<SystemTime> {
    let inside = std::fs::read_dir(path).into_iter().flatten().flatten();
    inside
        .filter_map(|e| newest(&e.path()))
        .chain(changed(path))
        .max()
}

/// `Err` says why `web/.page` is not to be embedded: a file is missing, or something it was built
/// from is not older than it. A pull or a switch of branch writes anew what it changes.
pub fn current(web: &Path) -> Result<(), String> {
    let copy = web.join(".page");
    if let Some(missing) = FILES.iter().find(|f| !copy.join(f).is_file()) {
        return Err(format!("web/.page lacks {missing}"));
    }
    let built = changed(&copy.join(FILES[0])).ok_or("web/.page has no time")?;
    match SOURCES.iter().find(|s| newest(&web.join(s)) >= Some(built)) {
        Some(source) => Err(format!("web/.page is not newer than web/{source}")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::time::Duration;

    #[test]
    fn the_copy_is_taken_only_when_it_is_whole_and_newer_than_its_sources() {
        let dir = tempfile::tempdir().unwrap();
        let web = dir.path();
        let at = |path: &str, secs: u64| {
            let path = web.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if !path.is_dir() {
                std::fs::write(&path, "x").unwrap();
            }
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
            File::open(&path).unwrap().set_modified(time).unwrap();
        };
        at("src/theme/a.ts", 100);
        at("src/theme", 100);
        at("src", 100);
        assert!(current(web).unwrap_err().contains("lacks board-next.html"));
        for f in FILES {
            at(&format!(".page/{f}"), 200);
        }
        assert_eq!(current(web), Ok(()));
        // Equal is stale.
        for (source, time) in [("src/theme/a.ts", 200), ("package.json", 300)] {
            at(source, time);
            assert!(current(web).is_err(), "{source}");
            at(source, 100);
        }
        // A file taken away shows in its folder's time.
        at("src/theme", 300);
        assert!(current(web).unwrap_err().ends_with("web/src"));
        at("src/theme", 100);
        std::fs::remove_file(web.join(".page/board-app/term.js")).unwrap();
        assert!(current(web).is_err());
    }

    #[test]
    fn git_holds_every_file_of_the_page() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for f in FILES {
            assert!(src.join(f).is_file(), "{f}");
        }
    }
}
