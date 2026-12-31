# The phone app

An app for iOS and Android that shows the hub's own board over an encrypted connection (#1853).
`core/` is the connection, without a window; `app/` is the Tauri app around it. It is in no shop:
it is built from here, for one's own phones. On the phone, look for **Agent Fleet**.

The name a person reads is `CFBundleDisplayName` in `app/Info.ios.plist`, for both systems;
`productName` stays `agent-fleet`, which names the app's files and its process.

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
  `Origin`. The web view gets a 401 only for a refusal that is believed.
- **A refusal** is believed only after four in a row, half a second apart: a handshake cut short
  looks like one, and a hub that refuses has its kept board dropped.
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
  under a strip with the hub's name, which is the app's own view and which a press turns into the
  list of hubs. A hub that is away is tried again by itself. A start opens the hub that was open
  last, which the key store remembers.
- **Unsent words**: before another hub takes a board's place the app asks, if that board was left
  with words not sent or did not say; before leaving a board whose page alone holds some, the
  system asks over it. A page's answer is read as yes, no or nothing (`web/unsent*.js`).
- **The hub's page gets nothing.** The one capability (`capabilities/local.json`) is for the app's
  own page, so Tauri refuses a remote page every command (`src/tests.rs`). The web view stays on
  the forwarder's origin and reaches the app's page only when the app asks (`src/nav.rs`).
- **The launch secret**: a web view sends a cookie of `127.0.0.1` to every port of it, and another
  app can take a port just freed. So before a new `Forwarder` the old page is left, its port
  freed, the web view's data cleared (and no launch cookie left), and only then is there a new
  secret. A call that a later one overtook changes nothing (`src/way.rs`).
- **The way back**: the list of hubs leaves the board's forwarder open and clears nothing, so
  "Back to <hub>" (and a tap on that hub) loads the board again on the same port: drafts, attached
  files and the place in a list are there. What the page holds in its memory alone is not. It ends
  when another hub is opened, the hub is forgotten, or the system takes the port: then the board
  is opened anew, without what it kept. A hub that is away is waited for on the app's page, and the
  kept board is gone back to when it answers. The way back waits for no answer of the hub: a
  refusal or silence that comes late leaves the board then, and only while that same visit of the
  board is still up.
- **A refused phone**: when the hub refuses a request of the board that is up, the app leaves it for
  its own page, which says that the hub does not let this phone in and keeps trying. The board's
  page would ask for a token, which the hub reads from no phone. That board is not kept, and
  unsent words on it are lost.
- **No board**: a page with nothing but the forwarder's word that the hub is away is left for the
  waiting screen, and the board kept, whichever load brought it.
- **Back from the background**, a forwarder whose port the system took is replaced.
- **Forget and Start over** drop the hub's forwarder, which holds its key, and the web view's
  data.
- **Cleartext**: the board is `http://127.0.0.1`, so Android's network security config allows
  cleartext to `127.0.0.1` alone (`platform/`). CI reads that from the built APKs
  (`platform/check_apk.sh`).
- **Android**: the keyboard is told to make no suggestions (`../.cargo/config.toml`); the app is
  kept out of backups and device transfer (`platform/`), and its page's service workers reach no
  network.
- **A store that does not open** (`VaultError::Damaged`) is answered with "Start over".

## The Android APK for your own phones

CI's `android-release` job builds it, runs it on an emulator and, on a push to `main`, keeps it
unsigned as the artifact `phone-android-release-unsigned` for 7 days. Sign it on your own machine;
the key never goes into a repository or CI.

**Sign only the APK of a `push` run on `main` whose `android-release` job succeeded, at a commit you
mean to ship.** Whoever chooses the bytes that are signed gets a phone that can type into your
terminals. A pull request's run, a fork's too, is built from unreviewed code, and so is a fork's
branch that is called `main`.

```sh
mobile/app/platform/sign_apk.sh new-key                     # once
# the runs you may sign from, newest first: run id and commit
gh run list -w mobile.yml -e push -b main --json databaseId,headSha -q '.[] | "\(.databaseId) \(.headSha)"' |
while read -r id sha; do
  gh run view "$id" --json jobs -q '.jobs[] | select(.name == "android-release") | .conclusion' |
    grep -qx success && echo "$id $sha"
done
gh run download <run id from that list> -n phone-android-release-unsigned
mobile/app/platform/sign_apk.sh unsigned.apk agent-fleet.apk
```

It needs a JDK and `apksigner` (the Android SDK's build-tools). The key and its password are in
`~/.config/agent-fleet-phone/`: back both up. Android updates an app only with the same key, so
without them a phone has to remove the app, install it again and pair again.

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
