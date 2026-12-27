# Trial for #2548: who starts herdr, hub and host after a crash or a reboot

A throwaway fleet in a container with a real systemd: a real herdr, hub and host, and stand-in
agents that the fleet takes for Claude Code. One script per case. The second trial, of the limits
on agents' commands (#2216), is in [LIMITS-TRIAL.md](LIMITS-TRIAL.md) and comes **after** this one.

Read the issue first, then its two comments: the units as text with ten objections to the plan
(all taken in), and what was measured while the rig was made.

**State: no case has been run.** The kinds `system`, `user` and `middle` were each started once
and came up; the VM booted once and ran the hand-started fleet. No pass rule has been exercised,
so expect faults in the scripts.

## Rules

- **Throwaway instances only.** Never the live fleet, never the live herdr session or its socket,
  never the live units. Never restart or stop `user@` on the computer itself: agents' commands
  live in it. No root on the computer, and nothing installed on it.
- **Wait for your lead's GO.** A long trial running on the same computer must not be disturbed.
- The computer's rule for heavy jobs holds: at most three at a time, none with less than 20 GB of
  memory available.
- Never copy a sign-in, key or token into a container. The stand-ins need none.
- End what you start, by the commands below, never by `kill` on the computer.

## What you need

- Docker 28 or newer (`--security-opt writable-cgroups=true`), cgroup v2.
- For the VM: `/dev/kvm` that Docker may pass into a container, and a connection to
  `cloud.debian.org` the first time.
- Two programs, copied into each container:
  - `AF_BIN`: agent-fleet built from current `main`
    (`agent-fleet run --heavy -- cargo build`, in the background), and note its sha.
  - `HERDR_BIN`: a herdr binary that runs on Debian (the static one does).

```sh
cd scripts/trial-2548
export AF_BIN="$PWD/../../target/debug/agent-fleet" HERDR_BIN="$(command -v herdr)"
sh rig.sh build
```

## The images, and the limits of each container

| image | holds | built by |
|---|---|---|
| `af2548` (2.4 GB) | `rust:1` (Debian), systemd, dbus and the user bus, python3, tmux, lsof, a user `t` (uid 1000). No fleet program: those are copied in at each start | `sh rig.sh build` |
| `af2548-vm` (2.5 GB, shares layers) | `rust:1`, qemu, genisoimage, an ssh client. The Debian cloud image goes into the volume `af2548-vmcache` at the first start | `sh vm.sh up` |

| container | limits | ends by itself |
|---|---|---|
| `af2548` | 8 GB memory, no swap, 2000 tasks, 2 CPUs, private cgroup namespace, not privileged | halts itself: 1 h for a case, 3 h for `up`; a case also has a `timeout` of 40 min |
| `af2548-vm` | 8 GB, no swap, 2000 tasks, 2 CPUs, `/dev/kvm`; the VM inside has 4 GB and 2 CPUs | after 3 h; a case has a `timeout` of 40 min |

One container of each name exists at a time: run the cases one after another. Add none without
`--memory`, `--memory-swap`, `--pids-limit`, `--cpus` and a time limit.

## Run case 1 alone

```sh
sh rig.sh case 01 system process
```

Tell your lead how long it took and what broke in the scripts, before any other case.

A case prints `PASS …`, `FAIL …` and `ROW …` lines and ends with `case 01 system process: rc=N`.

- **Pass:** `rc=0` and no `FAIL`.
- **Fail:** a `FAIL` line and `rc=1`.
- **Not a result:** a `NONE` line or `rc=3` (a wait ran out), `rc=2` (the case is not written for that kind), `rc=124` (the time limit), `no
  boot`, or an error from the script itself. A `ROW` is a measured value, never a verdict.
- A `FAIL` is only a finding once you have seen that the script did what its first lines say it
  does. Look before you believe it, in either direction: a pass too.

`case` removes its container, also after a failure. To look inside, do the same by hand:

