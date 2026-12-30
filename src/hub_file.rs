//! The file `hub` in the data folder, on a computer whose hub is elsewhere (#3016). A host is given
//! the hub's address on its command line; the commands in its panes are not, and read this file. So
//! the host writes it where it is missing, and `doctor` names one that has grown old.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::client::{Client, DEFAULT_INSTANCE, Paths, read_token};
use crate::fleet_config::{host_hub, no_login};

/// How long one look at a hub may take.
const LOOK: Duration = Duration::from_secs(10);
/// Between two looks of a host at a hub that does not answer yet.
pub(crate) const AGAIN: Duration = Duration::from_secs(5);

/// What the file says, `None` where there is none or it is empty.
fn says(paths: &Paths) -> Option<String> {
    let file = std::fs::read_to_string(paths.hub_file()).ok()?;
    let file = file.trim();
    (!file.is_empty()).then(|| file.to_string())
}

/// Whether two addresses, or lists of them, name the same places in any order.
fn same(a: &str, b: &str) -> bool {
    let set = |list: &str| -> BTreeSet<String> {
        let list = no_login(list);
        let each = list.split(',').map(|u| u.trim().trim_end_matches('/'));
        each.filter(|u| !u.is_empty()).map(String::from).collect()
    };
    set(a) == set(b)
}

/// Whether the hub at `url` takes the token in the data folder: the one the commands in panes
/// use. The host's own may be another, made for the host alone.
async fn takes_the_folders_token(paths: &Paths, url: &str) -> bool {
    let Ok(token) = read_token(&paths.token()) else {
        return false;
    };
    let client = Client::new(url, token, paths.spool());
    matches!(tokio::time::timeout(LOOK, client.schema()).await, Ok(Ok(_)))
}

/// Writes `given`, the address this host was started with, once that hub has answered. A file that
/// is there stays as it is: a person may have put another address there, of a tunnel say. The
/// default fleet needs none: its commands have a default address.
pub(crate) async fn keep(paths: &Paths, instance: &str, given: Option<&str>, again: Duration) {
    let Some(given) = given.filter(|_| instance != DEFAULT_INSTANCE) else {
        return;
    };
    let file = paths.hub_file();
    loop {
        if let Some(there) = says(paths) {
            if !same(&there, given) {
                eprintln!(
                    "agent-fleet host: {} names the hub at {}, this host uses {}: the file is \
                     left as it is, and commands with no address given go by it",
                    file.display(),
                    no_login(&there),
                    no_login(given)
                );
            }
            return;
        }
        // Looked at again after the answer: a hub that starts here meanwhile writes its own.
        if takes_the_folders_token(paths, given).await && says(paths).is_none() {
            // For this user alone, as the token: an address can hold a login.
            let line = format!("{}\n", given.trim());
            match crate::files::write_private(&paths.dir, "hub", line.as_bytes()) {
                Ok(at) => eprintln!(
                    "agent-fleet host: wrote the hub's address to {}, for the commands here",
                    at.display()
                ),
                Err(e) => eprintln!("agent-fleet host: write {}: {e}", file.display()),
            }
            return;
        }
        tokio::time::sleep(again).await;
    }
}

/// What the file says and what the host that runs here uses, where they differ and the hub of the
/// file does not take this fleet's token: commands with no address given fail. One that answers,
/// by a tunnel or on this computer's own address, is no fault.
pub(crate) async fn old(paths: &Paths) -> Option<(String, String)> {
    let (there, host) = (says(paths)?, host_hub(&paths.dir)?);
    let fails = !same(&there, &host) && !takes_the_folders_token(paths, &there).await;
    fails.then(|| (no_login(&there), host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const NONE: &str = "http://127.0.0.1:1";
    const SOON: Duration = Duration::from_millis(20);

    /// A data folder with `token` in it.
    fn folder(token: &str) -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("token"), token).unwrap();
        let paths = Paths {
            dir: dir.path().into(),
        };
        (dir, paths)
    }

    /// A hub that takes the token `tok`, on `listener`.
    async fn hub_on(listener: tokio::net::TcpListener) -> String {
        let url = format!("http://{}", listener.local_addr().unwrap());
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        let app = crate::hub::router(crate::hub::Hub::new(store).unwrap(), "tok".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    async fn hub() -> String {
        hub_on(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()).await
    }

    /// `keep` goes on for as long as the hub does not take the token: still going after some looks.
    async fn goes_on(paths: &Paths, url: &str) -> bool {
        let keep = keep(paths, "web", Some(url), SOON);
        tokio::time::timeout(SOON * 20, keep).await.is_err()
    }

    #[tokio::test]
    async fn a_list_of_addresses_is_written_whole_and_for_this_user_alone() {
        let (_dir, paths) = folder("tok");
        let list = format!("{NONE},{}", hub().await);
        keep(&paths, "web", Some(&list), SOON).await;
        assert_eq!(paths.hub_url(), list);
        let mode = std::fs::metadata(paths.hub_file()).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }

    #[tokio::test]
    async fn an_address_that_is_there_stays() {
        let (_dir, paths) = folder("tok");
        std::fs::write(paths.hub_file(), "http://tunnel:7711\n").unwrap();
        keep(&paths, "web", Some(&hub().await), SOON).await;
        assert_eq!(paths.hub_url(), "http://tunnel:7711");
    }

    #[tokio::test]
    async fn a_hub_that_refuses_the_folders_token_is_not_written() {
        let (_dir, paths) = folder("another");
        assert!(goes_on(&paths, &hub().await).await);
        assert!(!paths.hub_file().exists());
    }

    #[tokio::test]
    async fn a_hub_that_comes_up_later_is_written_then() {
        let (_dir, paths) = folder("tok");
        // Bound and let go of: nothing listens there yet.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(goes_on(&paths, &url).await);
        assert!(!paths.hub_file().exists());
        let at = url.trim_start_matches("http://");
        hub_on(tokio::net::TcpListener::bind(at).await.unwrap()).await;
        keep(&paths, "web", Some(&url), SOON).await;
        assert_eq!(paths.hub_url(), url);
    }

    #[tokio::test]
    async fn the_default_fleet_and_a_host_given_no_address_write_nothing() {
        let (_dir, paths) = folder("tok");
        keep(&paths, DEFAULT_INSTANCE, Some(&hub().await), SOON).await;
        keep(&paths, "web", None, SOON).await;
        assert!(!paths.hub_file().exists());
    }

    #[test]
    fn addresses_are_the_same_in_any_order_and_without_a_login() {
        assert!(same("http://a:1, http://b:2/", "http://b:2,http://a:1"));
        assert!(same("http://me:pw@a:1", "http://a:1/"));
        assert!(!same("http://a:1", "http://a:1,http://b:2"));
    }
}
