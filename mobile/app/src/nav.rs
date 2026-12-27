//! Where the web view may go. The hub's page is a stranger to the app: it stays on its own
//! forwarder, and the app's page is shown only when the app asks for it.

use url::Url;

/// The path on the forwarder's origin that means "show my hubs": the button the app puts on the
/// board goes there. Nothing is loaded from it.
pub const HUBS_PATH: &str = "/__app/hubs";

#[derive(Debug, PartialEq, Eq)]
pub enum Nav {
    Go,
    /// Do not go there; show the app's list of hubs.
    ShowHubs,
    Refuse,
}

/// Whether `url` is the app's own page.
pub fn is_app_page(url: &Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => url.host_str() == Some("tauri.localhost") && url.port().is_none(),
        _ => false,
    }
}

/// `wants_app_page`: the app itself is on its way to its page. `hub`: the origin of the one
/// forwarder that is open.
pub fn judge(url: &Url, wants_app_page: bool, hub: Option<&str>) -> Nav {
    if is_app_page(url) {
        return if wants_app_page { Nav::Go } else { Nav::Refuse };
    }
    match hub {
        Some(hub) if url.origin().ascii_serialization() == hub => {
            if url.path() == HUBS_PATH {
                Nav::ShowHubs
            } else {
                Nav::Go
            }
        }
        _ => Nav::Refuse,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUB: &str = "http://127.0.0.1:5000";

    fn to(url: &str, wants_app_page: bool) -> Nav {
        judge(&Url::parse(url).unwrap(), wants_app_page, Some(HUB))
    }

    #[test]
    fn the_hubs_page_stays_on_its_forwarder() {
        for url in [
            "http://127.0.0.1:5000/",
            "http://127.0.0.1:5000/__launch?k=0",
            "http://127.0.0.1:5000/#panes",
        ] {
            assert_eq!(to(url, false), Nav::Go, "{url}");
        }
        for url in [
            "http://127.0.0.1:5001/",
            "https://127.0.0.1:5000/",
            "http://localhost:5000/",
            "http://127.0.0.1.example:5000/",
            "http://u@example.com/",
            "https://example.com/",
            "file:///etc/hosts",
            "data:text/html,x",
            "about:blank",
            "intent://x",
            "tauri://localhost/",
            "http://tauri.localhost/",
        ] {
            assert_eq!(to(url, false), Nav::Refuse, "{url}");
        }
        assert_eq!(to("http://127.0.0.1:5000/__app/hubs", false), Nav::ShowHubs);
        assert_eq!(to("http://127.0.0.1:5001/__app/hubs", false), Nav::Refuse);
    }

    #[test]
    fn the_apps_page_is_shown_only_when_the_app_asks() {
        for url in ["tauri://localhost/#hubs", "http://tauri.localhost/"] {
            assert_eq!(to(url, true), Nav::Go, "{url}");
        }
        for url in ["http://tauri.localhost:81/", "tauri://evil/"] {
            assert_eq!(to(url, true), Nav::Refuse, "{url}");
        }
        let none = judge(&Url::parse(HUB).unwrap(), false, None);
        assert_eq!(none, Nav::Refuse);
    }
}
