# Trial for #2216: the limits on an agent's commands, on the live computer

Unlike [the #2548 trial](README.md), this one is **not** in a container: it switches the limits on
for one real agent. It comes after the #2548 trial, whose case 06 says how the limits are best
built inside a system service. The plan is a comment on #2216; what the settings mean is in
`docs/GUIDE.md`, "Limits".

## Before ON: who is rung

1. **Your lead gives the GO** and the name of the trial agent. Nothing is switched on and nobody
   is spawned before it.
2. Send your lead the trial agent's slice name with the minute you switch on. Their own watcher
   needs it: `af-<session>:<name>.slice` under `af.slice`, letters and digits kept, every other
   byte written `_xx` (`s-12` gives `s_2d12`).
3. Tell your lead the minute it goes **on** and the minute it goes **off**, and each stop.

## What is set to ON, on what, for how long

- One freshly spawned Claude Code implementer, on a small real task, for **4 hours**. It must be
  spawned after the build that runs here, so that it has the current hooks and env file.
- The only change to the computer's `fleet.toml` (in agent-fleet's config folder):

  ```toml
  [limits]
  on = ["<the agent's name>"]
  ```

  Nothing else in the section, `gate` stays off, default numbers (per command 16 GB and 6000
  tasks; per agent 24 GB, 2 GB swap, 8192 tasks; memory no higher than a share of the machine's).
- A private copy first (mode 0600, not in a repository). The whole section goes out at the end
  and at every stop, and **before any rollback**: a build from before #2332 refuses the whole
  `fleet.toml` when it sees it.
- The trial agent never edits the file.

## Preconditions

- The hub and the host run a current build; `doctor` says the limits are "switched off", not that
  there is no user manager or the old cgroup layout.
- `command-env.sh` in the host's data folder is two lines that source the limits file. (The first
  trial stopped because Claude Code pasted the file's whole text, read once at its first command,
  into every later one: #2447 fixed it. An agent older than that build is not reached by ON or
  OFF until it restarts or gets `/clear`.)
- A command of **another** agent is in no `afc-` scope (`cat /proc/self/cgroup` in its shell).
  Look again in the middle of the trial.
- Nobody restarts the user's service manager during the trial.

## On, watched, off

```sh
W="$TMPDIR/limits-trial"
python3 -I scripts/trial-2548/limits/on.py <agent> "$W"
python3 -I scripts/trial-2548/limits/watch.py --agent <agent> --session <session> \
    --pane <the agent's herdr pane id> --dir "$W" --hours 4      # in the background
# at the end, and after any stop:
python3 -I scripts/trial-2548/limits/off.py
```

`watch.py` writes `events.log` and `peaks.json` into the work folder and runs `off.py` by itself
at a stop. Check that its first line says `program found`.

**The first command after ON must show an `afc-…scope` group** (`cat /proc/self/cgroup`). That is
the proof, not the clock: none within 5 minutes, switch off. **After OFF the next command must not
be moved.** A change takes effect at the agent's next command, about two seconds later.

## The five steps, one at a time, sent to the trial agent

1. **One command over the cap.** Not the first step, and not before 30 minutes of normal work.
   At least 16 GB available. Add `command_memory_gb = 2` to the section for this step only, and
   give the agent no other work while the cap is 2 GB. `touch "$W/expect-oom"`, then
   `python3 scripts/trial-2548/in/greedy.py 3000`: it takes 3 GB at most and ends by itself.
   Expected: the command is ended (exit 137), the agent lives and is told at its next tool call.
   Then remove the line and `expect-oom`. Never an endless program.
2. Ten small commands at once, together under 4 GB.
3. A background command that outlives the command that started it.
4. A full build through the heavy queue. 20 GB of memory available.
5. The web tests through the heavy queue. 20 GB available.

Once a build with #2475 runs here, two more looks: a detached job ended for memory is told with
the caps; a detached job ended by `agent-fleet kill` reads as before (only that the pid is gone).

## The numbers watched

- per agent: `memory.peak` and `pids.peak` of its slice;
- per command: the same of its live `afc-*.scope`, sampled every 2 s (a shorter command is missed);
- commands ended: `oom_group_kill` in the slice's `memory.events`, `oom` in
  `memory.events.local`; did the agent get the word, and did it act on it;
- failed moves: `nolimit-*` in the host's data folder, "run with no limit" in the host's log;
- the agent still hears tells during long turns;
- time added per command (about 15 ms in a container).

## Off at once: switch off first, then look, then tell

By the watcher:

- less than 8 GB of memory available;
- any other agent's slice, the gate's slice, or an `afc-` scope outside the trial agent's slice;
- a fork refused at a tasks limit; a command ended for memory when none was expected;
- a move that failed twice in a row;
- a hub, host or multiplexer server in a command's scope;
- the agent's program ended;
- `systemctl --user` slower than 10 s or failing;
- the 4 hours are over.

By you, as the watcher cannot see them:

- a command does not run, hangs, or prints something that comes from the added line;
- a command within its cap is ended;
- a tell does not arrive;
- the agent's program was ended for memory (check the slice's events);
- the watcher itself ended.

## The table that comes out

| Kind of command | Largest peak | Largest tasks | Share of 16 GB |
|---|---|---|---|
| build (`cargo build`, `clippy`) | | | |
| tests (`cargo test`) | | | |
| web tests | | | |
| everything else | | | |

With the agent's slice peak against 24 GB beside it. It decides the numbers for all. After it: a
small PR that switches the limits on, whose body says what the trial showed; only then is the
task for #2216 done. #2412 waits until this trial is over.

**Not covered:** macOS, the merge gate's slice, the cap of all agents together, several limited
agents at once.

**Not tried:** `on.py` and `off.py` ran once against a made-up `fleet.toml`; `watch.py` is the
first trial's watcher with its names made arguments, and since that change has only been started
with an end time already passed.
