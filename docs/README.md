# docs

- [START.md](START.md): start here. One text to paste into your agent program, the steps it follows,
  and what works with which program.
- [USE.md](USE.md): a fleet already runs. One text to paste into Cursor or any other program so that
  it can use it, on this machine or over ssh.
- [FIRST-DAY.md](FIRST-DAY.md): when you need the fleet, what to say to it and where you decide.
- [GUIDE.md](GUIDE.md): the whole manual. Setup, services, wiring the agents, the TUI,
  configuration, how the fleet works, roles, the glossary and every command.
- [PROTOCOL.md](PROTOCOL.md): the fleet protocol, v1. The events, the rules the hub enforces,
  the HTTP API, and how presence, doorbells, spawning, self-update and `kill` work.
- [README.blatnoy.ru.md](README.blatnoy.ru.md): what agent-fleet is, told in Russian camp slang.
- [DEV.md](DEV.md): `agent-fleet dev` and the `.agent-fleet/dev.toml` reference.
- [EXTENDING.md](EXTENDING.md): how to add an agent program, a provider, a platform, an event
  type, a host pass or a tracked number.
- [STATE-MACHINES.md](STATE-MACHINES.md): how to hold state that has three or more states.
- [fleet.example.toml](fleet.example.toml) and [brief.example.md](brief.example.md): what
  `agent-fleet init` writes as `fleet.toml`, yours to edit, with every key explained, and as
  `brief.md`, the program's text, renewed with it. Your own rules go into `rules.md`.

Start with the [README](../README.md). [CONTRIBUTING.md](../CONTRIBUTING.md) and
[SECURITY.md](../SECURITY.md) are at the repository root.
