//! The phone's side of agent-fleet (#1853, docs/PROTOCOL.md "Phones"). A paired phone is as good
//! as a shell on the hub's machine, so: the key lives in the platform's key store, the hub is
//! known by its own key, and the loopback forwarder serves nobody without this launch's secret.
//!
//! Nothing here logs, and no error or `Debug` output carries a key, a code or the secret.

mod forwarder;
mod hubs;
mod link;
mod noise;
mod vault;

pub use forwarder::{Forwarder, Watch};
pub use hubs::{ForwardError, Hub, Hubs, PairError};
pub use link::{LinkError, PairLink};
pub use noise::Failure;
pub use vault::{VaultError, platform_entry, platform_start_over};
