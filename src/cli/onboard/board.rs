//! The board at the end of a `setup` that an agent ran (#2170): it opens signed in in the
//! person's browser, once. That it did is `board-opened` in the data dir. The lines here name no
//! address: the bare one opens a page that asks for a token.

use std::path::{Path, PathBuf};

const OPENED: &str = "I opened the board in your browser, signed in.";
const BEFORE: &str = "The board: setup opened it in your browser before. `agent-fleet ui` opens \
                      it again, signed in.";
const BY_HAND: &str = "The board: run `agent-fleet ui` in your own terminal on this machine. It \
                       opens it signed in, or says how to reach it.";

/// The next line, whatever the one on the board says: the board is where the person talks to it.
const TALK: &str = "Talk to the coordinator there, in the tab Panes.";

/// Where the person talks to the coordinator, when it is `up` and at `home`. One in T3 Code has
/// lines of its own.
pub(super) fn talk(up: bool, home: bool) -> Option<&'static str> {
    (up && home).then_some(TALK)
}

fn record(data_dir: &Path) -> PathBuf {
    data_dir.join("board-opened")
}

/// Keeps that the board was opened. A record that cannot be written costs one more open.
pub(super) fn remember(data_dir: &Path) {
    let _ = std::fs::write(record(data_dir), "");
}

/// For `setup --remove`: the next `setup` opens the board again.
pub(super) fn forget(data_dir: &Path) {
    let _ = std::fs::remove_file(record(data_dir));
}

/// What `setup` says. `open` runs the browser, only when there is a `screen` and it did not run
/// before, and says whether that worked.
pub(super) async fn open_once(
    data_dir: &Path,
    screen: bool,
    open: impl AsyncFnOnce() -> bool,
) -> &'static str {
    if record(data_dir).exists() {
        return BEFORE;
    }
    if screen && open().await {
        remember(data_dir);
        return OPENED;
    }
    BY_HAND
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn it_opens_once_in_each_fleet() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        for fleet in [a.path(), b.path()] {
            assert_eq!(open_once(fleet, true, async || true).await, OPENED);
            assert_eq!(
                open_once(fleet, true, async || panic!("twice")).await,
                BEFORE
            );
        }
        forget(a.path());
        assert_eq!(open_once(a.path(), true, async || true).await, OPENED);
    }

    #[tokio::test]
    async fn without_a_screen_or_a_working_browser_it_gives_the_command_and_tries_again() {
        let dir = tempfile::tempdir().unwrap();
        let none = open_once(dir.path(), false, async || panic!("no screen")).await;
        assert_eq!(none, BY_HAND);
        assert_eq!(open_once(dir.path(), true, async || false).await, BY_HAND);
        assert_eq!(open_once(dir.path(), true, async || true).await, OPENED);
    }

    #[test]
    fn only_a_coordinator_that_is_up_and_in_no_chat_is_talked_to_in_panes() {
        assert_eq!(talk(true, true), Some(TALK));
        for (up, home) in [(true, false), (false, true), (false, false)] {
            assert_eq!(talk(up, home), None, "{up} {home}");
        }
    }

    #[test]
    fn no_line_names_an_address_or_the_token() {
        for line in [OPENED, BEFORE, BY_HAND, TALK] {
            assert!(!line.contains("http") && !line.contains("token"), "{line}");
        }
    }
}
