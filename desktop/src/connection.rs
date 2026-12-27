//! Where the board is and how the app gets there. No I/O: the rules `main.rs` asks.

use serde::{Deserialize, Serialize};
use url::Url;

/// The hub's own default, offered when the address is left empty.
pub const DEFAULT_ADDRESS: &str = "127.0.0.1:7710";

/// What the app keeps between starts. It holds no token: the board keeps that itself, so
/// `address` is the hub's origin only.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub address: String,
    /// The ssh destination the address is reached through; empty for none.
    pub ssh: String,
}

/// A connection the person asked for.
#[derive(Debug, PartialEq)]
pub struct Wanted {
    /// The page to open: the hub's origin, with the pasted fragment (it may carry the token).
    pub page: Url,
    pub ssh: Option<String>,
}

impl Wanted {
    pub fn host(&self) -> &str {
        // `parse` refuses an address with no host.
        self.page.host_str().unwrap_or_default()
    }

    pub fn port(&self) -> u16 {
        self.page.port_or_known_default().unwrap_or(80)
    }

    pub fn saved(&self) -> Saved {
        Saved {
            address: self.page.origin().ascii_serialization(),
            ssh: self.ssh.clone().unwrap_or_default(),
        }
    }
}

/// Reads the two fields of the connect screen. `address` is what `agent-fleet ui` prints, or
/// `host:port`; `ssh` is what one would give `ssh`, or nothing.
pub fn parse(address: &str, ssh: &str) -> Result<Wanted, String> {
    let address = match address.trim() {
        "" => DEFAULT_ADDRESS,
        a => a,
    };
    let full = if address.contains("://") {
        address.to_string()
    } else {
        format!("http://{address}")
    };
    let mut page = Url::parse(&full).map_err(|e| format!("Not an address: {e}."))?;
    if !matches!(page.scheme(), "http" | "https") {
        return Err("The address must start with http:// or https://.".into());
    }
    if page.host_str().is_none_or(str::is_empty) {
        return Err("The address names no host.".into());
    }
    if !page.username().is_empty() || page.password().is_some() {
        return Err("The address must not hold a user name or a password.".into());
    }
    page.set_path("/");
    page.set_query(None);
    let ssh = ssh.trim();
    if ssh.is_empty() {
        return Ok(Wanted { page, ssh: None });
    }
    // A leading `-` would be read as an option of ssh.
    if ssh.starts_with('-') || ssh.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The ssh destination is one word, such as you@server.".into());
    }
    if !matches!(page.host_str(), Some("127.0.0.1" | "localhost")) {
        return Err("Through ssh, the address is the hub's on that machine: 127.0.0.1.".into());
    }
    Ok(Wanted {
        page,
        ssh: Some(ssh.to_string()),
    })
}

/// The arguments of the tunnel. `cat` on a piped stdin, not `-N`: when the app ends in any way,
/// the pipe closes and ssh ends with it, so no tunnel is left behind.
pub fn ssh_args(destination: &str, port: u16) -> Vec<String> {
    let forward = format!("127.0.0.1:{port}:127.0.0.1:{port}");
    [
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-L",
        &forward,
        "--",
        destination,
        "cat",
    ]
    .map(String::from)
    .to_vec()
}

/// Is this answer to `GET /`, or its start, the hub's board?
pub fn is_board(answer: &str) -> bool {
    let status = answer.lines().next().unwrap_or_default();
    status.starts_with("HTTP/1.")
        && status.split_whitespace().nth(1) == Some("200")
        && answer.contains("<title>agent-fleet board</title>")
}

/// Scheme, host and port alike. Not `Url::origin`: it calls no two `tauri://` addresses alike.
fn same_place(a: &Url, b: &Url) -> bool {
    (a.scheme(), a.host_str(), a.port_or_known_default())
        == (b.scheme(), b.host_str(), b.port_or_known_default())
}

