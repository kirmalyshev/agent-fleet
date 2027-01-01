//! The file `hub` in the data folder, on a computer whose hub is elsewhere (#3016). A host is given
//! the hub's address on its command line; the commands in its panes are not, and read this file. So
//! the host writes it where it is missing, and `doctor` names one that has grown old.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::client::{Client, DEFAULT_INSTANCE, Paths, Refused, read_token};
use crate::fleet_config::{host_hub, no_login};

/// How long one look at a hub may take.
const LOOK: Duration = Duration::from_secs(10);
/// Between two looks of a host at a hub that does not take the token yet: at first, and at most.
const AGAIN: Duration = Duration::from_secs(5);
const AGAIN_MOST: Duration = Duration::from_secs(5 * 60);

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

/// What a hub makes of the token in the data folder: the one the commands in panes use. The
/// host's own may be another, made for the host alone.
#[derive(Clone, Copy, PartialEq)]
enum Token {
    Taken,
    Refused,
    /// None in the folder, or none that can be read.
    Missing,
    /// Or one that says nothing of the token.
    NoAnswer,
}

async fn folders_token(paths: &Paths, url: &str) -> Token {
    let Ok(token) = read_token(&paths.token()) else {
        return Token::Missing;
    };
    let client = Client::new(url, token, paths.spool());
    match tokio::time::timeout(LOOK, client.schema()).await {
        Ok(Ok(_)) => Token::Taken,
        Ok(Err(e))
            if (e.downcast_ref::<Refused>())
                .is_some_and(|r| matches!(r.status.as_u16(), 401 | 403)) =>
        {
            Token::Refused
        }
        _ => Token::NoAnswer,
    }
}

/// Writes `given`, the address this host was started with, once that hub has answered; `wait` is
/// the sleep between two looks. A file that is there stays as it is: a person may have put another
/// address there, of a tunnel say. The default fleet needs none: its commands have a default
/// address.
pub(crate) async fn keep<F: Future<Output = ()>>(
    paths: &Paths,
    instance: &str,
    given: Option<&str>,
    mut wait: impl FnMut(Duration) -> F,
) {
    let Some(given) = given.filter(|_| instance != DEFAULT_INSTANCE) else {
        return;
    };
    let file = paths.hub_file();
    let (mut again, mut said) = (AGAIN, false);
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
        let token = folders_token(paths, given).await;
        // Looked at again after the answer: a hub that starts here meanwhile writes its own.
        if token == Token::Taken && says(paths).is_none() {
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
        // A hub that does not answer is in this log already.
        let why = match token {
            Token::Refused => Some("the hub refuses the token in"),
            Token::Missing => Some("no token can be read in"),
            Token::Taken | Token::NoAnswer => None,
        };
        if let Some(why) = why.filter(|_| !said) {
            said = true;
            eprintln!(
                "agent-fleet host: {} is not written yet, so commands with no address given do \
                 not find the hub: {why} {}",
                file.display(),
                paths.token().display()
            );
        }
        wait(again).await;
        again = (again * 2).min(AGAIN_MOST);
    }
}

/// What the file says and what the host that runs here uses, where they differ, the host's hub
/// takes this fleet's token and the file's does not: commands with no address given fail. A file
/// whose hub answers, by a tunnel or on this computer's own address, is no fault; and where
/// neither answers the hub is down, which says nothing about the file.
pub(crate) async fn old(paths: &Paths) -> Option<(String, String)> {
    let (there, host) = (says(paths)?, host_hub(&paths.dir)?);
    if same(&there, &host) {
        return None;
    }
    let (file_s, host_s) = tokio::join!(folders_token(paths, &there), folders_token(paths, &host));
    let old = host_s == Token::Taken && file_s != Token::Taken;
    old.then(|| (no_login(&there), host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const NONE: &str = "http://127.0.0.1:1";
    const OTHER: &str = "http://tunnel:7711";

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

    async fn no_wait(_: Duration) {
        panic!("it waits");
    }

    /// The pauses of `keep` over `looks` looks that find nothing to write; then somebody else
    /// writes the file, which ends it.
    async fn pauses(paths: &Paths, url: &str, looks: usize) -> Vec<u64> {
        let mut pauses = Vec::new();
        keep(paths, "web", Some(url), |pause| {
            assert!(!paths.hub_file().exists());
            pauses.push(pause.as_secs());
            if pauses.len() == looks {
                std::fs::write(paths.hub_file(), OTHER).unwrap();
            }
            std::future::ready(())
        })
        .await;
        assert_eq!(paths.hub_url("web").unwrap(), OTHER);
        pauses
    }

    #[tokio::test]
    async fn a_list_of_addresses_is_written_whole_and_for_this_user_alone() {
        let (_dir, paths) = folder("tok");
        let list = format!("{NONE},{}", hub().await);
        keep(&paths, "web", Some(&list), no_wait).await;
        assert_eq!(paths.hub_url("web").unwrap(), list);
        let mode = std::fs::metadata(paths.hub_file()).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
    }

    #[tokio::test]
    async fn an_address_that_is_there_stays() {
        let (_dir, paths) = folder("tok");
        std::fs::write(paths.hub_file(), OTHER).unwrap();
        keep(&paths, "web", Some(&hub().await), no_wait).await;
        assert_eq!(paths.hub_url("web").unwrap(), OTHER);
    }

    #[tokio::test]
    async fn a_hub_that_refuses_the_folders_token_is_not_written_and_asked_ever_less() {
        let (_dir, paths) = folder("another");
        let pauses = pauses(&paths, &hub().await, 9).await;
        assert_eq!(pauses, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
    }

    #[tokio::test]
    async fn a_folder_with_no_token_gets_no_file() {
        let (_dir, paths) = folder("tok");
        std::fs::remove_file(paths.token()).unwrap();
        assert_eq!(pauses(&paths, &hub().await, 2).await, [5, 10]);
    }

    #[tokio::test]
    async fn a_hub_that_comes_up_later_is_written_then() {
        let (_dir, paths) = folder("tok");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let url = format!("http://{at}");
        // Not up until the second look is over: who calls is hung up on. The test keeps the port
        // meanwhile: another could take one it let go of.
        let (tell, mut told) = tokio::sync::oneshot::channel::<()>();
        let mut tell = Some(tell);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut told => break,
                    call = listener.accept() => drop(call.unwrap()),
                }
            }
            hub_on(listener).await;
        });
        let (mut looks, mut file) = (0, Vec::new());
        keep(&paths, "web", Some(&url), |_| {
            looks += 1;
            file.push(paths.hub_file().exists());
            if looks == 2 {
                tell.take().unwrap().send(()).unwrap();
            }
            std::future::ready(())
        })
        .await;
        assert_eq!(file, [false, false]);
        assert_eq!(paths.hub_url("web").unwrap(), url);
    }

    #[tokio::test]
    async fn the_default_fleet_and_a_host_given_no_address_write_nothing() {
        let (_dir, paths) = folder("tok");
        keep(&paths, DEFAULT_INSTANCE, Some(&hub().await), no_wait).await;
        keep(&paths, "web", None, no_wait).await;
        assert!(!paths.hub_file().exists());
    }

    #[test]
    fn addresses_are_the_same_in_any_order_and_without_a_login() {
        assert!(same("http://a:1, http://b:2/", "http://b:2,http://a:1"));
        assert!(same("http://me:pw@a:1", "http://a:1/"));
        assert!(!same("http://a:1", "http://a:1,http://b:2"));
    }
}
