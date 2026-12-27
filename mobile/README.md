# The phone app

An app for iOS and Android that shows the hub's own board over an encrypted connection (#1853).
`core/` is the connection, without a window; `app/` is the Tauri app around it. It is unsigned and
in no shop: it is built from here.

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

## The app

- **Pairing**: scan the QR code (`tauri-plugin-barcode-scanner`) or paste the link. The hub's name
  and address are shown before anything is sent: a link from a stranger pairs with a stranger's hub.
- **The board**: the hub's own page in the app's one web view, through one `Forwarder` at a time,
  with a "Hubs" button the app puts on it. A hub that is away is tried again by itself.
- **The hub's page gets nothing.** The one capability (`capabilities/local.json`) is for the app's
  own page, so Tauri refuses a remote page every command (`src/tests.rs`). The web view stays on
  the forwarder's origin and reaches the app's page only when the app asks (`src/nav.rs`).
- **The launch secret**: a web view sends a cookie of `127.0.0.1` to every port of it, and another
  app can take a port just freed. So before a new `Forwarder` the old page is left, its port
  freed, the web view's data cleared (and no launch cookie left), and only then is there a new
  secret. A call that a later one overtook changes nothing (`src/way.rs`).
- **Back from the background**, a forwarder whose port the system took is replaced.
- **Forget and Start over** drop the hub's forwarder, which holds its key, and the web view's
  data.
- **Not yet for a release build**: Tauri's Android template allows cleartext only in debug, and
  the board is `http://127.0.0.1`. A release needs a network security config that allows it to
  `127.0.0.1` alone.
- **Android**: the keyboard is told to make no suggestions (`../.cargo/config.toml`); the app is
  kept out of backups and device transfer (`platform/`), and its page's service workers reach no
  network.
- **A store that does not open** (`VaultError::Damaged`) is answered with "Start over".

## Build and test

It is a workspace of its own, so the fleet's `cargo` commands never build it. The tests run
against the built hub:

```sh
cargo build                                        # at the repository root
cargo test --manifest-path mobile/Cargo.toml
```

In a worktree whose `.cargo/config.toml` moves the target folder, name the binary in
`AGENT_FLEET_BIN`.

To build the app, with `npm install -g @tauri-apps/cli@2.13.1`, in `app/`:

```sh
tauri android init && platform/android.sh && tauri android build --debug --apk
tauri ios init && platform/icons.sh ios && tauri ios build --target aarch64-sim --debug
```

The icon is `app/icons/icon.png`. `init` writes Tauri's own, so `platform/icons.sh` follows it, on
iOS by itself and on Android as part of `platform/android.sh`.

CI (`.github/workflows/mobile.yml`) tests `core/` on Linux, lints it for Android and iOS, and
builds both apps and drives them on an emulator and a simulator against scratch hubs
(`app/e2e/`). It runs for a change to the app or the hub's phone code, and once a day on `main`'s
head if that commit has not passed yet (#2254). Not run anywhere: a real phone, and so its camera, hardware-backed keys, backups and
a restore.

## TestFlight, for your own iPhones

On a Mac, with your own Apple developer team:

```sh
mobile/app/platform/testflight.sh                    # later uploads: --build-number <n>
```

It builds, signs with the distribution certificate already in the keychain and uploads for
internal testers only; signing is manual, so it makes no certificate. The App ID, the app record,
the testers are made in Apple's pages by the owner. What it
needs, and where the API key goes, is in the script's first lines.

`Info.ios.plist` answers export compliance for every build (`ITSAppUsesNonExemptEncryption` is
`false`), as the owner answered it: standard algorithms, not offered in France. **Ask again before
distribution in France, any store release or a change of algorithms.**
