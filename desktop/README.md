# The desktop app

The board in a window of its own, on macOS, Linux and Windows (Tauri 2, #1845). Nothing is
released yet: build it here.

```sh
cd desktop
cargo run
```

Linux needs WebKitGTK to build: on Ubuntu, `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
librsvg2-dev libxdo-dev`. It is a workspace of its own, so the fleet's `cargo` commands never
build it.

## Connect to my fleet

- **Address**: what `agent-fleet ui` prints, or `host:port`; empty is `127.0.0.1:7710`. The board
  asks for the token if the address holds none.
- **Through ssh**: for a hub on another machine, what you would give `ssh` (`you@server`,
  `ssh://you@server:2222`). The address is then the hub's on that machine. Signing in must need no
  password prompt. The tunnel ends with the app.

The next start connects by itself. `Fleet > Change connection…` goes back. The app keeps the
address and the ssh destination in `connection.json` in its config folder, and no token.

The window shows only the connect screen and that hub; other links open in your browser. The
hub's page can call nothing in the app. A plain `http://` address on another machine sends the
token unencrypted, as a browser does: use ssh or HTTPS.