/// May the window itself go to `url`? Only to the app's own page (`home`, the window's first
/// address) and the hub it is connected to: that page types into terminals, and no other page
/// may take its place.
pub fn stays(url: &Url, home: &Url, hub: Option<&Url>) -> bool {
    same_place(url, home) || hub.is_some_and(|h| same_place(url, h))
}

/// The window's connection: nothing, one attempt under way, or open. Every start is a new
/// attempt, and news of an older one changes nothing.
#[derive(Debug)]
pub struct Link<T> {
    attempt: u64,
    state: State<T>,
}

#[derive(Debug)]
enum State<T> {
    Idle,
    /// With the tunnel it has started, so that a newer attempt can end it.
    Connecting(Option<T>),
    /// With what holds it up: the tunnel, when there is one.
    Open(Option<T>),
}

impl<T> Default for Link<T> {
    fn default() -> Self {
        Link {
            attempt: 0,
            state: State::Idle,
        }
    }
}

impl<T> Link<T> {
    /// Any state → connecting. Hands back the replaced tunnel, to be ended.
    pub fn start(&mut self) -> (u64, Option<T>) {
        let old = self.close();
        self.state = State::Connecting(None);
        (self.attempt, old)
    }

    /// Whether `attempt` is the current one and still connecting.
    pub fn is_connecting(&self, attempt: u64) -> bool {
        attempt == self.attempt && matches!(self.state, State::Connecting(_))
    }

    /// Takes the tunnel of a connecting attempt, from the moment it runs; else it comes back.
    pub fn hold(&mut self, attempt: u64, tunnel: T) -> Result<(), T> {
        if !self.is_connecting(attempt) {
            return Err(tunnel);
        }
        self.state = State::Connecting(Some(tunnel));
        Ok(())
    }

    /// Connecting → open, for the current attempt only.
    pub fn opened(&mut self, attempt: u64) -> bool {
        if !self.is_connecting(attempt) {
            return false;
        }
        if let State::Connecting(tunnel) = std::mem::replace(&mut self.state, State::Idle) {
            self.state = State::Open(tunnel);
        }
        true
    }

    /// Connecting → idle, for the current attempt only. Hands back its tunnel, to be ended.
    pub fn failed(&mut self, attempt: u64) -> Option<T> {
        if !self.is_connecting(attempt) {
            return None;
        }
        self.close()
    }

