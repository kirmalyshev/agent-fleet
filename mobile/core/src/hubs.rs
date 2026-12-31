//! The hubs this phone is paired with, several of them, each with a key of its own: no two hubs
//! can tell that they talk to the same phone. All of it is one item of the key store.

use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use keyring_core::Entry;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::link::{PairLink, hex};
use crate::noise::{self, Failure, Peer};
use crate::vault::{self, VaultError};
use crate::{Forwarder, Watch, link};

/// A device's name as the hub keeps it, in characters.
const MAX_NAME: usize = 64;

/// A paired hub, as the app may show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hub {
    /// The hub's public key in hex: what the hub is known by.
    pub id: String,
    pub address: String,
    /// What the link called the hub, if it did.
    pub name: Option<String>,
}

/// What is kept for one hub.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Paired {
    pub address: String,
    pub hub_key: [u8; 32],
    pub private: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Drop for Paired {
    fn drop(&mut self) {
        self.private.zeroize();
    }
}

impl Paired {
    pub(crate) fn peer(&self) -> Peer<'_> {
        Peer {
            address: &self.address,
            hub_key: &self.hub_key,
            private: &self.private,
        }
    }

    fn hub(&self) -> Hub {
        Hub {
            id: hex(&self.hub_key),
            address: self.address.clone(),
            name: self.name.clone(),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Kept {
    hubs: Vec<Paired>,
    /// The hub whose board was last opened, to open at the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<[u8; 32]>,
}

/// Why a link did not pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairError {
    /// The hub was not asked, or did not take the phone.
    Hub(Failure),
    /// The hubs could not be read, so the hub was not asked.
    Vault(VaultError),
    /// The hub took the phone and the key could not be kept: remove the device on the hub.
    NotKept(VaultError),
}

impl fmt::Display for PairError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PairError::Hub(e) => e.fmt(f),
            PairError::Vault(e) => e.fmt(f),
            PairError::NotKept(e) => write!(
                f,
                "paired, but the key could not be kept ({e}): remove the device on the hub \
                 (`agent-fleet devices remove`) and pair again"
            ),
        }
    }
}

impl std::error::Error for PairError {}

/// The paired hubs. An app holds one of these: it keeps two writes from crossing.
pub struct Hubs {
    entry: Mutex<Entry>,
}

impl Hubs {
    /// `entry` is [`crate::platform_entry`] in the app.
    pub fn new(entry: Entry) -> Self {
        Self {
            entry: Mutex::new(entry),
        }
    }

    pub fn list(&self) -> Result<Vec<Hub>, VaultError> {
        Ok(read(&self.entry())?.hubs.iter().map(Paired::hub).collect())
    }

    /// Pairs with the hub of `link` under `name`. A hub paired before gets its new key and
    /// address in the old one's place.
    pub async fn pair(&self, link: &PairLink, name: &str) -> Result<Hub, PairError> {
        // A store that does not read is found before the code is used up.
        read(&self.entry()).map_err(PairError::Vault)?;
        let Some((private, _)) = noise::keypair() else {
            return Err(PairError::Hub(Failure::Unreachable));
        };
        let paired = Paired {
            address: link.address.clone(),
            hub_key: link.hub_key,
            private: *private,
            name: link.name.clone(),
        };
        let name: String = name.chars().take(MAX_NAME).collect();
        let payload = Zeroizing::new([&link.code[..], name.as_bytes()].concat());
        noise::dial(&paired.peer(), &payload)
            .await
            .map_err(PairError::Hub)?;
        let hub = paired.hub();
        let entry = self.entry();
        let mut kept = read(&entry).map_err(PairError::NotKept)?;
        kept.hubs.retain(|h| h.hub_key != paired.hub_key);
        kept.hubs.push(paired);
        write(&entry, &kept).map_err(PairError::NotKept)?;
        Ok(hub)
    }

    /// Drops the key for `id`; `false` when there is no such hub. The hub still lists the phone:
    /// only `devices remove` there takes it off.
    pub fn forget(&self, id: &str) -> Result<bool, VaultError> {
        let entry = self.entry();
        let mut kept = read(&entry)?;
        let before = kept.hubs.len();
        kept.hubs.retain(|h| hex(&h.hub_key) != id);
        if kept.last.is_some_and(|key| hex(&key) == id) {
            kept.last = None;
        }
        if kept.hubs.len() == before {
            return Ok(false);
        }
        write(&entry, &kept)?;
        Ok(true)
    }

    /// Keeps that the board of the hub `id` was opened.
    pub fn opened(&self, id: &str) -> Result<(), VaultError> {
        let entry = self.entry();
        let mut kept = read(&entry)?;
        let key = kept
            .hubs
            .iter()
            .map(|h| h.hub_key)
            .find(|key| hex(key) == id);
        if key.is_some() && kept.last != key {
            kept.last = key;
            write(&entry, &kept)?;
        }
        Ok(())
    }

    /// The hub whose board was last opened, if the phone still knows it.
    pub fn last(&self) -> Result<Option<String>, VaultError> {
        Ok(read(&self.entry())?.last.map(|key| hex(&key)))
    }

    /// Whether the hub `id` lets this phone in now; `None` when the phone knows no such hub.
    pub async fn probe(&self, id: &str) -> Result<Option<Result<(), Failure>>, VaultError> {
        self.probe_within(id, noise::PATIENCE).await
    }

    /// [`Hubs::probe`], for a hub that is away once it has not answered for `each`. One that
    /// refuses is asked a few times, each time that long at most.
    pub async fn probe_within(
        &self,
        id: &str,
        each: Duration,
    ) -> Result<Option<Result<(), Failure>>, VaultError> {
        let Some(paired) = self.find(id)? else {
            return Ok(None);
        };
        let looked = noise::dial_paired(&paired.peer(), each, || true).await;
        Ok(Some(looked.map(drop)))
    }

