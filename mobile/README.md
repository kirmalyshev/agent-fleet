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
  There is no file and nothing in web storage.

| | Store | Kept from backups and other devices by |
|---|---|---|
| iOS | Keychain, data protection keychain, through `apple-native-keyring-store` | `WhenUnlockedThisDeviceOnly`: not synced, and a backup of it opens on no other device |
| Android | encrypted by an Android Keystore key, through `android-native-keyring-store` | the Keystore key never leaves the device. The app must also keep the encrypted file out of backups (`allowBackup="false"`) |

## What the app around it must do

- Show the hub's address before it pairs: a link from a stranger pairs with a stranger's hub.
- Hold one `Forwarder` at a time, and keep the web view on its origin. A web view sends a cookie
  of `127.0.0.1` to every port of it.
- Make a new `Forwarder` after the system suspended the app.
- Give the hub's page no Tauri capability.
- Set `allowBackup="false"` on Android.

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
