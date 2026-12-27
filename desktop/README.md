# The desktop app

The board in a window of its own, on macOS, Linux and Windows (Tauri 2, #1845). On macOS and
Linux, look for **Agent Fleet**; on Windows, for `agent-fleet`. Nothing is
released yet: build it here, or take the unsigned installers a `Desktop app` run of CI keeps for
7 days (`.deb` and AppImage, a Windows setup; the `.dmg` for Apple silicon only on a release
and on a PR with the label `mac`).

```sh
cd desktop
cargo run
```

Linux needs WebKitGTK to build: on Ubuntu, `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
librsvg2-dev libxdo-dev`. It is a workspace of its own, so the fleet's `cargo` commands never
build it.

Signing the `.dmg` and adding the installers to a release is done on a Mac:
[scripts/sign/README.md](../scripts/sign/README.md).

## Run the fleet on this computer

macOS and Linux. The app shows what it will do, and one yes does it: it uses the `agent-fleet`
that is installed (Homebrew's first), else installs the one it carries as
`~/.local/bin/agent-fleet`; writes the settings `agent-fleet init` writes, where there are none;
and starts the hub and the host as your own services (systemd `--user`, or LaunchAgents, as in
[the guide](../docs/GUIDE.md)). The agents run in herdr, or in tmux where herdr is not installed.

It takes over nothing: with a hub already answering it only connects, and with a service file
already there, or a remote hub recorded for this computer, it changes nothing and says so. A
start that fails takes back the program and service files it wrote; settings templates stay.

To stop the fleet and remove the services, on Linux:

```sh
systemctl --user disable --now agent-fleet-hub agent-fleet-host
rm ~/.config/systemd/user/agent-fleet-{hub,host}.service
```

The agents go on: stopping the host leaves its tmux server and what runs in it. To end them too:
`tmux -L agent-fleet-default kill-server`.

On macOS, for `hub` and `host` each: `launchctl bootout gui/$(id -u)/agent-fleet.hub`, then delete
`~/Library/LaunchAgents/agent-fleet.hub.plist`.

The Linux and macOS installers carry an `agent-fleet`; a build in a checkout gets one with
`cargo build` at the root. The `.deb` puts it in `/usr/bin`, where it is the installed one. After an
update of the app, its next start gives hub and host the new one and restarts them: a package's
binary as the package left it, the app's own copy only if nobody changed it since and the version
is higher. Stop the services before removing the `.deb`.

## Connect to my fleet

- **Address**: what `agent-fleet ui` prints, or `host:port`; empty is `127.0.0.1:7710`. The board
  asks for the token if the address holds none.
- **Through ssh**: for a hub on another machine, what you would give `ssh` (`you@server`,
  `ssh://you@server:2222`). The address is then the hub's on that machine. Signing in must need no
  password prompt. The tunnel ends with the app.

After either, the next start connects by itself. `Fleet > Change connection…` goes back. The app keeps the
address and the ssh destination in `connection.json` in its config folder, and no token.

The window shows only the connect screen and that hub; other links open in your browser. The
hub's page can call nothing in the app. A plain `http://` address on another machine sends the
token unencrypted, as a browser does: use ssh or HTTPS.

## Its name

The name people read is the one line of [name](name). The files keep `agent-fleet` (`productName`): the `.app`, the
packages and the Windows install folder, so that an update replaces the installed app. On Windows
the Start menu and the list of installed apps take their name from `productName` too, and still
read `agent-fleet`.