    /// A loopback forwarder to the hub `id`, with a secret of its own. Hold one at a time: a web
    /// view sends a cookie of 127.0.0.1 to every port of it. `watch` hears of the hub's refusals.
    pub async fn forward(
        &self,
        id: &str,
        watch: Option<Watch>,
    ) -> Result<Option<Forwarder>, ForwardError> {
        let Some(paired) = self.find(id).map_err(ForwardError::Vault)? else {
            return Ok(None);
        };
        let forwarder = Forwarder::start(paired, watch).await;
        forwarder.map(Some).map_err(|_| ForwardError::Listen)
    }

    fn find(&self, id: &str) -> Result<Option<Paired>, VaultError> {
        let Some(key) = link::unhex::<32>(id) else {
            return Ok(None);
        };
        let kept = read(&self.entry())?;
        Ok(kept.hubs.iter().find(|h| h.hub_key == key).cloned())
    }

    fn entry(&self) -> MutexGuard<'_, Entry> {
        self.entry.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Why there is no forwarder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardError {
    Vault(VaultError),
    /// The phone gave no loopback port or no random bytes.
    Listen,
}

impl fmt::Display for ForwardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ForwardError::Vault(e) => e.fmt(f),
            ForwardError::Listen => f.write_str("the app could not listen on this phone"),
        }
    }
}

impl std::error::Error for ForwardError {}

fn read(entry: &Entry) -> Result<Kept, VaultError> {
    match vault::read(entry)? {
        // Nothing of the parse error goes on: it can quote what it read.
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| VaultError::Damaged),
        None => Ok(Kept::default()),
    }
}

fn write(entry: &Entry, kept: &Kept) -> Result<(), VaultError> {
    let bytes = serde_json::to_vec(kept).map_err(|_| VaultError::Damaged)?;
    vault::write(entry, &Zeroizing::new(bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use keyring_core::api::CredentialStoreApi as _;

    use super::*;

    /// A key store in memory.
    pub(crate) fn memory() -> Entry {
        let store = keyring_core::mock::Store::new().unwrap();
        store.build("agent-fleet", "hubs", None).unwrap()
    }

    fn link(address: &str, hub_key: &[u8]) -> PairLink {
        format!(
            "agentfleet://pair?v=1&a={address}&k={}&c={}",
            hex(hub_key),
            "00".repeat(16)
        )
        .parse()
        .unwrap()
    }

    /// A phone that is paired with `hub` alone, and the hub's id.
    pub(crate) fn paired_with(hub: &Paired) -> (Hubs, String) {
        let hubs = Hubs::new(memory());
        let kept = Kept {
            hubs: vec![hub.clone()],
            last: None,
        };
        write(&hubs.entry(), &kept).unwrap();
        (hubs, hex(&hub.hub_key))
    }

    #[tokio::test]
    async fn a_hub_that_does_not_answer_is_not_kept() {
        let hubs = Hubs::new(memory());
        // Bound and dropped: nothing listens there.
        let gone = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let e = hubs.pair(&link(&gone.to_string(), &[9; 32]), "p").await;
        assert_eq!(e, Err(PairError::Hub(Failure::Unreachable)));
        assert_eq!(hubs.list().unwrap(), []);
    }

    #[test]
    fn the_hub_last_opened_is_kept_until_it_is_forgotten() {
        let hubs = Hubs::new(memory());
        let paired = |key: u8| Paired {
            address: "hub.invalid:1".to_owned(),
            hub_key: [key; 32],
            private: [0; 32],
            name: None,
        };
        let both = Kept {
            hubs: vec![paired(1), paired(2)],
            last: None,
        };
        write(&hubs.entry(), &both).unwrap();
        let (first, second) = ("01".repeat(32), "02".repeat(32));
        assert_eq!(hubs.last(), Ok(None));
        hubs.opened(&second).unwrap();
        // One the phone does not know changes nothing.
        hubs.opened(&"03".repeat(32)).unwrap();
        assert_eq!(hubs.last(), Ok(Some(second.clone())));
        hubs.forget(&first).unwrap();
        assert_eq!(hubs.last(), Ok(Some(second.clone())));
        hubs.forget(&second).unwrap();
        assert_eq!(hubs.last(), Ok(None));
    }

    #[tokio::test]
    async fn a_damaged_store_is_left_alone_and_the_code_is_not_spent() {
        let entry = memory();
        entry.set_secret(b"hunter2").unwrap();
        let hubs = Hubs::new(entry);
        // An address nothing could answer: the refusal comes before any connection.
        let e = hubs.pair(&link("hub.invalid:1", &[9; 32]), "p").await;
        assert_eq!(e, Err(PairError::Vault(VaultError::Damaged)));
        assert_eq!(hubs.list(), Err(VaultError::Damaged));
        assert_eq!(hubs.forget(&"09".repeat(32)), Err(VaultError::Damaged));
        assert_eq!(hubs.entry().get_secret().unwrap(), b"hunter2");
    }

    #[tokio::test]
    async fn an_unknown_hub_has_no_probe_and_no_forwarder() {
        let hubs = Hubs::new(memory());
        for id in ["", "nonsense", &"ab".repeat(32)] {
            assert_eq!(hubs.probe(id).await, Ok(None));
            assert!(hubs.forward(id, None).await.unwrap().is_none());
            assert_eq!(hubs.forget(id), Ok(false));
        }
    }
}