    /// Any state → idle. Hands back the tunnel, to be ended.
    pub fn close(&mut self) -> Option<T> {
        self.attempt += 1;
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Connecting(tunnel) | State::Open(tunnel) => tunnel,
            State::Idle => None,
        }
    }

    /// The tunnel of `attempt`, to look at.
    pub fn tunnel(&mut self, attempt: u64) -> Option<&mut T> {
        match &mut self.state {
            State::Connecting(t) | State::Open(t) if attempt == self.attempt => t.as_mut(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn a_pasted_address_keeps_its_token_for_the_page_and_never_saves_it() {
        let w = parse(" http://127.0.0.1:7710/#token=abc ", "").unwrap();
        assert_eq!(w.page.as_str(), "http://127.0.0.1:7710/#token=abc");
        assert_eq!(w.saved().address, "http://127.0.0.1:7710");
        assert_eq!((w.host(), w.port()), ("127.0.0.1", 7710));
    }

    #[test]
    fn an_empty_or_bare_address_is_filled_in_and_the_path_is_dropped() {
        assert_eq!(
            parse("", "").unwrap().page.as_str(),
            "http://127.0.0.1:7710/"
        );
        let w = parse("hub.example:8000/board?x=1", "").unwrap();
        assert_eq!(w.page.as_str(), "http://hub.example:8000/");
        assert_eq!(parse("https://hub.example", "").unwrap().port(), 443);
    }

    #[test]
    fn what_is_no_hub_address_is_refused() {
        for bad in [
            "file:///etc/passwd",
            "http://",
            "http://u:p@hub.example",
            "a b",
        ] {
            assert!(parse(bad, "").is_err(), "{bad}");
        }
    }

    #[test]
    fn only_a_page_that_is_the_board_is_loaded() {
        let page = include_str!("../../src/board-next.html");
        for status in ["HTTP/1.1 200 OK", "HTTP/1.0 200 OK"] {
            assert!(is_board(&format!("{status}\r\n\r\n{page}")), "{status}");
        }
        for other in [
            "HTTP/1.1 404 Not Found",
            "HTTP/1.1 302 Found 200",
            "SSH-2.0",
        ] {
            assert!(!is_board(&format!("{other}\r\n\r\n{page}")), "{other}");
        }
        assert!(!is_board("HTTP/1.1 200 OK\r\n\r\n<title>router</title>"));
    }

    #[test]
    fn an_ssh_destination_is_one_word_and_never_an_option() {
        for bad in ["-oProxyCommand=x", "you@server -v", "a\nb"] {
            assert!(parse("", bad).is_err(), "{bad}");
        }
        let w = parse("", "ssh://you@server:2222").unwrap();
        assert_eq!(w.ssh.as_deref(), Some("ssh://you@server:2222"));
        assert!(parse("hub.example:7710", "you@server").is_err());
    }

    #[test]
    fn the_tunnel_ends_with_the_app_and_takes_the_destination_after_the_options() {
        let a = ssh_args("you@server", 7710);
        assert_eq!(a[a.len() - 3..], ["--", "you@server", "cat"]);
        assert!(a.contains(&"127.0.0.1:7710:127.0.0.1:7710".to_string()));
        assert!(!a.contains(&"-N".to_string()));
    }

    #[test]
    fn the_window_stays_on_its_first_address_and_the_connected_hub() {
        let hub = url("http://127.0.0.1:7710/");
        for home in ["tauri://localhost", "http://tauri.localhost/"] {
            let home = url(home);
            assert!(stays(&home.join("/index.html").unwrap(), &home, None));
            assert!(stays(
                &url("http://127.0.0.1:7710/#tab=panes"),
                &home,
                Some(&hub)
            ));
            assert!(!stays(&url("http://127.0.0.1:7711/"), &home, Some(&hub)));
            assert!(!stays(
                &url("https://github.com/o/r/pull/1"),
                &home,
                Some(&hub)
            ));
            assert!(!stays(&url("http://127.0.0.1:7710/"), &home, None));
        }
        // On Linux and macOS the name is loopback: another program's port under the app's name.
        let home = url("tauri://localhost");
        for other in ["http://tauri.localhost/", "http://tauri.localhost:8000/"] {
            assert!(!stays(&url(other), &home, Some(&hub)), "{other}");
        }
    }

    #[test]
    fn news_of_an_older_attempt_changes_nothing() {
        let mut link: Link<&str> = Link::default();
        let (first, none) = link.start();
        assert_eq!(none, None);
        let (second, _) = link.start();
        assert_eq!(link.hold(first, "old"), Err("old"));
        assert!(!link.opened(first));
        assert_eq!(link.failed(first), None);
        assert_eq!(link.hold(second, "new"), Ok(()));
        assert!(link.opened(second));
        assert!(!link.opened(second));
        assert_eq!(link.hold(second, "twice"), Err("twice"));
        assert_eq!(link.tunnel(second), Some(&mut "new"));
        let (third, replaced) = link.start();
        assert_eq!(replaced, Some("new"));
        assert_eq!(link.tunnel(second), None);
        assert_eq!(link.close(), None);
        assert!(!link.opened(third));
    }

    /// The port is free for the newer attempt only once the older one's ssh has ended.
    #[test]
    fn a_newer_attempt_gets_the_tunnel_of_the_connecting_one_to_end() {
        let mut link: Link<&str> = Link::default();
        let (first, _) = link.start();
        assert_eq!(link.hold(first, "ssh"), Ok(()));
        assert_eq!(link.tunnel(first), Some(&mut "ssh"));
        let (second, replaced) = link.start();
        assert_eq!(replaced, Some("ssh"));
        assert_eq!(link.hold(second, "other"), Ok(()));
        assert_eq!(link.failed(second), Some("other"));
        assert!(!link.is_connecting(second));
    }
}