```sh
sh rig.sh up system process            # stays up
N=af2548 KIND=system KILL=process RIG="$PWD" sh cases/01-herdr-killed.sh
sh rig.sh sh                           # a root shell; the fleet runs as `t`
sh rig.sh down
```

## Then the others

`rig.sh case <nn> [system|user|middle] [process|mixed]`

- **system:** system units that run as the user (`User=`), plus a root drop-in that starts `user@`
  again. **user:** user units only, no root. **middle:** user units and the drop-in.
- **process / mixed:** `KillMode` of herdr's unit.

| case | what | kinds | also |
|---|---|---|---|
| 01 | herdr killed | all three | **both** `process` and `mixed` |
| 02 | the same, a person's client attached | all three | |
| 03 | the user's manager killed, then with herdr | all three | |
| 04 | restart of the container | all three | again in the VM |
| 05 | memory short in herdr's unit | all three | |
| 06 | the limits (#2216) from inside the unit | system first | the plan's most important unknown |
| 07 | programs that outlived a pane | all three | **both** `process` and `mixed` |
| 08 | the program replaced, as an update does | system | |
| 09 | a unit that fails for ever, five tries | system only | |
| 10 | what a pane has today and lacks under the unit | system | |
| 11 | greedy program, whole container short | system | |
| 12 | hub failing for ever, no end to the tries | system only | |
| 13 | the move of a running fleet | system only | plain, `FAULT=3`, `FAULT=4`, `REBOOT=1` |
| 14 | the fleet in herdr's default session | system | |
| 15 | a user without root | `user` only | again in the VM |
| 16 | herdr's live handoff under the unit | system | |

```sh
FAULT=3 sh rig.sh case 13
REBOOT=1 sh vm.sh case 13
sh vm.sh case 04
sh vm.sh case 15 user
```

`vm.sh` boots a real VM, so a restart is a real boot. A restart of the container only stands for
one.

## Known faults and unknowns of the scripts

- Cases 02 and 14 start the person's client with `docker exec -d`. Under `vm.sh` that runs in the
  qemu container, not in the VM: **run them with `rig.sh` only**.
- Case 08: not known whether a replaced program file alone makes the host exit. Its `ROW` says.
- Case 16: the parameters of herdr's socket method `server.live_handoff` are not known; it is
  sent with none. Read the `handoff answers` row first.
- Case 06 is the least tried: it writes `[limits]` into the throwaway `fleet.toml`, finds the pane
  of stand-in `t-a1` by its folder and reads the command's answer from the transcript. Check each.
- The units in `in/units/` are those of the first comment with what was agreed after it: hub and
  host never stop trying (`RestartSteps`), herdr waits by `in/wait-then-serve`, open files and
  umask as a pane has them, `-500` on the hub only. `LimitNOFILE` and `UMask` on hub and host were
  added after the last start and have not been started.
- The stand-in (`in/claude.py`) is not Claude Code: it shows that the fleet's side works.

## Take it all down

```sh
sh rig.sh down; sh vm.sh down          # containers and the VM's volume
docker rmi af2548 af2548-vm            # once the trial is over
docker ps -a --filter name=af2548; docker volume ls --filter name=af2548   # both empty
```

Leave `rust:1`: others may use it.

## The table that comes out

One table on the issue, with the sha of `main`, the herdr version and the systemd version, then
**one** recommendation. A cell is `pass`, `FAIL: <what>`, `n/a` or `not run`; never empty.

| case | system / process | system / mixed | user / process | middle / process | what the rows said |
|---|---|---|---|---|---|
| 01 herdr killed | | | | | |
| … 16 | | | | | |

The recommendation says:

1. which kind of service, and `KillMode` for herdr;
2. what a person types to **really** stop herdr under `Restart=always` (expected:
   `systemctl stop agent-fleet-herdr.service`, as root for a system unit; `herdr server stop`
   alone is undone by the unit. To be confirmed by the trial), and what that ends;
3. how the limits are best built inside that kind (case 06);
4. what stays unproven.

No step on a running fleet before the operator's yes, which names each unit, each command as root
and the way back.
