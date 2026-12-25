//! The pairing link `agent-fleet pair` prints and its QR code holds:
//! `agentfleet://pair?v=1&a=<host:port>&k=<64 hex>&c=<32 hex>`, and `&name=` if the hub has one.
//!
//! A link comes from a camera or a clipboard, so anything else in it is refused.

use std::fmt;
use std::str::FromStr;

use zeroize::Zeroizing;

/// Longer than any link the hub prints.
const MAX_LINK: usize = 512;
const PREFIX: &str = "agentfleet://pair?";

/// A pairing link that was read.
pub struct PairLink {
    pub(crate) address: String,
    pub(crate) hub_key: [u8; 32],
    pub(crate) code: Zeroizing<[u8; 16]>,
    pub(crate) name: Option<String>,
}

impl PairLink {
    /// Where the hub says it is, for a person to see before pairing.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// What the hub calls itself. Its word, not proof of anything: show the address beside it.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

/// A hub's name: 1 to 32 of letters, digits, `.`, `_` and `-`.
fn is_name(text: &str) -> bool {
    (1..=32).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Without the code.
impl fmt::Debug for PairLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PairLink({})", self.address)
    }
}

/// Why a text is no pairing link. None says any of the text: it may hold a code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    /// Not an `agentfleet://pair` link.
    NotALink,
    /// A version this app does not know.
    Version,
    /// A part is missing, twice, unknown or not of its shape.
    Malformed,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LinkError::NotALink => "this is not an agent-fleet pairing link",
            LinkError::Version => "this link is from a newer hub: update the app",
            LinkError::Malformed => "this pairing link is damaged: make a new one",
        })
    }
}

impl std::error::Error for LinkError {}

impl FromStr for PairLink {
    type Err = LinkError;

    fn from_str(text: &str) -> Result<Self, LinkError> {
        let text = text.trim();
        if text.len() > MAX_LINK {
            return Err(LinkError::NotALink);
        }
        let query = text.strip_prefix(PREFIX).ok_or(LinkError::NotALink)?;
        let [mut v, mut a, mut k, mut c, mut called] = [None; 5];
        for part in query.split('&') {
            let (name, value) = part.split_once('=').ok_or(LinkError::Malformed)?;
            let slot = match name {
                "v" => &mut v,
                "a" => &mut a,
                "k" => &mut k,
                "c" => &mut c,
                "name" => &mut called,
                _ => return Err(LinkError::Malformed),
            };
            if slot.replace(value).is_some() {
                return Err(LinkError::Malformed);
            }
        }
        if v.ok_or(LinkError::Malformed)? != "1" {
            return Err(LinkError::Version);
        }
        let address = a.filter(|a| is_address(a)).ok_or(LinkError::Malformed)?;
        let hub_key = k.and_then(unhex::<32>).ok_or(LinkError::Malformed)?;
        let code = c.and_then(unhex::<16>).ok_or(LinkError::Malformed)?;
        if called.is_some_and(|n| !is_name(n)) {
            return Err(LinkError::Malformed);
        }
        Ok(PairLink {
            name: called.map(str::to_owned),
            address: address.to_owned(),
            hub_key,
            code: Zeroizing::new(code),
        })
    }
}

/// A host and a port, and nothing that would make it more than that.
fn is_address(text: &str) -> bool {
    let Some((host, port)) = text.rsplit_once(':') else {
        return false;
    };
    if !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p != 0) {
        return false;
    }
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        }
    }
}

pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != 2 * N || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(a: &str) -> String {
        format!(
            "{PREFIX}v=1&a={a}&k={}&c={}",
            "ab".repeat(32),
            "cd".repeat(16)
        )
    }

    #[test]
    fn a_link_of_the_hub_is_read() {
        for address in ["hub.example:7443", "192.168.1.20:1", "[fd00::1]:65535"] {
            let read: PairLink = format!(" {}\n", link(address)).parse().unwrap();
            assert_eq!(read.address(), address);
            assert_eq!(read.hub_key, [0xab; 32]);
            assert_eq!(*read.code, [0xcd; 16]);
        }
    }

    #[test]
    fn anything_else_is_refused_without_repeating_it() {
        let good = link("h:1");
        let refused = [
            ("https://hub.example".to_owned(), LinkError::NotALink),
            (
                format!("{good}&x={}", "a".repeat(MAX_LINK)),
                LinkError::NotALink,
            ),
            (good.replace("v=1", "v=2"), LinkError::Version),
            (good.replace("v=1&", ""), LinkError::Malformed),
            (format!("{good}&x=1"), LinkError::Malformed),
            (format!("{good}&a=other:1"), LinkError::Malformed),
            (good.replace("&c=cd", "&c=c"), LinkError::Malformed),
            (good.replace("&k=ab", "&k=zz"), LinkError::Malformed),
            (good.replace("&k=ab", "&k=+b"), LinkError::Malformed),
            (link("h"), LinkError::Malformed),
            (link("h:0"), LinkError::Malformed),
            (link("h:65536"), LinkError::Malformed),
            (link("h:+1"), LinkError::Malformed),
            (link(":1"), LinkError::Malformed),
            (link("user@h:1"), LinkError::Malformed),
            (link("h/path:1"), LinkError::Malformed),
            (link("a b:1"), LinkError::Malformed),
            (link("fd00::1:1"), LinkError::Malformed),
        ];
        for (text, why) in refused {
            let got = text.parse::<PairLink>().unwrap_err();
            assert_eq!(got, why, "{text}");
            assert!(!format!("{got} {got:?}").contains("cdcd"));
        }
    }

    #[test]
    fn a_name_is_read_when_it_is_of_its_shape() {
        let good = link("h:1");
        assert_eq!(good.parse::<PairLink>().unwrap().name(), None);
        for name in ["a", "Demo-hub_2.local", &"n".repeat(32)] {
            let read: PairLink = format!("{good}&name={name}").parse().unwrap();
            assert_eq!(read.name(), Some(name));
        }
        for name in [
            "",
            &"n".repeat(33),
            "a b",
            "a%20b",
            "a+b",
            "hub/1",
            "é",
            "<b>",
        ] {
            let got = format!("{good}&name={name}").parse::<PairLink>();
            assert_eq!(got.unwrap_err(), LinkError::Malformed, "{name:?}");
        }
        let twice = format!("{good}&name=a&name=b").parse::<PairLink>();
        assert_eq!(twice.unwrap_err(), LinkError::Malformed);
    }

    #[test]
    fn debug_hides_the_code() {
        let read: PairLink = link("h:1").parse().unwrap();
        assert_eq!(format!("{read:?}"), "PairLink(h:1)");
    }
}
