# The phone app

An app for iOS and Android that shows the hub's own board over an encrypted connection (#1853).
There is no app to install yet: `core/` is the connection, without a window.

A paired phone is as good as a shell on the hub's machine. The protocol and what a phone reaches
are in [docs/PROTOCOL.md](../docs/PROTOCOL.md#phones).

## What `core/` does

- **Pairing**: reads the `agentfleet://pair` link, makes a key for that hub alone, and shows the
  hub the code and the phone's name. Several hubs can be paired.
- **Connections**: `Noise_XK_25519_ChaChaPoly_BLAKE2s` through `snow`, as the hub does.
- **The forwarder**: a listener on `127.0.0.1` with a random port, through which a web view
  reaches the hub. Every app on a phone can reach a loopback port, so a connection is served, and
  the hub dialled, only when its first request carries the secret of this launch (the launch
  address, then an `HttpOnly`, `SameSite=Strict` cookie), with its own `Host` and no other
  `Origin`.
- **The key**: one item in the platform's key store holds the paired hubs and their private keys.
  The app writes no file of its own with them and nothing to web storage.

| | Store | Kept from backups and other devices by |
|---|---|---|
| iOS | Keychain, data protection keychain, through `apple-native-keyring-store` | `WhenUnlockedThisDeviceOnly`: not synced, and a backup of it opens on no other device |
| Android | encrypted by an Android Keystore key, through `android-native-keyring-store` | the Keystore key never leaves the device. The app must also keep the encrypted file out of backups and device transfer (below) |

## What the app around it must do

- Show the hub's address before it pairs: a link from a stranger pairs with a stranger's hub.
- Hold one `Forwarder` at a time, and keep the web view on its origin, with a test of that rule:
  `Host` and `Origin` are checked on a connection's first request only.
- Before it opens a new `Forwarder` (another hub, or after the system suspended the app), unload
  the old page (a blank page, or a new web view) and clear the web view's cookies and site data,
  service workers included. A web view sends a cookie of `127.0.0.1` to every port of it, and
  another app can take the port just freed: one request of the old page would hand it the new
  launch secret.
- Give the hub's page no Tauri capability.
- On Android, keep the store's file (the shared preferences `keyring-agent-fleet`) out of both:
  `allowBackup="false"` for backups, and `dataExtractionRules` that exclude it from cloud backup
  and device transfer, which from Android 12 that flag alone does not stop on every phone.
- On `VaultError::Damaged`, offer to start over (`platform_start_over`) and pair again. A phone
  that got the file without the Keystore key can get past it in no other way.

## Build and test

It is a workspace of its own, so the fleet's `cargo` commands never build it. The tests run
against the built hub:

```sh
cargo build                                        # at the repository root
cargo test --manifest-path mobile/Cargo.toml
```

In a worktree whose `.cargo/config.toml` moves the target folder, name the binary in
`AGENT_FLEET_BIN`.

CI (`.github/workflows/mobile.yml`) does this on Linux and runs clippy for the Android and iOS
targets. Neither key store has run on a device or simulator yet.
