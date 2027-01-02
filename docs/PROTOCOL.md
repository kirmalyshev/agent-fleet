# The fleet protocol, v1

agent-fleet coordinates many coding agents running in terminal panes across a few machines. It answers
two questions: *what is everyone doing?* and *did my message actually arrive?*

Three rules carry the design:

1. **The protocol is an event schema.** Every fact is a typed event in an append-only log.
   State is a fold over the events (`state = fold(events)`), and every view is a function of the
   state. A new feature is a new event type plus one reducer case.
2. **Messages are doorbells; events are the truth.** A prompt typed into an agent's terminal can
   be lost. So the message is an event first (`msg.sent`), and delivery is a second event
   (`msg.delivered`). A lost doorbell is visible as sent and not delivered, and it is retried.
   Two things typed into a pane at once are one line, so a look at a pane and what is then typed
   there are one step (#2714). The host does both under a lock in its memory and under
   `typing.flock` in the data dir, which a coordinator's rotation, another process, takes over its
   look and its Enter and over its look and `/exit`; the kernel frees it with its holder, and
   neither holds it over a turn. The host waits 3 s for it: then a ring stays pending with no try
   counted, a nudge is held back, a restart is refused and a move's `/exit` waits for the next
   pass. A rotation waits 30 s and then fails as for unsent text. A lock file that cannot be opened
   is said once in the log and typed past. A doorbell that waits for the agent to start working
   keeps the file 2 s, by when it is typed. While a spawn briefs an agent, from before it can be
   rung until the brief was taken or failed, no doorbell and no nudge goes to its pane; the mark
   is in the host's memory, so a host restarted mid-brief has none.
3. **Humans are authenticated, agents do not speak for them.** An event whose actor is a human
   may only enter through a human-only channel. The one channel is the board's routes,
   `POST /board/answer`, `POST /board/undo` and `POST /board/task`, behind the shared hub token; `POST /events` refuses `actor.kind = human` outright.

## Topology

```
        agent-fleet hub  (one process: SQLite log, reducer, HTTP + SSE, the only sequencer)
           ▲  events / SSE
           │
   agent-fleet host (one per machine and herdr session) ── herdr socket ──▶ agent panes
           ▲
   fleet CLI (agents) ── local spool when the hub is unreachable
```

- **Hub** (`agent-fleet hub`): appends events, folds them, serves `/state` and an SSE feed. It is the
  single sequencer for the task-ownership writes (`task.assigned`, `task.unassigned` and
  `task.state`). It binds a specific
  address (default `127.0.0.1:7710`) and refuses `0.0.0.0` / `::`.
  Writes that arrive while it commits go into the next commit together, outside its lock (#2649):
  each is checked against those still waiting, but sent to the stream and answered only once it is
  on the disk. `/state` and the board may show one a commit early. A commit that fails refuses
  every write in it and behind it (500, send again), and the hub reads its state from the log anew.
  It then takes no new write (500; an event already in the log is still a duplicate) until a commit
  of its own goes through, tried after 1 s and, if that keeps flapping, up to 60 s apart.
- **Host agent** (`agent-fleet host`): one per machine and herdr session. It publishes presence from
  herdr's push events, reports machine load, memory and disk health, keeps a full local replica
  of the log, and delivers doorbells to its agents.
- **CLI** (`agent-fleet …`): what agents use. Ordinary writes go to a local spool when the hub is down
  and replay later. Exclusive writes refuse instead; the task-ownership writes are exclusive.

The hub is never on a hot path: local locks, builds and merges do not depend on it. Hub down
means degraded visibility, not stopped work.

## Envelope

```jsonc
{
  "id": "01K…",                       // ULID chosen by the writer; replaying it is a no-op
  "v": 1,                              // schema version of this type
  "ts": "2026-01-01T12:00:00Z",
  "type": "blocker.raised",
  "actor": { "kind": "agent", "id": "agent:host1/main/builder" },
  "project": "demo",
  "task": "task:demo/42",              // optional
  "re": "01K…",                        // optional: the event this one answers or closes
  "data": { … }                        // type-specific
}
```

Ids are stable strings: `agent:<host>/<session>/<name>`, `host:<name>`, `human:<handle>`,
`task:<project>/<name>`; an issue's task is `task:<repo name>/<issue>`, so a spawn's assignment and the
agent's own `AGENT_FLEET_PROJECT=<repo name> task add <issue>` name the same task. `<host>` is `AGENT_FLEET_HOST` (default: the system hostname); `agent-fleet host`
and the CLI on one machine read the same setting, so an agent's writes and its presence carry
the same id. `actor.id` must start with its kind (`agent:`, `host:`).

One process's event ids sort in the order it issued them, also within one millisecond. An
`agent.up`'s id can therefore be compared as a session's opening time, as a decoded ULID (either
case), never as text.

`agent-fleet api fold <db> [--since-ms T]` prints the state folded from the events of an event log
whose ULID time is T (unix ms) or later, opened read-only. `agent-fleet api replay <db> --against <binary>
[--days N]` fixes T once (N days back, default 7), folds that window with this binary and with
`<binary> api fold --since-ms T` (main's build), prints the state shapes that differ with a count each, and
exits non-zero if any do. Map keys (agent ids, task ids, slugs) print as `*` and values never print, so
nothing from the log leaves the host. A merge gate runs it on the hub's host for a PR that changes the
reducer; the log is private, so it never runs in CI (#1052).

`agent-fleet api schema` prints the JSON Schema of every event and of the state; it is committed as
[`schema/agent-fleet.schema.json`](../schema/agent-fleet.schema.json) and a test fails when it goes stale.
The schema describes the shape. The rules below are stricter: required envelope fields per type,
allowed writers, ULID ids, `v: 1`, no unknown envelope keys, and a size limit.

## Types (v1)

| Family | Type | `data` | Envelope needs | Written by |
|---|---|---|---|---|
| presence | `agent.up` | agent, host, kind?, state, pane? — the agent is born: its event id opens the agent's session; one older than the session the agent is up in, or was last in before its down, changes nothing. In another pane or program it is a new life, and with no `agent.down` before it, it ends the old one as a down would: what that life was asked, told and delivered, its last report, first cwd, job sessions and rings go; its tasks stay (#1216) | | host |
| | `agent.state` | agent, state (`idle` `working` `blocked` `done` `unknown`), session? (the `agent.up` id it belongs to) — one naming another session changes nothing; one naming none is folded (older writers), bg_job? (its own background shell runs; kept on the agent record, restated by every move; `ps` shows `done (bg job)`; the host sets it on a `done` or `idle` whose screen shows the shell, #853, and reads a resting `claude` agent's screen again, writing the same state when the flag changed, #1221) | | host |
| | `agent.seen` | agent, session (the id of the `agent.up` that opened it), state — the heartbeat of an agent already up in the same pane with the same program; one of any other session, or of an agent that is not up, changes nothing | | host |
| | `agent.down` | agent, reason?, session? — one naming another session than the agent's current one changes nothing, so a late down of an older incarnation leaves the new one up; one naming none takes the agent down, but a scoped token's is refused (#574); one for an agent that is not up changes nothing, so a repeated or late down never releases what was given to the id since | | host |
| | `agent.cleared` | agent: the conversation that was rung is over (its program changed session in place, or its pane is back at a shell), so the tells rung to it have had no ring; written by its host | | host |
| | `agent.renamed` | agent, pane, from?, rule, prev? (rule `succeed` only, see "A successor takes the name") — the fleet, not herdr, set the agent's name (`pane-name-memory`: herdr dropped it when the agent restarted in its pane; `session`: herdr restored an unnamed pane running the last session (`agent_session.value`) of a known agent that is not up elsewhere, kept per host in `sessions.json` in its data dir — a pane back at its shell holds no agent and is not `agent.up`; if it held a known agent the hub had up, by session or herdr name, that is reported once to its lead (the root coordinator's to every up domain lead) as a `BLOCKED` with the `herdr pane run` command that resumes it, nothing started; `adopt`: `agent-fleet adopt <pane> <name>`, which the pane's host registers as an `agent.up` and takes the pane-id record down, reason `adopted as <name>`; `rename`: `agent-fleet rename <agent> <new-name>` (#711), see below); written just before the `agent.up` (or, on a re-listing, `agent.seen`) that carries it; the role held by `from`, and every role whose lead is `from`, move to `agent` | | agent, host, human |
| | `host.health` | host, disk_free (worktree volume), disk_total, agents, machine? (load1/load5/load15, cores, memory_used/memory_total, swap_used/swap_total), disk? (the statvfs sample time and cached `dust` breakdown; a cache entry carries `agent` when a spawn proof attributes it; a report with no `breakdown` and the `breakdown_at` of the one before leaves the list out, and the fold keeps the one it has; with a new `breakdown_at` it was measured and is empty: #1526. A host leaves it out only while the hub accepted a report with that list itself, not from the spool, under the event stream still followed now, less than 30 minutes ago), repos[]?, claude_untrusted[]? (sent, empty or not, by every host that can read its home and its connected repositories, absent otherwise; those of `repos` whose checkout Claude Code would ask to trust, "Is this a project you trust?", for one of the repository's claude review profiles (a profile another names as its `review`), or whose fleet.toml does not load: the checkout itself (its path or its real one) not trusted in the `.claude.json` that profile's pane reads; Claude takes a worktree's main checkout by that exact key only, so a trusted folder above the checkout does not count; a worktree under a trusted folder of its own is trusted too, which the list does not see, so it may name a repository Claude would not ask about, never the reverse; a report with no `repos` and no `claude_untrusted` does not know its repositories, as the one a host sends while it starts: the fold keeps both as reported before, and from that start report, which has no `disk` or `stats` either, the agent count too, #1332), numbers_apart[]? (those of `repos` whose forge numbers issues and pull requests apart, so `name#n` is the issue there and `name#pr<n>` the pull request, #2141. Empty says none of them; absent says nothing and changes nothing. A host says it of the repositories whose `[forge]` entry names a OneDev server, and sends it empty only once one it had said is no longer. `name#pr<n>` is read as a pull request on every forge), stats? (the host's own vitals and counters since its start; `recent`? lists what failed behind `ring_failures`, `herdr_errors` and `write_failures`: at most 10 `{at, kind, subject, text, recovered_at?}`, newest last, in the host's memory, plain words only, never the text of a message, a screen or a multiplexer's answer; `subject` is the agent's short name, else the pane, event type or host task that failed; a repeat of the same kind and subject (for herdr, of the same `text` too) replaces its earlier entry; `recovered_at` once a later ring of that agent, or the same herdr call for it, ended well, never for a write; when an agent leaves its pane, its ring and herdr entries without `recovered_at` are dropped, #1353), commit? (the commit its binary was built from), behind_since? (since when its 5-minute fetch has found `origin/main` ahead of that commit; every minute; a host that follows `main` counts neither the time after its last update that holds the next one (1 hour or 5 min) nor the time tells hold one, #3019, #3081), renames? (`true`: the host follows `agent-fleet rename`, #711; absent from older hosts, whose agents the hub does not rename), succeeds? (`true`: the host follows a successor that takes a name, #1356), scanned_at? (when its last worktree scan began; sent after that scan's `worktree.state`/`worktree.gone` events, so a tree missing from the fold is gone: #801. Sent by every host that scans; absent only when no scan has had every repository answer), heavy_running? (how many jobs of the machine's heavy queue run, #1646; each report replaces it, one without it clears it; sent with each full report by a host whose machine has `[heavy]`, counting the running marks whose process is alive with the recorded start; absent when the marks cannot be read, and from the report a host sends as it starts), heavy? (`{running: [{pid, since, cwd?, scope?}], next?}`: the 20 oldest running jobs of that queue (`heavy_running` counts them all) and why the oldest waiter does not start, #2598; `scope` is the program and, for a known few, its subcommand; each report replaces it, one without it clears it; a host whose queue files cannot all be read sends none. `ps` and `doctor` name the running jobs from it, else only the oldest, which the `heavy` resource holds), homebrew? (`true`: its binary was installed with Homebrew, which alone updates it, so `doctor` says `brew upgrade agent-fleet` in place of `self-update`, #1834), with_cleanup? (the connected repositories whose default branch has cleanup scripts, so the board offers to write none, #1902; absent: this report did not look, and the last answer stands. The host looks every 5 minutes at `origin/HEAD` for `.agent-fleet/clean.sh` and `left.sh`, filled in, fetching a repository that lacks them (after a failed fetch, not again for an hour); the board asks only the hosts of the repository's row that report), programs[]? (`{kind, source}`: the agent programs the host knows, `source` one of `built-in`, `shipped`, `local`; sent with the start report and each full one, a report without it keeps the list before, #2007), rotate_refused[]? (`{agent, why}`: the leads there that are due to hand themselves over and are not asked, as the handover would be refused, #2791; empty: none; each report replaces it, one without it clears it. Read now, written by nothing yet), held? (`{release, commit, since}`: the release its `[update] hold` keeps it at, [a held release](#self-update); each report replaces it, one without it clears it. Read now, written by nothing yet) | | host |
| | `agent.usage` | agent, rss_kb?, cpu_pct?, procs?, cwd?, session? (the `agent.up` id the sample is of; one naming another session changes nothing, one naming none is folded), context_tokens?, context_session?, behind? (#1968: `{running, installed}`, the versions when the agent's program runs an older one than the one installed for it; absent when it does not or that cannot be told; the host's scan sets it and each taken sample replaces it. `ps` lists them under `BEHIND`, `doctor` as `behind` findings; `doctor` looks at its own machine's agents itself, over what the samples say) (#458: the program's live context size and its own session id; a taken sample with them sets `State.context[agent]`. The size is one incarnation's: a re-up of the same life (a host restart) keeps it; a new life (another pane or program, or an up after a down), an `agent.cleared` and the agent going drop it, and for the snapshot freshness (10 min) and a minute (`State.context_dropped[agent]`; #855: a session Claude keeps across `--resume` is no longer refused) a sample whose `context_session` is the dropped size's is not taken. The host sends both from the agent's statusline snapshot, the file `<data dir>/claude-context/<agent id>.json`, if written in the last 10 min; that file is keyed by agent id, not by session, so after a handoff or `/clear` it can still hold the predecessor's size until the fresh session's first statusline, which is what the refusal covers. `ps` (a `CONTEXT` section) and `doctor` (a `context` finding, for the coordinator and domain-leads alone, past the `rotate_at_tokens` that holds for each) also read this host's fresh snapshot of an agent the wire has no size for, unless its session is the dropped one) (each scan) | | host |
| | `agent.role` | agent, level? (`root-coordinator` `domain-lead` `implementation-lead` `implementer`; absent `level` removes the role), lead?, domain?. The hub refuses the root-coordinator level for an agent that does not hold it, and a `spawn.requested` at that level, while a root on ANOTHER host is up or asked for and that host was heard of in the last 3 minutes or never (#2494); the fold takes both, and nothing is ended. One on the same host is left to that host | | agent, host |
| machine | `worktree.state` | host, path, repo, branch?, head, unpushed, dirty, dirty_submodules? (of dirty, moved submodule pointers), files[] (only what still differs from the default branch), last_commit, in_main?, herdr? (a linked worktree under herdr's worktree directory: `[worktrees] directory` in its config, default `~/.herdr/worktrees`) (on change; none for a tree whose git does not answer or that has no commit yet, whose last record stays. The default branch is origin's, else `origin/main`, else the branch the main checkout is on; a tree with no commit in common with it is not `in_main` and lists what it has and the default branch has not so) | | host |
| | `worktree.gone` | host, path: a tree `git worktree list` no longer names (a `worktree.state` not newer than it does not bring the tree back) | | host |
| | `worktree.retiring` | host, path, by, at, agent? (a retire owns the tree: until `worktree.retire_ended`, a successful `spawn.result` for a spawn that claims `path` or names `agent` is refused, and the host launches no spawn on it; written only by host `host`, which is `by`; `at` is the attempt) | | host |
| | `worktree.retire_ended` | host, path, done (true: removed; false: kept), at (the `at` of the `worktree.retiring` it ends: an end of another attempt, or from another host, is refused) | | host |
| | `worktree.procs` | host, path, procs, rss_kb, cpu_pct, names[], pids[], orphaned, read_at? (each scan; `procs: 0` once when they end; on macOS the working directories come from the scan's `lsof` read) | | host |
| | `agent.quota` | host, kind, windows[] ({name, used_pct, resets_at?}), plan?, exhausted, read_at (each minute, when anything but `read_at` changes) | | host |
| resource | `resource.taken` | host, resource, pid, started?, cwd?, scope? (for `heavy`, a job's command line without its arguments: the program and, for a known few, its subcommand, #2663; for another lock, its runner's label), agent? (whose it is by the marks of its process: that agent alone is charged for it, through a rename and a handover, though another's job also keeps the agent whose own tree it runs in from being retired; absent, whoever's tree `cwd` is in, #3066; read only, no writer yet; `host.health` has it on each running heavy job too), since (`started`: the seat's process start — a later process under a reused pid is a different seat; a take or wait naming a seat a newer event of the same attempt already superseded folds nothing) | | host |
| | `resource.waiting` | host, resource, pid, started?, cwd?, scope?, agent? (as in `resource.taken`), since | | host |
| | `resource.released` | host, resource, pid?, started?, since? (without `pid`: nobody holds or waits; `started`/`since` name the released seat — a release of an earlier process attempt or an earlier seat of it clears no seat taken since) | | host |
| | `resource.limit` | host, name, resources[], max, until? (empty `resources` removes it) | | agent, host |
| safety | `kill.refused` | host, pid, name, reason | | agent, host |
| | `pane.refused` | host, pane, agent, command (the herdr verb, `herdr pane send-text`; nothing of the target or the text, #2663. An older writer sent the whole argv) | | agent, host |
| | `watch.reported` | host, name, ok, line (a host's latest read of a watched log or unit; the newest per host, repository (the event's `project`) and name wins; folded only when the actor is `host:<host>`; written by `[chores.watch]`) | | host |
| | `lead.declared` | host, leads (each: repo, agent, profile, brief) (#1265: the standing leads the machine fleet.toml `[leads]` of `host` declares; the whole set replaces that host's earlier one; a repository another host already declared stays that host's (the first claim) until that host has sent no health for 24 h; an unchanged lead keeps its slot, a changed one keeps its holder and ends a stop, and another agent name takes the lead once nobody holds it: the holder keeps it while it runs, and then the new name is started, also after a retire; a new slot is held by the declared agent, or by the domain lead that host already spawned for the repository; folded only when the actor is `host:<host>`; written when the hub's set, compared by repository, differs from the file) | | host |
| | `lead.stopped` | host, repo, why (#1265: the declaring host stops starting a lead that was started 3 times in 60 min, or 6 times in 24 h, and is missing again; it holds until the lead comes up or its declaration changes; folded only when the actor is `host:<host>`) | | host |
| task | `task.created` | title, url? | task | agent, host |
| | `task.renamed` | to?, title? (`task rename`: `to` the new id `task:<project>/<slug>`, same project; at least one of the two). The hub refuses it while no host, or not every host that reported in the week before the event, has said `renames: true` (an older replica skips the event and keeps the old slug), a task that does not exist, a `to` that exists or that any record names, a slug with a `:` or a space, and an owned task's rename by anyone but its owner, the owner's lead chain or the root coordinator. The fold moves every record naming the task (state, handoffs, blockers, asks, deps, owner) to `to` and keeps `renamed[old] = to` | task | agent |
| | `task.assigned` | agent, lead?, expect? ({seconds, source}) — **exclusive** | task; a handoff takeover carries `re` = the assignment it takes over, and a reclaim of a finished task carries `re` = the terminal state it reopens, once that event is a logged event | agent, host |
| | `task.unassigned` | reason? — **exclusive** | task, `re` = the assignment it releases (legacy writes may lack it) | agent, host |
| | `task.state` | state (`submitted` `working` `input-required` `completed` `failed` `canceled`), reason? (why, when the writer is not the one whose work it is, #2576; of an end, what is left: `all`, `all, no code: …`, `rest: …; due …`, `given up: …`, #3172, kept as the task's `reason` until it is claimed again) — **exclusive**. A task that has ended takes one more kind: its own outcome again, `re` = the `task.state` that ended it, `reason` beginning `said after the end: `, from who may end it. It replaces the kept `reason` and moves nothing, and whoever counts ends skips it; a hub from before refuses it. A state that ends the task resolves its open blockers, also on a replay of an older log (#1222). | task, `re` = the assignment it reports on (legacy writes may lack it). | agent, host |
| | `task.record` | state (`open` `completed` `not_planned`), at — what the forge says of the issue or pull request that is the task's record, which the task's own `task.state` does not say: an agent may close its task with the issue open (#2573). `at` is when the forge says it came to that state, else when the writer asked. The fold keeps one value on the task, none read as `open`; any state follows any by date: a later word stands, a repeat included, an older one changes nothing. A task whose link changes (a url given to it, or a new id where the id is its link) drops the value, and a task nobody wrote of is not made. Written by the record pass for the open tasks it asks about, before the `task.state` that ends one, and for closed tasks with no end here in the slots those queries leave free (newest closed first, then the one asked longest ago; one the forge could not be read for waits a day), only when it changes the value (`open` only over an end) and only while the task has the link that was asked about; an end the forge gives no date is not written. | task | host |
| | `task.assessed` | kind?, rule_kind?, repo_times?, alike_times?, kind_times? (each `n`, `usual_s`, `slow_s`), alike? — what `assess` said of the task when it was given out, and the kind its writer gave; the last kind given counts. No title, no text. The fold keeps nothing of it: `assess` reads it off the log (#2198). Written by `spawn` (with `--kind`, when given) and by `assess --correct` (the kind alone) | task | agent, human |
| | `task.dep.added` / `task.dep.removed` | on (task is blocked by `on`) | task | agent, host |
| blocker | `blocker.raised` | what, owner?, unblocks_when?, agent? (#2576: the agent somebody above it, or a person, keeps at rest on purpose; on an event with no task. From anyone else, or with a task, the fold keeps nothing. An agent has one such word: a later one takes the place of the earlier, and an older one that comes late, or after a task given since, changes nothing. It ends at `wake_at`, or after 7 days when it names none, with a `blocker.resolved`, with a task given to the agent after it (it does not come back when that task ends), or with the agent. Until then an agent at rest reads as `held` in `ps`, `doctor`, on the Agents page and in the goals, its lead gets no `IDLE` of it, and the cleanup by itself does not retire it; a `retire` its lead asks for goes on. It explains the rest alone: an unread tell, `CHANGES`, a question, a lost login, a spent limit, an error or a hang is told as without it, and an agent that works is not `held` by it. After it the agent is one at rest like any other. Read only: nothing writes it until the hub and every host read it), wake_at? (#183: when the hold ends, an instant; `block --wake-at` sets it; the host tells the agent `WAKE` then, once for each hold and wake time (the hold keeps who was told and for which time, `woken`, so a new time or a successor is told again), rings its lead `HELD` only if it is still idle after, and rings nothing before), pid?, started? (`pid`: a process on the raiser's host it waits on, `started` when that process started). `agent-fleet tell <x> BLOCKED` to the root coordinator or a lead writes one too, before its tell: what = the text, owner = the recipient. Such a question is answered, and holds nothing, once the asker's own lead chain (or the coordinator where it has no lead) told it something since; anybody else's letter answers nothing (#2714). A task reads blocked, in `doctor`, on the goals page and on the board, only by a blocker not answered so or by an unfinished dependency (#456). A question the agent put to its lead (raised by it, owned by the lead) is answered once the lead told it something since: it holds no ring, whatever its `wake_at` (#1225). | task | agent, host |
| | `blocker.resolved` | note? (the raiser's host writes one once the blocker's `pid` is gone or started at another time). `unblock <id>` writes one for an open hold. For an id that ended (a `blocker.resolved` names it, its task has ended, or it was a word that an agent rests) it says `already ended`, exits 0 and writes nothing. Any other id, also of a hold that a restart dropped and raised anew, is refused with the caller's open holds and the line that ends each (#3339). With the hub out of reach it writes as ever and says that it could not check | re = the raise | agent, host |
| question | `ask.raised` | question, options[], recommendation?, context?, cause? (`<cause>@<host>`: the root's host's escalation of a stall only a person can clear, see Slow work; `cleanup:<reason>:<owner/repo>@<host>` is instead a host's offer to have a repository's cleanup written (#1891): the slow pass neither withdraws it nor rings it as an escalation, and it blocks no work; no host raises it yet; `ownerless@<host>` is a host's card of worktrees nobody owns and `ownerless@<host>/before-fleet` its one card about those from before the fleet, both treated the same way, see Worktrees nobody owns), note_options[]? (the options sent only with the operator's note: the board opens a text field and never sends one bare), not_urgent? (the card sits under "Not urgent"), lead? (the agent id of the lead who runs the work the question is about) and reference? (`owner/repo#n`, the work; its task names the lead when `lead` does not), rule? (the name of the rule by which this is the operator's decision) and why? (one sentence: why it applies here) (#1741). `agent-fleet ask` takes them as `--rule` and `--why` and, for a question to the operator, raises nothing without both or with a `rule` that is not on its list (`decide.rs`, #2725; in any case, written as the list has it), printing the list and the command to run again, with `other` in place of a name it does not know; one for a lead needs neither and may have any. No reason given is judged. The hub and the fold take an ask without them, and with any `rule`: an older program elsewhere, and a host, write their own names. The card says `Why you: <rule>. <why>`, or `Why you: not given` (an older CLI, a `tell ASK`). A host's escalation carries its own, addressee? (the agent the question is for, a lead's id or `coordinator`; absent: the operator) passes? (the ids of the questions a card to the operator passes on) (#1750) and merge_yes? (`{option, merges: [{repo, pr, head}, …]}`: the one option that is a yes, and to which merges, each at its full 40-hex head; written by `ask --merge-yes`, #2898, see the merge cards under **Who says yes to a merge**), builds? (`{option, issues: ["owner/repo#n", …]}`: the one option that is a yes to work, and to which issues; read, no writer yet, #3172, see **Agreed work**). `agent-fleet ask` sets `addressee` on an implementer's question (its lead, or `coordinator`; none when its lead is a person), `tell <x> ASK` sets `addressee` to its recipient (#2352), and `ask --passes <id>` sets `passes`. When the card is answered the hub answers the questions it passes on in the same transaction, again for a changed answer, and tells each asker. A question for an agent left unanswered rings that agent again, then the root coordinator, once each (`STILL-WAITING`, `re` = the ask), each after a term of the host's waiting time, see **Reminders of a question**. A question with an `addressee` waits on it while it is up, else on the root coordinator, else on the operator, computed and never stored, and shows in the Inbox and the digests only in the last case. A card passes on only open questions its writer may answer, one card for each. Each `/board` inbox item names who runs that work now, after renames and handoffs, as `lead: {agent, title?, url?, reference?}`, and has no `lead` when the ask names none. Where the card has "Send it back: <name> decides" (#2881: an agent asked, under a rule a chat may answer too, `decide::chat_may_close`), `send_back` is who then decides: an implementer's lead as it runs now, else the asker, and with that one gone or stopped on its account the next one up (the tells name the same one); absent otherwise. `GET /board` adds to an item `goal: {id, text}`, the goal of its task, and `rules`, its project where the Rules screen answers, and to a goals board project `rules: true`. No writer sets the first two until every host reads them (#1239). An item whose asker is down, with no agent that is up in its place by a rename or a handoff, has `gone: {to?, finished?}`: who the hub hands the answer on to, and whether the ask's task has ended. `agent-fleet ask` refuses a question over 300 characters; the hub takes any length. A command the operator is to run is a line of `context` that starts with `$ `: `$ <machine>: <command>`, written by `ask --run <command>` (repeatable; `--run-on` names another machine), or `$ <command>` by hand (#1641). The board and the tui show it apart; the board gives it a Copy button. `ask` refuses a command over 1000 characters (a line of facts holds 280) or with a control, format, default-ignorable or non-plain-space character; the board shows such a character if an event has one, and offers no Copy. `ask` also fetches every http(s) link in the question, context (outside commands and backticks) and options (HEAD, falling back to GET, 3 s per request / 6 s per link, skipping local paths and `claude.ai`) and refuses the card when one answers 4xx/5xx (other than 401/403/429), fails to resolve, or times out while another remote link answered (or on loopback), naming the link and reason; the refusal says how to pass a link only the operator can open: in backticks, saying where it opens, which is not checked; a `github.com` link that answers 404 anonymously is checked through `gh`, and 401/403/429 or an unverifiable `github.com` link raises the card with a note that it was not checked; on a network failure of the asking host itself (no route, offline DNS failure, or every remote link timing out with no answer), the card is raised with a note that links were not checked (#2351). It writes `lead` and `reference` (`--lead`, `--ref`); by default the task's issue and the caller's own lead (the caller, when it is a lead; the task's lead, when it is the root), and only `--ref` leaves `lead` to that issue's task. When none of these names a lead, it names the caller and prints a line saying so; an ask is never refused for a missing lead (#1252). `agent-fleet tell <x> ASK` to the root coordinator or a lead writes one too, before its tell: question = the text, context = the tell's recipient and ref (#456), `addressee` = the tell's recipient (#2352), and the tell's text ends with the `agent-fleet ask answer <id>` / `--passes <id>` note, so the recipient answers it or passes it on to the operator. Both take the open task the tell's ref names when the sender owns it or leads its owner, else the sender's one open task, and write nothing when that is not exactly one task, nor when an earlier tell of that kind from the sender raised the same text on that task (for an ASK, to the same addressee) and it is still open (the tell then names that one's id). An ask raised any other way (`agent-fleet ask`, another question) is never reused or named. A tell to a plain worker raises nothing. A failed raise sends no tell; the tell stays the doorbell goal_yes? (`{option, goal, proposal?}`: the one option that is a yes to a goal or to new words of it) is read, and the hub takes it from no writer yet (#3306). | task (none on a host's escalation) | agent, host |
| comms | `msg.sent` | to (an agent id, or `coordinator`), kind, ref, text, closes? (a host digest, `DEADLETTER` or `UNREAD`, or the hub's `STILL-WAITING` or `UNANSWERED` about more than one question), group? (a broadcast), answer_by? (a time by which the sender needs the answer, #2967: every reader takes it, nothing writes it yet, as an older binary refuses the field). `kind` is a free string on the wire; readers classify it through one list, `event::TellKind` (#456), where a kind it lacks is `Other` and means what it did before. `tell` and `broadcast` send only an agent's kind (`TellKind::is_agent`: READY, DONE, MERGED, REPORT, RETIRE, OPEN, FIX, ACK, INFO, FYI, NOTE, ASK, ANSWER, DECIDE, BLOCKED, HANDOFF, REVIEW, GO, CHANGES, QUESTION, STOP, HOLD), in its upper-case wire spelling, and refuse another; the rest (host notices, digests, dead letters, TICK, the tick's CHECKS, the hub's APPROVED and UNANSWERED, `orphan-pr`, `CARD`, `HIGH-LOAD`, `BACK`) only the fleet writes. The hub refuses (403) a `CARD` from anyone but a host. STOP and HOLD, the merge brake, and the tick's CHECKS of a red branch (the only CHECKS the root is sent) bypass the root's digest like BLOCKED, ASK and CARD, and `agent-fleet merge` refuses a PR while one to the caller (or a role it holds) whose ref is `<repo>#<pr>` is unread (#855): it looks before its checks and again, on a fresh state, right before it merges, and merges nothing when that state cannot be read (#2714). `HIGH-LOAD` bypasses the digest too: while a job of the machine's heavy queue runs, a host that for 60 s has a 1-minute load over 3 a core with memory short by the queue's own floor, or over 8 a core, writes it once per job to the job's owner (the agent in whose tree the job was started) and to `coordinator`, ref `heavy:<pid>`, with what it measured, which of the two it was and the job's processes (it stops nothing). The hub refuses (400) a `to` agent id the log never had in any field of any event (#456); an agent the fold has since pruned is not refused, and its tell dead-letters as before. The hub refuses (409) a host's `IDLE`, `HELD` or `UNMANAGED` ring, and a rule-made `retire.requested` (`auto`, `task_ended`, `review.recorded`), for an agent that is not up, or (not `UNMANAGED`) that works or is past the stretch the event's `re` names — the fold's own guards, run before the append (#742) | re? (a `DEADLETTER` or `UNREAD`: the tell; the hub's `STILL-WAITING` or `UNANSWERED`: the question) | agent, host |
| | `ask.answered` | answer, approve?, approves?, msg, rule? and why? (the row of the table of who decides what by which the answerer decided, and one sentence why; `agent-fleet ask answer <id> "<text>" --rule <row> --why "<sentence>"` writes them, both or neither; the command takes as `--rule` only a name of the lead's rows of `src/decide.rs`, the fold takes any string, #2823), avoidable? (the asker should have answered this without the operator; absent: not said, neither yes nor no, #1741; `POST /board/answer` takes it as `avoidable`; the board and the tui send `true` only with "Send it back" (answer `Decide this yourself`, `approve` false whatever the post says; who decides (`send_back`) is told so: the asker in its answer tell where it decides itself, else in a `DECIDE` tell beside the asker's, which says to wait, or in the answer tell where the asker is gone; a passed-on question's `ask.answered` holds `Sent back: <name> decides`, also `avoidable: true`) and none with any other answer; before #2881 its cards sent a tick that was on until taken off; other clients send none; on a re-answer the same answer and `approve` with another tick is not a duplicate, one without a tick is; a host's escalation takes none). On a card with `merge_yes` the hub sets `approve` itself, whatever the post says: true for exactly the marked option, false for anything else, the option with a note behind it included (its tell then says that it approves no merge yet) (#2898) — the operator's via `POST /board/answer`, or an agent's for a question whose `addressee` it is, or as the root coordinator (#1750): never the asker's, never an approval, only the first answer, and never for a question without an `addressee` (a card that passes others on is one) or one passed on. The hub refuses any other and the fold ignores it. A person may answer a question with an `addressee` at any time; the hub then also tells the agent it waits on (an `FYI` in the person's name, once), so that it is closed for it too. One its reminders raised tells the project lead as well, and one they escalated the coordinator and the project lead. Via `POST /board/answer`; on an already-answered ask it replaces the answer (the fold keeps the newest, the ack restarts on the new `msg`), when the post names the held one in `replaces` — a repeat of the held answer and `approve` is a duplicate (the held tell's id back, nothing appended) and a different `replaces` is `409` `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). | re = the ask | human, agent |
| | `ask.withdrawn` | reason, answer? (what the operator answered in chat, a record that decides nothing, `ask withdraw --answer`, #1741), standing? (bool, with `answer`: that answer holds from now on; `--from-now-on`, and `false` without it, #2584), quoted? (bool, with `answer`: that answer is the person's own words; read, no writer yet, #2584) — drops the ask unanswered, it decides nothing: only the asker, an agent on its lead chain, or the root coordinator, and for a host's escalation any host or the root coordinator, and for one about a PR's review rounds also a lead of that work (403 otherwise; 409 when already answered or withdrawn), `agent-fleet ask withdraw`. Without an `answer` it is also refused (409, "is being answered: retry in a few seconds") while an answer to the ask is in its Undo time (#2898); a log that has such a withdrawal folds it. With an `answer`, the hub writes in the same transaction an `ANSWER` tell (never `APPROVED`) to the agent that raised the ask, when the writer is someone else, and to the asker of each question the card passed on, one tell an agent: the words, as the writer reports them (#2173). An `answer` written by another agent than the asker is also refused (403) for a card that waits for a press on the board (#2173): one with a command to run, one from a host, or one whose rule is not `my lead cannot decide this` or `product choice` (so a new goal, merge approval, deploy, money, deleting, sending outside, access or login, personal or customer data, fleet settings or guards, an unknown rule and none all wait). A question that waits on an agent is no such card, and a question passed on is judged by the card that carries it. The refusal says so, and `ask withdraw` adds `answer it on the board: agent-fleet ui`, with `--instance` for a named fleet. Without an `answer` it is withdrawn at any other time | re = the ask | agent, host |
| | `answer.held` | answer, approve?, replaces?, press (the page's id of the press), until, avoidable? (the tick of `ask.answered`, held with the answer and sent with it, #1741) — **`human:board` only**, via `POST /board/answer` with `hold` (#1269): the answer is saved and not sent; at `until` the hub writes the tell and `ask.answered`. Folds onto an open ask, or an answered one whose answer `replaces` names; refused while another is pending | re = the ask | human |
| | `answer.undone` | held (the `answer.held` id) — **`human:board` only**, via `POST /board/undo`: the ask is open again, or has the answer it had before. Folds only for the pending answer it names and only before its `until` | re = the ask | human |
| | `msg.delivered` | to, observed, rung?, attempts?, session?, taken? (the ring is proven taken, so `hook unread` acks the tell and names it in one line; set by the host for a mailbox doorbell read at a tool call, and for a ring typed into a pane that was not busy whose program then reported a `prompt` naming the doorbell; never for a queued ring. The fold ignores it when a compaction, a `context_reset` or a new `agent.up` came after `rung`, #811) | re = the send | host |
| | `msg.read` | — (a second one for a tell already read is acknowledged as a duplicate and not logged, #456) | re = the send | agent (the recipient) |
| | `handoff` | to, next, done?, evidence[], learned? | task | agent |
| spawn | `spawn.requested` | name, agent, host, session, repo, issue?, branch, profile, brief, class?, estimate? and role? (the kind of work, how hard the requester judged it, and the role the agent was started in; `spawn` writes them and a handoff carries them on, #2823), level?, lead?, worktree?, in_place?, replaces?, takes_name? (the new agent takes the name of the one it `replaces`; #1356), expect? ({seconds, source}), mcp? (MCP servers to keep, by exact name; #1271), why. The new agent's lead is `lead`, else who asked; a root coordinator has none unless `lead` names one | re? (a `spawn.queued`: this is its retry — the request is the entry's `started` close, and one naming a `Left` entry never existed) | agent, host |
| | `agent.adopted` | agent, repo, profile, worktree?, branch?, lead? — an agent somebody started by hand joins the fleet (#1382). It folds as an answered spawn (`State.spawns`, `adopted: true`), so its `READY`, one sent before it too, starts a reader and every check sees its work; `lead` gives it a role when it has none that names one. The hub refuses (409) it for an agent that is not up or has a spawn record that did not fail, for a `worktree` that is a main checkout or another live agent's, for a `lead` that is no lead or not the one its role names, and from an agent that is neither itself, on its lead chain, that `lead` nor the root. The fleet never retires or hands off an adopted agent on its own (its lead gets the `HANDOFF?`), and never removes its worktree: that is no tree the fleet made, so once the agent is gone the adoption proves no process left in it an orphan; `ps` and the board mark it `adopted`. `agent-fleet take-in` writes it (#3075), and a host for a taken chat (#2193). That command refuses the agent itself, which the hub does not: its lead, the coordinator or a person agrees there that a later handover closes the pane, and only a person where the profile may ask less than the running program does. With no `worktree` the handover's `spawn.requested` has `in_place` and no `worktree` either, and its host starts the successor in its own checkout. The first handover to another profile that may ask less, by `--to` or by the fallback, is a person's too. The replaced pane is left open when its prompt line holds text that was not sent or cannot be read. `force_lead_handover` never takes an adopted lead, and a taken chat is not handed over | | agent, host |
| | `spawn.started` | agent, run — the host began the request and will run it, written before it touches a worktree, pane or agent; `run` is the host process. Folds only from the host the request names, once, before an answer. A request an earlier host process started and that is unanswered when the host restarts is adopted and answered ok when its agent is already up and was seen `working` since the start (its pane from herdr; its worktree from the request, else the one tree this start marked, else the request branch's; `branch` from that fresh tree when it is on another than the requested one, and none when it cannot be read), and the success then does what any success does (role, tasks, closing a replaced agent); while a retire owns that tree it waits for the retire to end. An agent that is up but not provably briefed, or whose pane or tree cannot be proved, is answered failed 15 minutes after the start, and left running. What the running host process itself ran and has no answer for is adopted only once it is 15 minutes old, when nothing of it can still be on its way. A request with an up agent and no start of any run is adopted the same way, and its agent must also have come up after the request, be in the pane it reports, inside the tree the request gives, and be named by no later request; it is answered 15 minutes after the request. An adoption a retire holds is answered failed after 15 minutes of waiting, one the hub refuses at once. `retire` of a reviewer in its author's tree whose spawn was answered failed closes its pane only on the same proof of pane and tree (#2437). A reviewer that came up before that request is proved another way: the newest earlier spawn of its id answered ok names the pane it reports, nothing (a retire, a handoff) has ended that incarnation since, no other agent reports that pane, and the multiplexer shows it there, in the author's tree. On this way alone the pane also stays when the agent is working, its input box holds unsent text or is not on the screen, a background shell of it runs, or the screen cannot be read. The tree is never touched; a refusal says that a person looks at the pane and closes it, and the cleanup does the rest. With no agent up, and only once the start is older than the longest spawn step — the ready hook's 15-minute cap, with margin; a younger one could still be a live overlapping host process inside it, nothing stopping two host processes running at once — it is handed back what the cut-off attempt took, through the same undo a spawn that failed in process uses and never anything not proved the attempt's own: the pane only when the mux shows it named for the agent with no agent running in it (a live agent is adoption's or the operator's) and its shell began at the start or after it (2 s of slack for a coarse clock, #2851), the workspace only the one the spawn's label names, with every pane's shell born since then (a multiplexer that tells no shell pid keeps both), or, on a proved fresh tree, the mux's window on that tree, and the tree and branch only for the one tree whose spawn marker names the agent and was written since the start, with the branch that tree is on (no start recorded, or two such trees, proves none) and no up agent works inside, under the ordinary uncommitted-work guards — a handoff's branch is the replaced agent's work and is never deleted, a borrowed or in-place tree never touched. What cannot be proved stays, the answer naming it, and the request is answered `host restarted`, never run again (an unfolded reject answer is retried as `spawn.result` says); one no process started is run. A host that dies after its ok answer and before the role and task writes leaves them to its next process, which fills, once, what is missing for spawns answered in the 10 minutes before it started (a handoff: the role only, #1225). | re = the request | host |
| | `spawn.result` | agent, ok, pane?, worktree?, error?, branch?, model? — `model` is the one the host started the agent with, the one thing of its profile told here; `running_on` of `/board` says `started with <model>` for the agent that was up by that answer, while no model was counted for it; read now, no host writes it yet (#3258). `branch` is the one the spawn used when not the requested one; readers prefer it to the request's; `None` when it is the requested one and on a failed answer (#1219). folds only from the host the request names, for the agent it names, except that a failed answer from any other host folds when the named host's last `host.health` is older than the request and more than 3 minutes older than the answer (the host is down and cannot answer; its own later ok still corrects it to up; a live host writes it for an unstarted request whose host has sent no health since before the request and for 10 minutes, #109); the spawn table (`spawn_next`) refuses a second answer, except that an ok after `expired` or a failure is a correction to up. Because replica order is not causal, an answer that folds before its request is held, and the held answers apply through the same table, in order, when the request lands. A failed answer is one recorded attempt in the host process's memory: its first send rings `SPAWN-FAILED` whether or not the answer is written, and while no result for the request folds the host re-sends it after 1 min, then 2, 4, 8 and every 15 min after that, ending after the 8th send with one log line. A capped reject leaves the request open; the cap is seen only in the host log. A hub verdict that refuses the answer itself is logged once and ends that request's retries. A restart loses the attempt count and ring marker, so a restarted process may ring once again; `spawn_next` still refuses a duplicate answer | re = the request | host |
| | `spawn.queued` | target, args, host, dir, reason — a spawn refused for the host's load, disk, memory or swap limit, kept for `host` to retry. The entry is one state machine: `Waiting` (tries so far) → `Trying` (the `spawn.retry` attempt) → `Left` (the outcome and whether the requester was told); a `Left` entry is kept a day, like an answered spawn | | agent, host |
| | `spawn.retry` | attempt — the entry's host claims attempt `attempt` before it runs it; a host that stops mid-attempt leaves the entry `Trying` (retried after the claim goes stale), never an unwritten retry. An attempt no newer than the last one claimed is refused. The retry runs in the host's session | re = the `spawn.queued` | host |
| | `spawn.unqueued` | outcome (`started`, `dropped`, `expired`, `failed`), detail? — the entry `Left` the queue; `dropped` only from its requester, the rest only from its host. `started` is normally the retry's own `spawn.requested` closing it (`re` = the entry); a `spawn.unqueued` `started` closes only an entry with no `spawn.retry` claim; `expired`/`failed` leave the requester a `SPAWN-FAILED` tell (`re` = the entry) that marks the entry `told` when it folds | re = the `spawn.queued` | agent, host |
| | `retire.requested` | agent, host, decide?, rule? (set when a rule asked: `idle.auto_retire`, `idle.task_ended` or `review.recorded`), replace_lead? (the reason a standing lead may be replaced) — the agent's host runs `retire` itself | | agent, host |
| | `retire.result` | agent, ok, outcome? (`retired`, `stashed`, `kept`, `gone`, `refused`, `expired`), text — folds only from the host the request names, for the agent it names, once (a removal also replaces `expired`) | re = the request | host |
| | `restart.requested` | agent, host, mcp? (MCP servers to add, by exact name; #1271), widen? (`from`, `to`: permission levels, #2894; read now, written by nothing yet: a host that reads it refuses the restart and does nothing) — `agent-fleet restart`: the agent's host ends its program and resumes the same session in the same pane. Folds only from who may: the agent, its lead chain, the root coordinator, or a host actor (a person at a shell). Refused before anything closes when the multiplexer would not start the program under the agent's name (herdr and a pane-id name, #2512) | | agent, host |
| | `restart.result` | agent, outcome (`restarted`; `refused`: the agent was left as it was; `failed`: it did not come back), text (where a codex's own resume and prompt proved it back, and not herdr, it says so; the command to recover stands in it only when the pane's shell is alone in its foreground) — folds only from the host the request names, once. A restart writes no `agent.down` or `agent.up`, so the agent's session, role, lead, tasks and keeps are untouched | re = the request | host |
| | `giveup.requested` | host, path — a give-up of a tree with no owner, asked of the host the tree is on (#1830); that host checks the event's actor as for `retire --worktree --give-up` run there, and carries out a request up to 10 min old. Where a machine runs several host agents, one works at a time and a refusal is held 3 min, so that the one that can close the panes answers. `retire --worktree <path> --give-up --host <host>` writes it, as the agent of the pane it runs in, else as that machine's host; `--as` is not read. With `--card <id>` (#2797) the path is a scratch folder of a gone agent and the id goes in `re`: see below | re = the card, when one is given | agent, host |
| | `giveup.result` | ok (the tree is gone), text — folds only from the host the request names, once | re = the request | host |
| | `trees.requested` | agent, host, repo — after a retire, asks another up host to take the trees the agent left there | | agent, host |
| | `trees.result` | agent, ok, text — what was taken and what stayed, with why | re = the request | host |
| | `merge.requested` | repo, pr, sha, host, allow_pin_rewind?, skip_review? — `[merge] host` runs `merge` itself | | agent, host |
| | `merge.waiting` | why (`kind`: `self_update` {target}, `gate` {pr, place?, since?}, `other` {text}; a new reason is `other` until every reader has its own kind) — what holds the asked merge back. The host says it once the wait is 10 s long, then only when the kind or its subject changes. Kept on the request while its gate has not started (`merge.started`, or `job.started`, with `re` = the request) and it has no result; after either it changes nothing. The waiting `merge` and `ps` print it. Read by every reader | re = the request | host |
| | `merge.started` | — the gate of the asked merge started, so it waits no more. The host writes it when it sees the gate start, and no `job.started` is written for one; a gate that ends within a second may have none, and its result clears the wait. Read by every reader | re = the request | host |
| | `merge.result` | ok, text | re = the request | host |
| | `merge.done` | repo, pr, sha, commit?, skip_review? — a PR `merge` merged or found it no longer open; it ends the PR lifecycle attempt that existed when it was written. One with no `commit` is of a PR found closed: its end is a close, not a merge, and `flow` counts no lead time for it (#1223). A merged PR always has one, also when it was merged at another head (`sha` is then that head) or the server names no merge commit (the head) (#2714). The terminal value keeps the `<repo>#<pr>` key, so an open ask naming it can be shown likely moot and spooled READY events and `ready` verdicts of the ended attempt fold to no change. A `review.posted` or a `changes` verdict that folds after a merge, or a `changes` that stands at the merged sha when the merge ends the PR, is kept on it (`late`: sha, by, word, at; the newest 20, one per agent, sha and kind) and told to leads (#2830, below); the merge stands. The ended PR also keeps who sent its last READY (`ready_by`), that one's `lead` and who asked for the merge (`merged_by`, absent for a merge outside the fleet). A merge is for good: a READY after it changes nothing | | agent, host |
| | `merge.batch` | step, and by it: `started` {repo, members: [{pr, sha}]}, `left_out` {pr, why}, `checking` {round, prs, tree}, `checked` {round, ok}, `merged` {pr, commit?}, `broke` {pr, report, body?}, `stopped` {why}, `done` — one step of a batch merge ([Batches](#batches)). Folded into `State.batches`. Written by `agent-fleet merge --batch`; `stopped` also by the runner's host | re = the `started` (none on `started` itself) | agent, host |
| | `review.verdict` | repo, pr, sha, verdict (`ready`, `changes`), at_head? — a verdict on the PR at that sha by `agent-fleet verdict`, which also posts the `VERDICT:` trail comment (it names the writer and, when the verdict rests on another agent's review logged at that sha, that reviewer, #1268); `merge` reads the verdict in the PR lifecycle, never the comment. The lifecycle counts the verdict only when the writer is the reviewer it names for the PR at that sha whose spawn succeeded, a lead or root (the implementer's chain included) while the PR's author is known, the reviewer spawned for it by a lead or root under the legacy `reviewer` profile rule, or the reviewer a lead or root named before it (`review.named`); the PR's own implementer's is refused — the implementer being the first worker whose READY tell named the PR (leads, roots and the reviewer never bind), moving with the work through a handoff, with each replaced predecessor still an implementer of that same work. While no implementer is bound, each lead or root that sent a READY tell on the PR is its author (`lead_authors`; not an agent spawned as its reviewer), so is whoever a successful handoff put in its place, and their verdicts are refused; once a worker's READY binds it as the implementer, a lead's READY tell only passes it on. A PR nobody sent a READY tell on has no known author: a lead's or root's rank does not count there, only the reviewer spawned or named for it, and the refusal says how to get one (#1265). Known limit: tells are the only evidence, so when another lead or a worker sends the READY tell, an author that sent none is not seen. A refused verdict is kept with why only while nothing accepted stands, so `merge` can name its writer. A `changes` verdict is a veto and is never refused on writer grounds. The newest accepted verdict at the PR's live head decides. The hub reads that head with `gh` as it takes the event and writes `at_head` (true or false) itself, dropping any value the writer sent. When the lookup fails the hub refuses the verdict (409, `hub could not read the PR head: <cause>`); it is absent only on events logged before the field. A `changes` at the kept verdict's sha is never dropped for its time (#2852): its writer's clock may be behind, so the order of the log counts, and it stands as of the later of the two times, so only a `ready` written after the one it replaced lifts it. A verdict at the live head replaces a kept one at another sha, and a verdict the hub saw was not at the live head never does. An unobserved one does not erase a kept verdict at the live head or at the newest READY's sha unless it names the sha of a newer READY. A `changes` at a sha is replaced by a `ready` at that sha only from the same writer, the root, or a reviewer spawned or named for the PR. The writer is whoever the hub token authenticates — the hub does not authenticate per agent, so in a herdr pane `agent-fleet verdict` pins the pane's agent and refuses a disagreeing `--as` | | agent |
| | `review.posted` | repo, pr, sha, findings — the independent reviewer's durable report evidence, written by `agent-fleet review-posted` after its PR comment and before its task closes. The hub refuses (409) a `completed` `task.state` on the task of a requested or running review attempt until this event moved it on (a post of that reviewer kept pending until its spawn result lands counts), so a reviewer stopped on its account, or one that ends without posting, is never done (#460); `canceled` and `failed` stay the lead's call, and an older log replays as written. The PR lifecycle counts it from the reviewer a lead or root named (`review.named`), else only from the reviewer it names for the PR at that sha, and only once that reviewer spawn has answered ok; because replica order is not causal, the fold keeps a post that arrives before that proof and promotes it when the proof lands; `review-posted` then says the post is pending until the spawn result lands and exits 0, and exits non-zero only when the post does not count. That refusal names the reviewer the lifecycle names at the sha, or the sha that reviewer is really reviewing when one exists and the sha moved; when no reviewer exists and the command's fleet.toml for the repository proves the READY writer's profile has no `review`, it says none is owed for that profile, and it says a lead or the root may give the verdict. A fresh READY starts a new attempt, which a prior attempt's post cannot satisfy. The comment remains the human-readable trail. The writer is whoever the hub token authenticates — the hub does not authenticate per agent, so in a herdr pane the command pins the pane's agent and refuses a disagreeing `--as` | | agent |
| | `review.named` | repo, pr, reviewer — a lead or the root names the PR's reviewer (`agent-fleet reviewer`, #1265). The fold keeps it only from a lead or the root, never naming the PR's author (its implementer, a predecessor of it, another worker that wrote a READY for it or, with no implementer bound, any READY writer and the replacement of a lead that is one) or the namer itself; a later naming replaces an earlier one. It holds for every later head until the PR ends: that agent's `review.posted` at the sha of the newest READY, written after it, settles a review that is due, requested, running or gone — and on a PR a lead wrote (no implementer, so no attempt), one at the sha of its author's newest READY (#1451); named after another's review settled that sha, its post there written after the naming replaces that review (#1493) — and its `review.verdict`, written after the naming, counts as a reviewer's, unless it has since become the PR's author. A refused verdict or review names the command (#1268). A hub older than the event refuses it at write time, and does not start on a log that holds it | | agent |
| | `review.handoff` | repo, pr, sha, reviewer, spawn, task — a host hands a PR's new sha to the reviewer that already reviewed the PR and is still up (#454), so it reviews the delta instead of a cold spawn. Host only. The lifecycle moves a `Due` review at `sha` to `Running` naming `reviewer` when `reviewer` is the PR's `last_reviewer` (the reviewer of the attempt the newest READY replaced, cleared when that attempt was `Gone` or the reviewer retired), is independent of the implementer, and the newest READY names the worker and `sha`; any other handoff changes nothing, and the review stays `Due` for the ordinary spawn. `spawn` and `task` are the reviewer's earlier spawn and task; that ok spawn proves the reviewer's `review.verdict` at the new sha, for that agent alone. Written by the host's review pass, on the host of the PR's worker, after a `REVIEW` tell to `reviewer` naming the old and new sha (`git diff <old> <new>`), when the review is `Due` at a new sha, no named reviewer can take it, and the PR's `last_reviewer` is up on that host (idle, working or done; not blocked, no retire asked) and its earlier spawn is still on record; the cold reviewer spawn is skipped for that PR in the same pass. Otherwise nothing is written and the ordinary spawn runs. The tell goes first: a lost event repeats the tell, never loses it | | host |
| | `agent.unmanaged` | host, pid, program?, cwd?, since?, started? — no `program` clears the report; a clear naming `started` touches only the record of that process attempt (no `started`, or a matching one) and a report older than the record folds nothing; only `host:<host>` may write or clear it | | host |
| | `proc.orphaned` | host, pid, cwd?, why?, since?, started? — one proof state keyed `<host>:<pid>`, with `started` the process-attempt id and `since` that attempt's first proof. A positive proof without `started` folds nothing; `stray in a live worktree` and a `why` starting `left behind (report only): ` are the report-only state, every other proof the killable `Orphan` state. A `why` starting `left behind` is a gone agent's leftover (#1371): the agent and how it is known, what is gone, the command, its CPU and the deleted files it holds (added after another rule's own `why` when that one stands). No `why` is the scan's clear: it touches no keep, nor the service state of its own attempt, and, for this or a newer attempt, leaves an `Unproved` tombstone even with no record yet, so a proof it superseded, folded late, is refused. While a keep stands, a proof of any attempt of that pid is refused. Only `host:<host>` may write or clear it. A write of an older process attempt, or a stale write of the same attempt, is refused. `kill` accepts the proof only from the `Orphan` state and only while the live process's start time is the recorded `started` exactly and the live table still shows it reparented, or under a reparented proof root (#547) | | host |
| | `proc.service` | host, pid, unit?, started? — a process a service manager runs, reported only for pids an orphan proof would otherwise hold: a systemd `*.service` cgroup member (a `*.scope` — a login session, a pane — a slice or the root is never one, and whatever the scan's own unit is exempts nothing), or a `launchctl list` job (not `application.*`, not `agent-fleet.*`); service-managed is intentional, never an orphan. It is another state of the same `<host>:<pid>` proof record; a positive report without `started` folds nothing. No `unit` clears the service state; folded only from the host actor it names (`host:<host>`) | | host |
| | `proc.kept` | host, pid, agent, why, until?, started, start?, cwd? — the owning agent (or its lead, via `agent-fleet keep`) declares the process intentional, another state of the same `<host>:<pid>` proof record; `start` is the start's boot identity (`boot_id`, `ticks`), which a wall-clock step cannot move: readers compare it before `started` when both sides have it, and `agent-fleet keep` sets it from the same read as `started` (Linux only); `cwd` is where it ran; a descendant of the kept process that started at or after it is covered too, whatever the descendant's cwd. For a process no worktree owns, `agent` is `--for` or the caller, written by the named agent itself, a domain-lead or the root-coordinator. Wherever the writer's pane is, the fold accepts it only while writer and owner are agents the hub knows up and the writer is the owner, in its lead chain, a domain-lead or the root-coordinator. A re-keep replaces, and an `until` already past folds nothing. A keep is never refused as stale against a scan written on the host's clock | | agent |
| | `proc.unkept` | host, pid, started — the host's scan ends the keep of that process attempt because the process is gone or a zombie. Another start on the kept pid is no end (a stepped wall clock moves a Linux start): a reused pid stays kept, failing closed, until its process exits too. Only `host:<host>` may write it, and a start that does not name the standing keep's attempt folds nothing | | host |
| | `proc.hog` | host, pgid, procs, pids[]? (first members, at most 1024), cpu_pct?, chain[], started?, since?, stopped?, stopped_at?, foreign? (every member another uid's or from an OS path: `doctor` gives one info line, no hog finding; set by the host, which then neither tells nor stops it) — a process group at or over 50% CPU for three scans and at least 15 min, owned by no agent pane or held lock; no `cpu_pct` and no `stopped` clears the report; folded only from the host actor it names (`host:<host>`) | | host |
| | `proc.hung` | host, pid, pids[]?, agent?, command? (the program and, for a known few, its subcommand, #2663; `evidence` names a descendant by its program alone; an older host sends whole lines), started?, evidence?, since?, checked?, notice? — the topmost hung process an agent started and the hung ones under it (the watch tick, every 2 min); no `evidence` clears the report. `notice` is `{state: untold}`, `owner_told` or `escalated` (with `at`) and only moves forward; no `notice` keeps the stored one (no writer sets it yet; a binary without the field drops a record that carries it, so every reader upgrades before the first writer does). A report naming a newer `started` starts a new episode and one naming none keeps it; a report or clear naming an older `started` than the stored one is a late event of the earlier process and is refused; a clear with no `started` clears whatever stands; folded only from the host actor it names (`host:<host>`) | | host |
| | `proc.detached` | host, pid, agent, cmd? (the program and its subcommand, #2663; `ps` on the job's own machine shows the live line and folder; an older writer sends the whole line), started?, confirmed? (host only, with `started`: its scan found the leader alive at that start, #483; until then the record gives its agent neither the group nor the session), sid? (the job's own session: `run --detach` starts it with `setsid`, so sid == pid; kept in `State.job_sessions` past the record's clear, until the agent's `agent.down` or the host's clear with `sid`, sent once no live process holds that session and its number may be reused, or its pid already leads a process newer than the job; neither clear judges a job started after the host's process-table read; a clear with `sid` ends the session and leaves the group records alone; the same agent's later leader record, `sid == pid` and started after the session's job, takes its reused session over; another agent's record never moves a session, as its `started` is its own claim: only the host's end clear does, handing the session to the group record at that pid when the host confirmed it and it started after the ended session, #477) — a `run --detach` process group: `pid` is the leader's, which is also the group id, `agent` the owner its retire stops, `started` pins the leader against pid reuse; folded only from the agent it names, with `started`; no `started` clears the record, only from the host actor it names (`host:<host>`) — the leader is gone or its pid was reused | | agent, host |
| | `tree.claim` | agent, host, tree — a worktree the agent made on `host` (often not its own, over ssh), claimed as its own (#884); written by `agent-fleet claim-tree <host> <path>`; folded only from the agent it names, into `State.tree_claims` (kept 30 days); `retire` names the trees an agent claims on other hosts, claimed within the last 30 days, in its answer and removes nothing on a claim | | agent |
| | `proc.killed` | host, pids[] (pid, started) — the process tree an agent's `agent-fleet kill` signalled: the named pids and every descendant the process table showed before the signal (#143). Folded only from an agent actor whose id names `host`, into `State.killed` keyed `<host>:<pid>` (a later record of a key replaces it; at most 512, oldest out; dropped on the agent's `agent.down`). `kill` reads it: a process whose pid and start match a record of the caller is the caller's own leftover, killable whatever its cwd. Written by `agent-fleet kill` after it signals: the pids it approved and signalled, plus what ran under them in the process table it read before the signal (at most 256, each with that table's start). A same-uid agent can post this as itself, naming any pid with its live start, so it is a claim of the same class as a forged host proof (#547): it never lifts the guards the judge keeps before it (another agent's process tree, a login shell, a service manager, a daemon) | | agent |
| | `agent.stuck` | agent, cause?, detail, until?, session? — no `cause` clears the record. One for an agent that is not up, naming another session than the agent's current one (#477), or a `cause` written before the agent last started working, is dropped | | host |
| | `agent.signal` | agent, program, signal, detail? — a stop kind (`rate_limit`, `quota`, `error`, `account`, `permission`, `question`, `context_full`, `compacting`) stops the agent; `compacted` ends a `compacting` stop only; `idle`, `asked`, `sandbox` and `unguarded` change no stop; `prompt`, `turn_end`, `resumed` and unmapped ones end the stop. Dropped: of an agent that is not up, or written before the current incarnation's `agent.up` | | agent, host |
| update | `update.requested` | host?, target? — every host (or only `host`) pulls, then rebuilds and restarts when the pulled commits change the binary; `target` names the `origin/main` head it asks for; written by `agent-fleet self-update` as `host:<this machine>` (no `target`: the head is read when the host answers), and by a host's own timer for itself | | host |
| | `update.result` | host, outcome — `{status: current, commit}` (the binary already runs it, or the request's `target` is the commit it runs — answered however old the request), `{status: skipped, running, target}` (the pull changed nothing the binary is built from; it still runs `running`), `{status: replaced, commit}`, `{status: failed, running?, error}`; a legacy `{host, ok, commit?, error?}` is still read and folds as `replaced`/`failed` — folded only from the host actor it names, only for a host the request asks (any host when it names none), first answer per host | re = the request | host |
| sweep | `sweep.requested` | host? — every host (or only `host`) runs its disk sweep now, with the same proofs, past its timers and pressure triggers, stale target caches going however much room the disk has (reviewers' scratch cargo targets keep their free-space gate; Docker prune and the repos' `[sweep] clean` keep their own free-space gates); written by `agent-fleet sweep`, which refuses a second ask within 5 min of the last one that reaches the same host, and, in a herdr pane whose agent cannot be named, refuses rather than write as the host; only a host acts on it, for itself, at most an hour after it | | agent, host, human |
| | `sweep.result` | host, report (freed space per filesystem, what was removed and kept, and why) — folded only from the host actor it names, and only if the request asked that host (or every host), first answer per host | re = the request | host |
| | `sweep.kept` | host, path, reason (a short code), bytes?, regenerable? (of `bytes`, what is ignored or regenerable) — one per clone or tree a disk sweep kept; folded only from the host actor it names, into `State.sweep_kept`: the newest record of each host and path, with `first`, when the oldest one it replaced was written; a host's report drops its own paths not reported for 48 h, and holds 500 paths a host; omitted from a snapshot when empty. Written by the host after each due sweep, one per kept item (at most 200 a sweep, unique work first, then the largest; none again for the same path and reason within 24 h), with the sweep's own byte count and a reason code from the keep text; `regenerable` is not written yet (the sweep does not measure it). Two or more loose entries of a temp folder, each under 10 MB and with no git clone or worktree in it, are one record of that folder (#2882): `bytes` is their sum, the reason `<count>_small_files_and_folders_left_loose` | | host |
| | `disk.freed` | host, repo?, bytes {worktree_files?, build_output?, packages?, caches?, temporary?, transcripts?} — what one cleanup freed, by kind; `re` is the `retire.result` or sweep notice (`msg.sent`) it details, which alone says how much was freed, so these never add to a total; one per repository. Read by `/disk` and `stats --disk` only, from the host actor it names; the state keeps nothing of it. Written by the host after a retire's answer and after each sweep notice, for what it measured by kind: build output is a cargo target dir (with its `CACHEDIR.TAG`), packages a `node_modules` or virtualenv, both measured inside a removed tree, whose rest is worktree files. A repo's own `clean` command and docker prune are not measured by kind | `re` | host |
| | `tokens.used` | host, agent, day (of the answers, UTC), models (model, effort?, input?, cache_write?, cache_read?, output?, billing?; an absent count is unknown; a Codex cache write its records do not tell is 0 and lies in `input`; an absent effort is one the program does not say; `billing` is what a price needs beyond the counts: `off_list`?, the part of the counts not at list price, one entry per reason (`why`: `batch`, `fast`, `region`; an answer with two counts once, under the first of them; a reader prices none of an entry, whether it knows the word or not) with its input?, cache_write?, cache_read?, output?; the counts less these are at list price, and the next two speak of that rest alone, so nothing is taken off twice: `cache_write_long`?, the part of its `cache_write` kept for the longer of the provider's two lifetimes; `above`?, for each prompt size the provider prices apart, `prompt_over` and the part of each count from requests above it, zero when there was none. An absent `billing` is not said, and the price of those counts is unknown. The state keeps the `billing` of the report that holds the counts it keeps, and none when a larger total came without one. A host writes it for each model and effort whose answers it all read with it: a sum with an answer read before has none. From claude's `usage`: the 1-hour part of the cache writes, `service_tier`, `speed` and `inference_geo`; from a Codex rollout: the thread's service tier and the request's input, and no lifetime of a cache write; a rollout that names no tier is taken as the default one, and one that a binary from before had begun to read has no `billing` until it says its settings again), gaps? (why the counts are partial: `program`, the agent's program tells none, or the host found no file of it; `unread`, a file was not read in full); envelope `task` when the work was a task's. The total so far for that agent, on that task or on none, on that day from that host, so a report sent again adds nothing. Folded only from the host actor it names, into `State.tokens` (omitted from a snapshot when empty), one entry per day, agent, task and host: the larger of each count per model and effort is kept, the gaps are the newest report's, and the newest 90 days that hold something stay. A sum of a task or a team is added up by its reader. Written by each host (not a scratch one) from its claude transcripts, kept in `tokens.db` in its data dir: one answer counts once by its id, whatever lines or files repeat it, and is its session's agent's (else, for a session the log never named, the agent last spawned into the tree of its folder) and goes to the latest assigned of the tasks that agent held at the answer's time, else the last it had held, else none. A total is sent when it changed: at once when its agent is down or on another task, else hourly, at most 20 a minute; nothing until every transcript of the last 90 days has been read once, 32 MiB a minute. A claude folder is counted before a retire or the disk sweep removes it | | host |
| rotate | `rotate.nudged` | agent, session, why — the host asked the root coordinator `agent` to rotate the `agent.up` incarnation `session`; the fold takes it only from that agent host's actor and only while `agent` holds the root-coordinator role, into `State.rotations` | | host |
| | `rotate.started` | agent, session, attempt — `agent` began rotation `attempt` of `session`; attempts increase monotonically, and a start of an older attempt or another session folds nothing. The fold takes it only while `agent` holds the root-coordinator role | | agent |
| | `rotate.failed` | agent, reason, session?, attempt?, at_shell? — rotation `attempt` of `session` failed; the rotating coordinator writes its own, and its host may write the one failure the session cannot (the detached finish process is gone). The fold takes it only while `agent` holds the root-coordinator role, or when that attempt's accepted start already proves it was the coordinator's. A legacy report without `session` or `attempt` is kept in the log but folds nothing. A session- and attempt-tagged report of any newer attempt folds even when its `rotate.started` was lost. The failure stands in `State.rotations` (a `doctor` `rotate` finding) until a new incarnation of `agent` comes up | | agent, host |
| gate | `gate.started` | gate — a release gate run began (#1167); its event id names the run, kept in `State.gates` as `GateRun::Running` (at most 64, oldest out). Written by `agent-fleet gate started` | | agent |
| | `gate.lane` | name, result (`green` `red` `waived`), secs — one lane of the run ended; a later report of a lane name replaces it. Folds only into a `Running` run that the same actor started in the same project; a lane of a finished or unknown run folds nothing | re = the `gate.started` | agent |
| | `gate.finished` | sha (7 to 40 hex), verdict (`green` `red`) — the run ended at `sha`; the first one is final (`GateRun::Finished`), a second or a later lane changes nothing. Same actor and project as the start. A red one is followed by one unowned `task.created` (`gate-red-<run>`, written by `agent-fleet gate finished`, only for the run's first finish) so the root cause is one task, not a watcher. A later green run of the same gate ends that task, see [A red gate that is green again](#a-red-gate-that-is-green-again) | re = the `gate.started` | agent |
| job | `job.started` | kind (e.g. `gate`), target, pid, started, output — a host detached long work from itself (#1412); its event id names the job, kept in `State.jobs` as `running` (over 64 the oldest finished one goes; a running one is never dropped). Read by every reader; no host writes it yet | re? = the request it serves | host |
| | `job.ended` | code? — the job's process ended with `code` (`ended`), or is gone and left none (`lost`, never run again on its own). Folds only from the actor that started the job; the first end is final, so a late end of an older attempt changes nothing | re = the `job.started` | host |
| | `pr.state` | repo, pr, state (`open`, `draft`, `merged`, `closed`), head?, checks? (`pending`, `pass`, `fail`), review? (GitHub's review decision), mergeable?, ci?, title? — what the PR looked like when the writer read it (#456). `title` (#2573) is the PR's own, at most 200 characters with hidden and control characters taken out, by the reader too. It is a stranger's text: the board draws it as plain text, and it goes into no ring, brief, prompt or hook, nor in `doctor` or `ps`; `state --json` and the event log show it. A writer takes it from the listing it already reads, with no other call to the forge, and leaves it out where that gives none; the event is written again only when something else in it changed, or the title itself did. Old changes are not filled in. The tick writes it for an open PR, and compares the title as cleaned, so a hidden character writes nothing anew; an end asked after one by one carries GitHub's title (GitLab's and OneDev's carries none). `agent-fleet merge` on GitHub writes one too, `merged` with the title its own read gave, right after its `merge.done`, for a PR the hub has no observation of, such as one opened and merged between two ticks (#2725): one try, and refused, the PR is merged all the same. A PR the tick saw is left to the tick, which still reads its check times; a merge only issued to a queue writes none. `ci` (#2012: `{secs, jobs}`, how long `head`'s checks took once all are green, from the first check's start to the end of the last required one, and each job's run) of a PR into the default branch (a stacked PR, into another one, is timed by no required check and gets none) goes into `State.ci[<repo in lower case>]`, one entry per head, whatever becomes of the observation. The coordinator tick writes it once per head (a PR that just ended included), ends it at the last check the base branch's protection or rulesets require (read once a day per repository and base branch; unread, nothing is written until it is). A head where a required check did not run (skipped, as on a docs-only PR) gets none. Every check that ran and was not skipped counts as a job under the name GitHub gives it, and none is named in the code: after the required names change, heads wait until the day-old names expire, and a job renamed or made of several has no time of before until the baseline holds it. The tick leaves `ci` out when it compares an observation with the folded one. In `State.ci` the median of the last 10 heads at least half as long again, and 30 s more, than that of the 100 before them (at least 30) is slow: the baseline stands, no slow head enters it, it ends under 1.2 times of it, and after 2 days the history starts anew. `doctor` says it as `slow-ci`. Both say where the growth is, from the jobs on more than half of the ten heads and of those before (a run longer than its head's checks not counted): the job that grew most, if by half of the growth or more, with the heads of the ten it ran on; a job on more than half of the ten and not of those before is named as new instead, when its time is half of the growth or more; else what the longest job from before grew by on a head, the rest being waiting, for a machine or for another job, which is not said while there is a new job. A job is named, grown or new, only if its median is longer now than the longest run of a head was before (the median over those heads, any job name): a shorter one, such as a job that is skipped on some heads and runs in full on others, ends before the checks of before would have. Which job is required is not kept, so an optional one on most heads and shorter than the checks counts too. The tick tells it once to the repository's up domain lead of domain `ci`, else its lead, else nobody: an `INFO` with reference `<repo>@ci-time`, which the fold reads as told, and again only when a quarter and 30 s worse. The fold keeps the newest observation per `<repo>#<pr>` in `State.pr_states` and refuses an older one and a move the phase table (`PrPhase::may_become`) lacks: open and draft move freely, closed may reopen, merged is terminal; a merged or closed PR's is pruned 24 h later, an open or draft one 30 days after its last observation (the tick writes only a change, so a live PR is observed anew; one of a disconnected repository or whose lookup keeps failing ends). The tick reads CI (these times, a red default branch) of the `[repos]` of its machine's `fleet.toml` and of the repositories that machine's host serves by its `--repo` flag; only the open PRs of `[repos]` are what it wakes the coordinator for, and of the others it writes a `pr.state` for a head it times and for a PR that ended, no more. The coordinator tick (`coordinator tick`, as its host) writes one per watched open PR (`[watch_prs]`) whose observation differs from the folded one (a mergeability GitHub is still computing keeps the last value at the same head), and for a PR the fold holds open that left the open list, the `merged` or `closed` one `gh pr view` reports. It writes them after its TICK, and none on `--dry-run` or when the hub is unreachable (the replica lacks the host's spool, so each tick would spool the same ones again). Its wake stays on the red/unowned PR entries (#803). A `merged` or `closed` observation also ends the PR's lifecycle (#1215), as `merge.done` does; a `closed` one older than the attempt's READY, verdict or merge request does not. After a close a READY written later opens the reopened PR's new attempt, and the close is not a merge: it silences no `MERGED` and proves no tree. The tick needs a scheduler, so every host also asks `gh pr view` every ten minutes about the open lifecycles of its connected repositories, and writes the `merged` or `closed` it finds. `agent-fleet tell` refuses a READY whose number `gh pr view` says is no pull request (an issue), so it opens no lifecycle; the host writes `closed` for such a number that already holds one | | agent, host |
| goals | `goal.created` | goal (`goal:<slug>` of a-z, 0-9 and `-`, the slug at most 100), project, text, known? (how we will know it), proposed? (written for work already open; only the coordinator) ([limits](#goals)). Its words are version 1. By the person, the coordinator or a lead. A second one with the same `goal` changes nothing: a name is used once in the fleet ([Goals](#goals)) | re = the Start new text it came from: its words and known stand in that text (spaces and line breaks aside), or 409 | agent, human |
|  | `goal.changed` | goal, on (the version it stands on), text?, known?, again?, why? — a new version. A missing `text` or `known` stays, an empty `known` takes it away, an empty `text` is refused; the same words make no version. With `again`, the older version it takes again, the hub copies that version's words into `text` and `known` (empty when it had none). The fold takes the words as they stand in the event; that they are those of that version is the hub's to check |  | agent, human |
|  | `goal.change_proposed` | the fields of `goal.changed`, why required — a change of the person's words that the goal's lead or the coordinator asks for, while the goal is Open; a goal has at most one |  | agent |
|  | `goal.change_accepted` | goal, said? — the change is taken: its words are the next version. By the person; or, for a proposal of its own, by the coordinator with `said`, their quoted words (#3306). Read only: no command writes it yet | re = the proposal | agent, human |
|  | `goal.change_refused` | goal, words? — the person keeps the words, or the proposal's writer takes it back. An agent's `words` are the person's, quoted by the coordinator about its own proposal (`goal answer --refused`); the hub checks them | re = the proposal | agent, human |
|  | `goal.accepted` | goal, version — the person makes a lead's words, or a proposed goal, theirs; the time of it is kept on that version as `accepted_at` `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). |  | human |
|  | `goal.given` | goal, lead — who answers for it; by the coordinator or the person. The hub refuses it (409) for an agent with no lead's role |  | agent, human |
|  | `goal.confirmed` | goal, version — the goal's lead works to it |  | agent |
|  | `goal.moved` | goal, project |  | agent, human |
|  | `goal.said` | goal, text — the lead's own sentences on where it stands |  | agent |
|  | `goal.wait_added` | goal, what, on (`operator`, or a name in words), pr? (`owner/repo#n`), since? — something the goal waits for with no agent on it; its event id names the wait. The hub refuses a goal's 21st open wait, a `pr` that is not `owner/repo#n` and one it knows as merged or closed (409) |  | agent, human |
|  | `goal.wait_ended` | (no fields) — the wait is over; the hub writes it for a merged or closed PR | re = the `goal.wait_added` | agent, human, hub |
|  | `goal.close_proposed` | goal, version, reached[], left? — the goal's lead, once it has confirmed that version |  | agent |
|  | `goal.returned` | goal, words? — "not yet", by the person or the proposal's writer | re = the `goal.close_proposed` | agent, human |
|  | `goal.closed` | goal, outcome (`reached` `dropped`), why? | re? = the `goal.close_proposed` | agent, human |
|  | `goal.reopened` | goal — the person opens an ended goal again | re = the `goal.closed` it undoes | human |
|  | `goal.workflow` | goal, mode (`interview` `none`), words? — the goal takes its [stages](#a-goals-stages), or skips them; `words` quote the person where the coordinator skips. The hub takes an agent's skip only on whole sentences or lines of theirs, at most 7 days old (one word never, two only as all they wrote), written since the goal was made or reopened, or, for a goal never reopened, in the record that holds the goal's own words; a pressed card option is the asker's wording and does not count (#3306). After the person's own `interview` ("Ask me first") only later words count |  | agent, human, hub |
|  | `goal.round_asked` | goal, round, questions[]: q (1, 2, ...), title (100), text (1000), options[] (0 to 6, 500 each), recommended[] (with options, each one of them), several?, facts? (500) — 1 to 12 questions, the event under 64 KiB; by the goal's lead |  | agent |
|  | `goal.round_answered` | goal, answers[]? (q, and `as_recommended` or picked[] and words), rest_as_recommended?, not_yet?, via (`board` `phone` `terminal` `pane`) — by the person; the lead with `via` `pane` | re = the `goal.round_asked`, or with `not_yet` the `goal.summed_up` | agent, human |
|  | `goal.summed_up` | goal, means, reached_when, form, not_wanted, risks (1000 each) — by the goal's lead, with no round open |  | agent |
|  | `goal.understood` | goal — the person's yes to that summary | re = the `goal.summed_up` | human |
|  | `goal.stage` | goal, stage (`design` `architecture` `breakdown` `work`), why? — by the goal's lead; a step back says why |  | agent |
|  | `goal.paused` | goal, why, ends, until? — by the person, the coordinator or the goal's lead; `until` only reminds |  | agent, human |
|  | `goal.resumed` | goal — by the person, or who paused it; what a lead paused also by the goal's lead, a new one too `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). |  | agent, human |
|  | `goal.no_questions` | start — the person's "Start without questions" at a Start new text |  | human |
|  | `goal.ordered` | goal, before? — the goal stands before that one, or with none last of the placed goals ([Goals](#goals)). By the coordinator or the person; the hub refuses (409) anyone else and a move the order cannot take `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). |  | agent, human |
|  | `goal.checked` | goal, version, words? (at most 500) — the project lead named for the goal's project finds a `proposed` goal fit for the person's yes. Only of the version that stands, once; kept on that version, so new words take it away and the person's yes does not. It opens nothing. `agent-fleet goal check <goal> <version> ["<what was seen>"]` writes it and refuses all of the same. |  | agent |
|  | `goal.linked` | goal, url (`http://` or `https://`, at most 500), title? (at most 100), role? (`source`: where it came from; `related`, the value when absent), removed? — a link added (the same url again takes the new title and role), or taken away; at most 20 are kept. `agent-fleet goal link <goal> <url> [--title <t>] [--source] [--remove]` writes it for any agent; it refuses a goal there is none of, another address, a 21st link and taking away a link that is not there (#2823). |  | agent, human |
|  | `task.linked` | url, title?, role?, removed? — the same for the envelope's task. `agent-fleet task link <task> <url>`, with the flags of `goal link`, writes it for any agent (#2823). | task | agent, human |
|  | `project.ordered` | project, before? — the project stands before that one, or with none last of the placed; by the coordinator or the person, and an agent moves nothing past one the person placed. The hub refuses (409) anyone else and a move the order cannot take. `agent-fleet priority before <project> [<before>]` writes it, for the coordinator; the command alone refuses a project that no connected repository, task or goal has (#2823). `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). |  | agent, human |
|  | `lead.project` | project (at most 100), lead? (at most 200; none: nobody) — who leads the project above its goals' leads, kept in `State.project_leads`. Folds only from the coordinator or the person, and takes any id. `agent-fleet role <agent> --leads <project>` and `--no-longer-leads <project>` write it, for the coordinator. The command alone checks the rest: it names only an agent the hub knows, that is not gone or retired and has a lead's role, in a project that a connected repository, task or goal has, and ends it only for the agent that leads it. |  | agent, human |
| proposals | `proposal.made` | proposal (its name, at most 100), project, text, gain?, cost? — work an agent proposes; a second one of the same name changes nothing. `agent-fleet proposal add <name> "<text>" [--gain <g>] [--cost <c>]` writes it for any agent, in the project `goal add` would take; it refuses a name that is taken, and says that nobody is told. `agent-fleet proposal ls [--all] [--json]` lists them, `--project` one project's: by default those not decided and those accepted with no outcome (#2823). |  | agent |
|  | `proposal.accepted` | proposal, goal?, task? (what it became; each at most 200) — only of one that is `made`, and only from the person, the coordinator or an agent with a lead's role. `agent-fleet proposal accept <name> [--goal <g>] [--task <t>]` writes it and refuses a goal or task there is none of. It starts nothing (#2823). `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). |  | agent, human |
|  | `proposal.declined` | proposal, why? — only of one that is `made`, from the same as `proposal.accepted`. `agent-fleet proposal decline <name> ["<why>"]` writes it (#2823). |  | agent, human |
|  | `proposal.ended` | proposal, outcome (what came of it, at most 500) — only of an accepted one, from the same as `proposal.accepted`. `agent-fleet proposal end <name> "<outcome>"` writes it (#2823). |  | agent |
|  | `task.ordered` | before? — the same for the envelope's task, among the open tasks of its goal | task | agent, human |
|  | `task.goal` | goal? — the task hangs on that goal, or with none on no goal (`task add --no-goal`, `task off-goal`). By the task's owner, the agent that made it, a lead above either, the coordinator or the person | task | agent, human |
|  | `task.looked` | goal, version, outcome (`kept` `changed` `dropped`) — what the goal's lead says of the task after a change to the words; `dropped` takes it off the goal and cancels nothing | task | agent |
|  | `task.due` | due? (RFC 3339 with its zone, kept in UTC; none: no longer due) — see **Due tasks and the journal**. `task due`, `task add --due` and `task done --rest` write it, ahead of now only, sent or not at all. Folds only from who may write `task.goal` for the task | task | agent, human |
| journal | `journal.noted` | text (1 to 1000 characters; refused where the fleet would mask a password or a token in it), goal? — one line of the journal (#2656). No command writes it yet | task? | agent, human |
| said | `said.kept` | speaker (`person`, `agent`), chars (of the masked text), text? — words said in the pane of the writing agent (#2509), passwords and tokens masked before they leave the machine. Before it takes its lock the hub cuts the text to twice the limit, masks it again and cuts it to the limit (8 KiB of a person's, 4 KiB of an agent's), keeps it in a table `said` of its own and stores the event without `text`, so it can be forgotten; the event stays as long as the log. Read by nothing in `State`. `hook signal` writes it at a turn's end (below) A line a person typed has as its `id` and `ts` the moment it was typed, by the transcript's own entry, not the moment of the record (#3306): the day of `said ls` and of forgetting is that day. | envelope `task`? | agent |
| decisions | `answer.marked` | decision (bool) — the answer is a decision, or only a question or a comment. By the asker, a lead above it, the coordinator or the person; once the person has said, only they change it ([Decisions](#decisions)) | re = the `ask.answered`, or the `ask.withdrawn` with `answer` | agent, human |
|  | `decision.noted` | words, question?, goal? (none: the whole project of the event), said (`chat`, or the Start new text), corrects? (the writer's own earlier note), changes? (the earlier decision that no longer holds), quoted? (bool: `words` are the person's own; read, no writer yet, #2584), standing? (bool: it holds from now on, not one case only; `goal decide --from-now-on`, and `false` without it; absent from an older writer; the hub writes `true` where the note corrects or changes one that holds from now on; a note said again with `true`, where the one that stands is not `true`, it writes as a correction of that one (a `changes` naming that one is dropped); where its `corrects` names another note that still holds, it is refused; a `corrects` of a note with no `standing`, written without the flag, stays without it; once `true` it stays with the note and what corrects or changes it, and only the person takes it away, with That is wrong, #2584) — what the person said, written down by the coordinator, or a lead for its own goals and projects. `words` and `question` at most 500 characters, `said` 100. Never an approval |  | agent |
|  | `decision.struck` | (no fields) — the person strikes the note out; it is not deleted `said`? (the person's words, quoted) is read, and the hub takes it from no writer yet (#3306). | re = the note | human |
|  | `decision.restored` | (no fields) — the person takes the strike back | re = the `decision.struck` | human |
|  | `decision.claimed` | words? — the person says of an answer a lead gave that the decision was theirs (#2823). The first one puts `claimed_at` and `claimed_words` (its `words`: what the decision should be; none: leave it, ask next time) on the answer the state still keeps, a lead's alone; the person's `DECIDE` tells of that write name the answer's event in `re`, and their receivers are its `claimed_to`; a later one, and one of an answer it does not keep (or kept before it recorded the answer's event), change nothing. Written by the board's "This was mine to decide" (`claim` on `/board/goals`) | re = the answer's event | human |
| red | `red.dismissed` | repo (`owner/repo`), workflow (its name), run (the failed or cancelled run), reason. Folds only from the coordinator or a lead of that repository, with a reason. Up to that run the tick says nothing of that workflow's red or red night, and nothing of a row of runs that did not start and began by then; a newer failure is told once. It holds or frees no merge. `agent-fleet dismiss-red <owner/repo> <workflow> <run> --reason <words>` writes it, after GitHub says that run is a failed one of that workflow on the default branch, of a push or a schedule; the reason is one line of at most 300 characters |  | agent |

**Whose words a quoted text is** (`goal.closed` by the coordinator, `goal.change_accepted`,
`goal.change_refused`, `goal.workflow`). The hub takes whole sentences or lines the person wrote in
the last 7 days: a line typed in the coordinator's pane, a text from the board, an answer on a card.
A pressed option does not count, a note behind it does. Where only pane lines say them, each sentence
of three words or more, and the whole quote, must not stand in what an agent or the fleet wrote in
the 14 days before the first line of theirs that says it: a short paste carries no mark. A line that
dictated new words accepts them though it is older than the proposal, when the words stand in it whole
and it is newer than the goal's current words and the person's last refusal.

**Due tasks and the journal** (#2656). A task's due time is what the newest `task.due` left on it. From that time on, while the task is open, the hub looks once a minute and writes one `msg.sent` from the actor `hub`, kind `STILL-WAITING`, `ref` = the task, no `re`, for each whole day of 24 hours past the due time: not calendar days. It goes to the task's owner, also one whose task only its own end released; else (given up with `task.unassigned`, retired, gone for an hour, a person, a pane outside the fleet tree) to the task's lead; else to the coordinator; with none of them up, to nobody yet. One that is away for a shorter time, or starting, is waited for. A blocked task is rung too, with what blocks it. Due tasks that ring somebody else than who holds them (#3172) are one tell to each recipient, at most one in 24 hours unless a further task falls due: its `ref` is the first task it names, and the fold takes all of that recipient's as rung (`rung.at`). It says of each whether anybody has begun, and of one held by somebody the hub does not ring (a person, a pane outside the fleet tree) who holds it. One never held and with no lead of its own goes to who made it, if that one leads, else to the lead above. The task keeps the newest day rung and who heard it, read from these tells, so nobody hears a day twice, also after a restart or with a clock that stepped back; after a time with no hub, only the day it is by then is rung. A new due time, or another recipient, is another ring. A task that ends is rung no more and keeps its due time: reopened, it is due as before and rings at once. The journal is read off the log, newest first, by day (UTC), author, task or goal; it is not in the state, and it rings and wakes nobody.

**Three lead levels** (#2823). Where the coordinator or the person named a lead for a project (`lead.project`), it stands between the lead of a piece of work and the coordinator: a question whose addressee is down waits on it; left unanswered after the addressee's reminder it is rung next, then the coordinator; it may answer any question of its project that is for an agent; it alone checks a proposed goal (`goal.checked`), except one it answers for itself; and `leads` does not call it unneeded. Where the addressee already is the project lead, nothing is added. Nobody is named while `agent-fleet role --leads` is off, so questions go lead, coordinator.

**Agreed work** (#3172). A card to the operator may say with `builds` which of its options is a yes to work, and to which issues. The hub refuses it (400, with the reason) where the option is not exactly one of the card's or is one the board sends only with a note, where there is no issue, one is there twice or is not written `owner/repo#n`, where neither the question nor the context names one of them, and on a card for an agent. The operator's answer with that option, alone or with a note behind it, puts each issue into `State.agreed`: the card, the time and the note. Any other answer of theirs to a card with `builds` takes its issues out, so the newest word counts. Words from a chat agree to nothing here. An entry stays while the work goes on; it goes 90 days after the yes once a task of the issue has the word of the forge that the issue has ended. It approves no merge, and nothing is made from it yet.

**Merge answers** (#2823). An answered ask stays in the state for 24 h after its answer was read. One with the rule `merge approval` and a pull request as its `reference` (`owner/repo#n` or `#pr<n>`) or in its `merge_yes`, read or not, stays until that pull request, the last one of several, is known to have ended and then as any other, so a no is not forgotten; where the state does not know the pull request at all, 30 days. So does one withdrawn with the operator's words; one withdrawn with none goes as any other. A word that holds a merge (a no, a yes with a note, words from the chat) also stays while a yes to the same pull request, not newer than it, stands on another card, one in its Undo time included: without it that yes would count again (#2898). A yes is kept by no other card.

**A model by role** (#2823, `[classes]` and `[roles]` of fleet.toml). With no `[classes]` in the machine's file the rules alone pick the profile. With it, a spawn without `--profile` takes its role (`--role`, else by level; with `--reviews`, reader) and the role's class: an implementer's from `--estimate` (`small`, `ordinary`, `hard`), else what `[roles]` says, else what is built in. The rule's list is cut to that class, and no fallback leaves it: the spawn, a handoff and `on_quota` alike. A rule with `match` or `repos` and no profile of the class holds as it is, except for a reader, which is refused; the plain default rule then gives the class's own list. With every profile of the class out of quota, at its cap or held, the spawn is queued, and in the queue only that entry waits (a machine over its limits still ends the pass); a class that names no profile is a refusal. `--reviews` without `--profile` takes `reviewer` where that is of the reader's class or of none, else chooses by the class. The host's reviewer takes only `review` candidates of the reader's class or of none, another profile than the author's first, and the author's own where it alone is left. The choice is in `spawn.requested.why`; `class` and `estimate` have the class and the judgement, where there is one. `--estimate` asks for `--reason`; so does `--profile` where `[classes]` is set, of an agent of the fleet only, and anybody else's goes through with that said in `why`. A repository's file sets `[roles]`, not `[classes]`, and never a lower class for a reader. `doctor` says `model-class`: a profile of `[classes]` there is none of, and a class a role needs with no profile.

**Who decides what** (#2823, `src/decide.rs`). One table, and `[decide]` of fleet.toml over four of its rows (below). A merge, a deploy or a rollout is the operator's unless the repository's rules say who does it; the shared test server is the lead's, as those rules say. The rule name `deploy or shared environment` is for the case where they name nobody, `test environment` for a test server they leave to the lead. `ask` raises no card to the operator under a lead's rule (`code design`, `pull request size`, `cleanup`, `starting agents`, `test environment`): the refusal says to decide it or ask the coordinator. The `Stop` check of a lead adds the table to its refusal. A lead or coordinator of a program whose `Stop` cannot be refused (`Program::stop_check`) is told it instead by its host, once in each of its lives after its first turn: a `CARD` tell, `ref` `who-decides`.

**Reminders of a question** (#2823). `State.asks.<id>.reminder` says how far they are: `asked` (nobody reminded; `tell` is the tell that puts the question, the `ASK` with the ask as its `ref` or in its words), `reminded` (`tell`, the reminder, and `at`), `raised` (the project lead was rung too; `tell`, `at`), `escalated` (the root coordinator has it; no more; `tell` and `at` of that ring, which a state read from the flags alone has not). The root coordinator counts as silent on a question (`State::coordinator_silent_since`) once it had it for a term: after the second ring, or after a reminder where the question waits on it; the term there is the default of `--waiting-min`. No `reminder` is `asked` with no tell known. The term begins when that tell was delivered (its own mail state; no second table), and begins again when a turn of the one rung ends: it does not run while that agent works. Three terms after the question, or after the first reminder, it is over whatever the tell and the turn say. `rung_lead` and `rung_root` are written beside it for one release, so a binary rolled back rings nothing twice, and a state without `reminder` is what they mean.

**A repeated question** (#2509). Before `agent-fleet ask` raises, it shows the earlier questions of the task and `GET /decisions` for the question's words. A card to the operator is not raised when the same question was already answered, when the same question is open on the task, or when the task had an answered card within an hour: any on an issue's task, one that shares two words on a lead's own standing task (one withdrawn with no answer not counted); `--new-fact '<what changed>'` gets past both and stands on the card as a `New fact:` line of its `context`. With no state or no hub it raises. An operator's answer that says only that it was decided ("already decided" or "уже решили" and the like, a `why` after it at most) also writes an `FYI` tell to the first one up above the asker, who finds the decision and answers; the asker's next question on that task within 15 minutes (on a standing task: one that shares two words with it or speaks of it), without `--new-fact`, gets that one as its `addressee`. No new event type or field.

`ask.answered` closes an `ask.raised` from the board's Inbox. The hub writes it together with the
`msg.sent` (kind `ANSWER`, or `APPROVED` when `approve` is true; `ref` = the ask) that rings the
asker's doorbell, so an answer is never recorded without its message. `msg` names that send, and
the host's `msg.delivered` for it, or the asker's `msg.read` when it reads it before any ring, is
the ack. `approve`
is a separate, explicit act, never implied by picking an option, and `approves` holds the exact
question text it applies to. The answer to a host's escalation goes to `coordinator` (whoever
holds the role when it is delivered), its text naming the host and its question: a host has no
inbox (#1758). For a cleanup offer answered "Have an agent set it up" the text ends with
the `repo sample` command to run (#1891). With nobody in the role it waits, and it is never handed on. Every question for the operator is
in the Inbox and answerable, an implementer's too (#1181): the answer goes to the implementer and the hub also
tells its lead (`msg.sent`, kind `FYI`, `ref` = the ask). An implementer's ask takes one answer:
a second, different one is `409`; a repeat of it is a duplicate. A question of an agent with no
declared role that names no addressee is the root coordinator's (#2714): it waits on the
coordinator, who is rung for it, and is in the Inbox only while no coordinator is up.

**Until it is taken** (#1350). An answered card leaves the Inbox when the Undo time is over and an
agent has acked the answer; until then it is one folded line with what was chosen and who has it
(`holder` on the `/board` item). 10 minutes past the later of that ack and the end of the Undo time
(`hold.until`, or `at` + 5 s), by the hub's clock, such a card with nothing pending is long over
(#3114): `/board` sends it no more, but for the card about the worktrees from before the fleet
answered in the operator's own words; the state keeps it. An item's `answer` there has no `ask`
(the item's own says it). An answer nobody takes for 3 minutes is handed on by the hub: a
`msg.sent` from `human:board`, the same kind and `ref`, to the next agent up that is up (the
asker's leads, nearest first, then the coordinator), its text saying it is the operator's answer
relayed from the asker, who did not take it. Each gets it once, 3 minutes apart; the hub decides
from the log alone, so a restart sends no duplicate. An ack of any of these tells acks the answer,
and a later one changes nothing. An answer to the coordinator itself has no one above it.

Answering an already-answered ask is a re-answer: the fold replaces the answer, its `msg` and
its time, and the ack restarts on the new tell (a late `msg.delivered` of the replaced tell
folds nothing). The new `msg.sent` says what it replaces ("(replaces: <old answer>)"). A
withdrawn ask still refuses one.

**A held answer** (#1269). With `hold: true` an answer is saved at the press and sent 5 seconds
later, so a reload, a closed page or a lost connection loses nothing and the operator can still
take it back. An ask is one `AskState`; `AskState::next` is its only transition table:

| From | Input | To |
|---|---|---|
| open | `answer.held` | pending |
| open | `ask.answered` / `ask.withdrawn` | answered / withdrawn |
| pending | `answer.undone` naming it, before `until` | open, or the earlier answer when it was a change |
| pending | `ask.answered` with the same answer and `approve` | answered |
| pending | `ask.withdrawn` (the hub takes a new one only with an `answer`, #2898) | withdrawn; nothing is sent at the deadline |
| pending (a change) | `msg.delivered` of the earlier answer's tell | pending, the earlier answer acked |
| answered | `answer.held` whose `replaces` names the answer | pending |
| answered | `ask.answered`, or `msg.delivered` / `msg.read` of a tell that carries it | answered |
| open, for an agent | that agent's or the root coordinator's `ask.answered`, not an approval | answered |
| open, for an agent | an operator card whose `passes` names it | passed (#1750) |
| passed | a person's `ask.answered`, or `ask.withdrawn` by the asker or its lead chain | answered / withdrawn |
| passed | its card is withdrawn with an `answer` | withdrawn, with that answer |
| passed | its card is withdrawn without one | open |

Everything else is refused: another press while one is pending (the first device wins), a late
Undo, an Undo of another press. The asker is told only at the send; until then the ask counts as
open for everyone but the board. The hub looks for due answers four times a second, and at its
start before it serves a request, so a restart keeps the deadline. The tell and `ask.answered`
are one transaction, so an answer is sent once. In `/state` a passed ask stays in `asks` and is
also in `passed`, with its card. A pending ask stays where older
readers look for it (`asks`, or `answers` with the earlier answer when it is a change) and is also
in `pending`.

A hub older than these two types does not start on a log that holds one (`hub --check` says so),
so the hub cannot roll back past them once a page has sent `hold: true`. No page does until every
hub and host runs a build that reads them.

An ask can carry pictures (`agent-fleet ask --image <file>`, repeatable). They are not in the
event: the client sends the ask unspooled, then uploads each picture to `POST
/asks/<ask>/images`, and the hub keeps them in `ask-images/<ask>/` beside its log, numbered in
upload order. The hub takes a picture only for an ask that is still open and in the Inbox, only
from a token that may post as the asker, only as PNG, JPEG, GIF or WebP by its first bytes (never
SVG or HTML), at most 5 MiB each, 8 per ask and 512 MiB for all asks together; it keeps them after
the ask closes. Only the canonical (upper-case) spelling of an ask id names a directory. The hub
decides under its lock and writes and reads the files outside it. The board shows an open ask's
pictures on its card, fetched with the token. On the card the http(s) URLs in `question`,
`context` and `options` are links titled with their host (a `Label: <url>` line one
link named by the label as written; an option's sit under its button, stripped from the text the button
shows), an option `label — detail` shows the detail under its label, the
recommended option is the primary button, and `Approve…` is the secondary act that asks for
the exact question text before writing `approve: true`. A note
typed with an option goes out in the one `answer` as `<option> — <note>`.

The hub prints the Inbox address (`/#tab=inbox` on every address it listens on) for each ask
that lands there. With `[hub] open_asks = true` in the hub machine's fleet.toml (off by default),
it also opens the board on that tab in the machine's browser (`$BROWSER`, else `open` on macOS
and `xdg-open` elsewhere). The URL carries no token, since the opener's argv is visible to every
local user: the browser is signed in from an earlier `agent-fleet ui`, or the page asks for the
token. The board page is
served with a Content-Security-Policy that allows only its own files and the one inline script it
names by hash, fonts from the hub alone, and
refuses framing (`frame-ancestors 'none'`). Its modules are files of their own,
`/board/app/<hash of the build>/<name>`, and its fonts
`/board/font/<name>-<hash of the bytes>.woff2`, all open like the page and sent with
`Cache-Control: public, max-age=31536000, immutable`; a path the hub's build does not have is `404`.
A page of another build says so and offers to reload, and a font it does not get is drawn as a system
one. A page open since before the files asks for
`/board/late.js` or `/board/term.js`, which are `404`, and takes that as another build. A page whose script is not there loads
again; a page that is itself a reload says so instead, so it never loops. A picture is served with `default-src 'none'; sandbox`.

`ask.withdrawn` drops an `ask.raised` that went stale — the PR merged, a later release
superseded the gate, the human answered in chat — without deciding anything, so it is not
limited to the board's human channel: `agent-fleet ask withdraw <ask-id|task> --reason <text>`
(the task names its one open ask; several asks for the id, `agent-fleet ask ls` lists the open
ones) writes it for the asker, an agent on the asker's lead chain or the root coordinator. The
sequencer refuses anyone else (403), an ask already answered or withdrawn (409) and an ask
that does not exist (400). The fold takes the ask off the open asks and keeps it, with the
reason and the writer, for 24 h.

Task states follow the A2A task lifecycle names, so tools that know A2A read them as-is.
Ownership is one explicit phase in the fold, not a state field beside an owner field: `queued`;
`owned` (owner, the `task.assigned` id that opened the ownership, when it opened, and the open
sub-state `working`/`input-required`); `orphaned` (last owner, that assignment id and the open
sub-state); or `finished` (outcome, closer, the terminal `task.state` id, and the assignment and
last owner it closed with, when it had any). A finished task has no live owner; the finisher is
history readers may show, never a claim the sequencer protects.

The sequencer and the fold use one transition table. A task exists from its `task.created`, or
from the `task.assigned` that first sights it; a state or release write before either is refused.
One issue is one task: the sequencer refuses a first-sighting `task.created` when another open
task already tracks the same issue — proven by the record the url names, or the digit slug of a
project exactly one connected repository names — since a second task would split the ownership,
the blockers and the digest (#456). A pull request is never proof (serial review rounds share
one by design), a terminal task is no bar, and the fold never refuses on it: an old log folds
exactly as written.
Dependency and handoff writes are not sightings either: they apply only to a task that exists.
A claim moves `queued` or `orphaned` to `owned` with a new attempt; a claim of `finished` is an
explicit reclaim and reopens it as `working`, except that a handoff takeover never reopens a
finished task. The reclaim names the terminal `task.state` it reopens in `re`: a claim written
before that close but sequenced after it is refused, not silently made the new owner. A second
claim of an `owned` task is refused except the handoff takeover. The owner, an agent on its lead
chain or the root coordinator may write `working`/`input-required`, a terminal state, or a
release for an owned task. A host may write only `completed` or `canceled` for an open task
whose record a repository it serves holds — the task's project is the repository's name, or
its url points into it: when GitHub says the issue closed or the pull request ended, the host
ends the task itself (#785). Those `task.state` and `task.unassigned` writes name the current
assignment id in `re`, and a handoff takeover names the assignment it takes over; a write naming
an older attempt is refused. Events written before attempts existed carry no `re`; the fold
skips the actor and one-PR checks for that history, but the table's other refusals apply to it
too, so a refold drops a terminal after a terminal, a bare reopen, progress on a queued or
released task, and a write about a task that was never created. The sequencer refuses a new
write that omits the attempt once the assignment is a logged event. `submitted` on an owned task, a bare non-terminal state on a
finished task, and terminal after terminal are refused. A terminal state by the last owner, its
lead chain or the root coordinator closes an orphaned task — and one by the host serving its
repository, on the same two outcomes; any other progress on one is refused.
`submitted` on an orphaned task, naming the assignment in `re`, from a host, the last owner's lead
chain or the root coordinator, takes it back to `queued` (#2576). The task still says who held it
last: the next owner is its successor, and that one, an implementer that delivered too, may take it
again. Two write it, both only for a
task that reads `working`, so that one waiting for input keeps saying so. A release by hand (`task
rm --release`, the terminal screen's release) writes it right after its `task.unassigned`, reason
`released`. And the host of the root coordinator writes it for a task whose last owner is gone for
good (presence no longer remembers it, or a retire removed it and it is not up) with no spawn open
under its name, reason `owner <id> retired`, `down since <T>` or `gone`.
A terminal state closes a still queued task (there is no owner to protect).

Each host asks GitHub once a minute about the records of the open tasks its repositories
hold — `task:<repo name>/<n>` with `n` all digits is issue `n`, and a task url that is a
GitHub issue or pull request link is that record. One batched `gh api graphql` read per
repository — `issueOrPullRequest`, so an issue number that became a pull request still
answers — with each record's own `errors` entry answering for itself alone. One `task.state`
write per ended record, naming the current attempt in `re` so a task reassigned meanwhile is
left alone: a completed issue or a merged pull request writes `completed`, any other close
writes `canceled`; the task's open blockers resolve with it. After the pass, each live owner or
live lead with ended work hears one `FYI` summary line listing its task ids (the first 20, then
`+N more`); the root is never a recipient, and a gone owner or lead is not told. A task whose
close the fold would refuse is left untouched, blockers and tells with it.
When more than one host reports serving the repository, the first live one by name writes; a
skewed clock may pick a second, and the loser's write is refused on `re`. The pass runs off
the host's loop so a hung `gh` holds nothing up. Its writes need the writer rule above, so a
host running this build sees its closes refused — logged, retried — until the hub runs it too.

`agent-fleet migrate` is the one-shot pass that folds the backlog accumulated before that
check into the same rules: run as the root coordinator, it asks GitHub about every open
task's record and ends the task when the record closed, when the task names no record, or
when its repository is one no fleet.toml and no host's report names — a host gone quiet is
not a repository gone — and only ever for a task whose owner is gone for good: a
`retire.result` that removed it and no later `agent.up` under the same id — a kept retire
outlives a respawn — or an owner presence no longer remembers: its away record outlived the
day the log keeps. A merely-away owner's task stays, whatever its record says,
for the host check and a coming-back owner to finish.
A dry run counts `closed`, `no-issue`, `repo gone` and `stay` until `--apply` writes the ends.

Attempts are a rolling-upgrade migration, not a second ordering system. Writers that read the
hub's `/state` and send the current attempt or terminal id can run against an old hub, which
accepts `re` without enforcing it; therefore writers and host daemons upgrade before the hub.
Once the hub upgrades it refolds the whole log: pre-upgrade writes that carried no `re` keep the
order they were originally sequenced in, while their assignment and terminal event ids become the
attempts new writers must name. A hub-first upgrade makes old writers unable to release or finish
tasks those writers already own and is not a supported order.

Ownership is tied to a live implementer or implementation-lead pane, not to a pane that has
already gone: an `agent.down` moves that owner's open tasks to `orphaned` in the fold and
resolves the blockers open on the tasks that moved — a listing gap is not the work's end, and
the agent may come back (#785). A domain-lead or root-coordinator task survives `agent.down`,
because that role survives the restart and its holder comes back under the same id. An explicit
retire is different: a `retire.result` of `retired`, `stashed` or `gone` releases the owner's open
tasks and drops its process keeps whatever level it holds — and a released task that names no
GitHub record (no `task:<project>/<n>` id, no url into an issue or pull request) ends `canceled`,
because with the owner gone for good and no record to wait on, the owner's end is the work's end;
that end is a consequence of the fold, so a refold shows `canceled` written by no `task.state`
event. `kept`, `refused` and `expired` release
nothing. A request is `requested` until its one answer closes it with that outcome. It pins the
agent's life (the `agent.up` that began it; a re-up in the same pane keeps it) at the moment it was
asked: a newer life — or, for `idle.auto_retire`, `idle.task_ended` or `review.recorded`, new work since the rule's decision — is refused by the host, and a late
answer releases nothing of a newer life. The host answers a request older than 15 min `expired`; a session that does not run the agent does so only after 30 min. If the retire ran all the same, its `retired`, `stashed` or `gone` replaces that `expired` and releases as above. This release is part of the
fold, not a synthetic event appended behind anyone's back. A domain-lead or root-coordinator is a
standing lead: `agent-fleet retire` refuses one (`standing lead; leads are not retired`) wherever
the command runs, unless `--replace-lead <reason>` says why the lead is being replaced — an
incarnation a handoff replaced stands no longer; the role went with the work, so its retire is
only the pane close and needs no reason (#699). Every retire
by agent name goes through the hub, even on the agent's own host: the hub's append order is the
order whose fold pins the agent's life, and only the host may write a retire's result. For a
standing lead the refused `retire.result` is the logged refusal, and the request carries the
replacement's reason as `replace_lead`. The host journals a taken request before running it and
the exact answer and its follow-up events before publishing them (`retire-spool` in the instance
data dir): after a restart it sends them again rather than run the retire again, while a crash
before the answer was complete takes the request up again. The CLI asks nothing of a host that
has sent no health for 3 min and says to restart it. The journal gives up after 24 h on an event
the hub keeps refusing and on an unfinished entry whose request is closed. A host that cannot write that journal
refuses the request.

`agent-fleet task rm --orphaned` is the coded backlog sweep for logs written before that rule:
for every open task whose owner is gone, and every ownerless open task past `submitted`, it
writes the existing events — `task.unassigned` with reason `retired`, `task.state` (`canceled`),
and a `blocker.resolved` for each blocker open on the task. The task writes carry the current
assignment id in `re`. A `submitted` task with no owner is queued work that no agent has
started, not a corpse, and survives the sweep. Tasks of live domain leads and the live root
are outside the sweep by definition; tasks of leads retired long ago are not exempt. The
ownership table still decides what the sweep's actor may write: one still owned by a down lead
takes its owner, its chain or the root coordinator, and an orphaned one its last owner, that
chain or the root. One refused task does not stop the rest; the sweep reports every task it
could not write. The sweep reads the hub itself and refuses rather than choose a bulk cancel
from a stale replica or spool it for later. Running it again is a no-op.

`agent.role` declares an agent's level of responsibility — `root-coordinator`, then `domain-lead`,
`implementation-lead`, `implementer` — and the lead it reports to, with `domain` naming what a
domain lead owns. Whoever spawns the agent, or the agent itself, writes it
(`agent-fleet role <agent> <level> --lead <lead> --domain <domain>`); it is never guessed from a
name or a pane. A role can be declared before the agent's first `agent.up`, survives the agent
going down and coming back, and only an `agent.role` without `level` removes it. An agent's
reports (`agent-fleet role`, and what keeps a lead from being idle) are only those that are up.

`agent.quota` is the usage quota of one agent program account on one host — each machine is
logged in to its own accounts, so `kind` (`claude`, `codex`, `devin`, `agy`, `omp`, or anything new) is
scoped per host. A claude profile that exports `CLAUDE_CONFIG_DIR` is a separate account: its
quota kind is `claude@<the configured value, with non-path characters percent-encoded>` rather than plain `claude`, so routing and `ps`
never confuse it with the stock account. The raw configured value is the account key, so different
spellings of one directory are different keys, except an empty value or the stock directory
spelled `~/.claude`), which stays plain `claude`. The same directory as an absolute path keeps its
own key and reads the stock file. Only a value declared in the profile's `env` splits
an account: a `CLAUDE_CONFIG_DIR` the pane merely inherits counts toward plain `claude`, so a claude
profile should set the variable or unset it. A pane herdr restores after a restart is a fresh shell
without the profile's exports, so an agent resumed there runs on the account that shell names.

A profile with `env_file` pays with that key (#1694): whatever its program and config directory,
its quota kind is `key@<the configured paths, encoded as above, joined with +>`. Where such a
profile points its program at `https://openrouter.ai/` (claude's `ANTHROPIC_BASE_URL`, codex's
`base_url` in `args`), a host that has the key file sends `GET /api/v1/key` every five minutes,
to that fixed address and following no redirect, and reports it as this `agent.quota`: with a cap
one window `credit` (the share spent, no reset) and `plan` `$<limit_remaining> left`, `exhausted`
at zero; without a cap no window and `plan` `no limit set`; on 402 `plan` `no credit` and
`exhausted`. Nothing else of the answer is kept. An agent of a key account that is stopped, and
either stopped no more than six minutes before its account was read as out or ended its turn on
`API Error: 402` (Claude Code names that error `unknown`), is stopped on `quota` with no reset,
and unlike other quota stops with no known reset is handed to `on_quota`. An agent whose turn
ended on `API Error: 402`, with no lead in the fleet tree that is not down and no root
coordinator other than itself, is stopped on `quota` whatever it pays with, and its host raises one
card (`ask.raised`, cause `refused:<agent>@<host>`, the refusal as its context) and tells no
agent. While that card is open, or was closed after the agent's latest refusal, it raises no
other. It withdraws the open one once the agent has sent `turn_end`, or is retired or gone; not
while it is only down. Two get no card: one of a key account that `on_quota` can still move (a
handoff under way, or one its host can make with `--stuck-act`, none having failed), which moves as
above, and an implementer whose tasks are all finished (#3260).

The host samples three file/cache sources every minute:
the newest session log under `~/.codex/sessions` for codex, the
`claude-rate-limits*.json` files in the fleet data directory root for claude (written by
`agent-fleet hook statusline`, the status-line wrapper that stores the `rate_limits` it is fed
and passes the input on to the command it wraps; the hook picks the file by the
`CLAUDE_CONFIG_DIR` it inherits, `claude-rate-limits.json` for the stock directory and a digested
name for any other; a configured account reads its own file, and plain `claude` reads the newest
file no profile's account claims, or only the stock file while some profiles cannot be loaded), and the newest cached `devin auth status` under `~/.cache/devin/cli` for devin. For agy (Google
Antigravity CLI) it runs a 20-second `agy -p "/usage" --output-format json` probe every five
minutes, with stdin closed so a logged-out CLI cannot wait for an authentication code and with
`--log-file` pointed at the null device so the probe itself does not fill agy's log directory.
agy's rows are normalized to
`gemini 5h`, `gemini week`, `claude/gpt 5h` and `claude/gpt week`, those the report has (an
account may lack one); a bucket of another window keeps its name. Epoch reset times
mean the bucket has not started and are omitted. An authentication failure is a report with no windows and
`exhausted: true`. Unlike the file/cache reads, a successful agy probe is published even when its
numbers are unchanged: its `read_at` is the probe time and is the freshness fact spawn routing
uses. `read_at` stamps the data itself, not the scan, so the views can say how stale the numbers
are; a quota event whose `read_at` is older than the folded row does not overwrite it, however
late the event arrives.

A folded row is in one state at a time, read against the clock: **out by window** (a 100% window
whose reset is still ahead), **out by flag** (else, an `exhausted` read at most 30 min old),
**stale** (an older `exhausted` read, not believed) or **ok**. `exhausted_since` is the start of
the current outage: a report that finds the account out keeps it only if the previous row was
still out when that report was read, so a reset no report saw starts a new outage.

**A change of windows.** Plans differ and vendors change them, so the fold keeps in `windows`, for
each quota key, the set of window names its reports have (`key@` balances have none). A differing
set is a change once it has stood 1 h with no report against it, by the clock: most programs report
only when a number moves. A first report is no change, nor is a window that comes and goes within
the hour, nor a report with no windows (a sign-out, a failed read).

```mermaid
stateDiagram-v2
    [*] --> settled: first report with windows
    settled --> differing: a report with another set
    differing --> settled: a report with the old set, or with none, within 1 h
    differing --> changed: 1 h passes with no report against it
    changed --> settled: the next report settles the new set
```

The key's host tells the coordinator once, as `FYI`, while the change is under 24 h old; the id is
made of the key and the time the new set was first reported, so no later report or restart adds
another. `agent-fleet doctor` says it for 7 days (`limits-changed`); the board, the TUI and
`status` do not show it.

`agent-fleet doctor` also says, for each profile of each connected repository, why a spawn of it
would be refused now (`profile`), judged on the host it is pinned to, else this one: quota and
login as reported, agents that never started, and, on this machine, a program the fleet does not
know or an `env_file` it cannot use. With it goes what would start instead by `fallback`. A full
`cap` is not said. What holds a whole host is said once. Profiles of whose limits there is no
report are named as not known (`profile-limits`). `doctor` runs no program for this, so whether a
program is installed or signed in is not known to it.

agy checkpoints its own context, so there is no context-full footer to
read, and `agy` is a native binary, so `ps` shows `agy`.

## Goals

A goal is what should be true in the end, and one lead answers for it (#2130). `goal add` and
the board write these events. A hub refuses to start on a log with an event it cannot read, so once
one is written the hub cannot go back to a version that does not read it.

The fold refuses what the tables do not list, not only the hub: an event carries the version or
the proposal it stands on, so a late or repeated one changes nothing in any copy of the log. "The
person" is the actor `human:board`, "the coordinator" the root role, "a lead" a domain or
implementation lead.

`State.goals` holds each goal by its `goal:<slug>`: project, the current version of its words
(older ones are in the log), its phase, who answers, the change that waits, what the lead said,
open waits, and when it was made and last moved. An ended goal keeps only what the list and a
reopening need. A task's `goal` is what `task.goal` and `task.looked` left on it, and
`created_by` who wrote its `task.created`.

The order (#2576). `State.goal_order` is one order of goals for the whole hub, and a goal's
`order` one of its open tasks. Both hold only what somebody placed, each with `person` when the
person put it there; the unplaced goals stand after the placed ones, oldest first, and the unplaced
tasks newest first. `agent-fleet goal before <goal> [<other>]` and `task before <task> [<other>]` write them, and so does `place` on `POST /board/goals`, as the person; a hub or host from before the two events (#2705) skips them, so it keeps no order.

- A move takes one goal or task and puts it before another of the same order, or last of the
  placed. When nobody placed the one it names, that one and those before it get the place they
  have, then the move is made.
- What the person placed, only the person moves. An agent's move also carries nothing past such a
  place, up or down, by itself or by placing neighbours (the unplaced stand below). Above, below
  and between those places the coordinator orders the rest as it likes.
- Refused: a goal that is proposed, ended or unknown; a task that is finished or under no goal;
  a `before` that is not another one of the same order. The order stays as it was.
- A goal that ends, a task that finishes and a task that leaves its goal drop out. A reopened
  goal has no place.

The phase. A new version keeps a goal `proposed` or `open`, and puts a `closing` one back to
`open`, as does another lead: the proposal was about other words, or the new lead has not said it.

| From | Event | Who | To |
|---|---|---|---|
| none | `goal.created` (`proposed`) | the coordinator | proposed |
| none | `goal.created` | the person, the coordinator, a lead | open |
| proposed | `goal.accepted` | the person | open |
| proposed, not checked | `goal.checked` of the version that stands | the project lead named for the goal's project | proposed, checked |
| proposed | `goal.closed` `dropped` | the person, the coordinator | dropped |
| open | `goal.close_proposed` of the current version, no change waiting | the lead that confirmed it | closing |
| closing | `goal.closed` naming this proposal | the person | reached or dropped |
| closing | `goal.returned` naming this proposal | the person, its writer | open |
| open, closing | `goal.closed` naming none | the person | reached or dropped |
| open, closing | `goal.closed` with `why`, naming the proposal or none | the coordinator | reached or dropped |
| reached, dropped | `goal.reopened` naming that close | the person | open |

**The coordinator ends a goal on the person's words** (#3306, `goal end`). `why` is the words. The
hub takes an agent's `goal.closed` from the coordinator alone, and only where the words are whole
sentences or lines, spacing aside, of what the person wrote: a line they typed in the
coordinator's pane (`said.kept`, without what they pasted and without a fleet tell), a text of
theirs from the board, or their answer on a card; among the newest 2000 such records, written after
the goal was made and last reopened, and in the last 7 days. A `.`, `!` or `…` at the quote's end
may be left out, a `?` may not. A quote of one word is refused; one of two words counts only as all
of one such record. The command sends
the typed lines the turn's end has not sent yet before it writes. The goal keeps who ended it and
the words; only the person reopens it. This guards against a mistake and against other agents'
text, not against a coordinator that writes its own `said.kept`.

**The coordinator answers its own new words** the same way (`goal answer`): an agent's
`goal.change_refused` with `words`, or its `goal.change_accepted`, is taken from the coordinator
alone, about the proposal it wrote, on words the person wrote after it (and in the last 7 days).
Before writing, `goal end`, `goal answer` and a taking back of new words ask the hub's schema: an
older hub would take the event and check nothing.

Who answers: nobody, unconfirmed, or confirmed at a version. `goal.given` to another leaves it
unconfirmed (a lead that writes its own goal is confirmed at 1), `goal.confirmed` with the current
version confirms it, as does a new version the lead writes at once of its own words (after a
change the person accepted it still confirms, as it must see the yes), and a new life of the lead's agent, or a successor that takes its name,
unconfirms it. A host restart, a `/clear` and `agent-fleet rename` keep it; after any other
`agent.renamed` the `agent.up` under the new name is a new life. The goal's end leaves nobody.

Texts have limits in characters, as what they say stays in the state. The hub refuses a longer
one and the fold changes nothing for it (`over_goal_limit`):

| Field | At most |
|---|---|
| `text`, `known`, `why`, a wait's `what`, `left`, the `words` of a no | 500 |
| `goal.said` `text` | 300 |
| `decision.noted` `words` and `question` | 500 |
| `decision.noted` `said` | 100 |
| the slug of `goal`, `project`, a wait's `on` and `pr` | 100 |
| `reached` | 10 lines of 200 |

A change asked for waits until `goal.change_accepted` or `goal.change_refused` names it, and falls
with a new version, another lead or the goal's end.

Who may change the words: the person at once. When they are the person's (written or accepted by
them, or from Start new: `goal.created` with `re`, which the hub checks), the goal's lead and the
coordinator propose. When they are not, the lead changes them at once, and the coordinator asks
the lead in a tell.

A goal that ends leaves its open tasks as work with no goal; a reopening brings them back. A goal
moves (`moved`) when a task is put under it, taken, finished or blocked, a question of its task is
asked or answered, a PR of a worker on it opens, merges or closes, and when it is made or reopened.

### A goal's stages

A goal may take stages before its work: an interview with the person, a summary, the person's yes.
A goal with no `goal.workflow` has none and works as before. The stage is `course` on the goal in
`/state`, a value beside its phase; an older program skips it. Every move needs an open goal; the
table is `Course::next` (`src/state/goals/course.rs`). While `STAGES_ON` is off the hub refuses
(409) each of these events and writes none of its own. With it on, the hub writes, in the same
commit as what caused it:

- `goal.workflow` `interview` for a new open goal, or one accepted, unless its Start new text has
  a `goal.no_questions`;
- while a round is open, a `goal.wait_added` on `operator`, "Questions on the board: round N",
  and while a summary waits, "The summary on the board waits for your yes", in the lead's name,
  which every older page shows; `goal.wait_ended` once there is nothing to answer, a pause and a
  goal asked to be closed included, and the wait anew after the resume or the "Not yet".

Before the person's yes, and while paused, nothing new starts on the goal. The hub refuses (409),
and `task add --goal` and `spawn --goal` refuse before they write anything:

- `task.goal` that puts a task on it, unless it is the one task of the goal's lead (before a lead
  is named, of the lead about to be);
- `task.assigned` of a task on it to anyone but that lead;
- `spawn.requested` (not a handoff) by a lead that has no open task but on such a goal.

A pause, like the wait for the yes, stops new work, not what runs: a `spawn.requested` already
in the log goes on. A spawn that waits in the queue keeps waiting while its retry is refused so;
while its goal is paused its 2 hours do not run, and they count anew from the resume.

A host's and the hub's own events pass. A lead of a goal with stages sends its `spawn.requested`
at once or not at all, never through the spool.

The lead reads what was asked and answered with `agent-fleet goal interview <goal>`: every round,
each question with its last answer ("as recommended" in words), the summary and a "Not yet" with
its words. It reads them off the log, so a lead that took the goal over sees the same. The tell of
an answered round names the command.

A release whose switch over the stages is off (`writers::STAGES_ON`) holds nobody, also on a goal
whose log has stages, so that it is one to go back to. The lock and a pause refuse nothing, a
queued spawn's wait runs through a pause, the rows and `goal_stands` read the goal as one with no
stages, and the two waits the hub writes for a stage ("Questions on the board: round N", "The
summary on the board waits for your yes") are not shown. The hub still takes `goal.resumed` and
`goal.understood`, which only end a hold, and refuses every other event of a stage. What the log
says of the stages is kept: with the switch on again they stand as they were. A hub with the switch
on brings the stage waits of every goal that has not ended in line with its stage when it starts: it
writes the one that is missing and ends the one that is stale, by the rule it follows as it runs.

## Decisions

A decision is an answered question, or what the person said in a chat. `agent-fleet goal decide` writes a note, `agent-fleet ask mark` an answer's mark, the board's presses
the rest. The hub refuses with the reason what the book would not take, and answers a retried note
with the id of the one that stands. A note whose `said` is not `chat` quotes that Start new text: its
words stand in it, and its writer is who it went to or the coordinator. `State` keeps none of them, as it would grow for ever: `decisions::Book` reads them off
the log, given each event after `State` folded it, and refuses what the tables below do not list.
No goal is stored on an answer: it has that of its task when it is looked at.

A note (`decision.noted`) and an answer told in chat (`ask.withdrawn` with `answer`) stand:

| From | Event | Who | To |
|---|---|---|---|
| stands | `decision.noted` that names it in `corrects` | its writer | corrected: only the new words are shown |
| stands | `decision.struck` | the person | struck |
| struck | `decision.restored` that names this strike | the person | stands |

An answer of an agent, such as a lead's to its team, is no decision of the person: `Entry::whose`
says whether the person pressed it, it was said in chat, or it is an agent's, and no note changes
an agent's. `corrects` and `changes` are event ids, in the one spelling the log writes.

An answer is a decision until `answer.marked` says it is a comment, and back. Once the person has
marked it, only they do. An answer the operator changes is corrected by the newer one.

A **line** is an answer with the newer answers of its question, and every note that names one of
the line in `changes`. A decision **holds** when it stands, is a decision, and is the newest of its
line that does. So one of a line holds at most, in whatever order the events came: when the newest
is struck out or marked a comment, the one before it holds again. A newer answer of the operator
takes over the line, and its `changes` names what held in it, else what the old answer stood on.

Only one that holds can be changed, corrected or struck out, and `changes` names one of the same
project. A strike is taken back only while what it changes still holds. A note that corrects another takes its place: it changes what that one changed, and is
of its line; one that names another in `changes` moves to that line and lets the old one go.
A retry writes nothing: the same words, question, goal or project, `said` and writer as a
standing note, the one named in `corrects` aside. Struck words are refused from every agent for the
same goal or project when the question is the same, or one of the two has none. A goal's decisions
are of the project the goal is in now.

## Rules the hub enforces

- **Strict on write.** `POST /events` accepts only known types at `v: 1`, with no unknown fields
  in the envelope or in `data`, with the envelope fields the type needs, at most 64 KiB, and from
  an allowed actor kind, and with every recipient (`msg.sent.to`, `handoff.to`,
  `task.assigned.agent`, `agent.role.agent`, `agent.role.lead`) a full agent id — or, for
  `msg.sent.to` only, the role name `coordinator`. A malformed or oversized event is `400`; a forbidden actor (any `human`,
  any `hub`, or a kind not in the table) is `403`. The board's `POST /board/answer`
  (`{ask, answer, approve?, replaces?}`) is `400` for an unknown ask or an empty answer, on one already answered a post that repeats the held answer and
  `approve` is a duplicate (the held tell's id back, nothing appended), a differing answer is a
  re-answer only when `replaces` names the held one (`409` otherwise, so a stale tab cannot
  silently replace a newer answer), and one with a pending answer is `409`. Clients apply the same rules before sending,
  so an invalid event is refused locally and never spooled.
- **Exclusive assignment and ownership writes.** `task.assigned` for a task that already has
  an owner is `409`. The check and the append happen under one lock. Release with
  `task.unassigned` or finish the task to free it. Claiming a finished task is an explicit
  reclaim naming the terminal `task.state` it reopens in `re`: it reopens the task (`working`),
  so it is exclusive again. A bare `task.state` never reopens one. A handoff is the one takeover
  (#474): once the replacement's successful `spawn.result` has folded the target incarnation's
  handoff to `replaced`, the host of that spawn may assign the replaced agent's task to that
  spawn's agent; a requested, failed or expired replacement is no authority (#553). Nobody else
  may, and not to another agent, and never a finished task (#477): only the lead or a plain
  claim reopens one. The takeover names the assignment it acts on in `re`. `task.state` and
  `task.unassigned` go through the same table: they must name the current assignment in `re`
  and come from the owner, its lead chain or the root coordinator, or the write is `409`.
  The fold applies the same table to what is already in the log, except that
  pre-attempt writes are kept in their historical order, and leaves a refused move unchanged.
- **A handoff moves the work (#474).** Once a spawn with `replaces` succeeds, its host reads
  the hub's authoritative state and assigns the replaced agent's open tasks as they stand once
  the spawn is done: those it still owns, and those now orphaned with it as their last owner,
  so work its `agent.down` released while the replacement spawned still moves (#545). One it
  finished stays so. The spawn's own task moves when it is open and unowned then (even one
  released meanwhile: it is the spawn's), except when it is provably an earlier same-id
  incarnation's orphan. Each takeover names the attempt it acts on. When the
  hub refuses that attempt as stale, the host re-reads the hub and retries once against the
  authoritative attempt if the task is still the replaced agent's open work (or an orphan whose
  last owner is the replaced agent), or is the spawn's own open unowned task, with the same
  earlier-orphan exception. A task that still
  cannot move is named in the lead's `HANDOFF` tell (`ref` the new name):
  `<old> → <new>, profile <profile> (<why>)`. An open orphan whose last owner is the replaced
  agent, whose release time is absent in an old state document or falls within five minutes
  before this incarnation's spawn request (the writer clock-skew window), is unknown work:
  the tell names it and the replaced agent stays up. One released before that window is
  provably earlier same-id work: it neither moves nor keeps the replaced agent up. If the
  host cannot read the task list or the handoff state proving its
  success, no task moves and the tell says so. Where the old agent's program can move a session away from its
  pane (Claude Code, `ended.rs`, #2506), on herdr and tmux, the host asks twice. Before the
  replacement starts it refuses, with a failed `spawn.result`, a handoff beside a session that is
  not the old one's and writes under its name: nothing was started, and the handoff can be asked
  again. Before the old pane closes, and before its name is taken, what the program moved out of
  the pane is ended; without proof of that the pane stays open, the name is not taken (it is asked
  again), the tell says why, and the host closes the pane on a later pass, once the proof holds. Records that cannot be read refuse only
  where a name goes over (the coordinator's, a lead's, `takes_name`): a plain agent is handed off
  as before, and the tell names what was not proved and why. A session that did not move ends with
  its pane. The replaced agent's pane and workspace are
  closed only when its start is verified and every task moved, so review tells and FIX requests
  go to the right agent. The pane stays open, too, while its prompt line holds text that was not
  sent, or its screen cannot be read; a suggestion the program draws there is no text, nor are the
  words Claude Code's list of sessions offers in its own empty box, and an agent in a turn or with
  a background shell is no reason (#3075, #3085). The tell says why and names `retire <old>
  --pane-only`. The host asks again every 5 minutes, also after a close that failed, for as long
  as the successor is up and the old agent was not started again, and closes the pane once nothing
  holds it. On such a later pass a turn of the old session holds it too, by its recorded state or
  by its screen: somebody gave it that turn after the handoff (#1390). The lead
  hears (`INFO`) only when the reason changes. After a host restart the handoff is taken up again
  while the old agent is up and got no work since; a tell it never read is no work. Over what may
  be a draft the host does not try again for the pane of an agent started by hand, which stays
  until it is retired, nor ever for a forced handover's. No card is raised for a replaced agent:
  `ask retire` refuses one and says what holds it. A program whose prompt line the fleet cannot read at all
  keeps only the pane of an agent started by hand. A pane or workspace already gone counts closed — herdr removes a
  workspace when its last pane goes, so its `*_not_found` answer is the goal met (#699). Only
  the call's own gone codes count — `pane_not_found`/`terminal_not_found` on a pane close,
  `workspace_not_found` on a workspace close; another refusal is a real failure. A workspace's
  close counts its panes on herdr and tmux, where it takes them with it — Orca's is a no-op that
  proves nothing about the pane. When the pane verifiably stays open the tell names the fleet
  way to close it: `agent-fleet retire <old> --pane-only`, which only an agent a handoff
  replaced may take — its host closes the pane and nothing else; a downed agent's recorded
  pane is closed only on a positive name match (herdr reuses pane ids) — a pane another agent
  took, an unnamed holder, and an `agent_not_found` answer leave it open and say so. A retire
  asks the same of the pane of an agent that is up, and refuses, with nothing removed, where
  the answer is not that agent (#2851): the pane asked is the one its presence names, else the
  spawn answer's. A pane id is given out again after the multiplexer restarted: tmux starts at
  `%0`, and herdr 0.9.5 gives the id of a workspace closed before the restart to the next one,
  and starts at `w1:p1` when its session file is gone. The refusal ends when presence names the
  agent's pane again, or a person closes it. The
  replaced incarnation holds the tree
  no longer either way: it went to the replacement, so its own `retire` closes only its pane,
  and the `retire` of the chain's last agent closes it with its own before the tree
  goes — never removed under it, never refused as another agent's tree.
- **One handoff state per incarnation (#640).** The state is on the replaced agent's own spawn:
  `none`, `requested`, `replaced` (`old_closed`), `failed`, `suggested`; the table is
  `handoff::next`. `replaces` is read as that spawn's request id or the agent id, and `handoff`
  as who asked (`quota`, `worn`, `manual`, `release`, and `wider`, which is read and written by nothing yet, #2894; absent reads as `manual`). Writers still send the
  agent id and no `handoff`, so an older peer takes the event; the new shape ships later.
  A pre-#640 handoff restored from a state snapshot has no per-incarnation `requested` state
  its result can complete; its proof is absent, so it fails closed with the replaced agent up.
  A request is never spooled: the hub answers `409` to one whose target has no spawn record,
  and to a second one while one is open or done. A host asks nothing on its own after
  `HANDOFF?`. A failed or expired spawn allows a retry. A `requested` replacement nobody
  will answer lapses to `failed` (#503): the fold moves it once the replacement's record is
  pruned, or once that request was never started `REQUEST_MAX_AGE` (15 min) after it was asked
  with its agent not up. The lapse reads the fold's order, not the writers' clocks: a late ok of the
  lapsed attempt with no retry opened since is accepted and turns it `replaced`, while once a retry
  is open the lapsed attempt's answers are refused. Task takeover authority and the
  replacement's work list read this state too: only `replaced` counts, never a bare
  `spawn.requested` scan. A legacy agent-id `replaces` is bound to the incarnation whose
  handoff the request opened, and every takeover read ends when that agent id is spawned
  again; an orphan counts only when its release is at or after the replaced incarnation's
  spawn request. One released in the five minutes before that request may be writer clock
  skew, and a pre-#545 state document has no release time; both are unknown work, so the
  handoff does not close the replaced agent and the lead's tell names it. An orphan released
  before the skew window is provably earlier same-id work: it neither moves nor blocks the
  close.
  The same proven link is the only way a replacement inherits the predecessor's delivered
  `READY`, worktree home, or borrowed reviewer tree. The PR lifecycle's implementer binding moves at that successful
  spawn too — never at a mere `agent.up` a failed handoff may have reached first — so even the
  replaced worker's late `READY` binds the replacement; the predecessor remains an implementer
  of the same work for verdict independence. If the replacement is still that work's active reviewer, the move is refused for independence
  and the same successful-spawn evidence is re-offered when the review finishes or its reviewer is
  replaced. A replacement's `READY` that folded before the successful handoff is kept as durable
  evidence and replayed through the same transition when the handoff lands, with the handoff's
  profile, repository and lead filling what the early fold could not yet know.
- **A READY takes a gone implementer's PR over (#1586).** Without a handoff, the implementer binding
  moves from O to N when N tells `READY` on the PR and all of this holds: N owns a task that O owned
  directly before it, a release in between or not (`Task.before`); a person, a lead or the root gave
  it to N, by its own `task.assigned` or by asking for the spawn the host's assignment answers (a
  task N took itself is no proof); N wrote the READY after that assignment; O was gone when N wrote
  it, retired or down for 10 minutes (`GONE_AFTER`); and N may be an implementer of the PR (no lead,
  not its reviewer). Every time is the events' own, never a clock's, and the evidence may fold in any
  order. The move is the handoff's: O stays an implementer of the same work, so its later `READY`
  moves nothing and neither O nor N may approve. An O the log forgot (a day after its down) counts as
  gone for a READY of that day; one the log never saw up does not. No event ties a task to a PR: an N
  that was given one of O's tasks can take another of O's PRs by naming it in its own READY.
- **One implementer, one PR (#457), the lead's call.** `task.assigned` to an `implementer` that
  already sent a `READY` in its current incarnation (`State.delivered`, cleared on its
  `agent.down`; a handoff's replacement inherits its predecessor's when it comes up, as it
  continues that PR, #477, and the handoff's host may still move the predecessor's work to it)
  is `409`, unless it owns the task or was its last owner, or the assigner is on its lead chain
  or the root coordinator: whether one PR or several is faster is the lead's call. So the implementer
  claims no new work itself and no other agent gives it any. A task done or a tell sent without a
  `READY` binds nothing, and only `implementer` is bound. The sequencer and the fold use the
  same rule.
- **Idempotent append.** An event whose `id` is already in the log is acknowledged as
  `{"duplicate": true}` and not appended again, before any other check, so replaying an
  accepted event never fails, even after the rules tighten.
- **A readable log.** The hub refuses to start on a log holding events it cannot parse or fold:
  that means the binary and the log drifted apart. A task event the ownership table refuses is
  not a parse failure; it folds as no change, exactly as the sequencer would have refused it.
- **Bearer token.** Every endpoint needs `Authorization: Bearer <token>`; a missing or unknown
  token is `401`. The hub creates a random shared token file (mode 0600) on first start;
  clients read the same file. Before that `401` the hub reads and drops the rest of the request's
  body, at most 10 MiB and for at most 1 s, so that a client still writing gets the answer and no
  connection reset. It reads none of a body declared longer, or one that waits for `100 Continue`.
- **The token binds the actor.** `agent-fleet mint-token <scope> --out <file>`, run where the
  hub runs, writes a new token to `<file>` (mode 0600) and appends `<scope> <token>` to the
  hub's token table, `hub-tokens`. The hub reads the table when it starts. A `host:<name>`
  token may post as `host:<name>` and as agents `agent:<name>/…`; an `agent:<name>` token only
  as agents `agent:<name>/…`. The shared token may post as any actor, except a host that has a
  `host:` token of its own. Any other actor is `403`, checked after the duplicate check, so a
  replay is still acknowledged. Every valid token reads; only the shared token answers the board.
  Upgrading changes nothing until the operator mints tokens: no table, the shared token keeps
  every right it had. Migrate one host at a time: mint `host:<name>`, copy the file to that
  host, run its `agent-fleet host --token-file <file>` (the flag, not `AGENT_FLEET_TOKEN_FILE`,
  which its agents would inherit), restart the hub. From then on only that file posts as that
  host. To take the shared token away from a host's agents, mint `agent:<name>` and make it
  that host's `token` file. A token file guards against other hosts, not against a process of the
  same Unix user on the same machine, which can read it (see Who can post as a host).

## Who can post as a host

A `host:<name>` token stops other machines from posting as `host:<name>`. It does not stop that
host's own agents. The host agent runs as the Unix user its agents run as, and that user can read
every token file the host reads. So an agent can post as its own host, for example a `proc.hung`.
That report alone kills nothing: `agent-fleet kill` checks every hung report against the live
process itself (see Killing processes), so a forged report cannot kill a process that is not
idle by the watch's rules. A forged `proc.orphaned` is checked against the live table too (#547): `kill` accepts the proof
only while the process is still reparented (to init or the user's service manager, or in a group
whose leader and parent are gone) or runs under a reparented process that is itself a proof root.
Every proof kind starts from such a process, so a forged proof cannot take a program attached to a
shell or a pane. It can still name a process that really is reparented, outside every agent's tree
and past the judge's other guards; the sealed token below closes that.

On Linux the token can be kept from the agents (#547): `agent-fleet host-install` (as root, once per
host) puts the token in a root-owned file and runs the host from a system unit whose launcher seals it
in a possessor-only session keyring; the host takes it once at start and turns non-dumpable. Then an
agent cannot read the host token or the host's memory. A host that is not installed this way, and
every macOS host, still reads a token file its agents can read. The limit: the launcher runs as root only from a root-owned copy of the binary, but it then starts the *user's* `agent-fleet host`, which self-update rewrites, so a same-uid process that replaces that binary reads the token from its keyring at the next start. The install pins the hub address in the unit, so a sealed host never sends the token to an address read from a data directory its agents can write.
The host never gives the token to the `coordinator tick` it starts, which is the user's program too (#3239): the tick hands each event to
the host over a socket pair, and the host posts only a `pr.state`, a `TICK` to the coordinator, and a `CHECKS`, `CHANGES`, `MERGED`, `REPORT` or `INFO`
to an agent of the fleet or to who led or merged the ended PR it is about, each as itself. The limit here: who replaces that binary can have those events written as the host, but does not get the token from a tick. The hub's own `token` and `hub-tokens`
are a separate matter (item 3 below).

The host cannot yet run as a separate user. Each of these host features needs the agents' uid,
and each runs in the host agent, not in the agents' CLI:

- **herdr.** herdr creates its socket with mode 0600, owned by the agents' user. Another
  non-root user cannot connect, so presence, doorbells, spawns, stuck causes and handoffs stop.
- **The process scan and the watch tick.** On Linux, `/proc/<pid>/cwd` and `/proc/<pid>/fd` of
  another user's process are unreadable without ptrace access, so `agent.usage` loses its cwd and
  `worktree.procs` and the orphan proofs miss processes. `lsof` run as another user exits 0 and
  leaves out the agents' sockets and output files. The watch tick then sees a server or a writer
  as idle and reports it `proc.hung`: a false proof that `kill` accepts. On macOS, `lsof` needs root
  for another user's processes.
- **Spawns.** The host runs `git fetch`, `git worktree remove`/`prune` and `git branch -D` in the
  agents' checkout, and the `ready` script in the new worktree. As another user these fail on
  permissions or leave files the agents cannot change, and git refuses a repository another user
  owns unless `safe.directory` names it.
- **Quotas.** The host reads `~/.codex/sessions`, `~/.cache/devin/cli` and
  the claude rate-limit files in its own data directory, and runs `devin auth status`, all as its own
  user. As another user it reads another account, or nothing.
- **Device orphans (macOS).** `simctl list devices booted` lists the caller's simulators. As
  another user the list is empty, so a tool on a booted simulator looks orphaned when it is not.

Root reaches herdr and every process, but then `git` and `ready` write root-owned files into the
agents' repositories, and quotas and simulators are read for root. So root is no answer either.

The host never signals an agent's process: `agent-fleet kill` runs in the agent's own CLI as the
agent, the TUI's kill runs as the operator, and the host signals only its own update build.
Self-update needs only the host's clone, `git` and `cargo`.

What the operator can do today:

1. Mint `host:<name>` on the hub machine and run that host with `--token-file <file>` (see The
   token binds the actor). Other machines can no longer post as that host.
2. Mint `agent:<name>` and make it the host's `token` file in its data directory, the file every
   agent CLI on the machine reads by default. Its agents lose the shared token, but they can
   still read the host's own file.
3. Keep the hub out of the agents' reach: run it on a machine, or as a user, no agent runs as,
   from a binary and a data directory agents cannot write. Its data directory holds the shared
   `token` and `hub-tokens`, every scoped token. The hub follows its binary, so a binary an agent
   can replace runs the agent's code as the hub. Agents that cannot read the hub's URL file need
   `AGENT_FLEET_HUB`.

## Tolerant on read

A reader keeps an event of a type it does not know, or of a known type at a newer `v`, verbatim,
skips it in the fold, and counts it in `state.unknown`. It never crashes on it and never drops it
from the log, so host agents and CLIs upgrade independently of the hub.

## HTTP API

| Method | Path | |
|---|---|---|
| `POST` | `/events` | append one event; `200 {"id", "duplicate"}`, or `400/401/403/409/413/415/422/500` with `{"error"}` |
| `POST` | `/events/batch` | `{"events": […]}`, many events in one request (#2676): `200 {"results": […]}`, one result for each line from the first, in order, each taken as a single post and checked against the ones before it, so a refused line stops nothing. A result has `status` and what `POST /events` would have answered, with the `id` that was sent on a refusal too (null for a line without one). Fewer results than lines: the hub stopped before a line that would answer `500`, after 100 lines, or once 3 s had passed (the first line is always taken); what has no result was not taken, so it is sent again. One wait for the commit for all of them; a commit that fails is `500` for the whole request, and sending it again is safe by id. A body over the limit of a single event (2 MB) is `413`, one with no `events` list `400`. A hub from before has no such route and answers `404` with no body |
| `GET` | `/events?after=<id>&limit=<n>` | the log in arrival order after the given event, at most `limit` (default 1000); `410` if the cursor is not in the log |
| `GET` | `/events?types=<a>,<b>` | the same, only the events of those types, through the index on the type (#1722). A hub from before answers every type, so the reader picks its own |
| `GET` | `/events/stream?after=<id>` | SSE: the backlog after the cursor, then live events; `410` for an unknown cursor |
| `GET` | `/state` | the folded state; gzip-encoded when the client accepts it. The CLI and the host ask for that unless the hub runs on their machine: its URL is written as loopback (`localhost`, `127.*`, `::1`) and the instance's own `hub.db` or its write-ahead log was written in the last 10 minutes. The near end of a tunnel has the address but no such log |
| `GET` | `/schema` | the same document as `agent-fleet api schema` |
| `GET` | `/board` | the board projection of the state, `doctor`'s findings, the worktree each agent is in, `tokens` (absent while none are counted: `tasks`, the sums of each task sent, over the 90 days kept; `teams`, of each lead with its team over `team_days`; a sum is `output`, `input` (all three kinds), each `null` when unknown, and `partial`, why the true number is higher; once anything here has a list price, `priced` (`on`, the day the price pages were read; `own`, a machine's rows among them) and each sum's `price`, in words, and `off` (`tokens`, `why`) when a part is not at list price), the Inbox (each item's `pending`: `{answer, approve, held, until, by, at}` or null), `given` (the up `coordinator` or null, and the newest three `TASK`s sent from the board, each `{id, press, text, since, state, outcome, agents}`; `state` is `sent`, `late` after 10 minutes unrung, `delivered`, `read` or `dead`; `agents` are those started for it, each `{id, by, host, state, tasks: [{id, title, state}]}` with `state` null for one that is not up; `outcome` is `unlinked` with none, `working`, `done` or `failed`, and null for a task the fold did not follow; `card` under a report, here and in `chats.tasks`, is the question it speaks of, `{id, question, answer?, at?, open?}`: one whose id the report names, else the newest to the person about a task linked to this work, raised after it and no later than the report, else absent; `says` in `given` is true where the hub has `/board/say`; `repos` in it is one `{repo, hosts, agent, waits}` for each repository a host serves: `agent` is the one on its scripts, from the function `repo sample` asks, or null; `waits` is the press of the newest `TASK` asking for them (`Set up <owner/repo> for the fleet on <host>…`, or the older `Set up cleanup for <owner/repo> on <host>…`), whose work has not ended and that no such agent was started since, or null), `now` (the hub's clock at this answer, for the seconds left of a pending one), `rest` ([why agents rest and what has nobody](#agents-at-rest-beside-free-work)), `task_window`, and `images` (an open Inbox ask's picture names, by ask id): what the board page reads. `?all=1` includes all tasks; without it the finished tasks are those of the last 7 days, and with `?ended=1d` only those finished in the last 24 hours, those failed in the 7 days and those a card, an open question or a finding names, said by `task_window.ended_days: 1` (#2405); an `ETag`/`If-None-Match` answer is `304` when nothing changed. The tag is of the body without its `now`, so an event that changes nothing on the board leaves it; time-only findings refresh at most a minute apart; the body is gzip-encoded when the client accepts it. `?wait=<seconds>` (at most 20) with the board's `ETag` is kept until the board is another one (`200`) or the time is over (`304`); a kept request builds the board at most once a second, for all of them together. An answer says `Board-Wait: 20` when the hub keeps requests; it says nothing on a `wait` refused at once: 32 are kept already, or the hub is about to replace itself. `?since=<ETag>` asks for what changed since that board, see **Only what changed**. Every `200` and `304` has `Board-Page`, the name of the page `GET /` serves now (#1963): a hash of the built page, so only a changed page changes it |
| `POST` | `/board/differs` | `{page, names}` (#3117): a board page found that the board it put together from changes is not the hub's; shared token only. `page` is the name the hub wrote into it, `names` the entries, never what is in them. The hub keeps the first 20 names, 120 characters of each, and writes `_` for every character but ASCII letters, digits and `-_./:#`. It logs a line, at most one a minute, and as the actor `hub` sends the coordinator one `FYI` for the page it serves and one for all others, once while it runs. `200 {now}`; `400` for a body over 32 KiB or without a name |
| `POST` | `/board/answer` | `{ask, answer, approve?, replaces?}`: the operator answers an Inbox ask; shared token only. Sent at once: `200 {id, duplicate, now}`. With `hold: true` and `press` (the page's own id of the press, 1 to 64 characters) it is saved and sent at `until`: `200 {held, until, duplicate, now}`; the same `press` again, also after the send, gets the same `held` and `until`. `held` and `until` are null when the answer in force already says the same. `409 {error, now, pending}` while another press is pending. Every refusal carries `now` |
| `POST` | `/board/undo` | `{ask, held}`: takes back a pending answer; shared token only. `200 {undone: true, now}`, or `409 {error, now, answer, at}` with the answer that stands (null when there is none) once it was sent or when `held` is not the pending one |
| `POST` | `/board/task` | `{text, press, without_questions?}`: the operator gives the fleet work (#1496); shared token only. `without_questions` ("Start without questions", #3035) also writes `goal.no_questions` for the text, in the same request: a goal made from it begins with no [interview](#a-goals-stages); `409` with nothing sent while `STAGES_ON` is off, and `given.stages` is on `/board` only while it is on. The hub writes `msg.sent` from `human:board` to `coordinator`, kind `TASK`, `ref` `press:<press>` (1 to 64 characters), `project` the coordinator's session: `200 {id, duplicate, now}`. The same `press` again writes nothing (`duplicate: true`; `id` is empty once the fold has dropped the tell). `400` for an empty text or an event over 64 KiB, `409` when no coordinator is up, and for a text that asks to set a repository up (`Set up <owner/repo> for the fleet on <host>…`, or the older `Set up cleanup for <owner/repo> on <host>…`) when it is asked for already: a task not yet acted on, or an agent at the scripts (#1902) |
| `GET` | `/board/say?task=<id>`, `?given=<id>` or `?goal=<id>` | what the person can write about a task, about a sent text (`given`, its `TASK`'s id) and its report (#3251), or to a goal's lead (#2918); shared token only, a paired phone has it too. `{to, questions, said, missing?}`: `to` is who gets words now, `{agent, as}` with `as` `owner`, `lead` or `coordinator`, or null when nobody is up; `questions` the newest 50 of the task, each `{id, question, by, since, you?, answer?, at?, answeredBy?}` (`you`: it waits for the person; `answeredBy`: an agent answered), one taken back with no answer left out; `said` what was written here, each `{id, text, to, since, state}` with `state` as in `given`, while the fold keeps the tell; `missing` why answers the fold has let go are not there (the decision book is not read). `400` for an id that is not on the board. For a goal, `questions` is empty and two fields more come: `answers`, the `goal said` of the goal, each `{id, by, text, at}`, and `older`. Both are read from the log, off the hub's lock, as are the words of `said` whose tell the fold has let go (these have no `state`); a read that fails is said in `missing` and `answers` is then empty; the newest 20 of `said` and `answers` together are given, and `older` says that more was said |
| `POST` | `/board/say` | `{press, text, task}`, `{press, text, given}` or `{press, text, goal}`: sends the words; shared token only. To the task's owner when it is up and the task has not ended, else its lead when up, else the coordinator; for `given` always the coordinator; for `goal` its lead when up, else the coordinator. Worked out as it is sent: `200 {to, duplicate, now}`. The hub writes `msg.sent` from `human:board`, `ref` `press:<press>`, to an owner or a lead as `DECIDE`, to the coordinator as `TASK`, which is then a line of `given` too. No event has a field for what it is about: the text ends with a line `[about <id>] "<title>"` (no title for a task of an issue or with a link, whose title may be a forge's words), by which `said` finds it, and which the board does not show. A tell about a goal to its lead has one more line after it (the coordinator's has none: it answers by a report), which asks for the answer with `agent-fleet goal said <goal> "…"` and says that this replaces the sentence on the goal's card; the board shows neither line. The same `press` again writes nothing (`duplicate: true`). `400` for an empty text, an id that is not on the board or an event over 64 KiB, `409` when nobody is up |
| `POST` | `/board/dismiss` | `{id}`: the operator clears a sent task from `given` (#1971); shared token only. A note in the hub's store, no event: the work goes on. `200 {now}`, also for one cleared already; `400` for an id `given` does not list, neither in `sent` nor in `chats.tasks` |
| `POST` | `/board/retake` | `{ask}`: "This was not me" on an answer a chat gave (#2192); shared token only. Raises the question again, see **A chat's answer**. `200 {now}`, also for one raised again already; `400` for a card with no answer from a chat; `409` when neither asker, lead nor coordinator is up |
| `GET` | `/board/goals/goal?id=` | one goal's page, `GoalPage` of `web/src/goals.ts`; shared token only (a paired phone has it too), `404` for a goal there is none of. `GET /board` has `goals` (`GoalsBoard`) too, also while there is no goal. Each of its projects carries `lead` where one is named to lead it (`lead.project`), `order` is their names as the order of projects stands, a project's `proposals` counts those nobody has decided on, and `writes` says that the hub offers what is new of #2823: the page then has its "Map" of goals, projects and leads. `inOrder` is the view "In order": `goals` as the queues take them, each with `id`, `project`, `text`, `lead`?, `person`? (the person placed it), `up`? and `down`? (an arrow can take it past the goal beside it), `begun` (its tasks under way or blocked), `free` (those nobody has begun, in their order, each with `person`?) and `next`? (the lead whose next task is the first of `free`, on that lead's first goal with one). Since #3299 each also has `name` (short, from its id, else its words), `beside`? (as `holds`, with what waits for the person left out), `steps`? (what the person has to do with no question open on it), `work`? (the tasks in work: `id`, `title`, `does` = `works`, `shared` with `of`, `asks`, `handed`, `rests` or `nobody`, `agent`?) and `own`? (what waits for our own work), and beside `goals` stands `outside`? (what waits outside the fleet, over all goals and work with none). `own` and `outside` are lists of `{kind, who?, tasks}`, the tasks that wait for the same: `kind` = `task`, `who`, `not-said` or `failed` in `own`, `outside` or `time` in `outside`; a task has `id`, `title`, `goal`? (in `outside`), `after`? (the title of the task before it), `since`?, `until`? (when it ends or is looked at again), `past`? (that time is over), `ends`? (its end in words) and `looks`? (who looks again). `begun` stays for a page opened before the update. Each of `rows` has `way` ("In order" takes it, and `holds`, from the row of the same id), its tasks counted as `done`, `working`, `yours`, `held` and `todo` (cancelled ones in none), and, unless it is only proposed, `holds`: `line` (`moves`, `operator`, `stuck` or `paused`), `text`, `since`?, `until`? (when what holds it ends, in no words of `text`) and `rest`?, shown as "text, how long: rest"; `text` and `rest` are cut at 300 characters. `sums` counts the rows that have `holds`: `goals`, `moving`, `waiting`, `stuck` and, absent while none is, `paused`. A goal's stages come before its tasks and agents: a paused one is `paused` ("Paused by <who>", its why in `rest`, `since` where the pause kept its time), counted in none of the other three, drawn in the plain colour and not marked as still, unless a question, a close or a change waits for you; before your yes, with nothing waiting for you, the line says what its lead does (`moves` while the lead is at work or was less than an hour ago, else `stuck`). "In order" gives no `next` at a goal that is paused or before your yes. The three are absent from an older hub. A row that has `holds` takes its `mark` from the same answer: `working` where it moves, `asking` where it waits for you, `stuck` where it is held (blocked, or a wait outside), else `idle`. An agent that holds a task of it, rests and gives no reason, or was told something, is between two turns for ten minutes (#3254): the line is "<agent> was at work N min ago" or, told something since, "<agent> was told something N min ago", and its task counts as `working`. A lead has an hour, always from when it last worked, whatever it was told since: "Its lead was at work N min ago" for the goal's own lead. A lead is the coordinator, an agent in a lead's role, or the lead of a goal that has not ended. After that the goal is `stuck` by it, and one that was told something "was told something and has not answered". `toldAt` is there as far as the state still holds the tell; the decisions come from the decision book, and are left out until it is read ([Goals](#goals)) |
| `GET` | `/board/goals/history?id=`, `/board/goals/none?project=`, `/board/goals/reached?project=` | `History`, `NoGoal` and `Reached` of `web/src/goals.ts`; who may as for `goal?id=`. `history` takes the words of each version from the log, by the event the state names for it; `404` for a goal there is none of. A sent text on `GET /board` (`given.sent`) has `goal` (`GivenGoal`) where it stands under one: written from it (`goal.created` with its `re`), else that of a task given for it |
| `GET` | `/board/goals/proposals?project=` | `Proposals` of `web/src/goals.ts`: the work agents propose in the project, what waits first, then the decided ones, each with `goal` where it was started as one; who may as for `goal?id=`. Writes nothing. `goals.suggested` of `GET /board` has the ones that wait in every project: the newest three and how many more each project has, outside the Inbox's number |
| `GET` | `/board/goals/decisions?project=[&who=leads]` | `Decisions` of `web/src/goals.ts`; who may as for `goal?id=`. From the decision book, which a thread reads off the log after a start: until it has, `503 {error: "reading the log"}`, and where it cannot, `503` with why until a restart, and `board.goals` and a goal's page leave their decision numbers and lists out rather than say none. `who=leads` groups the answers of leads to their teams in place of the person's decisions |
| `GET` | `/board/goals/rules?project=` | `Rules` of `web/src/goals.ts`: who says yes to a merge there (`[merge] mode`) and the rows of who decides what; who may as for `goal?id=`. Read from the checkout of the one repository of that name connected on the hub's machine (its fleet.toml as `origin/HEAD` has it, as of the last fetch) over the machine's file, off the hub's lock, one reading a minute, a refusal kept as long as a reading (a press that writes forgets both). `models` (`role`, `model`) is what a spawn in that checkout starts each role on, and is left out without `[classes]`. `asked` is left out once `[merge.repos."owner/repo"]` of the machine's file has a `mode`: that is the person's answer. `404` where none is connected, `409` where a file does not read. `projectLead` is who is named to lead the project, read at every ask. A row the repository's file gives to the lead with no yes of the person yet has `source` `Repository, waits for your yes`. `waits` (`number`, `url`, `value`, `is`, `mine?`, `holds?`), on a row and beside `mode`, is the pull request the newest Save of that key opened, from the log alone, the forge not asked. `is`: `open` while the log has it open, and for 10 min after the press where the log has not seen it (so where no tick runs the line goes then, though the pull request may still wait); `moved` where its head is no longer the one of the yes; `closed` for an hour after; `merged` until the file on the default branch says the saved value, an hour at most. A closed one whose value that file says already is not said (the reading fetches that branch for both). `mine`: the mode in force lets the person merge it, not the fleet. `holds`: a stricter mode, written to this computer at the press. Writes nothing but that fetch |
| `POST` | `/board/goals/rules` | `{project, mode}`: "Allow it" (`mode` is what the repository asks for) or "Keep mine" (what holds) writes `[merge.repos."owner/repo"] mode` into the fleet.toml of the hub's machine, and nothing else. "Keep mine" is also recorded, as Save's yes is, with a no. Where that section has a mode, a looser one in the default branch's file is asked again only while the newest of the person's Save and Keep mine presses for the repository, read from the log, is Save's yes to that very mode; nothing looser is written without "Allow it". Shared token only. Taken only where that machine runs the merges: `[merge] host`, as it counts for the repository, names it, or it is unset and no other computer of this hub reports that repository (one that is away counts). Else, and for a press on what is no longer asked, `409` with why. Refused while this release writes nothing new |
| `POST` | `/board/goals/rules/models` | the signed-in board's "Save" on a project's models: `{project, roles}`, each of `project-lead`, `goal-lead`, `reader` with a class of the hub machine's `[classes]`. Writes `[roles]` in that machine's `fleet.toml`, so for every repository run there; `409` for a role the repository's own file sets, and while this release writes nothing new . A role the repository's own file sets has no `key` on the Rules answer, and `repo` with the file's name and, on GitHub, its address on the default branch |
| `POST` | `/board/goals/rules/save` | "Save" on Rules (#2823), `{project, mode}` (or a row's `{project, key, who}`, "Who decides what, in fleet.toml"), the operator only: a commit on the default branch that changes `[merge] mode` of `.agent-fleet/fleet.toml` and nothing else, pushed (never forced) to `agent-fleet/merge-mode` (a number after it where one is left over) from the hub's checkout, and a pull request of it with the hub's own sign-in. The press is recorded as an answered question of rule `merge approval` at the head, with one `FYI` to the project lead, else the coordinator. A stricter mode than the one that counts is also written to the machine's `[merge.repos]` section where its merges run here. `409` with the reason: another build on a computer that works on the repository, a pull request already open (named), a file that cannot be changed by that one line, what git, the hook or the forge said, and while this release writes nothing new. . Where the hub computer's own `[decide]` keeps a row the person's (`elsewhere` on the row: who decides it in other projects once the line is gone), `lead` is refused unless the body has `unkeep`, the person's tick. With it the pull request is opened first, the yes recorded, and only then that one line taken out of the machine's fleet.toml, every other byte kept: it counts for every project of that computer. A step that fails leaves the line, and a second Save goes on from there. A fleet.toml that does not parse is named with the place and the kind, no line of it |
| `GET` | `/board/goals/notes` | `Notes` of `web/src/goals.ts`: what agents wrote down as said by the person since there are goals, of every project, newest first, a struck one included; who may as for `goal?id=`, `503` as `decisions`. A note's `task` is `{id, title?, url?}`; `board.goals.noted` holds those of them the person has not seen, and `notedAll` how many there are |
| `POST` | `/board/goals` | a press on the goals page: `{press, do, goal, …}`, `do` = `accept {version}`, `reword {on, text, known?, why?, accept?}`, `change-yes {proposal}`, `change-no {proposal, words?}`, `close {outcome, proposal?, hold?}`, `not-yet {proposal, words}`, `take-back {held}`, `again {on, version}` (the hub copies that version's words), `give {lead?}` (no `lead`: only the coordinator is told), `move {project}`, `reopen {}`, `task {task, goal?}` (no `goal`: off it), `place {goal | task, up?, past}` (an arrow of "In order", #2576: the goal, or the task nobody has begun, goes up or down past `past`, which the page drew beside it; the hub writes `goal.ordered` or `task.ordered`; `409` where `past` is not beside it any more, or for a goal where the two projects have different places in their order) and `given {given, to}` (`to` = `{goal}`, `"none"` or `{new: <project>}`, a new goal there with the sent text as its words, `409` where those are over the limit: the open tasks given for that sent text go there, and a goal written from it is dropped while it holds no other task and its words are version 1, else `409`; with no task and no such goal `409`). Shared token only (a paired phone has it too). The events are written all or none, only where the fold takes each, and with them one `FYI` tell (`ref` `press:<press>`) to the goal's lead, for a proposed goal to who proposed it, or to the coordinator where that one is gone or there is none. `200 {now, said?}`, `said: "coordinator"` where the coordinator was told; a retried `press` answers as before with `duplicate`; else `409 {error, now, newest?}`, `newest` being `{version, text, known?}` where the press stood on older words. `close` with `hold` ("Not a goal", a proposed goal only) answers `{now, held, until}` and writes nothing before `until`: until then the row says `notAGoal {held, until}`, `take-back` undoes it and other presses on the goal are refused. It is kept in memory: a restart drops it. After a restart a press that was written is still known by its tell (looked for in the newest 20,000 events), and a `take-back` with nothing left to write answers `200`. `strike {note}` writes `decision.struck` on a note that holds and answers its id as `strike`, `undo {strike}` writes `decision.restored` while what the note changed still holds; its writer and the goal's lead get the tell. `seen {notes}` writes no event: the hub keeps it, and those notes are not new on any screen, as a struck one is not. `tell {note, words}` sends the person's words for what is right in place of a struck note to its writer and the goal's lead (else the coordinator) and writes nothing else; `409` for a note that is not struck. `claim {ask, words?}` ("This was mine to decide"; `words`: what it should be, 500 characters at most, none: leave it and ask next time) writes `decision.claimed` on the answer a lead gave and tells that lead and the project lead as a `DECIDE`, which rings at once, the coordinator where both are gone; `409` for one claimed already or whose `ask.answered` event the state does not keep, and while this release writes nothing new. A goal's page marks which answers take it. `is-decision {answer}` writes `answer.marked` true of the person and tells the asker: only the person changes it after. All five answer `409` "reading the log" until the decision book is read. `lead {project, lead?}` and `order {projects}` (#2823) write `lead.project` and `project.ordered` as the person: only from here, as `/events` takes no person's event. `lead` without one is "Nobody", and takes an agent that is up with a lead's role; `order` names every entry of `goals.order` once and places every one of them but the last, so the queue ranks them as saved. A `lead` that changes something tells the newly named lead, and the one replaced if it is not gone, an `FYI`; so does `role --leads`. Both `409` while this release writes nothing new. `proposal {proposal, accept, text?, known?}` (#2823) is "Start it as a goal" and "No", for a proposal nobody has decided on. With `accept` it writes a `goal.created` as the person (not `proposed`: the press is the yes; `text` absent: the proposal's words) and `proposal.accepted` naming that goal, both or neither, tells the coordinator to give it a lead and tells who proposed it, and answers `{now, goal, told}`; pressed again on an accepted one that names a goal it answers that goal with `duplicate` and writes nothing. Without `accept` it writes `proposal.declined` and tells who proposed it, the coordinator where that one is gone; so do `proposal accept|decline`, where accepting starts nothing. `unstart {proposal}` ("Drop the goal" after a start) drops the goal with `goal.closed` and tells the coordinator and who proposed it, while no lead has it and no open task is under it, else `409`; the proposal stays accepted. `link {goal, url, title?, source?}` writes `goal.linked` as the person: a web address only, up to 20 to a goal. Five write a goal's [stages](#a-goals-stages) as the person, all `409` while `STAGES_ON` is off: `round {goal, round, answers?, rest?, via}` (answers to the open round; `rest`: "All as recommended"), `understood {goal, summary}`, `not-understood {goal, summary, words, via}`, `stages {goal, act, why?, ends?, until?}` (`act` = `interview` "Ask me first", `skip`, `pause`, `resume`) and `no-questions {start}` ("Start without questions" at a Start new text) |
| `GET` | `/board/panes` | `{panes: [{agent, role, domain, host, life, state, reason, commands?}]}`: the root coordinator, then the domain leads that are up, by declared role (#1397). `reason` says why one has no terminal (another host that does not offer its panes, no herdr session of that name here, an Orca terminal (`term_…`) that is closed or not titled `fleet:<name>`, or a tmux pane `%N` that is gone, is in no fleet window or no longer carries the agent's name), or is null; no pane id is sent. A seat of another host has `remote: true`; with a `reason` it also has `commands: [{says?, machine, command}]`, which the page shows with Copy, and `price`, one paragraph on what turning reading on gives away: `agent-fleet peek <agent>` on that machine, which only reads, then the two commands that turn reading on (#2500). A host that `pane-tokens` names has no `reason` for 60 s after its socket goes or the hub starts; after that it gets `peek` and `panes on`, not `mint-token`. Shared token only |
| `GET` | `/board/pane?agent=<id>[&life=<its life>]` | a WebSocket onto that agent's pane (#1397). No `Authorization` header: the client offers the subprotocols `agent-fleet.pane` and `token.<the shared token in hex>`; the hub answers with the first. Refused before the upgrade: `403` without an `Origin` naming the request's own `Host`, `401` for a missing or wrong token, `403` for a scoped one or an agent `/board/panes` does not list, `409` with the reason for one with no terminal. Hub to client, JSON text: for an Orca pane first `{"type":"reads"}`, which says there is no history and no held size (both are refused); then, from any hub, `{"type":"answers"}`, which says it answers probes and confirms input (#1855), and `{"type":"composes"}`, which says it takes `send` (#1465); then, for a herdr pane somebody has scrolled back, `{"type":"scrolled","back":true}`, and again with `back` false or true whenever that changes, asked once a second (the frames of such a pane are the old screen). Every write into it first scrolls it to the end (`pane.scroll`) and comes after that; a herdr that does not scroll it gets nothing and the input is `refused`. Only input scrolls: watching never does. A pane scrolled back less than a second before a key may get that key unseen. Then `terminal.frame` messages (`bytes` in base64, `width` and `height` the pane's), herdr's own lines on herdr; on tmux the first is the screen as it is and the rest the program's own output, queries and mode switches included, which the client must not answer or act on for mouse and focus; on Orca each is the whole screen as `terminal read --screen` gives it (plain text without blank rows, the composer's `draft` put on the last prompt line, cursor hidden, at least 80 × 24), read about once a second and sent when it changed (the view ends on a read that says `terminal_not_found`, or after three failed reads in a row), `{"type":"history","text","none_above"?}` (`none_above: true` (#3253) when the multiplexer says it keeps nothing of the program above its screen: on tmux while the program is on the alternate screen, and `text` is then the screen alone; on herdr while no row is above the screen, whatever the reason, as the look at the pane each second last saw it, so that a history makes no call for it; absent when not known), `{"type":"refused","reason","n"?,"from"?,"fate"?}` for input not confirmed as typed (`n` is the highest number the client gave it: letters joined into one write are refused together, under the last one, `from` (#2879) is the first of them, and everything numbered up to `n` is settled; `fate`, on typed input, is `not_sent`, `may_have_arrived` (the multiplexer was asked and did not confirm it, or a message was pasted and its Enter was not typed) or `too_late`; a hub of before #2879 sends neither), `{"type":"stale","on"}` while the checks of the open pane fail, so the view may be old, `{"type":"probed","n"}`, `{"type":"typed","n"}` (everything numbered up to `n` is written to the pane, or was refused by a message before this one; several writes can share one, and what a socket still had queued when it ended is dropped and never confirmed), and `{"type":"gone","reason"}` before the close when the pane closed or the agent left it. A write of which not one byte was sent, because herdr's socket took no connection or the check before the write got no answer, is tried again until 4 s after its first try, and nothing typed later goes past it; when that time is over, a check still unanswered included, it is refused with everything that waited behind it. So is what waited behind a write to herdr or tmux that got no answer by then; that write itself `may_have_arrived`. A write that may have arrived is made again only on tmux 3.0 or later, whose server types a numbered call once however often it is asked; elsewhere never, and what is typed after it is still written. Orca is asked through a program of its own, so there only the check before a write is tried again. What had to be tried again does not answer a question its writer has not seen: after a wait of 300 ms or more, it and what came in behind it are typed only once the pane was without a question for 500 ms, by its screen, by herdr's word and by the fleet's state; after a shorter wait only when a look at the pane shows no question, or when the agent was known to wait at a prompt as it was typed. Else all of it is refused as `not_sent`. An open view is checked each second: an answer that the pane is gone ends it at once, any other failure only when no check was good for 5 s. Client to hub: `{"type":"text","text"}` (bytes as typed), `{"type":"paste","text"}`, `{"type":"file","file"}` (an uploaded file's path on the hub's machine, escaped as a dropped file is and pasted with no Enter), `{"type":"key","key":"up"\|"down"\|"left"\|"right"}`, `{"type":"send","text","files"?,"anyway"?}` (one message, for the composer: the text with its line breaks sent as Enter's byte and every other control but Tab dropped, then on lines of their own the paths of the uploaded `files`, as one paste, and only once that was written, the pane still holds the agent and, unless `anyway`, the agent is not `blocked`, an Enter; nothing is typed when the paste is refused; while the fold has the agent `blocked` it is refused with `"blocked": true` unless `anyway`), `{"type":"history","lines"?}` (the last 2000 lines, or fewer when `lines` says so), `{"type":"fit","cols","rows"}` (hold the pane at that size: `herdr terminal session control` without takeover, or tmux `resize-window`, whose window gets its size back when the hold ends; clamped to 20–500 and 5–200) and `{"type":"release"}`; The hub sends `{"type":"beat","at":<ms of its wall clock>}` each second, apart from the pane's calls, and the page puts `"beat":<the newest `at` it had>` on each `text`, `paste`, `key`, `file` and `send` as it sends it (#2632): at each write, a message's Enter too, an input whose beat is later than the hub's clock or more than 5 s behind it is refused (`it came too late`), so a stalled line or a sleeping phone types nothing old. One without a beat is typed all the same, for a tab opened before the beats; `{"type":"probe","n"}` is answered with `probed` at once, also while a pane call runs (of several waiting, only the newest one is); any input may carry a number `n`, rising over the socket, and only one that does is confirmed; anything else is ignored. A client that was not told `answers` cannot read silence as a dead socket: a hub of before #1855 ignores both. The board numbers what types (`text`, `paste`, `key`, `file`), probes an open pane when the page is seen again or the network is back, and takes no answer in 1.5 s (on loopback, a private address or a `.local` name) or 4 s as a dead socket: it opens a new one, and shows what was not confirmed without sending it again. Its retries wait 2 s, then twice as long each time up to 30 s, not while the page is hidden. The hub answers both with `{"type":"fit","on"}`, and sends `on: false` and a `refused` with the reason when the multiplexer ends the hold. The hold also ends with the socket. The hub pings every 30 s and ends a socket that leaves two pings unanswered; time before the first ping does not count. On Orca every write first checks that the terminal is titled `fleet:<name>` and `agent list` still has an agent in it; a paste is always bracketed and at most 100 000 bytes. Nothing typed or shown is logged. Whose pane is on the hub's machine (#2500): the agent's host is the hub's own name, or the `name` in `host-here.json` of the data dir, which a host writes under its lock and which counts only while the file is the hub user's, `served-repos.lock` is held, `served-repos.json` is the one the file was written beside and the process `pid` has exactly the start `started`; any doubt is another computer. It is asked again at each write and each second of an open view |
| `GET` | `/host/panes` | a host's control socket (#2500), WebSocket, `Authorization: Bearer <pane token>`. The hub sends `{"view","agent","life"}` for each view it wants, never a pane id or a command. One per host: a newer replaces the older. Pinged; closed when its token leaves `pane-tokens` |
| `GET` | `/host/pane?view=<id>` | the host's end of one view it was asked for, same token; `404` when no view of that host waits for it |
| `POST` | `/asks/<ask>/images` | the raw bytes of one picture for an open Inbox ask; `200 {"name"}`, `400` (not a picture, not a canonical ask id, no such ask), `403` (a token that may not post as the asker, or an ask outside the Inbox), `409` (closed, already 8, or all pictures at 512 MiB), `413` (a body over 5 MiB) |
| `GET` | `/asks/<ask>/images/<name>` | one stored picture with its own content type and `nosniff`; `404` for a name the hub did not store |
| `POST` | `/files?name=<given name>` | the raw bytes of one file for a text to an agent; shared token and the hub's own page (`Origin`) only. `200 {file, name, marker}`; `400` (neither a picture nor UTF-8 text), `403`, `409` (the 512 MiB it shares with the asks' pictures is full, or the hub's disk floor), `413` (over 10 MiB). See Attached files |
| `GET` | `/files?host=<host>` | a host says it brings attached files; its own token or the shared one |
| `GET` | `/files/<file>` | one attached file, for any fleet token, as a picture or `text/plain` with `nosniff`; `404` for a name the hub does not have |
| `GET` | `/` | the board page itself, without a token: it holds no data and reads `/board` with the token it is given. Gzip-encoded when the client accepts it, with a strong `ETag` from its content (one per encoding) and `Cache-Control: no-cache`: a browser asks each time and gets `304` while the page is the same. The page sends its first `/board` request before its script has loaded. The hub writes the page's own name into it; when `Board-Page` names another, the open board says that a new version is ready and offers Refresh, which fetches `/` past the browser's copy before it reloads. It asks once: if the page it then gets is still the old one, it says so and offers no button |
| `GET` | `/tokens?days=<n>` | the Stats card's token sums over the last `n` days (all 90 kept when absent): `from`, `to`, `total`, `models`, `days`, `leads`, `tasks`; `priced`, and `price` and `off` on the sums, as on `/board`; `null` when nothing is counted |
| `GET` | `/stats?since=<s>` | the hub's vitals and numbers read off the last `s` seconds of the log (see Metrics) |
| `POST` | `/ui/code` | `{code}`: a new one-time sign-in code (see The board); shared token only. With `{here: true}` in the request the code is bound to the user of this connection |
| `POST` | `/ui/sign-in` | `{code}`: `200 {token}` with `Cache-Control: no-store`, the shared token for the code. No `Authorization` header. `403` without an `Origin` naming the request's own `Host` (the code stays good), `409` for a code bound to another user (it stays good), `410` for a code used, ended or unknown |
| `GET` | `/ui/fleet` | `{name}`: the fleet's instance name, for the sign-in page. No `Authorization` header. `404` unless the connection and `Host` are both loopback and no `Forwarded` or `X-Forwarded-For` header is there |
| `POST` | `/phones/pair` | `{link, minutes, qr}`: a new pairing code (see Phones); `qr` is the link's QR code, a row of `0` and `1` per line of squares, without the quiet margin; shared token only. `409` when the hub listens for no phones, or while pairing is paused |
| `GET` | `/phones/devices` | `{devices: [{name, paired_at, last_seen}]}`; shared token only; `409` as above |
| `POST` | `/phones/remove` | `{name}`: `{removed}`, false when no phone has the name; shared token only; `409` as above |
| `GET` | `/disk` | the disk space the fleet cleared, read off the text of `retire.result` and the sweeps' `msg.sent` notices: `since`, `total`, `retired`, `swept` (every size as written, measured or not: for a page from before), `high` (of them, what was counted before shared files were left out), `cleanups`, `per_cleanup`, `days`, `per_day`, `by_day` (with `high_cleanups`, those of the day's cleanups that are in `high`), and `cuts` (the same bytes by day, host, repository, whether a sweep wrote them and whether they are in `high` (`high`, left out when not), with cleanups, the largest one, `kinds` as `disk.freed` records name them and `unrecorded`, the bytes none accounts for beyond the rounding of the written size; the repository is theirs, else read off the path a retire's answer names, else null); bytes. All of the log; the hub keeps the tally and adds what is new. `measured` is the same report of only the measured bytes (#2102), the one the card and `stats --disk` show: what a record names as `measured=<bytes>` after a freed size (the disk blocks that came free, where no clone shares them: ext2, ext3, ext4 and tmpfs on Linux, never macOS; every pass writes it after each size, 0 where nothing was measured, and never counts Docker's own figure or the disk's difference around a repository's `clean`), and, before 2027-01-01, the tree of a retire's answer with `unshared` from a host none of whose retires name a path under `/Users/`. `mac_cleanups` counts by day the unmarked cleanups of the other hosts, whose sizes are in no measured sum |
| `GET` | `/did` | what the fleet did (#2008), read off the log: `today`, `since` (the first day `merges`, `reviews`, `asked_operator`, `asked_leads` are recorded), `prs` (each `{repo, pr, merged, ready_min, reviewed, sent_back}`: merged by `merge.done` or `pr.state`, reviewed by a `CHANGES` tell, a `review.posted` or a `merge.done`, `sent_back` by a `CHANGES` tell whose reference names it, before the merge, `ready_min` from the first `READY` tell) and `questions` (`{day, lead, n}`; `lead` null: an agent's `ask.raised` to the operator; else an `ASK`/`QUESTION` tell of one declared no lead to one an agent reports to, or an `ask.raised` to one, under the name now of the lead declared of a lead level: that one, else the first above it, else `Others`) and `waits` (`{day, on, lead, seconds}`, `lead`: the one that waited leads others: the time an agent was up, had a task that had not ended and was `idle`, `done` or `blocked`; `on` is the first of `operator` (its open question), `ci` (pending checks of its PR, which is the PR its tells first named), `lead` (its open question card to one, or a tell that waits on its lead as `agent-fleet leads` counts it, unsettled by a tell or the lead's `review.verdict` and with no merge), else `unknown`; nothing for one `idle` or `done` whose last tell is a `DONE` or whose PRs are all merged or closed, until its next task). `answers` (`{open, days}`, each `{day, answered, back}`): the operator's questions by the day they closed, `answered` by an `ask.answered` or by a withdrawal that records an answer in chat (`answer`, else a `reason` that speaks of a chat), `back` by another withdrawal, none for one whose `reason` says it was replaced; `open` is those not closed now. Absent from a hub from before, whose `questions` to the operator are every card raised. `kinds` (#2725; absent from a hub from before): `{since, goals_open, periods}`, `since` the first day the log holds each kind (`cards`: from which a task without a card can be told from one with, 23 December 2026 at the earliest), `log` anything at all, `tokens` the state, which keeps 90 days of them, `periods` one each for 7 days, 30 days and the whole log (no `days`): `tasks` (newest state completed) and `without_card` of them (no card to the operator raised on the task, naming its issue, or passing on a question about it), `settled` (the first answer of an agent to a question for an agent), `sent_back` (merged changes with `sent_back`, each once), `hung` (a `proc.killed` of a command seen hung in the day before), each `{all, apart}`: `apart` leaves out those of an agent, or for `settled` about a task, that is counted in `without_card`; `handed`, `closed` (retired or stashed), `folders` (a closed agent's worktree that went, each removal once), `goals_reached`, and `decisions` (`{product, unnamed}`: what the decisions of the log call the operator's, pressed or said in chat, standing and no comment, on a card of a product choice and on one whose rule does not say what it is about: none, `other`, or a name that is not listed; absent while the hub reads its log), and `saved` (`{lines, minutes, since?}`, absent under one minute: the person's time this saved, our estimate, the minutes of `src/saved.rs` times `without_card` and the `apart` of `settled`, `sent_back` and `hung`, a line `{what, n, each}` for each kind there is; counted from 27 December 2026, which `since` says where the period begins earlier), and `merged` (changes), `asked` (questions to the operator) and `tokens` (output; absent where none is counted), absent from a hub from before. `setup`'s test is in none. UTC days; the reader picks the period. Token as for `/disk` |
| `GET` | `/did/field?days=<n>` | the rows the Stats page draws (#2573), `n` 7 when absent and at most 31, UTC: `from`, `to`, `since` (the first day of `changes`, `questions`, `tokens`), `changes` (`{repo, pr, at, title?, task_title?, team?, sent_back}`: the merged PRs; `title` the PR's own, as `pr.state` said it; `task_title` of the one task its `READY` sender held at the first `READY`, absent when it held none or more than one, `team` the lead that sender counts under, as in `/did`), `questions` (`{id, at, by, project, team?, text?}`: the operator's; `text` only while the Inbox lists the question; one withdrawn as replaced is not counted, the one in its place is), `firsts` (`{task, title, url?, team?, minutes}`: the tasks whose first change went in during the period, from their creation to it, longest first), `tokens` (`total`, `cells` `{day, team?, project?, output}`, `teams` and `projects` `{name?, output, price?, models: [{model, output, price?}]}`; `price` in the words of `stats --tokens`) and `left_out` (rows a list lost at 5000, by list name). An absent `title`, `team` or `text` is one nothing says: a reader shows it so. It carries what the Inbox shows, so a reader stores none of it. Token as for `/disk`; gzipped as `/did` |
| `GET` | `/did/names?days=<n>&list=<list>` | what the fleet did, by name (#2725), `days` counted as in `/did`, the whole log when absent: `{from?, lists}`, `lists` by name, one with nothing in it absent: `goals_reached`, `goals_open` (now, whatever the days), `decisions` (the person's, on a product choice), `tasks` (finished), `reports` (those of them that ended with an agent's `REPORT` or `DONE` and no change: no PR of theirs or that names their issue, none named as `<repo>#<n>`, with or without its owner, or by a link in the task's title or link, so no review, each agent had a folder and no work outside the default branch, none a lead; some are missed), `folders`, `changes` (merged; `id` `<owner/repo>#<n>`), `sent_back` (those of them first sent back), `settled` (questions one agent asked and another settled) and `tokens` (the tasks tokens were written for in those days, the most first). Each `{n, rows}`: how many there are, and the newest three, or with `list` that one alone with its newest 5000. A row: `{id, at, project?, text?, said?, by?, answered_by?, url?, bytes?, tokens?, price?, asked_you?}`: `text` the task's or the change's title, the goal's words or the question; `said` the answer or the report; `bytes` of a folder only where they were measured; `tokens` the output for that task, `price` its list price only where every token has one, `at` their last day; `asked_you` a task with a card for the person. Questions, answers, reports and goals are one line of at most 300 characters, without a path or web address at its start. Token as for `/disk` |
| `GET` | `/did/sent-back?repo=<owner/repo>&pr=<n>` | why that change was sent back (#2725): `[{at, by, text}]`, each `CHANGES` that counts in `sent_back`, whole, oldest first; empty for another. Token as for `/disk` |
| `GET` | `/said` | what was said in panes (#2509): `id`?, `agent`?, `day`? (UTC), the newest 500, oldest first, each `{event, text}`; `text` null when forgotten. The shared token reads all; a host's token only with `agent` naming one of that host, as the hub cannot tell its agents apart |
| `POST` | `/said/forget` | `{id?, day?, agent?}`, at least one, all that are given have to match: deletes the texts and overwrites them in the file, the events stay; `{forgotten, cleared}`; `cleared` false: a reader stood in the way of emptying the write-ahead file, so run it again. Shared token only. A copy of the log made before still has them |
| `GET` | `/kept` | `State.sweep_kept`: the newest record of each host and path disk sweeps kept (`at`, `first`?, `host`, `path`, `reason`, `bytes`?), oldest report first, each with who last had the tree (`agent`?, `was`? its earlier name) and that agent's `goal`? (`id`, `text`), worked out when asked; the board's Worktrees tab reads it |
| `GET` | `/decisions` | the decisions that hold and match (#2509), off the decision book: `q` (words), `task`?, `asker`?, `all`? (every word has to match; else two shared words, with `asker` only among its own questions and the task's project; everything of `task` matches). At most 20, the task's first, then by shared words, then newest: `id`, `ask`?, `at`, `project`, `task`?, `whose` (`operator`, `chat`, `agent`), `by`, `asker`?, `question`?, `words`. 409 while the book is being read |
| `GET` | `/assess` | the finished tasks as `assess` reads them (#2198): title, repository, start, end at the merge or completion, `--expect`, pull requests, issue; `?repo=owner/name` gives that repository's alone; after 5 min the old answer is given once more while they are read again |
| `GET` | `/flow` | per project: READY→merged lead time, PRs waiting for review, idle seat-hours today (see Metrics) |

### A page that gives its name (#2879)

On `/board/pane` a hub says `{"type":"remembers"}`, and on `/host/pane` a host that types does, right after `typing`. Only then may a page give its name, and the hub passes it on only to such a host. A page that gives none is served as above.

- **Page to hub:** `{"type":"name","name","sent","ended","beat","after"}`, after its first `beat`, with that and the ms since, as on an input: the name is its own choice, 64 bytes at most, `sent` the newest number it has sent and `ended` up to where each has its end; a new page says 0 and 0. The answer is `{"type":"named","on","known"}`; it sends no input before that. With `on` false it types without a name; if something had no answer, that may have arrived, as for a name not known, and none of it is sent again. To a host the hub adds `by`, who opened the page, and replaces what the page says there.
- **Its inputs** (`text`, `paste`, `key`, `file`, `send`) carry numbers without a hole, across its sockets, the first one 1. Beside `beat` they carry `after`, how many ms after that beat it was typed, and `kept`, true when the page held it back or sends it again. `beat` and `after` stay as they were when it is sent again.
- **Whom it is for:** the page opens `/board/pane?agent=<id>&life=<the life /board/panes gave>`. If another life is there now, the hub answers `gone` with `final` and types nothing, so that what the page held for the one before goes to nobody. A page that says no life is served as before.
- **What is remembered**, by the machine the pane is on, in its memory only: up to which number all is settled and the refusals the page has not confirmed. So the page sends again, on its next socket, all that has no answer; what was typed is confirmed and not typed twice. The name belongs to the agent, its life, its terminal and who opened the page; for any other it is not known. 256 names are kept, each for 10 minutes after its last socket. A page never has more than 1024 inputs without an answer on their way: with more its socket is closed, at the same place each time.
- **An input is tried for 60 s** from the moment it was typed, then it is `too_late`; so is one typed before the machine slept. Each check before a write has 4 s for its answer and all of one try 12 s; after one that failed nothing was sent, and it is tried again. The write itself has 15 s, is never made again where it may have arrived, and meanwhile nothing else goes into the pane; with no answer by then it `may_have_arrived`, and what waited behind it is refused. An answer that is only slow is no gap. That the pane was without a question for 500 ms holds for 4 s for what waited behind. What was kept, sent again, tried again or 300 ms longer on its way than the quickest goes into no question its writer had not seen, by the same rule as above.
- **A gap:** whatever ends other than typed (`refused` with `from`, `n` and `fate`) stops the typing, and everything behind it is refused too, until the page says `{"type":"heard","n"}`: it knows the end of all up to `n`, its newest number. A hole in the numbers is a gap, refused with the input behind it, and so is a name that is not known with `ended` below `sent`: then each input between may have arrived.
- **No end without its beginning:** once the page gave something up or refused it while its line was away, it holds nothing typed after that, and names it at once, until it is named on a socket again.
- **The last word:** a hub or a host that ends in order (after an update, on `SIGTERM` or Ctrl+C) sends `{"type":"last","n"}` within half a second: all up to `n` is settled, and nothing after it was typed or will be. The page gives its name to the next program with `sent` and `ended` both `n` and sends the rest there. It is not said after a gap, nor by a hub for a pane of another host, which still knows the name. Without it, what has no answer may have arrived.

**The report on a board task** (#1902, #2884). The root coordinator sends `msg.sent` to `human:board`, kind `DONE`, `ref` the task's `press:` ref or event id, 1 to 2000 characters: once the work has ended, or at once for a task it finds done already or needless. It is mail to nobody: the fold keeps the words on the task's `phase` (`open` → `answered`, the end; the first report stands), and no agent is linked after it. Agents linked to the task, and whether their work has ended, refuse nothing: an agent that already ran counts its later tasks here too, so an open one cannot say that this work goes on. The line shows the words, two lines until opened. Its `outcome` follows the tasks linked at the report, and no later task joins them: `answered` with none or while one is open, then `done` or `failed` as they ended. A hub from before says `answered`. A chat's set of tasks closes the same way; its line says `failed` for a failed one of them, also beside an open one. A reported board task leaves the state once its tell is gone and a day has passed since the report; past the 64 reported ones go before those that wait. Among chats a report of the last day goes after the open tasks at rest (work ended, or no agent in a day). A line that had left comes back, and stays a day from the report unless cleared; a cleared one stays cleared. The hub answers `409` for another sender or kind, an unknown task, a reported one, or one whose tell was dead-lettered. A hub from before refuses a report on a task an agent has taken on or one over 300 characters; its fold passes such a report over.

`given` also leaves out what the operator cleared, and a task whose `outcome` has been `done` for 10 minutes, or `answered` for a day (the work's `finished_at`, set by the fold and cleared when the work goes on). An answered line's `since` is the answer's time.

**A task from a chat** (#2192). `agent-fleet hand-in` writes, as `agent:<host>/chat/<id>` (the last 12 letters and digits of the thread's id), a `msg.sent` to `coordinator`, kind `TASK`, `ref` `chat:<id>`; the text holds the repository, the person's words as said and, apart from them, what the chat's agent added. The fold follows it as a board task and keeps the chat on `given_work.chat`. It carries no `press:` and counts as nobody's approval. The root's digest does not hold it (#2722), nor the `DONE` or `READY` of an agent linked to it until the report (#2951): the person waits for the work to start and to end. Its report is the board's (above). Nothing is mailed to the chat, which is never up: `agent-fleet follow` reads the state for the open questions of the linked agents and for the report, and the log for a report whose task is no longer kept. They are not in the board's `given.sent` but in `given.chats`. `follow` tells only what waits on the operator: an ask of a linked agent or task, or a card that passes one on, and under each either the `ask withdraw --answer -` line or that it needs a press (**A chat's answer**, below); it waits on `/events/stream` and reads the state after an event that can be news. Every line of a question or a report stands after `> `, so that no agent's words pass for a command printed for the chat, and each printed command carries `--instance` where one is needed. `hand-in` refuses an agent the ledger knows (by `--as` or its herdr pane): it goes to its lead. Words may come from the standard input (`hand-in -`, `tell … -`, `ask withdraw --answer -`). A chat calls a task off with a `CHANGES` tell to `coordinator` naming it; the CLI refuses that for a reported task, with the report. `hand-in` takes no thread id where a pane mark is set (#2227). Chat tasks are kept up to 64 of their own, beside the board's 64, past the end of their tell until the report. Without `--instance` it takes the one fleet of the computer whose fleet.toml lists the repository, else the one whose hub has a host that serves it (10 s each; one that does not answer is passed over and named); none or several is refused with the command for each. `hand-in` first reads `/schema` and refuses a hub that does not know `given_work.chat`; a hub from before takes such a `TASK` as a plain tell and refuses the report. No new event type or field. Where Claude Code does not trust a connected repository's folder on this machine (the spawn's own question, asked of the profile the task would start with; where that is not known or is no claude, and at `repo add`, of every claude profile of the fleet), `repo add` and `hand-in` say so with the command, and `follow` says it and ends at once while no agent has started; `--seen` carries `trust` once it was said and `unstarted` once a wait's limit said that no agent has started (#3344). The fleet never answers that question, and starts nothing again by itself when the trust is given: where a start was refused, the refusing host tells the coordinator (Escalation, below).

**A chat's answer** (#2192). The chat that handed a task in (`given_work.chat`, and no agent that is up) may write `ask.withdrawn` with the person's words as `answer` for a card of that task, and no other withdrawal. The hub takes it when all of these hold, a list of what is allowed, and else refuses with 403 `waits for a press on the board`: the words are not empty; the card is open, not passed on and not held by a press; its asker or task is linked to a task of that chat, or it passes such a question on; it waits on the operator, not on an agent; no host raised it and it has no `cause`; neither it nor a question it passes on has a command line; a question it passes on names no other rule and no pull request; it has no `note_options`; its `reference` is no pull request the fleet follows; its `rule` is `product choice` or `my lead cannot decide this`. A card that is closed already is refused with 409 that says how and with which words. The askers hear `ANSWER`, "answered from the chat", never `APPROVED`. **What the hub cannot see:** it reads fields, not meaning, so a card whose *text* asks for a deletion under `product choice` passes; and it does not prove who writes as the chat, as it proves it for no agent on a host's token. The guard is that the answer approves nothing and that the person can take it back.

`given.older` holds the board tasks beyond the three of `sent`, which the board shows after `N more`; it lists `sent`, `older` and `chats.tasks` as one list, newest first, last on the Inbox. `given.chats` (absent when there is nothing of a chat) is `{tasks, answered}`. `tasks`: open ones before reported ones, each newest first, `{id, words, repo, since, state, outcome, report, agents}`; `words` is the first line of the person's; `outcome` stays `failed` under a report; a reported one leaves after a day, `/board/dismiss` clears one. `answered`: the answers chats gave in the last day, `{ask, question, answer, chat, again}`. `POST /board/retake` (`{ask}`, shared token only) is "This was not me": the hub writes the card again as an `ask.raised` with the old question, choices, context and task, under its asker, else its lead, else the coordinator, with no `rule`, so that it waits for a press, and a last context line, `Asked again: you said the answer from the chat was not yours.`; asker and lead get `CHANGES` with the old card as `ref` (which makes a second press do nothing), saying that the answer does not hold, to stop acting on it and what rests on it. No new event type or field.

**The last test of `setup`** (#2151). With the yes `--agreed test-task` (or `setup --test` after it) `setup` hands one task in as a chat whose id starts with `setuptest`: the words "Read the project and say in one sentence what it is. Change nothing.", and as the chat agent's note what the coordinator does: start one agent in a worktree with `GO`, raise one card with the agent's sentence, and report with the card's id alone. `GET /board/given` leaves such a task out of `chats.tasks` once its report names its card (an ask raised after the task by the coordinator that reports, which `given_work.phase.by` keeps for such a task alone), so the card is all the person sees; any other report is listed. The test passed when the report names that card, an agent is linked to the task and no linked task failed; `setup` then writes `proof` (`task`, `at`, `version`) in `setup-record.json` and does not test again. The test is `setup`'s last step, after all it has to say otherwise. It waits 10 minutes; a later `setup --test` goes on with a try that is not over, and names `--test --again` once a try older than that ends the wait again. A card the coordinator raises before it has started an agent is said once and the wait goes on: it may be about other work. After a pass it retires each linked agent that was started for the test alone (`is_new`, spawned since the task by the coordinator or by another agent of the test, for no issue, linked to no other work) and names each other one as staying, as it does every one when the report is older than the 10 minutes it waits (a `setup` cut off and run again later); one it retires only when its worktree is clean and its branch still stands at the commit it was made at, and deletes that branch only when `dev clean`'s rule calls it finished; else it says what stays.

**The skill** (#2192), on trial. `skills/fleet/SKILL.md`, in the binary, tells a person's chat how to use `hand-in` and `follow`. A normal `setup` says nothing of it. `setup --chat-skill` alone writes it, to `$CLAUDE_CONFIG_DIR` or `~/.claude`, and to `~/.agents` (where Codex reads the person's skills; `$CODEX_HOME/skills` is its deprecated place), each under `skills/fleet/`, for the programs on `PATH`; it touches nothing else, so it works on a fleet `setup` did not make. The command is the person's yes, written with the files' checksums to `setup-record.json` (`skills`). A file `setup` did not write, or one changed since, stays as it is; an unchanged one gets the newer text on the next run. `setup --chat-skill --remove` takes away the unchanged ones and nothing else; `setup --remove` takes them away too.

**The work of a board task.** The `TASK`'s event id names it, and so does the `press:` ref it
carries (#1971). A `msg.sent` of kind `GO` whose
`ref` is either, from the root coordinator or an agent already linked to it, links its recipient
(never the root). What a linked agent started after the `TASK` spawns is linked without a tell, as
is a handoff's replacement of a linked one, new only if that one was (a successor that takes the name goes on under it); an agent that was already running passes the work on by
`GO` only. Once a linked agent's work is finished, a new spawn under its id counts no more here. An agent's tasks are those assigned to it once linked, and for a new one those it holds
or finished. `done` needs at least one task, every task completed, and no linked agent without one
unless it passed the work on; a failed or cancelled task makes it `failed`. The fold keeps a
`TASK`'s entry while its tell is kept or any of its tasks is open or its outcome is `working`, at most 64. Past that, reported tasks go first
(**The report on a board task**, above), then those waiting for a report, then the oldest at rest. A board task with linked agents and no report is kept 7 days more for one (`given_work.waits_since`, set
at the first event that finds its tell gone and its work at rest): it takes no more agents or tasks, no list shows it,
and past the 64 it goes after the reported ones. After that a report is refused as for an unknown task. No new event type: an older binary
reads the same log and passes the new field over.

Current hubs answer their own `400`, `413`, `415` and `422` extraction
rejections with the `{"error"}` body. Older hubs answer those rejections without that body, so
the status alone never proves the hub itself answered; the JSON error body is the wire proof.

The cursor is an event id, but order is **arrival** order at the hub. A spooled event with an old
ULID that arrives late is still returned after the cursor, so a follower never misses it.

## State

`GET /state` carries `hub` (`host`, `commit`, `host_commit`, `older`, `since`) while the hub runs
another commit than the host that has its own node name, unless the hub's clone shows the hub is the
newer one; `doctor` and the board say it after an hour. The hub puts it there as it answers: no
event carries it. A host under another name than the node's is not compared (#2500, part 1).

`GET /state` carries `untaken` (`asked_s`, `heard_s?`) keyed by `merge.requested` id: a merge whose
host has said nothing of it (no `merge.waiting`, `merge.started` or `merge.result`) for 5 minutes,
until its asker stops waiting at 75, and whose pull request has not ended. Both times are seconds by
the hub's clock, `asked_s` from when the request reached its log; no `heard_s`: this hub has no
report of that host. The hub puts it there as it answers: no event carries it. `agent-fleet merge`
and `ps` say it (#1388).

`GET /state` returns `goals` ([Goals](#goals); absent with none), `hosts`, `agents` (state + since), `roles` (level, lead, domain, by, since)
keyed by agent id, `spawns` (the request, who asked, the result and answer time, and that
incarnation's replacement state when it is not `none`) keyed by
`spawn.requested` id, `spawn_started` (the run and time of each started one)
— kept for 24 h after its answer (or its request, when unanswered), and never while the agent
is still up — `early_spawn_results` (answers whose request has not folded yet, kept the same 24 h)
— `spawned` (every agent a spawn answered `ok`, the compact indefinite proof cache
attribution uses after the full spawn record prunes), `updates` (who asked, each host's
`update.result` as one explicit state per host — `asked` (no answer yet), `current`,
`updated` or `failed` with the commit each names, and the error on a failure; a terminal state refuses a
second answer; `/state` carries each as `{host, ok, commit?, error?}` with `current` and `updated` both
as `ok`) keyed by
`update.requested` id (with the `target` it named, when it named one),
kept for 24 h — unless a host still runs the commit its failed answer reports — `disk_sweeps` (who asked, the one host it asks, each host's `sweep.result`) keyed
by `sweep.requested` id, kept for 24 h — `quotas` (windows, plan, exhausted, read_at, exhausted_since — when the reports
first showed the account out) keyed by `<host>:<kind>` (for a separate claude account, the `claude@<configured value, with non-path characters percent-encoded>` kind), `hogs` (the hot process-group report and
when it was last refreshed) keyed by `<host>:<pgid>` and kept for 24 h, `proofs` (one
process-attempt state — killable or report-only scan proof, keep or service claim, or the
unproved tombstone; every scan or claim state carries the attempt's mandatory `started`, and
a tombstone prunes 24 h after its last accepted write so cleared pids do not accumulate forever)
keyed by `<host>:<pid>`,
`tasks` (`phase` — queued; owned with owner/assignment/assigned_at/sub-state; orphaned with
last owner/assignment/released_at/sub-state; or finished with outcome/by/terminal plus the assignment and
last owner it had, when it had them — plus since, lead, expect?, blocked_by, handoffs; each task
also carries the flat `state`, `owner` and `assigned_at` compatibility view readers before
`phase` needed), open `blockers` and `asks` (with their context link) keyed by their raising
event id, every tell (`mail`, keyed by its `msg.sent` id, with one state: below), `escalated`
(tells handed back to their sender as `UNREAD`, while queued), `owed` (the questions between
agents, see Questions between agents), `gone` (when each agent not up
went down, 24 h), the id of the `last` event folded, and the `unknown` count.

A spawn is one stored phase — `requested`, `running`, `up`, `failed` or `expired` — not a set
of independently nullable fields. Its fold moves `requested` to `running` on the one legal
`spawn.started`; `running` to `up`, `failed` or `expired` on the one legal answer; and a
`failed` or `expired` answer to `up` when the same host later corrects it with an ok result.
The wire keeps the older shape (`result`, `answered`, `spawn_started`) so mixed-version peers
can read one another, but the reducer carries each phase's data only on that phase.

A tell's state, with the only moves the fold makes (any other event leaves it as it is):

| From | Event | To |
|---|---|---|
| `sent` | `msg.delivered` with `ack`, `attempts` not 0 | `delivered` (`at`, `rings` 1) |
| `sent` | any other `msg.delivered` | `dropped` |
| `delivered` | `msg.delivered` with `ack`, `attempts` not 0 | `delivered` (`rings` + 1; 1 if rung to another agent) |
| `delivered` | `msg.delivered` with `attempts` 0 and no `ack`, from the recipient's host of an `FYI` or of a quiet tell that is dead — expired, or tied by its ref to a terminal task (an expired quiet one also from the coordinator's host) | `dropped` |
| `delivered` | the `agent.down` of the agent rung (not `gone from herdr`), an `agent.up` of a new life of it, or its `agent.cleared` | `delivered` (`rings` 0: no recipient has had one) |
| `sent`, `delivered` | a `TELL-DIGEST` naming it | `digested` (`digest`) |
| `sent`, `delivered`, `digested` | the recipient's `msg.read`, of it or of its digest | `read` (`by`, `at`) |
| `sent`, `delivered`, `digested` | a `DEADLETTER` naming it or its digest | `dead-lettered` (`letter`, `at`) |

A `msg.delivered` counts only from the recipient's host and for the current recipient (none while
its role is vacant). One whose `session` is not the recipient's current `agent.up` (an older one, or the recipient is
down) is refused; a session changed in place (`/clear`) opens a new `agent.up`. A digest closing
a digest does not take it. `read`, `dead-lettered` and `dropped`
are final and kept 24 h.

### Tells across hubs

An address on another hub is `peer:<peer>/<name>` (#2570), `<name>` a short name or
`coordinator`, `<peer>` this hub's name for that one.

**The link.** Hub B mints `peer:<a>` into `peer-tokens` beside its token table; hub A keeps
`<name> <url> <token> <hours>` in `peers` (`agent-fleet peer add`). Both files are 0600, and no
older hub reads them. A dials `GET /peer/link` (a WebSocket, `Authorization: Bearer`), pings it,
takes 45 s of silence for down and dials again. A peer token opens that route and nothing else.
One token is let in for each name: `mint-token peer:<a>` again replaces the line. `peer rm` and a
new token end the running link within a second, and no tell crosses it from the change on. A
second connection with the token takes the first one's place and ends it; the hub logs that once,
as it is also what a stolen token looks like. A dialed link that ended within 2 min is dialed again
like a failed dial, 5 s doubling to 60 s. `GET /peers` (the shared token) lists each line of both
files as `{name, dials, up, since?}`, for `agent-fleet peer ls`.
Frames are JSON, `{"frame": "tell" | "receipt" | "reply", "req": n, …}`, and only these:

- `tell`: `{id, from, to, kind, ref, text, answers?}`, short names. The receiving hub checks the
  kind (`ASK QUESTION ANSWER ACK INFO FYI BLOCKED DONE`), the sizes, that no file is named and
  that `to` is one agent up there, and writes the `msg.sent` itself. An `id` it holds is taken
  once more without a second event.
- `receipt`: `{id, what: "delivered" | "read" | "failed"}`, only for a tell sent to that peer.
- `reply`: `{req, refused?}`.

`POST /peer/tell` `{actor, project, to, kind, ref, text, answers?}` (an agent's own token) sends
one: `200 {id}` once the far hub took it, after which this hub logs the `msg.sent` under the same
id; `400`, or `409` with the reason (no link, refused there, no reply), and nothing logged.
`/events` refuses a `msg.sent` to `peer:…` (400). The hub writes receipts and tells that came over
the link under actor kind `hub`, which no token can post for these types. A `msg.sent` under
`peer:` opens and settles no lead's wait and gives nobody work.

- A `msg.sent` to `peer:<peer>/<name>` from an agent or a person is no mail here: no host rings,
  digests, reroutes or dead-letters it.
- A `msg.sent` whose actor is `{kind: hub, id: peer:<peer>/<name>}` is another hub's tell to an
  agent here: mail like any other.
- Both are kept in the state's `peer_tells`, by the id of the `msg.sent`, with one phase:

| Phase | On | Becomes |
|---|---|---|
| `sent` | the far hub's `msg.delivered` or `msg.read` | `delivered`, `read`, or `failed` (`attempts` 0) |
| `delivered` | the far hub's `msg.read`, or `msg.delivered` with `attempts` 0 | `read`, `failed` |
| `sent`, `delivered`, `read`, `failed` | an `ACK` or `ANSWER` the other way between the same agent here and the same peer: the tell its `re` names, else every one on its ref | `answered` |

The far hub's receipts are `msg.delivered` / `msg.read` with `re` = the send, by
`{kind: hub, id: peer:<peer>}`; from any other actor they change nothing. For a tell that came
from there, the phase follows the mail's own state. A `STILL-WAITING` by a hub with `re` = the send
marks `reminded` (`Chase` in the code, one table with the questions between agents here). Finished records (answered, failed, or read when no answer is asked: every kind
but `ASK`, `QUESTION`, `BLOCKED`) are kept 24 h, the rest 7 days from the send; 500 at most.
`agent-fleet sent` shows the caller's, `sent --across` and `ps` show all of them. `GET /board` has
them as `state.peer_tells`, and beside them `peers`: `{name, connected, since?}` of each hub they
are with and of each linked since the hub started, `since` when its link went down, from the same
record as `GET /peers`. The board's Doorbells tab shows both.

## Doorbells

`agent-fleet tell <agent> <TYPE> <ref> <text>` writes `msg.sent`. `<agent>` is an agent that is
up — a full id or its short name — or `coordinator`; anything else (an agent or pane that is
gone, `coordinator` while no agent that is up holds the role) is refused with a non-zero exit
and nothing is written. `coordinator` stays in the event: the host resolves it at each delivery
attempt to the up agent holding the `root-coordinator` role (of several, the latest declared),
so a message already queued follows a coordinator that restarts in another pane or hands over.
An agent whose lead (its role's, else its spawn's) is a declared domain or implementation lead
below the root, up and able to read (not stopped on its account, not parked on a rate limit or
quota), that sends a report, a calm kind, or a lead-owned urgent outcome (`READY`, `HANDOFF`,
`SPAWN-FAILED`, `REPORT`, `DONE`, `INFO`, ... the digest's
list below) to `coordinator` or the root's id is told so on stderr, and the tell goes to that lead
instead, its text ending `[sent to the root; rerouted to you, its sender's lead]`. A reply stays
the root's: the root told the sender something since the sender's last report, or under the same
ref. So do `BLOCKED`, `ASK`, `QUESTION`, `ANSWER` and other kinds. A rerouted tell still unread
by the lead after 2 rings and that ring's retransmit wait goes to the root as a `DEADLETTER`
(`[unread by the lead, …]`), not a day later.
The host agent of the recipient's machine types it into the agent as

A host can be up here while its agents belong to another hub, so a tell may come from an agent
this hub knows nothing of (#2634). `read`, `hook unread` and the ring then name the sender by its
full id and `(of another hub)`. `tell` to that id is refused, naming the ref of its newest tell:
the way back is a comment there. `tell <short name>` goes to the agent of this hub, and says so
when an agent of another hub by that name told the caller.

```
[fleet <from>→<to>] <TYPE> <ref>: <text> (ack <id>)
```

A tell rung again because it was not read ends `(ack <id>; run agent-fleet read)`: an agent that
never saw a brief learns from it how to acknowledge. No command takes the id. Before #1562 the
line was `[agent-fleet <from>→<to>] … (event <id>; ack: agent-fleet read)`; every reader of the
line (the `prompt` signal of `hook signal`, the transcript proof of `hook unread`) takes both.

The `[fleet` prefix marks the turn as machine-sent, so it is never mistaken for a human
instruction. The host agent rings an `idle` or `done` agent, never a blocked one, and writes `msg.delivered`
only after it has itself observed and logged the agent turning `working` after the prompt: a prompt
that was merely submitted proves nothing. A `working` blip can be only the typing's redraw: a wedged
codex pane flips `working` for a second and back to `done` with no turn. So for an agent whose
program (the agent's current kind) has reported a `prompt` signal before, the host also waits up to
20 s for a `prompt` from it after the ring, once per recipient per pass. Without one,
`msg.delivered` records `observed: done` (and the host counts a ring failure); the fold treats it
like any acked delivery: the tell stays unread and is retransmitted on its usual backoff, and the
deaf-agent `STALLED` is what tells the lead. herdr's state lags a dialog, and it can report `idle`
or `done` with one still up (#823): so before any ring the host reads the screen, and while it
shows a selection dialog (in its last 25 lines, the last `❯` or `›` line is a numbered option, the
cursor: digits, `.` or `)`, then a space or the line's end, so `❯ 0.1.14 is cut` in an input box is none (#3045), while `❯ 1. push it` typed there still counts, or a line starts with the footer `Enter to select` or `Esc to cancel`; an agent's prose
question or numbered list is not one, nor a past prompt, which has the input line below it) or cannot be read, nothing is typed and the tell stays pending. Nor is anything typed while it shows a Devin or Codex limit notice, unless the limit recorded for it is past its reset: herdr's `done` can replace `blocked` until the next screen pass (#1605). The screen is read for a dialog again under the typing lock, right before the typing: one may open while the lock is waited for, and the input-box read finds no box in it (#2851). The time a ring has been held starts over once the screen reads clear or the agent is seen `working` (#1223). A busy `claude` agent is the one exception. It queues input
typed mid-turn, so it is rung at once (its pane re-read as `working`) and `msg.delivered` is
written once the doorbell's event id shows on its screen 2 s later. It is never rung while its
screen shows a selection dialog: the tell stays pending, since an Enter there would answer the
dialog. A ring whose text is not on the screen
after 2 s (or whose screen cannot be read) is logged as an alert and left pending; it is never typed a
second time, and is acknowledged if the text later shows. An unreadable screen blocks a queued ring like a dialog. Any other `working` agent (Devin CLI,
Codex: they take no typed input mid-turn) gets the doorbell in its **mailbox** instead, a
file in the host's data dir (`mail/<pane>/<agent name>/<event id>`, cleared when the host starts), and `agent-fleet hook mail`, its harness's
`PostToolUse` hook, hands it to the agent at its next tool call as `additionalContext`; a turn
made of tool calls never goes idle, so this is its turn boundary. A doorbell gone from the mailbox
was taken, and the host then writes `msg.delivered` (`ack: true`). One still there when the agent
stops working or leaves the pane is taken back (the hook renames a file before reading it, so only
one of the two gets it) and the agent is rung as usual. A blocked agent waits. A failed ring is retried at most once a
minute; if `msg.delivered` itself cannot be written, the message stays pending and the event is
written again, without typing again. An attempt belongs to one recipient and one of its program's
sessions (herdr's `agent_session`): when the role moves, the session changes or the agent leaves
its pane, the tell is rung afresh, and a mailbox file taken for the earlier attempt delivers
nothing. A ring typed and not seen is kept across a host restart (`unseen-rings.json` in the data
dir), so it is not typed twice. So is every queued ring before it is typed, and a `msg.delivered` still
to be written. `agent-fleet doctor`
raises `undelivered` for an up recipient whose tell has waited 10 minutes.

`agent-fleet broadcast <TYPE> <ref> <text>` tells an audience, with exactly one of `--all`,
`--repo <owner/repo>`, `--holders <resource> [--host h]` (holders and waiters of a resource; a
hold's cwd maps to the agent whose tree, spawned or first cwd, contains it), `--host <h>` or
`--leads` (the up root coordinator and the domain and implementation leads). It writes one
`msg.sent` per up recipient, all with the same `group`; the sender is never a recipient. The text
starts with `[1 of 4 via --repo o/r, by sender]`, so the doorbell and the digest show the
audience. An agent's repo is its spawn's, else the connected repo whose checkout holds its tree,
else `none`; an agent with no repo is only in `--all` or `--leads`, never in `--repo`, `--holders` or `--host`. `ps` shows the column. Every audience is the **fleet
tree** only: the root coordinator plus each agent whose lead chain — its role's lead, else its
spawn record's — reaches the root. A pane outside it (an `agent.up` with no spawn record and no
role, or a chain that dead-ends short of the root) is never named: each is skipped and the
summary line counts them (`broadcast <id>: 3 agents (--all): boss, a, b; skipped 1 outside the
tree`). Only the root coordinator and
domain leads broadcast. From any other agent the command writes one `ASK` to its lead (else the
coordinator) with the audience, type and text, and the lead re-sends it if it agrees. The gate is the CLI's: `--as` or `AGENT_FLEET_AGENT` bypass it, which is enough against honest-but-sloppy agents, not against a deliberate one. A plain
`tell` from such an agent is unchanged for its lead, the coordinator and an agent on its task (its
lead or reports, an agent with the same lead, or the same repo and issue); to any other agent it is forwarded the same way once
the same sender, type, ref and text went to 3 other agents in the last 10 minutes.

A machine `fleet.toml` may set `[[locks]] name = "mac-sim"` with `notify = ["build-slot",
"repo:o/r"]`. When the host sees that lock granted, it writes an `INFO` (holder, scope, since) to
the holders and waiters of the listed resources and the agents of the listed repos, except the old and new
holders' own agents, as one group. No `notify`, no broadcast.

### Read and retransmit

A ring is not proof the agent saw it: Claude Code can drop queued input. So every tell goes
**sent → delivered → read**. The doorbell ends `(ack <id>)`, and the
recipient pulls its own mail with `agent-fleet read` at every turn start: it prints each tell sent
to it (or to a role it holds) that it has not read and that has not expired, delivered or not, oldest first with the
**original** sender and send time, then writes one `msg.read` per tell (`re` = the send). Only the
recipient's own `msg.read` counts; one from any other actor is ignored. The last line `read`
writes names every tell it has just marked, by sender, kind and ref, since a cut output keeps
that line (#2247). The `msg.read`s of one `read` carry one time. `agent-fleet read --again` shows
read tells again and writes nothing: the last 30 by read time, or more when one read marked more,
from the hub's state, which keeps a read tell 24 h. A `msg.read` still in the spool is named as
not yet at the hub. A tell that started a
`claude` turn is read when the turn ends (#2160): the `Stop` hook writes its `msg.read` when the
session's transcript has its doorbell line as that turn's prompt. A line queued behind a running
turn, a compaction or an interrupt since, a failed turn and any other program leave it unread. A tell read before its
ring is never rung.

A ring that asks for the ack writes `msg.delivered` with `ack: true`; only such a delivery leaves
the tell unread (a `msg.delivered` without it, from a host older than the ack, delivers for good,
so an upgrade never re-rings the day's tells). A delivered tell with no `msg.read` is rung again (a
retransmit, written as another `msg.delivered`) 5 min after its delivery, then 10, 20, 40 and
60 min after each further one, at most 6 deliveries in all; then it stays unread on the board. A
retransmit follows the rules of a first ring, except that its old ring on the screen proves
nothing: once typed it counts as rung, and it is typed at most once per backoff step, even when
its `msg.delivered` has to be written again. A tell to a pane outside the fleet tree is rung
once, never retransmitted. A calm kind (the digest's list below: a report, an `IDLE`, an `INFO`)
is retransmitted once, in case its first ring was dropped from a queue, then rests unread: more
rings would only repeat what the recipient most likely saw.
A tell still unread 10 min after it was sent and 10 min after it was delivered (one never
delivered goes back 10 min after the later of the send and the recipient's blocked, idle or done state, as `blocked (ring not delivered)` or `idle (ring not delivered)` (#1217): a ring typed and not seen on the screen is not typed again, and the fold cannot tell it from one not yet typed; where the host has tried no ring since it started, the letter says why instead: `idle (not rung: <why>)`, `blocked (not rung: <why>)`, #2972), while its recipient is idle, blocked or done (the letter
says `idle` for done), or has been `working` for over 60 min without a turn boundary (likely hung), goes
back to its sender, if the sender is up and in the fleet tree (a pane outside it is never rung,
even back). A recipient that is working for less than that is mid-turn and cannot read: no bounce,
the tell is retransmitted as usual. The recipient's host writes, once, a `msg.sent` to the sender
with kind `UNREAD`, `re` = the tell, the tell's ref, and the text `[unread <age>: <recipient> is
<idle|blocked|working with no turn boundary for <age>> and has not read it] <TYPE> <ref>: <text>`.
Several such tells from one sender to one recipient go back as ONE letter, `re` = the oldest and
`closes` = the others, with one line per tell in the text; where they were not rung for different reasons, each line has its own. For a tell held for the coordinator's digest the reason names the digest and its window in seconds, also right after a start of the host (#2972). A letter takes the oldest tells that fit one event; the rest go back on a later pass. The tell stays queued; that one event
only marks every tell it names (state `escalated`, dropped with the tell), and its id is derived
from the tells' ids and `UNREAD`, so a retry of the same set is the same event, and a letter for tells already handed back is dropped. Status reports, informational tells (`ACK`, `INFO`, `FYI`) and the
fleet's own `DEADLETTER` and `UNREAD` never go back. A `DONE`, `MERGED`, `READY` or `REPORT`
sent while its sender still has unread tells is refused:
`tell` prints those tells to stderr and exits 1, nothing is written, so the agent reads and acts
first. `tell --force` sends it anyway, with `[forced past <n> unread tell(s): <TYPE> <ref> from
<sender>, ...]` appended to its text, which is how the override is logged. The gate counts the
tells `agent-fleet read` shows (expired and stale ones do not count) and is skipped (with a
note) when the hub is unreachable. `--force` goes before the text.

`tell` refuses a `READY` that names no `<owner/repo>#<pr>` in its ref or text (`repo#12` lacks the
owner): it would start no review and nobody would be told (#1268). The refusal gives the right form.
So does it for a task of the sender's repository in place of the repository (`<project>/<issue>#<pr>`),
and it refuses a repository GitHub does not know (#1611). The fold reads such a task in an older
`READY` as the worker's own repository, from its spawn, so the record is the PR's and ends with it.
It also refuses one that names an issue (#1215), and one whose text does not name the PR's head on
GitHub, in full or by its first 7 or more digits; the refusal gives the head. The review starts at the
text's last full sha, so `tell` adds the head at the end when the text names it short or names another
commit after it (#1316). When `gh` cannot read the head, a text with a full sha goes out and one without
is refused. `--force` lifts none of these.

A worker's `READY` that does not move the PR, because another agent is its implementer, is sent all
the same and exits 0; `tell` says so on stderr, with each proof that is missing for it to take the PR
over and what brings it (#1586). A lead, the root, the PR's reviewer and the implementer itself get no
such note, nor does anyone while the hub does not answer: the replica may lag.

The host starts a review only at a commit the PR holds, read from GitHub just before the spawn or the
handoff. At any other sha it starts none and tells the worker (its lead when the worker is not up)
`BLOCKED` once with the PR's head, and asks GitHub again after a minute: the review starts once the PR
holds the sha. With no answer from GitHub it asks again next tick. A refusal that
passes by itself (host over its limits, profile at its cap, quota) is told to the lead once per PR and sha,
whatever the load in it, and the host tells `INFO` when it then starts the reviewer (#1316).

**Cards in the coordinator's conversation (#2173).** When the host's multiplexer is T3 Code, the
coordinator's host writes `msg.sent` kind `CARD` to `coordinator` for the cards that wait on the
operator (open, for no agent, not the coordinator's own) and were not shown to this session of it,
once the newest of those it names is 20 seconds old. One tell holds them all: ref the first card's
id, up to five in full (question, choices, recommendation, whether it needs a press), the rest by
id. A line `card <id>…` marks that card shown to this session (`State::cards`, the session being the
coordinator's `life`), so a restart sends nothing again and a rotation sends the open ones once
more, a line each. A line `closed <id>` says once that a shown card was closed by someone else,
beside the next card, never alone. A card's words are flattened to one line each.

A send into a T3 Code chat with an open question answers it, so the host types no tell into a T3
Code thread unless that thread, read at that moment, says it has no question open; one that cannot
be read, or says neither `waitingForInput: false` (the list) nor `pendingRequestCount: 0` (a read),
counts as open, and a tell held 10 minutes by
that is told to the recipient's lead (`STALLED`). A `CARD` also waits for the turn to end.

**A box a person is writing in (#2566).** herdr appends a prompt to what an input box holds and
submits both. So right before it types a tell, the host reads the styled screen, and types nothing
while the box holds text the program's reader counts as typed (for claude and codex: neither dim
nor inverse), nor while that read fails. After 10 minutes the recipient's lead is told once
(`STALLED`), with the time the text was first seen and never the text. A recipient with nobody
above it (the coordinator) is put into the operator's Inbox instead (cause `box:<agent>@<host>`:
who, since when, how many tells wait), and the card leaves once no tell waits or the pane takes
tells again (before the host has listed its panes, a missing pane proves nothing). No `CARD` tell
carries it: it would wait behind what it tells of. The same goes for a ring held by a dialog or an unreadable screen. One dialog is told of to nobody and makes no
card (#3035): a question form of an agent that declared its wait (`agent-fleet wait`), where the
screen ends in a question's footer and the program said since that wait that its last prompt is a
question: one prompt at most, and no work, since it. The tell stays held until the form closes,
and what follows the form counts its 10 minutes from its own start. Where one of the three is missing, as in a
tmux pane, which records no signal of its program, the lead is told as above. A doorbell of the fleet left there
unsent, and nothing else, holds nothing. A program with no reader of its box, a box that is not on
the screen, a read with no style in it (Orca, T3 Code) and a T3 Code chat are typed into as
before. The nudge's `continue` looks the same way, and so does the `/exit` of a coordinator's
rotation, which first sends a doorbell left unsent and waits out its turn.

**The left-over of a terminal's answer in the box (#2822).** A program asks its terminal where the
cursor is, and the end of the answer can land in its box as text. A box that holds only such ends
(`8;3R`, `[69;3R`, `3Rc`, one or more) holds nothing a person typed: it keeps no pane from being
closed or restarted. Before a tell or an `/exit` is typed (by the host, a restart, a coordinator's
move or rotation), the box is emptied, under the typing lock: it is read a second time, and only when it
holds the same and the screen shows no turn, as many backspaces as characters are sent. What was
taken out stands in the log word for word, as does what a pane was closed over. A box that is not
empty after it gets nothing typed and no more keys in that try. In a turn nothing is taken out and
the tell waits. A lone letter, `3R`, or anything more is a person's text. White space is not
seen: the left-over with only a space beside it reads as the left-over.

**Claude Code's list of sessions (#2617).** A line typed into it starts another session. While a
pane shows it (its three headings, each a line of its own, with no prompt or reply of a conversation
above the first; or, at the bottom of the screen, the list's own input box, empty, over a footer
ending `? for shortcuts`, or any box over a footer beginning `enter to create`), no tell is typed, held as a box
with text is; the nudge, the rotation's `/exit` and `restart`'s leave the pane alone. No key is
pressed to leave the list. A screen that shows neither is not recognised.

A `CARD` tell that expires is closed unrung (`msg.delivered`, `attempts` 0), never dead-lettered;
if it was never typed, the fold takes its marks back and its cards come with the next one. The
answer's command in the tell reads the person's words from a here-document whose end mark is new
in each tell.

Tells to the root coordinator are coalesced into at most one wake per five-minute window.
These go direct at once: `BLOCKED`, `ASK`, `STOP`, `HOLD`, `CHECKS`, `CARD`, `HIGH-LOAD`, `BACK`, a human's
tell (`human:` sender), a `TASK` from a chat (#2722), and the result of a chat's task (#2951): a
`DONE` or `READY` of an agent linked to work a chat handed in, while that work is not reported.
From an agent started for that work any `ref` counts until it is given a second task; from every
other linked agent, and after that, only a tell whose `ref` is the `TASK`'s event id. Every other
tell, including `TICK`, `HANDOFF`, `SPAWN-FAILED`, `ROTATE`, any other `DONE` or `READY` and a
forced tell, waits in the same digest.
A tell already rung on its own joins a digest only once its retransmit is due (see Read and
retransmit), which the digest then carries in place of a ring of its own — except a `BACK` and a `HELD`,
which ring a first time and never again (`max_rings` 1, so neither a digest
nor a lone retransmit). A `HELD` is news once, and its source never re-sends the same text either — a wait that does
not change is not news (#456); new text, or the agent working, starts over. A batch waits until
`[tells] digest_sec` (the machine's fleet.toml; default 300 seconds) has passed since the later of
its oldest tell and the previous digest, so after a quiet spell a lone tell still waits a window
from its own send. The host writes one `msg.sent` to `coordinator` with
kind `TELL-DIGEST`, ref `digest`, text `<n> relayed tells:` and one line each, `- <sender>
<TYPE> <ref>: <text> (event <id>)`, oldest first. A batch that is still one tell when it
would flush is never wrapped: that tell rings as itself (#456). A digest never nests.
A digest takes the oldest tells that fit one event of 64 KiB (#1220), counted as written (JSON
escaping and the `closes` ids, 4 KiB left for the envelope); the rest wait for the next digest.
A tell that leaves no room for a second in a digest goes direct.
The digest's `closes` lists every tell it represents; the fold moves those tells to `digested`,
only the digest is rung, and the coordinator's one `msg.read` of it acks every tell in the batch. Its id is derived from the whole
set like a hand-over's, so a retry or second writer is the same event.
A tell that is dead, or in a digest the host wrote and does not fold yet, stays out of the next
digest and holds back no other. A digest not folded 60 s after it was written never folds (the hub
refused that event before, which is final): its tells then ring as themselves (#2972).
A digest dated later than the host's clock starts no window. Whatever keeps the digest away, a tell
is held at most `digest_sec` and one pass (10 s), counted on the host's own clock from when that host
first held it, a restart of the host starting the count again: then the oldest one rings as itself,
is in no later digest of that host, and the host's log says why no digest came. Its `read` brings
the others too, so the next one rings only after one more window without a digest.
A letter whose id is made from its tells (a dead letter, a dropped quiet tell, the digest of stale
reports, an `UNREAD`) and that the host does not fold is written again once an hour, not at every pass.
A member's `msg.read` written while the tell still waited for the window can land after the
digest folds (`digested` reads), so every member can end read without the digest ever read.
Such a digest stands for nothing — it is spent — and never rings, first time or again, nor
dead-letters (#456).

`agent-fleet coordinator tick`, run by the host or a scheduler, wakes the coordinator through an ordinary tell:
the host actor writes `msg.sent` to `coordinator` with kind `TICK` and ref `coordinator.tick`
when its machine-local snapshot differs from the previous run. The snapshot file is an execution
detail, not protocol state; the tell is the whole wake. The file is replaced only when that tell
is sent. While a tell carrying the `coordinator.tick` ref is still pending, or while nobody holds
the coordinator role, a changed run sends nothing and leaves the snapshot alone, so the unreported
diff cannot become the baseline silently. `TICK` joins the coordinator digest, and the folded
tick still counts as pending until that digest is read. The snapshot holds only what is the root's to
act on: per host, whether it is under its disk floor (`pressure=disk`, else `-`; load, memory and
swap are left out), each quota's exhaustion, probes, and each watched open PR while it is red: not a
draft, and failing a check or conflicting (`health=failing|conflict`, under its number: no title
and no branch, which are its author's words), whoever's PR it is, since a lead has no tick of its
own. A green PR's new heads, its opening and
its merge are its agent's to report and are not in the snapshot, unless no live agent of this
fleet works on its branch (an agent of another fleet, or one that retired): then nobody here would
report it, and a PR that is not red stays in as `health=unowned`. While an agent's branch cannot be
named, it may hold any PR of the repository its tree record's checkout names, or, with no record,
on another host or in a checkout that names none, of any repository. Of such a PR the snapshot
keeps what was last said of it being unowned: a listed one stays, an unlisted one is not added,
and neither is a change to wake on (#2097).

Which forge a repository is on is `forge` of the machine's fleet.toml (#2141),
`[forge."owner/repo"]` with `kind = "none"` (no forge, only git) or `"github"`; any other kind reads
as not GitHub. A `gitlab` entry has `url` and `token_file` too, and is read and written as a `onedev` one below (`open`, `comment`, `READY`, review, `verdict` on `name#pr<n>`), except that a line starting with `/` is sent escaped, since GitLab runs such a line as a command, and that its `merge` takes only a branch of the same project that holds its base, judges every job of every pipeline of the head (the builds OneDev runs on the preview run there on the head) and pushes only when GitLab itself says `mergeable`. A `onedev` entry also has `url` and `token_file`, which `doctor` and `dev prs` read with. `pr open` and `pr comment` write with them, under the token's one account: `open` takes the branch and commit of the worktree it runs in, refuses unless the server's branch is at that commit, and gives back the branch's open pull request instead of making a second; `comment` puts the agent's name under the text. A write is never sent twice: where its answer is lost (no answer, or a 5xx) the server is asked whether it arrived. Both refuse a GitHub repository and name the `gh` command. They write no event. A `READY`, its review and `verdict` work there on `name#pr<n>`: a `READY` and a verdict are taken only at the head the pull request has now (an open one's is its source branch), since the server's updates also hold heads a force push threw away. `merge` there takes the server's preview commit (`refs/pulls/<n>/merge`, its parents the base's tip and the reviewed head), wants a green build of it from every job the entry's `required_jobs` names (none named: nothing is merged) and from every other job, runs the `[merge] gate` on it and pushes it to the base branch without force, the token in git's environment. `gh` is asked nothing about a repository that is not on GitHub. With no entry, what
proves work safe before a delete asks only when the tree's own `origin` is a github.com address,
and every other call follows the checkout's `origin`, or asks as before where the machine has no
checkout. No event and no `State` field carries it. Rollout: an older binary refuses a fleet.toml
with this key, so it may appear only once the hub and every host run one that knows it, and is
removed before rolling a machine back. `repo add --no-forge` and `setup --no-forge` write a `none`
entry, `repo rm` removes the repository's entry, and nothing writes one for a github.com origin.

Which open PRs are watched is `[watch_prs]` of the machine's fleet.toml (#1360), `"owner/repo" =
"ours"` (the default, also for a repository it does not name) or `"all"`, slugs compared without
case; another value fails both parsers of the file with an error naming the key. Under `ours` a PR
is watched when the `gh` account wrote it (`gh pr list --author @me`), or its head is a branch, in
the repository itself rather than a fork, held by an agent of this fleet whose spawn names no other
repository. An agent whose branch is unknown adds nothing. A PR that is not watched has no
snapshot entry, `pr.state` or `CHECKS`, and `orphan-pr` neither names nor closes it. It is still
open: the tick also lists every open PR cheaply (at most 1000), so a PR the fold holds open that is
only unwatched is not looked up and not written `closed`; a list that may be cut short looks none
up. A failed lookup, or a setting the tick cannot read, keeps the repository's previous entries and
marks it unavailable.

Before the diff, each entry is damped against a continuity
memory kept next to the snapshot (#456): a host-pressure, quota, PR or failed-lookup entry may
wake only once it has differed from the reported baseline for half an hour, a probe for one
tick (seen on two consecutive ticks), counting from the first differing tick. The clock ends
only when the value has been back at the baseline for a full dwell — a shorter return, one tick
of a loop or a carried-forward probe timeout or `gh` blip, does not reset it — so a value that
keeps moving still reports once its divergence outlives the dwell, and a loop or steady flap
rings about once per dwell instead of hiding or storming. What settles back inside its dwell
and stays never wakes the coordinator. The memory is rewritten every run, woken or
quiet, or no divergence could age into its dwell. A write that fails, or a read that fails
beyond the file's absence, breaks the damping itself — every tick would restart every episode —
so the tick fails open instead: it reports the raw observation, noisy rather than hiding, above
all on the full disk whose report must never be hidden. The snapshot written after a wake is the damped copy (a young
divergence was no part of the wake and must not become the baseline), while `--baseline`
records the raw observation.

The same tick wakes a PR's own agent when its checks end (#848). For each open PR whose checks at
its head all passed or one failed, it writes `msg.sent` (as its host) with kind `CHECKS` and ref
`<repo>#<pr>`, text `green at <sha>: send READY if the work is done` or `red at <sha>: <check>
failed` (`cancelled` for a cancelled check). Red rings at the first failure, while other checks
may still run; their results at that head ring nothing more. It goes to the one up agent whose
worktree is on the PR's branch and whose spawn record names the PR's repository, when that agent
is `idle` or `done`, no READY in the PR lifecycle names that head, and no `CHECKS` tell of that
head to it is in its mail or in this host's spool. Two such agents on one branch, an agent with no
spawn record, and the root coordinator get none. A read or dead-lettered tell leaves the mail 24 h
after it ended, so an agent that stays idle at a head without a READY is told again at most once
a day. The tick writes them after its `pr.state` events, and none on `--dry-run` or when the hub
is unreachable; an unwritten one is owed again by the next tick.

The same tick tells an open PR's implementer straight from the host (#454), kind `CHANGES`, ref
`<repo>#<pr>`: `review CHANGES at <sha> by <reviewer>: ...` for a kept `changes` verdict, and
`merge gate refused at <sha>: <last line of the gate's output>; fix, send READY` for a
`merge.result` with `ok` false whose last line names `MERGE GATE FAILED (<status>): MERGE GATE: <the gate's failing step>`, `REQUIRED CHECK
FAILED` or `CONFLICTS`. A kept `changes` that is a hold (by a lead of the task or the root, #1377)
reads `CHANGES held by <writer> at <sha>: ...` instead and goes to the PR's reviewer (the one the
review lifecycle or a naming names) as well: its `ready` does not lift it. Each writer's `changes`
at a sha stays open (`other_changes` beside the kept verdict) until a `ready` lifts it or the head
moves: a writer lifts its own, the root any, and the reviewer any that is not a hold. Each needs the sha to be the one the implementer's newest READY names, and
is sent once per kind, recipient and sha (a hold: per writer too; a same-kind tell naming the sha in
the recipient's mail or this host's spool stops it). A `READY` written after an open `changes` at its sha is passed to that verdict's writer too (`READY again <time> from <implementer> at <sha>: ...`, #1386): no new reader starts, so the writer reads again; a writer that is gone leaves it to the `READY`'s lead, which is told instead, with what lifts that `changes`: a new reviewer (`agent-fleet spawn <owner/repo> --reviews <key>`) or a new head, and for a hold the root or a new head. That lead's own `ready` does not. It needs no `gh`. The root coordinator is never told.

The tick tells how a PR ended (#3051), once, to whoever sent its last READY (a plain worker, or the
lead that wrote it): `MERGED`, ref `<repo>#<pr>`, `merged at <sha> by <agent> (<time>)`, or `outside
the fleet` where no agent asked for the merge; a PR closed without one is a `REPORT` that begins `closed
without a merge at <sha>`. It needs no CI and no `gh`: the end is the lifecycle's, by whatever way it
came. An author that is gone is stood in for as below, then by the lead of that READY; with nobody up
it is sent once somebody is. Nobody is told of a merge it asked for itself, nor where its mail holds a
`MERGED` of that PR already, whoever wrote it. A merge that names nobody waits 2 min for the
`merge.done` that may; one that ended 24 h ago is not told.

The tick also tells what came after the merge (#2830), kind `CHANGES`, ref `<repo>#<pr>`: `late
review by <reviewer>: <n findings|CHANGES> at <sha>, after the merge (<time>). ...`,
or `and the PR was merged past it` for a `changes` that stood when it ended. It goes to the
author's lead (the one the last READY recorded, else the author's lead now; the writer itself where a
lead wrote the PR) and to who asked for the merge, once where they are the same, and never to the
reviewer itself. For one that is gone it goes to the agent that took it over, else to the first
lead above that is up. One tell per reviewer, sha and recipient, checked in the mail and the spool as
above; a review with no findings rings nobody, nor does a post 24 h old. `review-posted` and
`verdict ... CHANGES` then exit 0 and say when the PR was merged and who hears it; `verdict ... READY`
is refused with the time of the merge. A PR closed without a merge keeps no late post.

`agent-fleet sent` shows the sender each of its tells as `sent`, `unread <age since the last
delivery>`, `read`, `dead-lettered` or `dropped`; the board lists unread ones the same way. The
last three stay in the state for 24 h.

A host's status line (a `HELD`, `IDLE`, `SLOW`, `RATE_LIMIT`, `INFO`, `FYI`, `UNMANAGED` or
`UNREAD` from a host) is never typed to a working recipient, never left in its mailbox and never
digested: it waits for the recipient's next `agent-fleet read` (#1162). An `IDLE`, `SLOW` or
`UNREAD` is also rung once when its recipient is idle or done, which has no next turn to read it
at (#1930); one ring a pass, as the recipient reads them all on it. The host logs, once per tell
and reason, why a tell for one of its agents is not rung.

No unread tell is silently discarded. A STOP or HOLD does not expire: it brakes until it is read
(#2714). One to an agent that is gone or replaced is still a dead letter, and the merge of that
agent, or of the one that replaced it, stays refused until the letter is read. A tell still unread (delivered or not) 24 h after it was sent, or to an agent
down (`agent.down`) for 10 min (a listing flap that comes back up is not), is a **dead letter**:
the recipient's host (for an expired one, also the coordinator's host, so a tell to an agent whose
host is gone still arrives) writes one
`msg.sent` to `coordinator` (or a reviewer's writer, below) with kind `DEADLETTER`, `re` = the tell, the tell's ref, and the text
`[expired|recipient gone, queued <age> ago from <sender> to <recipient>, sent <time>] <text>`. That
one event takes the tell off its recipient's queue (only a host's `DEADLETTER` does; one for a tell
already read or handed over is ignored), and its id is
derived from the tell's id, so a retry or a second writer is the same event and the hub keeps it
once. The coordinator redistributes it. A dead letter never expires itself and waits while no
agent holds the role; the board counts them. The `FYI` kind alone is the exception for a gone
recipient: its host writes `msg.delivered` with `attempts: 0` and no ack, which drops it without a
`DEADLETTER`; `READY`, `HANDOFF`, `SPAWN-FAILED`, `BLOCKED`, `ASK` and every other
action kind keep the dead-letter fallback, whatever their reference. A quiet tell — a status
report (`MERGED`, `DONE`, `RETIRE`, `OPEN`, `FIX`) or informational (`ACK`, `INFO`, `FYI`),
nothing for anyone to act on — that is dead anyway never reaches the coordinator at all (#456):
it is dropped through the same `msg.delivered` with `attempts: 0` and no ack, one log line a
drop, never a ring. Dead is: expired; or tied by its reference to a task in a terminal state
once it would otherwise relay (recipient gone, rerouted and unread, or a stale undelivered
report), since the task it speaks of no longer exists to act on — the coordinator once got
hundreds of them in one digest. The recipient's host writes the drop; an expired one is also
the coordinator host's to write — the recipient's may be gone — the same event either way,
and no other host's word counts. A quiet tell in flight to a live reader is none of these:
delivered, or digested, as before.

An unread tell to an agent a handoff replaced goes, as such a letter, to the agent that runs its
work now (the end of the chain of handoffs) and not to the coordinator, also while the old session
is still up (#1390). The text says so when the old session was rung and may have seen it. A letter
goes on the same way when its holder is replaced, but for one a STOP or HOLD brakes through.
Nothing moves while a successor has still to take the name: those tells are the name's.

A tell to a reviewer (spawned for a pull request's review) that is down and was not replaced goes,
as such a letter, back to its writer, or to who runs the writer's work now, when that one is up;
else to the coordinator (#2822). The coordinator keeps getting the letters of a STOP or HOLD, which
brake a merge, of a tell that was meant for it, of what a host wrote, and of every tell to any
other agent that is down: that one's work has nobody else to take it up. A letter whose holder goes down with no successor goes on
once to the coordinator and no further. A host from before this leaves it with the holder.

Nothing is closed unrung either, with one exception (#456): a `MERGED` to the root coordinator
whose `<owner/repo>#<n>` (ref first, then text) the log already ended with `merge.done`, and whose
ref and text hold nothing but that PR (`<owner/repo>#<n>` or `#<n>`), a sha and the words `merged`,
`at` or `PR`, says nothing new. It is never held for a digest, and its host closes it unrung:
`msg.delivered` with `attempts` 0 and no `ack`, so the fold drops it. One rung before its
`merge.done` is not rung again after it. Any other word (another `#n`, a follow-up) rings it as
usual. Status reports (`MERGED`, `DONE`, `RETIRE`, `OPEN`, `FIX`) still
undelivered 6 h after they were sent are not rung (they waited out a reconnect); each pass, the
recipient's host writes them to the coordinator as **one** `DEADLETTER` digest — past 24 h they
are the quiet drop above instead — ref
`digest`, text `<n> status reports unread over 6 h:` and one line each (`- <age> ago <from> → <to>
<TYPE> <ref>: <text>`), oldest first. The digest's `closes` lists every report it hands over, and
that one event takes them all off their queues. Every hand-over's id is a ULID derived from the
whole set it closes (the earliest id's time, an FNV-1a hash of the sorted ids): the same set is the
same event, and a larger one is a new event. A long absence
costs the coordinator one message per pass, never one per report. A spooled tell replays with its own actor and `ts`, whichever call drains the
spool, so a tell spooled for days arrives expired and goes to the coordinator, never rung.

## Presence (herdr)

The host runs its agents in one multiplexer, the machine fleet.toml's `mux`: `herdr` (the
default), `orca`, `tmux` or `t3code`. Everything below speaks herdr's vocabulary. On Orca (`src/mux/orca.rs`) the host
answers each method through the `orca` CLI instead, in herdr's reply shape: a pane is an Orca
terminal (its handle), its name the `fleet:<name>` title the host gave it, and the subscribed
events are the diffs of one poll of Orca's terminals and agents every 2 s, since Orca pushes
none. On tmux (`src/mux/tmux.rs`) the host answers through the `tmux` CLI on its own server
(`tmux -L agent-fleet-<instance> -f /dev/null`), in the session named after the fleet session: a
workspace is a window (`@N`, marked `@fleet`; only a marked window or its panes is closed), a
pane a pane (`%N`), its name the pane option `@fleet_name`, its agent the shallowest agent
program in its process tree, its `agent_status` the screen's verdict or `unknown`, and the
events the same 2 s poll's diffs. A target tmux cannot find is `pane_not_found`,
`workspace_not_found` or `session_not_found` (the session ends with its last window; no
server at all is the same). The host sets `exit-empty off` on its server, so the server
outlives its last session and its pane ids keep counting up. A restarted server starts again at
`%0`, so the poll takes a pane as the same only under the same server pid, and every pane of
an old server as closed, before any pane of the new one is detected. On both, a
terminal or pane gone from the poll is `pane.closed`, and an agent status subscription on it
ends, as herdr drops a closed pane's: never an agent leaving the pane, which would skip the
close (the agent's scratch dir goes with a close, #726, #730). A close event alone takes
nothing: see "A close is proved by its server" below. A method with no Orca or tmux
equivalent fails as `unknown_method`. On T3 Code (`src/mux/t3code.rs`, [docs/mux-t3code.md](mux-t3code.md))
the host answers through T3 Code's MCP endpoint: a pane is a T3 thread (its id the host's ledger key,
which is the launch's `clientRequestId`), its name the `fleet:<name>` title, its `agent_status` the
run's (`idle` before a run, `working` while one runs, `blocked` while a question waits, `done` after one that ended, `idle` after one that failed),
`pane.read` the thread's transcript, `pane.close` an interrupt with `stop` and an archive. The ledger
(`t3code-ledger.json` in the host's data dir) is the only proof a thread is the fleet's: no other thread
is read, prompted, stopped or archived. No pid, no screen and no key but an interrupt exist, so
`pane.process_info` and any other key fail as `unknown_method`, and the spawn sends no shell setup
line (the agent's fleet identity goes in its brief). Events are the same 2 s poll's diffs.
T3 Code accepts a brief before the provider is asked, so after sending it the spawn watches the first
run: one that fails within 15 s fails the spawn with T3 Code's reason (the `error` item of the
thread's `activity` view). A run that fails later is an `agent.signal` `error` from the host, its
`detail` that reason, once while it stands (one thread list for all agents in a pass, which ends early when T3 Code does not answer); `resumed` follows when the latest run is no failed one.

The host agent talks to herdr over its socket API (newline-delimited JSON, herdr protocol 22).
It checks the protocol at connect. On a mismatch, or when herdr is down or restarts, presence
retries with backoff instead of misreading events; replica sync and delivery keep running.

While it cannot ping its multiplexer, the host's `stats.recent` holds `{kind: "herdr", subject:
"presence"}` with no `recovered_at`, its text saying that no agent can start there and what
opens the multiplexer (#1644). The hub folds that entry, by kind and subject only, into the
host's `mux_down`; a report without it clears it. It changes only where a spawn goes: `spawn`
refuses such a host before anything is written, an open rule takes another allowed host, a
queued spawn waits (`spawn --queued` exits 69), and a fresh reviewer goes elsewhere. The host
is otherwise up: its agents, tasks, leads and locks are judged as before. `ps` and `state` show
the sentence, and `doctor` lists it as a `host` finding; nothing is told and no card is raised.

**Taken chats** (#2193). `<data dir>/taken-chats.json` names the chats of a person's T3 Code that the fleet has taken in: `{version: 1, chats: [{name, session, program, url, token_file, thread}]}`. It is a file of its own, never the `t3code` ledger of what the fleet started: a program from before it does not know it, so after a rollback the chat is a stranger's and nothing archives it. A host reads the file at each listing, so it follows it with no restart, and lists each chat of its session as the agent `<name>` in the pane `t3chat-<name>`, beside its multiplexer's agents (a T3 Code host too), with T3 Code's state of the thread. It writes one thing into it, the line of its waiting tells (below), and reads its messages only to see that line arrive. It has no process, and every other call that would type into, read, stop, rename or close its pane is refused. A chat whose name an agent in a pane already has is left out. A server that does not answer leaves the state `unknown`; only T3 Code's word that the thread is archived or gone removes it from the list. A file that cannot be read, or of a newer version, is said in the host's log, keeps what was last listed and proves no close; a host that starts on one lists no taken chat until it can be read. Every host has the port that joins these chats and the coordinator's seat to its multiplexer; without the two files each of its answers is the multiplexer's own. Each entry also holds `repo`, `profile`, `lead` and `cwd`; a host of before passes them over. No new event.

`agent-fleet found --take <chat> --started <time> --name <name> --repo <owner/repo> --profile <profile> --lead <agent> --card <ask>` takes one in. `agent-fleet found --propose <task> --chat '<chat> <time> <name> <owner/repo> <profile> <agent>'` (one `--chat` for each) raises the card, to the person even when a lead runs it, and refuses there everything `--take` refuses but the answer itself (one function), and a chat or name twice. The card holds first one line for each chat, `"<title>" in <folder>` (hidden characters and links taken out, cut at 60 and 40; `--take` does not compare this part) and then its name and way, then what changes, and last, after `For the program, nothing to read:`, the `take` lines. `--take` needs the person's yes: the card `<ask>` is addressed to them, holds the line `take <chat> started <time> as <name> repo <owner/repo> profile <profile> lead <agent>`, a line that begins with a quote sign and ends `, its name in the fleet: <name>, <way>`, and the fixed words of what changes (the fleet writes into the chat; the chat works as an agent of the fleet, and one with full access can be led by a message to run commands; nothing is closed or its rights changed; how to take it out), was answered `Take them in` by the person (not by an agent, and not written down on a withdrawn card), and no newer card names the chat. The way is the chat's `runtimeMode` as T3 Code says it now: `asks before commands`, `full access`, or `access not known` (said with: it may run commands without asking); a chat whose way changed since the card is proposed anew, as is one whose card lacks the words. `--take` refuses a chat of a program whose chats were not tried (`Program::takes_in`: Claude only; Codex is listed only), a chat that T3 Code no longer lists or whose start time differs, one of the `t3code` ledger, the seated one, one already in the file, a folder that is no checkout of `repo`, a repository no host serves, a `lead` that is no lead, a `profile` the checkout's fleet.toml does not have and a name an agent had before. It writes the entry in one step (a new file, then the rename, under a lock). The host that then lists the chat writes `agent.up` and, in the same pass, `agent.adopted` with no `worktree`, so the fleet never closes or cleans it; it writes the adoption again at each pass until it is in the log, never through the spool. One the hub would refuse by the host's own view is not sent; a refused one is said once and in `host.health`, and not sent again until the entry changes or, for a reason the host saw itself, that reason does. The command takes the entry out again only when the hub would refuse the adoption. `agent-fleet found --release <name>` takes the entry out; the host reports `agent.down` with reason `released`, and each agent whose tell still waits for it is told that it was not delivered, or was put into the chat and is not marked read; the command says so when it could not tell them. A taken chat is not listed by `found` again, and its program is not reported as `agent.unmanaged` when it is proved to be the chat's: the one process with the thread's `T3CODE_THREAD_ID`, of the chat's program, in no terminal pane. Unproved, both stay.

**Tells to a taken chat** go as to the coordinator's chat (below, `t3 thread send`): one line for all that wait, only while the chat is proved idle, so never into an open question or approval, and `delivered` only once its messages show the line. The chat has no hook of the fleet's: while it works its tells wait, and the line always names `agent-fleet [--instance <name>] read`, which the chat runs itself. Its shell is that agent: with `T3CODE_THREAD_ID` the thread of an entry in `taken-chats.json`, `agent-fleet` writes as `agent:<host>/<session>/<name>`, only while the file has it. A shell with a thread id that this file or the seat file names and a pane's mark (`HERDR_PANE_ID`, `TMUX_PANE`, `ORCA_PANE_KEY`) is nobody: it takes no writer from herdr or `AGENT_FLEET_AGENT`, its hooks print nothing, and it says why; `--as` works. It is not the person either: `sweep` and `restart` are not written as the host, and the kill guard holds. No taken chat gets `ui --link`. `found` says so of a chat whose program carries a mark, and `--take` refuses it. A chat that asks before commands asks before that `read` too. A line sent as a turn begins arrives as the next turn.

A host whose coordinator sits in a T3 Code chat (#2227) adds `{kind: "away", subject:
"coordinator"}` to a report while it has not read the chat for ten minutes. Its text says which of
two: no answer (open T3 Code), or an answer that refuses, or no token to ask with (renew it). The hub folds it into
the host's `away`; a report without it clears it. `ps` shows the sentence in the host's row,
`doctor` and the board as an `away` finding. It changes nothing else: cards reach the board and
no spawn is refused.

- `agent.list` gives `agent.up` for every agent, or `agent.seen` for one this host process
  still holds in that pane and the hub's own state has up there with the same program (its
  session). Without the hub's word it is `agent.up`, so an agent the hub lost comes back. A host
  restart opens new sessions on purpose: the new process holds no pane yet. A host whose clock is behind the agent's last session numbers its `agent.up` just after that session, so the fold takes it. Agents the hub believes are up in this session but herdr
  no longer has are marked `agent.down`.
- `events.subscribe` to `pane.agent_detected` drives `agent.up`, always a birth; `pane.closed`, `pane.exited`
  and `workspace.closed` drive `agent.down`.
- A close is proved by its server (#2215). The host notes which server listed the agent of each
  pane: herdr's process at its socket, tmux's server pid and start time, Orca's runtime id, the
  T3 Code MCP session. A close cleans up (the scratch dir, `retire`) only when that same server
  still answers and no longer lists the pane. A server that ended, or came back and handed its
  pane ids out again, one that names no id, and a host that never heard one list the pane prove
  nothing: the `agent.down` says `gone from herdr` and nothing is removed for it then. Such an
  agent's scratch dir and tree go later, by the rules for any agent that stays down: the disk
  sweep, after an hour (`tree::DEAD_AFTER`), or a `retire` by name.
- A shell under another server is a lost agent (#2215). The host keeps on disk
  (`ran-under.json`) the server each agent was last seen running under: seen as its program in
  front of the pane's shell, not as the multiplexer's word, for herdr names a restored agent
  before its program runs and goes on naming one whose resume ended. Where a pane is back at its
  shell and another server answers than the noted one, the `agent.down` says `gone from herdr`,
  not `agent left the pane`, and the agent is kept as lost. The host looks every 10 s. A new
  server takes the note only once the same program has stayed in front for 30 s, so 30 to 40 s
  after it is up; a `/exit` sooner than that counts as lost. An agent not noted yet (the first
  10 s of its life) is booked as before. Where
  the server is not proved another one (none noted, or one that names no id), a down is booked as
  before: otherwise every plain `/exit` on a multiplexer without a server id would count as lost.
  The price: a real crash there still books left.
- The host keeps one state per pane — an agent running, left (the program exited, the shell is
  alive), at its shell after a herdr restart, or nothing. One ordered writer applies every herdr
  report whole before the next begins; every report carries a sequence, so an older inventory,
  adoption or watcher answer cannot move a newer state.
- One `pane.agent_status_changed` subscription per agent drives `agent.state`, on change only.
  Right after subscribing it reads the agent's current state, so a change made before the
  subscription existed is not missed. A dropped subscription is re-armed with backoff.
  Pushed events wake presence at once; they do not replace the read. With no event, the host
  re-reads herdr's `agent.list` every 30 s and reconciles it as at start (a rename or an agent
  leaving its pane that herdr never pushed), keeping the watcher of an agent still up under its
  session. Orca and tmux are the same read every 2 s, as diffs (`mux::feed`); making herdr's the
  same snapshot-and-diff feed is the rest of #725.
- A Devin pane's screen overrides herdr's status, which stays `working` (or turns `done`) after a
  rate-limit notice while the pane waits at its input box. Each pass of the host's 5 s loop reads
  every Devin pane: the notice (`▲` … `rate limit` … `reset in N minutes (at HH:MM UTC)`) as the
  last block above an idle box (past the working-directory line `● <path>` newer Devins draw
  there) is `blocked` until the reset, with one `agent.signal` `rate_limit` per episode whose
  `detail` names it. While that reset is ahead no devin spawn goes to that host (the limit is
  its login's): a multi-profile rule takes its next profile, a fallback walk moves on, and an
  explicit `--profile` is refused, as for an exhausted quota. Only Devin's signal does this. An idle box (`Ask Devin
  to build features` or empty, no spinner), the reset past, is `idle`, so its pending tells are typed in; a spinner or `Guide Devin
  while it works` is `working`. Text typed in the box, or a dialog, leaves herdr's status alone; a block
  this loop set ends at its recorded reset even then. A countdown with no clock time counts from
  the first sighting (the signal's time), never from each read. A doorbell typed into such a pane
  that shows in its transcript is delivered even when no `working` is seen.
- A Codex pane's screen overrides herdr's status the same way: herdr calls it `done` at its
  usage-limit notice (#335). The notice (`■` … `usage limit` … `try again at 9:26 PM`, or `try
  again at Dec 4th, 2026 1:15 AM` for another day, in local wall-clock time) as the last block
  above an empty box (`Ask Codex to do anything`) is `blocked` until that time, with one
  `agent.signal` `quota` per episode whose `detail` names the reset in UTC (a notice with no time
  lifts 30 min after it was first seen, and is read again). That reset stays the episode's until
  the agent works: the same clock time left on screen and read as the next day's is not a new
  limit; `esc to interrupt` above the box is `working`; anything else at an empty box is `idle`. The
  line codex 0.174 on draws above and below the box where it has no background colour is not a
  block: the one above is skipped, and only with the same line right under the box. A
  `blocked` agent with a quota (or rate-limit) cause is not read as a permission prompt, and a
  Codex quota signal acts without the stall grace, as agy's does: `ps` shows QUOTA and the
  profile's `on_quota` handoff runs as for any quota. The stuck check reads a `done` agent's
  screen too, worked or not (#381): that notice on it is the quota cause, with its reset, even
  before the signal lands; a `done` agent without it is not stuck. Each program's reader is one entry of the
  host's per-kind screen classifier.
- A Grok pane's screen is read for its usage limit only, which herdr calls `done` (Grok Build
  2.0.25): the box in the input box's place (`You've hit your usage limit` on a line of its own,
  numbered `View Usage` and `Try Again` under it, no input box below), or the refused turn's `┃`
  line naming the limit as the last thing above the input box. Either is `blocked` with a
  `quota` `agent.signal` and no reset, so it stands 30 min and is read again. It acts without the
  stall grace; with no reset the lead is told `QUOTA` and nothing is handed off. Any other screen
  leaves herdr's status.
- A listing does not undo such a block: where herdr says `done` or `idle` of a pane held
  `blocked` and its program's reader still sees the notice, the `agent.seen` says `blocked`.

If any of the host agent's loops stops (a panic, a poisoned lock), the process exits, so a
supervisor restarts it rather than leaving a host that looks healthy and no longer delivers.

Machine load and memory are read with every minute's `host.health` (`/proc` on Linux, `sysctl` and
`vm_stat` on macOS). Free disk is a statvfs read of the worktree volume, never a traversal. The
separate answer to what uses the disk is a cached breakdown refreshed at most every 30 minutes. It never walks home: `dust` (niced, `-x`)
measures only each herdr worktree, each served checkout's `.claude/worktrees`, and a fixed list of
build caches (`~/.cache`, `~/.npm`, bun's and cargo's caches, `~/.maestro`, Playwright, Xcode
DerivedData, CoreSimulator devices, the headless Chrome profiles), so no TCC folder or network
volume is ever opened and macOS never asks for access. A cache root is measured one direct
child deep. Under `~/.cache`, a direct child named exactly an agent's short name, or that name
plus `-` or `.` and a suffix, becomes its own breakdown entry with `agent` when successful spawn
proofs attribute the short name to exactly one agent on this host; those bytes leave the root's
unowned remainder exactly once. A name another agent also claims (another session's same short
name, an overlapping name, a live agent no spawn proves, a spawn in flight) is ambiguous and
stays unowned, and so does a name without a `-` (`go`, `uv`: a shared tool cache), a
well-known tool cache whatever an agent is called (`ms-playwright`, `go-build`, `node-gyp`,
`pre-commit`, `google-chrome*`, `cargo`, `pip`, `uv`, `agent-fleet`, ...) and the fleet's own
scratch base. `AGENT_FLEET_SCRATCH_ROOT`, when set, replaces `/tmp/claude-<uid>` as Claude's scratch root, and such a host leaves the entries directly
under `/tmp` and `$TMPDIR` alone (#1477).
`AGENT_FLEET_CACHE_ROOT`, when set, replaces `~/.cache` as the root read here,
by `doctor` and by `retire`. One breakdown spends at most 10 s,
measuring roots one at a time, never-measured first; a root it does not reach keeps its last
size, and one that cannot finish even with the whole 10 s is tried last. Swap is
the size `sysctl vm.swapusage` or `/proc/meminfo` reports, and `other` is the volume's used bytes
minus everything measured;
it is absent when `dust` is not installed or a scan fails, and never decides whether free space is
low.

### A successor takes the name

A domain lead has one name for as long as its job exists; a session is an incarnation behind it
(#1356). `agent.renamed` with rule `succeed` gives the name to the session that goes on: `agent`
the name's id, `from` the live successor, `pane` its pane, `prev` the id the earlier session is
kept under (`<name>-prev`, then `-prev-2`; cut to herdr's 32 characters). One fold step:

- To `prev` go the earlier incarnation's own records: its presence (still up or not), its spawns,
  retires and restarts, and what its session said or did (idle, stuck and stall episodes, reports,
  context size, killed processes), and the aliases of the name that are working ids
  (`<name>-next`, `-next-N`): it was spawned under one, whose scratch dir is its own (#1634). An
  alias given by hand stays on the name. Its later reports, still under the
  name, are read as `prev`'s by session or pane.
A succession cut off after its pane rename leaves the pane named `-prev` while the records still
say the name. A retire closes such a pane only where the fold has that agent itself up in that
very pane and no earlier session in it; everywhere else, a down agent's recorded pane included, it
wants the exact name, as the `-prev` holder may be a live predecessor (#2864). The close of the
pane a replacement replaced takes either name.

- On the name stay the role, the agents led, tasks, tells, asks, keeps and the standing-lead slot.
- `from`'s records take the name, as `rename` moves them, and `from` becomes an alias of it.
- An unread tell the earlier session was rung for counts as not rung; a read one stays read.

A handoff asks for the name with `spawn.requested.takes_name: true`. The successor runs under its
own id until its ok answer; then the replaced spawn's `handoff` is `replaced` with `name: due`, and
the succession makes it `taken`. Without the field it is `own`: the successor keeps its own name.
While it is due and the successor is up, the host rings nobody for the name, for 10 minutes at
most, so a tell sent then waits for the successor.

The host of the handoff does it: it names the old session's herdr pane `prev` first, so nothing
that pane runs is read as the name's, then writes the event, then follows the fold with its own
records and the successor's pane. If the hub refuses, the old pane gets its name back. It does not
wait for the old pane to close. A host that died in between goes on at its next tick from what the
hub holds: it finishes, or, with no successor up, gives the old pane its name back.

The hub refuses (`409`) a successor that is not up or not in `pane`; a name whose agent is up,
unless its handoff is due to `from`; a name nobody is up under, unless the log proves the same job
(a chain of handoffs leads from it to `from`, or `from` holds the standing lead declared under it)
and no spawn of it is pending; a `prev` that is up or names another agent's records; a writer that
is neither `from`'s host nor allowed to rename it; and any succession while `from`'s host, or a
host that reported in the last week, has not sent `succeeds: true` in `host.health`. The refusal
names the host to update.

Two writers use it. A handoff of a domain lead sends `takes_name: true` and starts the successor as
`<name>-next` (else `<name>-next-2` and on: the first that no agent has, and that is no running
agent's scratch dir, #1634), at the level the lead's role declares; while a host does not follow
successions it names the successor as any other handoff does. A handoff's own names skip such a
dir too. `agent-fleet rename` writes the rule instead of `rename` when the new name has only
the records of earlier incarnations of the same job. A binary older than the readers (the release
before) refuses all three fields, `prev` with them, so the readers run on the hub and on every
host first.

### Renaming an agent or a task

The commands named here ship with the writers (see the end of this section).

`agent.renamed` with rule `rename` (#711) renames a live agent: `agent` the new id (same host
and session), `from` the live agent, `pane` its pane. `agent-fleet rename <agent> <new-name>`
writes it. The hub refuses (`409`) an agent that is not up, a name herdr refuses
(`[a-z][a-z0-9_-]{0,31}`), a name already up, a name any record still names (an earlier agent's
role, tells or keeps would merge into the renamed one; the renamed session's own are taken
over, see below), a pane that is not the agent's, the old name of another renamed agent that runs or
is due back (its scratch dir, #1634; the same refusal meets a `spawn.requested` under it), a rename
while the agent's host, or any host that reported in the week before the event, has not said
`renames: true` in `host.health` (an older host would fold it the old way: neither rename the herdr
pane nor ring the new id, and keep two ids), and a writer that is not the agent, its lead chain, its own
domain's lead (the same `domain` on both roles) or the root coordinator. No `agent.up` follows:
the fold moves the live incarnation and every record that names the old id (presence and
session, roles and the leads that name it, task owners, queued tells, keeps, PR lifecycles,
spawn records, idle episodes) to the new id, and records `renamed[old] = new`. It does so
through the `/state` wire shape every reader round-trips, so a record added later moves too;
presence, idle episodes and update requests, whose wire shape drops part of the record (an away
agent's last session), are moved directly. Ids are matched whole, never inside text.

A name that has records is taken all the same when they are the renamed session's own (#1533): its
herdr pane alone was called so for a while, and the CLI derived the id from it. The proof is
`up_in`, the one pane each id was ever up in (`null` once there were two, or an unknown one), kept
for good: no agent was up under the name, or only in the renamed agent's pane, and none was spawned
under it. Then tells, reports and the traces of presence may name it; a role, a task, a keep or
any other record still refuses the rename. The records stay under the name, now the agent's. An
older binary folds such a rename as refused, so the hub takes it only while every host that
reported in the last week runs the hub's own commit (`host.health.commit`).

`task.renamed` (see the table) moves a task the same way; `agent-fleet task rename <task>
[<new-slug>] [--title <text>]` writes it.

The agent's host moves its own record of the pane, its saved session, its incarnation counters
and the tells it is ringing to the new id in place, then renames the herdr pane (on Orca the
terminal's `fleet:` title; on tmux the pane's `@fleet_name` and its window, the pane id kept). On
herdr its own workspace follows (#795): a workspace with no other agent in it, still labelled with the
old name or with the old name and its issue (`name #12`, as its spawn labels it), is relabelled,
keeping that suffix. A pane at a shell does not make it shared (#1503). A shared or hand-relabelled
workspace keeps its label, and a missing one is skipped. The workspace of an agent that was
taken in keeps its label too when its successor takes the name (#3075). `agent-fleet rename` says when a label stays
and why, read from herdr just before the write; from another host, or outside herdr, it gives the
rule instead, as it cannot read that workspace. A herdr rename, of the pane or of that workspace, that fails is tried
again 5 minutes later. A re-listing of a pane the hub holds under the new id
keeps it (and its counters), even while herdr still says the old name. An inventory that read the
hub before a rename does not take the old id down while the pane holds its session under the new
id. The worktree, the branch and the scratch dir keep their names; the disk sweep takes the
scratch dir of the old name with the retired agent.

While nothing holds an old id again, an event that names it is read under the current id, by
the hub before it checks and appends the event and by the fold of every replica (a host's replica
keeps its own copy of what it wrote, not the hub's rewrite): the writer (`actor.id`, except in
`review.verdict` and `review.posted`, which stay pinned to the writing pane's own name), the
envelope's `task` (not in a `task.created`), and `msg.sent.to`, `msg.delivered.to`,
`handoff.to`, `task.assigned.agent`, `agent.role.agent`, `agent.role.lead`, `task.dep.*.on`,
`agent.cleared.agent` and `agent.usage.agent`. The renamed agent's own host may report it under
the old id before it folded the rename: an `agent.up` in the renamed agent's host and pane, and an
`agent.seen`, `agent.state` or `agent.down` of its session, are read as the renamed agent's. So a
tell queued before the rename, an agent's `task done <old slug>`, or a host's late report still
land. `tell` resolves an old short name or id the same way. An `agent.up` or `spawn.requested` of
another agent under the old id, or a `task.created` of the old slug, is a new holder of the name:
it is left alone, and its fold ends the alias. An alias also ends once its target is gone (not
up, not away, not a task).

herdr is not followed: a pane herdr names otherwise than the hub (`herdr agent rename` alone) is
a `doctor` finding (`name`) with the `agent-fleet rename` that makes the fleet follow. The fleet's
name is the one tells, lead chains and tasks address, and only `rename` checks a new one and
moves those records. Left alone, the host keeps the fleet's id (#760): a pane herdr names
otherwise is the agent the hub has up in that pane, of this host and session, while the pane runs
the herdr session (`agent_session.value`) the host last saved under that id in `sessions.json`
and that agent runs in no other pane. It is re-listed under that id, at every host start too: no
`agent.down` of the old id, no `agent.up` of herdr's name. A pane that closed and opened another
program runs another session, or none herdr reports, and is a new agent under herdr's name. With
no saved session to match, a name changed outside the fleet still splits the agent at the host's
next start: under Orca and tmux, whose listings carry no session (a tmux pane renamed with `set-option` splits the same way); when `sessions.json` is missing or was
moved aside as unreadable; and when the pane's session changed (a rotation, `/clear`) after the
host last saved it. While held, herdr is addressed by the pane, never by the fleet's name: screen
reads, nudges, rings, and the mailbox, which is keyed by herdr's name as `hook mail` reads it. The
host learns herdr's name from a listing only (at its start or a re-subscribe), so a rename made while it runs is not seen until then: the host writes the busy mailbox under the old name while `hook mail` reads the new one. The doorbell is not lost: the host takes the file back and rings once the agent leaves `working`. The
host holds the id rather than writing `agent.renamed` itself: it writes nothing new (no wire
change, so any mix of hub and host versions agrees), and a name herdr chose skips the checks
`rename` makes (a live name, a name a record still names, who may rename).

The readers (the fold, the hub's checks and rewrites, the host's side, `host.health.renames`)
ship before the writers (the `rename` and `task rename` commands, the `doctor` finding, and the
host writing `renames: true`): a binary older than the readers folds rule `rename` as the earlier
rules (the role moves, nothing else), skips `task.renamed`, and refuses a `host.health` carrying
`renames`.

## Spool and replica

- **Spool.** When the hub is unreachable, or answers with anything that is not a verdict on the
  event (401, 404, 429, 5xx…), an ordinary write is appended to `spool.jsonl` in the data
  directory. The next write from any `agent-fleet` process on that machine, and the host agent's sync
  loop, replay it in order before anything new. One process replays at a time; the spool is
  rewritten by write-then-rename, and replay is idempotent, so a crash mid-replay is harmless.
  A line counts as spooled once it is synced, which its writer does after it lets go of the spool
  lock (#2611). Sent lines may stay at the head until the replay has caught up, which empties the
  file in place; it is rewritten only when lines stay unsent, after a refusal, or past 500 sent.
  Who replays writes its pid, start time and command into `spool.flush` and marks the file's time
  after each line it sends. Past 60 s with no mark, a writer that finds the replay taken names
  that program and since when, and so does `doctor` on that machine (`spool`). Only a pid that is
  alive with the start time written is named; with none, as under an older binary, nothing is
  added. Nothing ends it (#2618).
  A writer that finds replay busy appends while holding the spool lock, so a later direct write
  cannot overtake it. The replayer keeps draining lines appended during replay until the spool
  is empty, the hub gives a transient failure, or the caller's per-pass limit is reached. A writer
  that takes the replay lock first also appends its own event under the spool lock before sending
  any older line, so interrupting its drain leaves that event on disk. The host drains at most
  100 lines per sync pass and schedules another pass when more remain, while ordinary writes may
  drain the whole spool.
  Two or more waiting lines go in one request, `POST /events/batch` (#2676), at most 100 lines and
  about 1 MB, ending before an unreadable one; each result is judged as the answer to a single post.
  A request the hub does not take as a batch (400, 403, 404, 405, 409, 413, 415, 422, a 2xx whose
  results are not these lines', or no answer within the post's 10 s) judges no line: that replay
  goes on line by line. So does one against a hub from before the route, which answers 404.
  Only a verdict (400, 403, 409, 413, 415, 422 with the hub's error body) or an unreadable line
  moves an event to `spool.rejected.jsonl`. A 2xx that is not JSON is no hub's: the event waits
  (#1480). While events wait, every later write says why.
  A refusal also goes to `spool.verdicts.jsonl` (id, status, reason), for the host's replica.
- **Exclusive writes never spool.** `agent-fleet task add` with the hub unreachable fails: two
  partitioned copies cannot both grant the same task. It also waits for the spool to drain, so
  it never overtakes a spooled release.
- **Replica.** The host agent pulls `GET /events?after=<cursor>` and then follows the SSE feed
  into its own SQLite copy. Each row of the host's own writes has a standing: `local` (spooled,
  folded), accepted (the hub echoed it) or refused (a verdict on its replay: no longer folded).
  A local row moves to accepted or refused. Accepted is final. A refused row gives way only to
  the event itself from the hub's log, which goes to the end of the replica and is folded there as
  the hub has it, whatever the refused one said (#2974); a write of this host never replaces it.
  Where the hub answers such a write as a duplicate, the host looks for the event in the hub's
  log, from the first tell it names on; a look with no answer is tried again after 1 min, then
  at doubled distances up to an hour. A letter that comes back so rings only while a tell it
  names is unread, its sender up and, for a question, no answer given; it stays readable. Its own writes go into the replica at once, unless they could not
  be written. Copies merge by event id, with no conflicts. If the hub answers `410` (its log was
  replaced), the host re-reads the whole log. Read commands (`ps`, `task ls/show`, `state`,
  `ui`) ask the hub and fall back to the replica only when the hub is unreachable, saying how
  old the replica's last event is. A hub that takes the connection is up, however slow: after
  60 s `ps`, `top`, `read`, `sent`, `kill`, `task ls` and `ask ls` do without its state and do not
  fold the replica for it (#1374). Every other command asks twice more, after 5 s and 15 s
  (the TUI does not), and then takes the replica, so that what it sends is spooled and what it
  checks is checked.

## The line for the gate

The merges of one repository that wait for its gate on one machine go in the order they were asked
for (#2979, `src/merge/line.rs`). Beside the lock `agent-fleet-merge.lock` in the git common dir
stands a folder `agent-fleet-merge.line` with one file per waiter, named by its time. Only the first
live one tries the lock.

- **The time.** A `merge.requested` counts by its event's `ts`, the asking host's clock; a merge run
  on the gate's host by when it began, that host's clock. A time in the future is cut to now, once
  per request: the cut value goes to the gate's process in `spec.json` (`asked`), where a restarted
  host finds it. An asker whose clock is behind gains as much as it is behind. Equal times go by the
  request's id.
- **Who is in it.** Only a merge that tries for the lock. One that waits for its host's self-update,
  for checks or for a place in the heavy queue is not, and comes back with its old time. A merge's
  rebuild has that merge's place; a batch has the time it began, for all its rounds.
- **Who has gone.** A waiter holds an flock on its own file, so a killed one is seen at once, and the
  next that looks removes its file. One that ends in any other way removes it itself.
- **One that lives and never tries**, as a stopped process: once the lock was free for 10 s the
  second goes, after 20 s the third, and so on. The log says who was passed over; it keeps its place.
- **No line.** A merge of a program from before the line polls the lock and may take it out of turn. A
  line that cannot be read or written is no line: that merge polls too. A wait ends after 60 min, as
  before.

A wait behind the gate of a named PR says its place (1 is the next) and when its merge was asked for:
`the merge gate of #6 runs first; 2nd in line (since 07:20Z)`, `next in line` for the first. The host writes it as `merge.waiting` of kind `other`, which
every reader knows, and again only when those words change. The typed `place` and `since` of kind
`gate` are read by every reader since #2980 and written by no host: that waits for every hub and host.

## The one order

One order drives the heavy queue, the spawn queue, the members of a batch merge and the offers
of work (`src/priority.rs`): a merge gate first; then what has waited 30 minutes, oldest first;
then reviewers; then the place of the work in [the order of goals and tasks](#goals); then age.
It picks who goes next and stops nothing that runs.

- A heavy ticket names its agent (`AGENT_FLEET_AGENT`) on its 8th line. A gate is ranked as the
  pull request its command names, by the tasks of that PR's implementer; another ticket by the
  tasks its agent holds; a reviewer as `review`. While a gate runs, a waiting one ranks as other
  work, so gates stay one at a time.
- The queue asks no hub: each host writes the ranks of its agents and the open PRs to
  `<data root>/heavy.ranks/<instance>.json` at each pass over its spawn queue, and every waiter
  reads them. A hub that is down leaves the last known ranks; with none the order is by age. A
  binary from before reads no ranks and goes by age.
- A queued spawn is ranked by the task of its issue, and as `review` when it was asked with the
  `reviewer` profile.
- `merge --batch` keeps `Fixes-main` first and `--only`'s own order; after them the order
  stands before the age of the `READY`.
- Projects come before goals: those placed by `project.ordered` in their order, the others
  after them. Work on no goal stands last in its project when the project is placed, and has no
  place otherwise.
- `agent-fleet priority` (`--json`) prints the order's tasks and the spawns that wait in it. It
  changes nothing: `goal before` and `task before` do.

## A second reading

A standing reviewer handed a new sha reads only the delta (`review.handoff`). A reviewer started
cold for a PR that has a recorded review (`review.posted`) at another sha is told the same: read
`git diff <that sha> <sha>`, or the whole where that sha is no ancestor.

## Who decides what, in fleet.toml

`[decide]` with `user_sees`, `deploy`, `test_server` and `code`, each `"you"` or `"lead"`, is read from the fleet.toml of the computer that asks and from the one on the repository's default branch, as last fetched (`decide::answers`). The four built-in rows (money and access; publishing, customer data, production; weaker protection and unique work; a new goal and its end) have no key.

- `"you"` in either file wins. On `user_sees` and `deploy`, so does any word that is neither `"you"` nor `"lead"`: the row is the person's. `doctor` names an unknown word or key.
- `"lead"` hands `user_sees` or `deploy` over only by the person's own yes: the computer's file says it, or the repository's does and the newest recorded press of the person on the Rules screen for that repository and row is Save's yes to the goal lead. A repository's file alone hands nothing over.
- Where the answer cannot be known, the row is as with no `[decide]`: a file that does not read, a checkout that does not name its default branch, a repository that cannot be told (a coordinator that stands in none), a log that does not come. A `"you"` that was read still counts. A missing word, an unknown word on the other rows and an unknown key say nothing. The Rules screen shows what holds on the hub's computer; another computer's own file may say otherwise.

It changes who is asked: `ask --rule` (`product choice` is the row of what a user sees, `deploy or shared environment` that of a deploy), the text at the end of a lead's turn and the one its host sends, and the Rules screen. It gives no permission: no guard, check or `[merge] mode` reads it, and `my lead cannot decide this` always raises a card. The refusal of `ask` for a row handed over names what stays the person's, each with its rule: money, access, customer data and production under names no chat may close. A press counts only where the hub raised its question. The check at the end of a turn refuses also where this is not read in its time, then with no `[decide]`. With the release's switch off (`writers::WRITERS_ON`) none of it has effect and `doctor` says so.

On the Rules screen "Change" on a row with a key, and Save, go the way of the merge mode's Save (`POST /board/goals/rules/save` with `key` and `who`, the person's alone): a pull request from `agent-fleet/decide-<key>` that changes that one key, and the press recorded as the person's yes at its head. "lead" is refused where this computer's file keeps the row the person's. A row saved to "you" is told to every lead up that works on the repository, not to the project lead alone, in the same write as the press, with the way open until the merge (`--rule "my lead cannot decide this"`; for a deploy, whose cards wait for a press, `--rule other`). Where the default branch, freshly fetched, says "lead" for `user_sees` or `deploy` already, Save of "lead" records the yes to that file at its commit and opens and pushes nothing.

## What a repository adds to the check

`[review]` in `fleet.toml`, read now and written by nothing yet. The machine's file and the base
branch's both count, so a repository only adds: the larger number, both lists, both files. A PR
never changes the rules of its own check.

- `also = "<file>"`: added to the reviewer's brief, whichever brief is used.
- `readers = N`: `agent-fleet merge` asks, on top of the lead's `READY`, for posted reviews
  (`review.posted`) of N agents, none the PR's author nor the lead who wrote the `READY`, at the
  head or at a sha the head is carried from. The fleet's own reviewer is one of the N, and a post
  counts whatever it found: the lead's `READY` answers the findings. The refusal says how many are missing and who has
  read. The fleet still starts one reviewer; the others are started by hand
  (`agent-fleet spawn <repo> --reviews <repo>#<n> --name <name>`); `review-posted` tells such a
  one that its post is recorded. A new `READY` that opens a new review drops the extra readers'
  posts, also after a clean merge of the base: they read again. `--skip-review` waives it as it
  does the review.
- `one_more_for = ["<glob>", ...]`: one reader more where the PR changes such a path (`*` is any
  run of characters). With no `readers` that means two.

## Who says yes to a merge

`[merge] mode` in `fleet.toml`, per key like the rest of `[merge]`, read from the PR's base
branch. It adds to the proofs a merge needs (checks, the gate, `READY`, no `HOLD`) and takes
none away. `setup` and the board's Rules page write it; a program older than 0.1.11 refuses a `[merge]` with it.

| `mode` | What `agent-fleet merge` asks on top of the proofs |
|---|---|
| `ask` | the operator's yes for this PR at this head |
| `visible` | nothing while the PR has no merge card. A merge card about it, whatever its head and answer, marks the change as one a user sees: from then on the yes at this head, as under `ask`. Whether a change is such a one is the lead's to judge; no program can |
| `leads` | nothing |
| `never` | it refuses: a person merges |
| absent | nothing, as before the key |

- A word not listed is read as `ask`, and `doctor` names it (`merge-mode`), as it names the
  repositories with no mode.
- The machine's `[merge.repos."owner/repo"]` counts first. A repository's own file may make the
  machine-wide `mode` stricter (`never`, `ask`, `visible`, `leads`, the strictest first), never
  looser.
- A PR whose head would loosen the mode of its base, or drop it, needs the operator's yes.
- A merge card is an ask to the operator with `--rule "merge approval"` (any case). Its
  `merge_yes` marks the one option that is the yes, and names the merges: repository, pull request
  and full head of each. The hub refuses the card (400, with the reason, so the asker hears it when
  it raises the card) where the option is not exactly one of the card's, or is one the board sends
  only with a note; where there is no merge, a pull request is in it twice, a head is not 40 hex,
  or the question and context name one of the pull requests nowhere; where the question, the
  context or the marked option shows a full 40-hex commit that is the head of none of the merges,
  or has names of issues or pull requests before it on its line and none is its own pull request (a
  card may show no head at all; any other commit is written short); where the one of `reference`
  is not among them; and on a card of another rule or for an agent. The marked option alone, to the
  letter, approves each of its merges at that head. With a note behind it it approves nothing: the
  asker does what the note says and asks again. `agent-fleet ask --merge-yes "<option>" --head
  <owner/repo>#<n>@<full sha>` (one `--head` per merge) writes it: the first merge is the default of
  `--ref`, and the card is sent at once or fails, never spooled. Marked cards with other merges or
  heads are different questions, and one with the same merges and heads as an open card is a repeat in
  any words: an answer at an old head is shown to the asker and refuses no card
  at a new one. Once such a card is raised, `ask` names each older open one of the same pull request:
  with the command that withdraws it, with its asker where the hub would refuse that, or with the pull
  requests the new card leaves out (#2898).
- A merge card without it is read by its `--ref owner/repo#n` and its question: the yes is the
  operator's approved (`approve`) answer to a question that names exactly one full 40-hex head and,
  where it names a pull request (the first `owner/repo#n`), the one of `--ref`. Any other card of
  the rule approves no merge. The board sends `approve: false` with every press,
  so on such a card only the terminal's `A` is a yes; `ask` says so, and how to
  withdraw the card and ask again with the mark. The tell of a yes on a marked card names each merge
  with its full head.
- The newest card decides, for each pull request on its own. Any word but a yes holds the merge,
  whatever head the card names: open, a no, a yes with a note, or an answer in its Undo time. A yes
  counts only at its head; one that names another head, or no one merge, is passed over: of several
  merges on one card, a head that moved drops its own yes and no other. Under `visible` a pull
  request with no
  card of the rule passes. A refusal names the card by its ask id. The yes holds over clean merges
  of the base, by the proof a `READY` is carried by; a change of the PR's own lines ends it.
  The answer to a merge card, and a withdrawal with the operator's words, stay while the PR is
  open (`ask.answered`), 30 days where the hub does not know it.
- A merge card withdrawn with the operator's words from the chat (`ask.withdrawn`'s `answer`) is
  never a yes, whatever they say: the yes is a press on the board. From the withdrawal on it holds
  the merge like a no, in both modes, and no older yes counts over it; a newer card with a yes
  lifts it. One withdrawn with no answer leaves no mark: the lead took back its own judgement.
- `ask` raises no merge card where the merge could not happen: the base requires no status
  check and the repository has no `[merge]` gate of its own. What cannot be read counts as
  possible.
- The mode is looked at before the gate and again right before the merge. A batch holds each PR
  the same way.

## Metrics

The log is the record, so most numbers are read off it; the hub stamps each event's arrival
time, and the host agent reports its own vitals in `host.health.stats`. `agent-fleet stats --log`
shows them, `GET /stats` returns them as JSON.

A window holds the events whose `ts` is in it. For it the hub reads the log from the first event
that arrived up to 5 minutes before the window, and before that only `agent.up` and `agent.down`,
for who is down now. So an event stamped by a clock more than 5 minutes ahead, which arrived
before that margin, is not counted.

A tell a host digest stands for (`closes`) is delivered when the digest is, and read when the
digest is read; the latencies time the digest's ring only. A tell still undelivered whose recipient is down now counts as `closed`. `lost` is
the rest after 10 minutes, each listed in `lost_tells` with why; a `msg.sent` the fold refused is
no doorbell.

`agent-fleet stats --per-pr` is tells and tokens per merged PR, per day and in all, over the whole
UTC days before today (`--since`, default `7d`; at most the 90 days tokens are kept). The command
computes it from the log and the state, so it asks nothing new of the hub. Merged PRs are those of
`stats --did`; tells are every `msg.sent`; `quiet` is the share that is `INFO`, `FYI`, `NOTE` or
`ACK`; `to leads` the share sent to `coordinator` or to an agent declared a lead by then; tokens are
cache read and output of `tokens.used`. It changes no number of the other views.

`agent-fleet stats --flow` (`GET /flow`, the board's Flow tab, the tui's `6 Work`, Flow) is the flow
per project (`src/flow.rs`, pure over the log and the folded PR lifecycles): the lead time from a
PR's first READY tell to its `merge.done` (p50, p90 and fix rounds, i.e. later READYs at another
sha, over merges of the last 7 days); two lists of PRs, oldest first; and the seconds
agents spawned for the project spent `done` or `idle` while up, since UTC midnight. The tui
reads `/flow` only while its Flow tab is shown, at most every 5 minutes, and so does the board. The hub reads only the last 7 days of the log (an id range) and serves one fold for 60 s to every caller, so a PR whose first READY, or an agent whose spawn, is older than 7 days has no lead time or project. No split by release mode yet: no such mode exists in the config.

The two lists are of open PRs that have a READY, judged at its newest sha (#2126): the bound
implementer's, or with none bound the newest one of a lead or the root that wrote the PR (#2139). `waiting`
(for a review): no kept verdict and no posted review there; each `Ready` (no reviewer; the reason
when the lifecycle is `Gone`) or `InReview`. `to_merge`: the kept verdict there is `READY`, the
one `merge` reads, or GitHub's decision is `approved` (`merge` itself still wants the verdict).
A standing `CHANGES` and a draft are in neither. GitHub's draft mark and decision come from
`pr.state` and count only when its head is the READY sha; `changes_requested` puts a PR in
neither list unless a new READY answered a `CHANGES` of the log. Each row carries the title of the
PR's task when the log has one, the author agent, and who reviews or approved. A READY that
names no sha puts a PR in neither list.

`agent-fleet stats [--since 14d] [--by profile|kind] [--json]` is the scorecard: one row per
routing profile (or agent program, from `agent.up`), read off the log by `src/scorecard.rs`. Spawns
start at `spawn.requested`; `spawn.result` `ok: false` is a spawn failure and is left out of the
rest. An agent's own `OPEN`, `MERGED`/`DONE`, `FIX` and `BLOCKED` tells give time to PR, time to
done, review rounds and blocks. A failed `merge.result` answering a `merge.requested` for a PR the agent's own tells name (`#12`,
`PR 12`, `pull/12`; the requester when none does) is a gate red. Review rounds and blocks are proxies: the
agent's `FIX` and `BLOCKED` tells (a verdict the log keeps, `review.verdict`, says the PR's
verdict itself, not which round it was). A later spawn on the same repo and issue within 7 days of a finish is a fix-up. A
`handoff` by the agent, or a spawn that `replaces` it, is a handoff. IDLE and STALLED tells, UNREAD
hand-backs, `proc.hung` and `agent.stuck` with a cause other than `waiting`, `held` or `resource` are interventions, divided by the hours from
`agent.up` to `agent.down`; those records with cause `quota` are also counted apart as quota
stops. The quota proxy is the rise of the program's busiest `agent.quota`
window over the agent's life; concurrent agents share it. A figure with no data prints `?` and is `null` in `--json`. A spawn with no
`spawn.result` and no `agent.up` is `unconfirmed` and left out of every other figure.

- **Doorbells.** Sent, delivered, read unrung (read before their ring, so never delivered),
  pending, and lost (neither delivered nor read for over 10 minutes). Time to
  delivery splits into `wait` (sent until the ring that worked: the agent was busy) and
  `react` (that ring until the agent turned `working`), from `msg.delivered.rung`. A delivery
  that took more than one ring (`attempts`) counts as retried.
- **Presence.** Agents seen, ups and downs, state changes, flaps (a state that lasted under
  5 s), and changes into `unknown`.
- **Lag.** Hub arrival minus the writer's `ts`; spooled events are the long tail.
- **Hosts.** Reports received against those expected, the longest silence, restarts (a drop
  in `uptime_s`), and the last vitals: memory, CPU, rings and failed rings, herdr errors,
  events spooled or not written at all. Machine load, memory, disk free space and the cached
  breakdown are in `host.health` itself; `agent-fleet ps` prints a HOSTS section with them and
  their pressure reasons, the board and TUI mark a host over a default limit red, and
  `agent-fleet doctor` reports a live host currently over one.
- **Hub.** Uptime, memory, CPU, log size, followers, the time each recent posted event
  (a line of a batch too) spent in the hub (lock wait included), and posts by outcome (accepted, duplicate, 400, 409…).

`agent-fleet bench` runs a throwaway hub in-process and measures it with the same client the CLI
uses: post latency alone and under contention, throughput, how far a follower lags a writer,
and whether racing claims stay exclusive. It measures the hub and the client, not herdr or
the agents.

## Watching the machine

Every 5 minutes the host agent scans its machine. It writes facts, never verdicts:

- **Agents' cost.** For each agent, the pane's whole process tree: memory, CPU since the last
  scan, process count and working directory (`agent.usage`), from `/proc` on Linux and one `ps`
  call on macOS.
- **Worktrees.** Every git worktree of every repository an agent works in, plus `--repo`
  extras: branch, HEAD, commits no remote has, dirty files, files changed against the default
  branch, last commit (`worktree.state`, sent when it changes; `worktree.gone` when removed:
  its repo no longer lists it, or, when the repo does not answer, its directory surely holds no
  `.git` any more; a stat error proves nothing).
- **What repositories run.** A repository runs its own processes: dev servers, bundlers,
  databases, test suites. Processes whose working directory is in a worktree, outside every
  agent's tree, are grouped per worktree (`worktree.procs`). A process still running in a
  *deleted* directory beside the worktrees is an orphan: nothing that could stop it knows it is
  there. A deleted-directory group also drops any pid a live keep covers (the live parentage
  walk proves the cover, whatever the descendant's cwd), so the record's kill line never
  contradicts the keep. An empty process table, or one with no working
  directories at all, is no evidence: the scan stops rather than clearing proofs, keeps,
  detached-job records or sessions from it. An ssh
  ControlMaster (argv retitled `ssh: <ControlPath> [mux]`, under init because
  ControlPersist backgrounds it; or an `ssh -M`) and what runs under it are never orphans:
  every later ssh/git call rides its socket. Nor is a crashpad handler (Chrome's or an Electron
  app's `chrome_crashpad_handler`), which detaches to init on purpose, while the browser it was
  started for lives: a main process (no `--type=`) of the same install (the `.app` bundle on
  macOS, else the handler's directory) that started at most 30 s before it. Its `--database=`
  is no tie: Chrome keeps the default one whatever `--user-data-dir` says. Once that browser is
  gone it is an ordinary orphan again, even while another browser of the same install runs. One table holds
  what detaches to init by design and through what it is owned.
  Git calls run with `GIT_OPTIONAL_LOCKS=0`, so a scan never takes an agent's index lock.

- **Resources.** Every 5 seconds, each lock given as `--lock <name>=<dir>`. A lock is a
  directory, held while it exists. The holder's pid is in its `owner` file, else in `pid`; it
  counts while either process is alive. Optional `cwd` and `scope` files say where and what.
  Waiters are files in `<dir>.waiting/`, named `<unix seconds>.<pid>`, with pid, scope and cwd on
  their first three lines. Changes go out as `resource.taken`, `resource.waiting` and
  `resource.released`; a host starting to watch a lock first releases it in full, so nothing it
  missed while down survives. The host only reads: the scripts keep doing the locking.

  `agent-fleet run --heavy --list` prints what runs, who waits and what holds the next one. The
  ticket of a waiter that was stopped is set aside (`heavy.left/`) until 5 minutes after its last look (each look stamps the ticket): it admits nothing
  and blocks nobody, and the same command from the same tree takes its place back.
  `agent-fleet run --heavy` queues on one machine-wide lock of this shape: `<data root>/heavy`,
  next to `instances/`, shared by every fleet instance on the machine, which its host reports as
  `heavy` whenever the machine's root fleet.toml — the default instance's config dir — sets
  `[heavy]`; the queue being machine-wide, its switch is too. A waiter files a ticket in
  `heavy.waiting/`; an admitted job is a mark in `heavy/running/<pid>` under the held lock, whose
  `owner` names the oldest running job and `last` the last admission's unix second. Admission is
  local, never through the hub: every waiter re-runs the same rule under a flock on
  `heavy.flock`, every 5 s. Tickets go in [the one order](#the-one-order); with no ranks and no
  goal order, the oldest live ticket goes first, but for the merge gate (a ticket whose
  command is `agent-fleet merge …`, #2224): with memory free it goes ahead of the others, one at
  a time, and right after one was admitted the oldest other ticket goes (`heavy.after-gate`), if it asked before
  every waiting gate; else the gate goes, or, while one still runs, the next in the order (#2979). A gate that goes leaves
  the mark for the turn after it. The gate
  whose turn it is starts under a load ceiling 1.0 a core higher than the machine's, while no gate runs and
  the machine has a ceiling at all; an older ticket's turn after a gate counts only while the load is under
  the usual ceiling, or once that ticket is 15 minutes old, when the gates wait for it. The oldest ticket,
  passed over for 60 s with room for it, goes all the same: the one picked may run an older binary,
  which goes only as the oldest, or be stopped. No job is
  admitted while the machine is under the memory floor — less available than the report's floor,
  or, on Linux, swap 90% full or more while less than a quarter of the total is available (old,
  idle pages stay in swap; a machine that cannot say its total counts full swap alone; macOS makes
  swap as it needs it, so swap does not count there), or, on macOS, the system's own memory
  pressure level (`kern.memorystatus_vm_pressure_level`) at warn or critical — except that a ticket
  15 minutes old goes while no heavy job runs, and says so. A waiter says on stderr once why it
  waits. A job beyond the first also needs the 1-minute load per core under
  `[heavy] max_load_per_core` (default 0: one job at a time). A job admitted less than 60 s ago
  has not shown in either figure yet, so it counts as 3 more of load and 5 GB less of memory
  until then, and the next starts while both still hold with those counted; two admissions are
  3 s apart at the least (#2224). Beside other jobs memory has to hold for the one about to start
  too, at the same 5 GB; the first on an empty queue goes by the floor alone. On battery under `[heavy] min_battery_percent` (default 30; 0: off) no job starts, the merge
  gate's, a self-update's build and a ticket 15 minutes old included (#2472); a return after a crash does not wait, a
  running job is left
  to end, and a waiter's line names the charge and the key. On AC at any charge, with no battery of
  its own, or where the power cannot be read, nothing waits for it. On macOS `pmset -g batt` is
  asked (5 s limit); on Linux `/sys/class/power_supply`, where a supply of `scope` `Device` is none
  of the machine's and an online charger counts as AC. The answer serves every waiter of the
  machine for 30 s (`agent-fleet/power.json` under the user's cache dir). A binary from before the
  key refuses a fleet.toml that sets it. Each host also looks once a minute, whether or not it has
  `[heavy]`, and tells the root coordinator once when on battery at 20% or less, once at 10% or
  less (`BLOCKED`, with the charge and how many wait in the queue, no command line), and, only after such a tell, once
  that AC is back (`INFO`). What was told is kept in `battery.json` in the host's data dir, so a
  restart says nothing twice. A tell made within 30 min after the looks stopped for over 5 min,
  the last one on battery, says from when and at what charge (the machine slept or the host was
  stopped): in memory only, so a host that died with the battery says nothing of it. The look's
  reading goes in `host.health` as `machine.power`, left out where there is no battery or it
  cannot be read; `ps` hosts and the board say "on battery at N%", and `doctor` has a `battery`
  finding at 20% or less, which rings nobody. A dead ticket or mark — its pid gone, or the recorded process start (the boot id and ticks on Linux, which a stepped clock leaves alone, #1225) no longer
  matching — is pruned by whichever process next takes the lock, and the lock dir goes with the
  last job. `owner` names the oldest running job alone, so `--holders heavy` shows it, though
  every running mark is a live seat. A stopped waiter (SIGSTOP) stays a live ticket and holds
  the head of the queue until doctor's `waiting` finding names it; and an `AGENT_FLEET_HOME`
  layout roots a queue of its own. An admitted job's processes carry `AGENT_FLEET_HEAVY`, a
  token its running mark records (line 6): a `run --heavy` whose token names a live mark is
  inside an admitted job and runs at once, with no ticket or mark of its own — queued, it would
  wait for the job it is part of, which waits for it. A gate script putting each step through
  `--heavy` therefore holds one seat, its own. A nested `run --heavy --detach` is refused: it
  would outlive that seat, a second heavy job nothing shows. A nested foreground run sent to
  the background (`run --heavy -- x &`) is not refused, but it holds its parent's seat only
  while the parent lives: once the parent exits, its mark is pruned and the child runs unseated.

A capacity rule (`agent-fleet resource limit <name> <resources>… --max N --until HH:MM`) says
how many worktrees may hold any of a set of resources at once.

`agent-fleet doctor` (and the board) reads verdicts off that state:

| Finding | When |
|---|---|
| `seat` | an agent idle, done or held for 15 minutes in a profile at its `cap` while a task of the repository is `submitted` or a spawn for it is queued: names the agent, what it waits on and the queued work, and, only when nothing keeps it (`recommend::keeps`) and no hold is on it, says to close its task so that the cleanup takes it, or by hand to ask the person (`ask retire`). The host sends one `INFO` to the root coordinator per idle stretch (`ref` `seat:<agent>`); it retires nothing itself (#1177) |
| `skipped` | `doctor` ran past its 60 s budget: names the checks of this machine's disks and programs it did not do (temp dirs and folders, scratchpads, connected repos, build folders, browser tabs, caches; `--apply`'s cache cleanup always runs) |
| `battery` | a host whose last report says it runs on its battery at 20% or less: a person plugs it in (#2472). It rings nobody: the host's own watch tells the coordinator at 20% and at 10% |
| `swap` | a host with more swap in use than the machine's `[doctor] swap_used_gb` (off unless set); names the top three resident-memory holders on it |
| `session-records` | records of a program's sessions, in the config folder of `doctor`'s own environment, that cannot be read in two looks half a second apart: how many and the first. A handoff or `coordinator rotate` may then not prove that the old session ended |
| `stale` | an agent idle, done or blocked for 2 h |
| `hung` | working for 30 min at under 2% CPU, its worktree unchanged as long; or (subject `<host>:<pid>`) a process the watch tick reported in `proc.hung` |
| `heavy` | an agent's tree, or a worktree's processes, over 4 GB or 200% CPU (the machine `[doctor]` limits); an agent's finding names the top three resident-memory holders on its host |
| `duplicate` | two agents in one worktree, or two agents' worktrees changing the same files (lockfiles, and files that 10 or more worked worktrees change, aside) |
| `forgotten` | a worktree herdr made (`herdr`; spawn makes its worktrees through herdr) that no agent works in, with unsaved work for an hour, or clean and 3 days untouched, or clean with processes still running 10 min after it last changed; running processes are named, dirty files that are only moved submodule pointers say so, and `agent-fleet kill` accepts them unless the worktree is a main checkout |
| `guard` | a claude here with the fleet's settings whose guard is neither at the path they name nor on its `PATH`; found on the `PATH` alone, or a `PATH` that cannot be read, is said as such. Each names what mends it |
| `missing` | a connected checkout whose `.agent-fleet/rebuild.sh` at the default branch has a line `# needs-bun: <file>` (#1989), and neither this shell's `PATH` nor `$BUN_INSTALL` (else `~/.bun`) holds the Bun that `packageManager` in that file names: `agent-fleet merge` here cannot rebuild the built files. The script is read, never run. A host service that merges has a `PATH` of its own, which this does not see. Reported only |
| `ownerless` | a linked worktree on this host that no agent is in, no spawn record names and no mark gives an owner (#1830): its size, the unpushed commits, uncommitted files and running processes that hold it, and the likely maker when its name fits one agent — a hint, not a proof. The host follows them up (below) |
| `unpushed` | an agent's worktree holding commits no remote has for an hour |
| `orphan` | processes running in a deleted, retired or unheld worktree, with their pids; a `stray in a live worktree` is reported the same way but carries no kill hint (the fleet never proves it, the tree's agent can kill it itself). A keep or service claim is a different state of the same proof record, never a second record beside it; a covered descendant's scan record stands until the host's scan clears it |
| `kept` | a `proc.kept` still holding (an `until` keep to its deadline, an `until`-less one while its owner is up or only briefly down), with the pid, its `why`, the owner — and the writer when it was the owner's lead or the lead naming an owner for an unowned pid — and `until` when set; or a `proc.service` ownership, shown `service <unit>`; either carries no kill hint |
| `hog` | a process group no agent pane or held lock owned stayed at or over 50% CPU for three scans and at least 15 minutes, with its parent chain; while every member is a proved orphan and no member is named by a `proc.kept` record — one lapsed only by its owner being down never licences a stop — it carries the kill command, and once the host stopped one it stays visible for an hour |
| `breach` | more worktrees hold a rule's resources than its `max`, while the rule lasts |
| `undelivered` | tells to an up recipient pending 10 min (a `coordinator` tell counts for its holder); one per recipient, with the count, the oldest, and what the recipient is doing; also, from the command `doctor` alone and named by the host of the coordinator, two or more relayed tells never rung and past two digest windows (#2975) |
| `queued` | a process waiting 10 min for a resource (`heavy` aside), with who holds it |
| `held` | a run held 5 min by host load or memory (#246): a waiting seat in a watched lock whose scope line starts `held ` (the runner writes e.g. `held load 97.0 > 60`), so `ps` RESOURCE shows it. The host also tells the root coordinator once per seat (`INFO`, `ref` `held:<host>:<lock>:<pid>:<since>`), naming the busiest worktrees per agent with CPU%; the seat leaves `queued` |
| `waiting` | a `heavy` ticket 30 min in the machine's queue, with its scope and its place |
| `refused` | `agent-fleet kill` refused a pid in the last hour, with the reason; a pid already gone (`no such process`) is no finding. Also a herdr write into another agent's pane `hook bash` refused in the last hour (`pane.refused`), with the command |
| `watch` | a host's latest `watch.reported` for a name says not ok (a watched log's last refusal line, a unit's failed state), until a later report says ok |
| `lead` | a declared standing lead (`lead.declared`) is missing for 2 min or more (with why: never up, went down, its last start failed, its handoff failed), its start or its handoff was answered ok 3 min ago and the agent never came up, its retire has had no answer for 20 min, or it is stopped (`lead.stopped`, `retire --replace-lead`) (#1265). `agent-fleet doctor` also names one the machine's fleet.toml `[leads]` holds that is not up and that no host has declared yet |
| `role` | an agent's declared lead is down, the lead's level is not above its own, or a second root coordinator is up |
| `quota` | a program's quota is exhausted, or a window ≥ 90% used resets in the future |
| `comeback` | the return after a crash waits for memory or load, with what and since when (#2215); or, by `agent-fleet doctor` for an instance whose multiplexer is herdr: the return is on and herdr's config (`HERDR_CONFIG_PATH`, else `herdr/config.toml` in the user's config folder) does not say `resume_agents_on_restore = false` under `[session]`, or cannot be read |
| `stalled` | an agent idle or blocked for 15 min after it last worked |
| `sandbox` | the last start on a host that asked for `--mode auto` had no sandbox (#2890): its host read `Terminal sandbox unavailable: <why>` at the start of agy's `--log-file` and wrote `agent.signal` `sandbox` with the reason. Such an agent runs and asks at each command: who leads it is told once (`INFO`, reference `asks:<agent>`), its first prompt counts as `asking`, and `doctor` names the host. A later start whose log asks for the mode and says nothing of the sandbox, once it has worked, writes `sandbox` with no `detail`, which clears it; `doctor` says it for 7 days after its record. The fleet changes no system setting. A hub from before this reads the signal as unnamed, which ends a stop |
| `unguarded` | an agy at its widest level (`--dangerously-skip-permissions`) in a checkout of its own, where no guard hook is written (#2894): it runs with no question and no guard. Its host sees it by the start's record (`asks_nothing`) and the folder's `.git`, writes `agent.signal` `unguarded` once a life, and tells who leads it once (`INFO`, reference `unguarded:<agent>`). Named with its host while that life lasts. It is not refused: the profile says so. A hub from before this reads the signal as unnamed, which ends a stop |
| `asking` | an agent that keeps asking for permissions (#2894): 3 prompts of one life within 15 min, or one that has stood 15 min, over the refusals and rings in between. A prompt is claude's `permission` signal, or, for a program that signals none, a new `blocked` after its first turn. A question to a person (`AskUserQuestion`, `ExitPlanMode`) and the coordinator are not counted. Its host tells its lead once a life (`INFO`, reference `asks:<agent>`), with the level its profile starts it at; `ps` shows `permission x3`. Nothing is changed or restarted |
| `update` | a host's latest self-update that it answered `ok:false` (for 170 minutes, and for as long as the host's `host.health` still names the commit the failure reports: nothing asks it again until `origin/main` moves; the hub keeps, past its usual day, the update a host answered last if that answer failed on its current commit; a host that has not sent `host.health` for a day is gone, not failing), or that a live host (`host.health` in the last 3 min) has not answered 125 min after it was asked (the wait for another update's lock, 35 min, a seat in the heavy queue, 20, the lock again, 35, plus a build, 30, plus git). A request already older than 15 min when the host process started was ignored by it, not left unanswered. A later success clears it. Subject `host:<host>`, with who asked and the error |
| `scan` | a live host, its multiplexer neither down nor away, whose `scanned_at` is 30 min old or more (six scan periods), or that started that long ago, lists its `programs` and has sent none: a remote handoff onto it cannot tell. Subject the host. `doctor` run on that host also names what holds the time, once it has for 30 min: each worktree whose git does not answer and that has no record (subject `<host>:<tree>`, with its repository, since when, and what ends it: a look for work still needed, a repair, else `git worktree remove`/`prune`), and each repository that cannot list its worktrees (subject `<host>:<repo>`). The host's scan keeps them in `scan-held.json` in its data dir, written when they change and removed when nothing holds; a line whose folder is gone, or since which a scan has passed, is not said, and an unreadable file says nothing |
| `build` | each host that sent `host.health` in the last 10 min whose `behind_since` is 15 min old or more (it left a commit binary-affecting `origin/main` commits have passed; its self-update did not take), with how long, the other hosts' commits when they differ, and why its newest answered update failed, when it did. A host that reports no commit is one too when the others report one. That hosts differ is no finding by itself: a macOS host follows only published commits, and reports `behind_since` only once there is a newer published one to take, or after 2 hours with none. A host whose `behind_since` is 10 min old or more while a `merge.requested` for it is unanswered says `update waits for a merge since <time>` instead; so does `doctor` run on that host while a gate runs in one of its connected checkouts. A gate run by `agent-fleet merge` writes no event, so `doctor` elsewhere and the board do not see it |

**Worktrees nobody owns** (#1830). Once a minute the host takes its `ownerless` trees at least
15 minutes old, but not the two warm trees of `scripts/merge-gate.sh` beside a checkout
(`merge-gate.result`, `merge-gate.replay`; #1970). It tells the likely maker, while up, to run `agent-fleet worktree claim` (a tell
of type `OWNERLESS`, `ref` the path), and after 30 minutes the maker's lead, or the root
coordinator, to look inside and remove what nothing needs. A tree neither answered for, or with
no likely maker, goes on the host's one card: an `ask.raised` with cause `ownerless@<host>`
(`not_urgent`) listing up to 12 trees, one line each with size, age, likely maker, contents and the
first files the default branch lacks, answered
`keep <n>` or `give up <n>` (several as `keep 1, 3; give up 2`, or `all`; a part with a word it
cannot read, or a tree answered both ways, says nothing and is carded again). The answer reaches the
root coordinator, which carries out a give up; the host removes nothing. A kept tree is not
asked about again while it is on disk, a given up one still standing a day later is listed again, and after an answer
the rest are carded at once. A tree that joins replaces the open card with one listing both, at
most once an hour. The host remembers where each tree stands in `ownerless.json` in its data
directory. The likely maker is the agent whose own name the directory has, else the one
whose name claims it, under its name now. The lead asked is the maker's own, else an up domain
lead of the repository, else whoever the maker's tells escalate to. A tree carded because nobody
was there to ask is asked about once somebody is. A tree in use goes on no card: one with something other than a shell
running in it, or whose `worktree.state` changed in the last hour. A tree from before the fleet, or
of unknown age (#2968), is asked of no agent and is on no such card. An answer to a card that still
lists one counts: given up there, an agent may remove it for a day, and `doctor` names one that still
stands.
Nobody is asked about a tree of a repository nobody connected (#3060), on this card or the next.
A tree a person locked
(`git worktree lock` with no reason or in free words), or one locked by a program that still runs
or by a fleet for an agent that is up in any instance on this machine (one that cannot be read
counts), is asked about by nobody while the lock is on (#2965), and one from before the fleet is on no card of its own then either. Every
other lock leaves it on the card, and all but
the fleet's own are named there: one of a program that is gone (its pid too, or that is now a process
started after the lock), git's `initializing` of an add that broke off, and one that cannot be
read or does not tell who made it. A tree locked while the card is open leaves with the next card
that is due anyway; a card with only such trees is withdrawn. Any lock but the fleet's own refuses a
give-up, the operator's too. A give-up is carried out with `agent-fleet retire --worktree <path> --give-up` (from another
machine with `--host <host>`, which writes `giveup.requested` and waits for the answer),
on the tree's host: `ownerless.json` stands in for the proof that the fleet made the tree. It
takes the operator's answer, the one asked about the tree, or the root coordinator; the tree must
still have no owner, have nothing to lose, and run nothing but idle shells untouched for a day, or never typed into since they started.
A tree whose commit the repository it reviewed holds and that has nothing else to lose is asked
about by nobody (#2882): no tell, no card, and an open card is replaced by one without it or
withdrawn; the idle cleanup takes it. A tree that holds only what the remote's default branch has (#3100; the proof is below) is asked
about as any other, the maker and then the lead, but goes on no card and leaves an open one: it
stays at the lead until a file differs, and then the card is due at once. Not one with a lock that
refuses a give-up: the cleanup would never take it. That look holds for an hour, and for as long as
the default branch does not move. A pass waits 10 s for all its trees together to find that
out; a tree whose look has not ended is asked about no further until a later pass hears it, and
no second look starts beside it.
Nothing to lose (#2348) is: every commit on a remote or in the repository it reviewed, no `keep`, rebase or bisect, and a status
that is empty, or names only tracked files deleted from the work tree and untracked directories
that the `.gitignore` files of `HEAD` ignore (the build output; a name such as `build` or
`target` proves nothing). A tree that is not clean needs more: its last commit at least an hour old, no
stash made on that commit, and no process in it besides the shells left running. Its deleted files
are then put back from the index and those directories removed, by the retire itself, past its
refusals and under its locks, unless the tree is locked or a repository inside holds unpushed
work. Each write is logged before it is made and named in the answer, and the retire goes on as
over a clean tree. The answer and the host's log
name the tree and its last commit.
For a tree nobody gave up, on the look above and in the idle cleanup, more is asked (#3100): each
changed, new or staged file is, in its bytes and its executable bit, one that the remote's default
branch has in its newest commit or in one of its own (first parents, 200 at most) that `HEAD` lacks,
read anew each time; a deleted one is not in the newest; a link, a submodule or an untracked folder
that differs keeps the tree; and what the tree ignores the `.gitignore` files of `HEAD` ignore too.
The cleanup asks it where it would stop at a changed file, and puts the files back as its last step,
once nothing else refuses. What it puts back stands before that in `agent-fleet-put-back.json` in the
tree's own git dir (`tip`, `files` with the commit that holds each, `deleted`); without that file
nothing is written. When the removal refuses after it, the log and `doctor` say so from there.
No cleanup takes a tree a person answered `keep` for (#3301): not the idle one, not those of
temporary trees, temporary folders and scratchpads, and not `dev clean`. It goes by a later word of a
person about that very tree: a give-up, or `x` in the TUI. What counts is the `ownerless.json` of every
instance on this machine and an answer no pass wrote there yet. One that is missing keeps
nothing, one that cannot be read keeps every such tree, and of the temporary folders and scratchpads
those that hold a worktree; the others go as ever. The sweep's report and `doctor` name that file;
`doctor` also names a missing one a card was raised from. The answer on the card counts from the moment it is given. The caller is the agent of the pane the command runs in; `--as` is not read.
It closes the panes of those in panes. One outside every pane (a tab of another terminal app) is
left running and named in the output; a repository's own `retire` script may still refuse for it.

**The one card about the worktrees from before the fleet** (#2968): an `ask.raised` with cause
`ownerless@<host>/before-fleet`, once for a host's data directory, at least 3 days after `since` in
`fleet-since.json`; never where that says anything else. An hourly look takes every such tree that all
proofs of the idle-tree rule let go but its age, less those answered on the card above. `context` has a
line `- <name>: <path>` for each, as many as half an event holds; `options` are
`Keep — you are not asked about them again` (`about it` for one) and `Delete — these <n> only`. The host keeps it in `old-trees.json`
in its data directory (states and table: `Card` in `src/old_trees.rs`), written before the card is sent,
with each tree's path, where that led, its time of making, tip, and the project's own cleanup script
(`retire::caller_script`, with a hash of the file it names) when it has one: that one removes the tree,
may remove more, such as the branch, and the first line of `context` says so by the project's name; what was not sent goes again under the same event id.
Only the Delete option word for word, as that card had it, answered by a person and no longer held,
removes; the hub cannot tell a press from the same line typed. For any other words the coordinator's
`ANSWER` tell says that nothing was deleted (after an earlier answer: that this one deletes nothing, and
what an earlier Delete removed is gone), names the paths and the two ways left (the hub writes it
with the answer), and the board shows the card for as long as the hub has it, to change the answer. The state keeps
this card for 30 days after its answer is read, not one: its host may be off for days. The host does it
itself, tree by tree: it reads the answer again before each and right before the removal, and proves the
tree again. While it does not follow the hub it has no answer: nothing goes and the state stays. One with
another tip or time of making, used or changed later than the card's id was made
(also a file git ignores, by its own time; an ignored folder counts as one entry), whose project's cleanup script is another one, or whose path is a link by then, stays. So does one with any lock but the fleet's own
of an agent that is up in no instance here (`lockowner::owner_of`); for a program that is gone the reason
names `git worktree unlock`. Such a lock also keeps a tree off the card. The host alone removes
on this card: an agent's `retire` is refused as without it. A changed answer counts until every tree was looked at; a
withdrawn card, or an answer the state no longer holds, ends it. When something stayed, or a removal ended that way, the root
coordinator gets an `OWNERLESS` tell, `ref` the card. A file that cannot be read is no yes and raises no
card. An older host does not read the file: it puts these trees on its own card again and removes none.

**Since when a project is connected** (#2968) is in `repos-since.json` beside `fleet-since.json`, one for all
instances (states and table: `When` in `src/connected_since.rs`): each project's git folder, name,
checkouts, since when, and whether it was asked about. A worktree made in a project before that time is
treated as one from before the fleet. A project is away once no instance's `[repos]` or noted flags have it;
a checkout that does not resolve is still there. One that is connected and does not stand in the list
counts as connected this moment, and one a host cannot note (the file cannot be written, or the clock is
behind the time in `fleet-since.json`) is not its to act on yet; without the file, and
for a project nobody connected, all goes by `fleet-since.json`. A program that started in the folder of a
project before it was connected is not stopped; in a tree with a birth record it goes by
`fleet-since.json` alone, and where its folder is deleted and git has no record of it, the latest
connection counts. An older host does not know the file.

A project connected later has a card of its own, by the same rules, for the trees made in it before that:
cause `ownerless@<host>/<project>/before-fleet`, at the earliest 3 days after it was connected, also where
`fleet-since.json` says `existing`. No tree is on two cards, and no project has a second one: that it was
asked about is written before the card is, and never taken back. The card is in
`old-trees/<hash of the git folder>.json` beside `repos-since.json`, with the data directory of the
instance that raised it, which alone follows it, and with the project's name at that time, which the
cause keeps. On a "Delete" for a project taken away since, every tree stays and the card is done:
connecting it again removes nothing. An older host does not know the file: it does nothing on
a "Delete" there, and removes an old tree of the project by the rules for new ones.

A person's yes to one scratch folder of a gone agent is carried out the same way (#2797):
`retire --worktree <folder> --give-up --host <host> --card <id>`, always through the hub. The
host checks all of it, and again right before the delete:
- asked by the root coordinator, and no other;
- the card was answered by a person's press with one of its options, whose first word is `yes`
  or `да` and which holds nothing that takes it back (`not`, `keep`, `only`, `except`, `but`,
  `first`, `later`, `after` and their Russian words); it was carried out by no give-up before;
- the folder's full path, or one that resolves to it, stands as a whole word in the question or the context (a `--run`
  command is a line of it), no other scratch or kept folder or recorded tree does, and the
  question, the option or the command with the path says to delete or remove (`удалить`,
  `убрать` and their forms);
- the folder is, or is in, the scratch or the held scratch of an agent that is not up, due
  back, lost or being spawned, under this name or one it took since; or it is below the
  scratchpad of a Claude session that no config folder shows live, root and pad this user's own
  and not kept by name;
- it is a folder itself, not a link; a link inside is removed, never followed; no linked git
  worktree ties it to anything outside it; nothing in it was written after the card was raised
  (the index files and the folder times inside a git dir aside), and what cannot be read refuses;
- no process has it open or stands in it, and none that may does so unread.

Changed, untracked and ignored files and commits on no remote of each repository in it,
submodules included, and the files in no repository, are listed by name in the host's log, with
the card's question and answer, before the folder goes; the answer takes the first 16 KB.

`hung` and `stalled` are also pushed, not only read: the host writes one `msg.sent` per episode
— `HUNG` or `STALLED`, `ref` the agent's full id, `re` its `agent.up` session, the finding's own
detail for text — to the agent's declared lead, else to an up `root-coordinator` (from
`state.roles`), else nobody; it never messages an agent about itself. A hand-started agent has no
role and no lead, so its notices go to the root coordinator. The reducer folds each up agent's
notification ladder in `state.stalls` (`classified` from `agent.stuck`, `pushed` when `HUNG` or
`STALLED` folds, `escalated` when `ESCALATED` folds, with `delivered` set from the recipient host's
first `msg.delivered` matching the standing `msg.sent` id) keyed by full agent id and guarded by
session: a restart does not re-report (a re-up of the same pane and program keeps the ladder under
the new session), an unwritten push retries on the next pass, same-short-name agents on different
hosts never suppress each other, and a late push, escalation, classification, or delivery from an
older session or episode is refused. Working (except a deaf non-queuing pane's ring blip while its
unread tell stands), another state change (none between `idle` and `done`, #2858), or `agent.stuck` clear resets the ladder to `none` with
a floor timestamp (so a late `agent.stuck` from before the reset cannot resurrect it); a new
incarnation or `agent.down` drops the row. Each finding's detail says who was told, or that nobody
was.

A deaf agent is `STALLED` too, whatever its state's age: not `working`, with a tell (not a status
report, an informational tell, a `DEADLETTER`/`UNREAD` or its own) rung at least twice and still
unread 15 min (`--stall-min`) after its send. Its episode starts at that send, so the `working`
blip a ring draws from a `done` pane (codex) neither restarts the stall nor reads as a parked
agent; a pane that queues input (claude) is rung mid-turn, so its episode starts no earlier than
its current state. The text names the tell (`ASK 4045 from lead unread for 20m`).

## Stuck causes

Every 5 seconds the host looks at each of its `idle` or `blocked` agents — and at a
`working` one `doctor` calls `hung` — and names ONE cause. The cause is authoritative only
when it comes from a structured signal: the agent's own `agent.signal` (the latest one
stored for the agent — `prompt`, `turn_end` and turning `working` clear it, so what remains
belongs to this episode, and one older than the last working stretch is a replay), or herdr's
`blocked` and the fleet's own holds. For Devin, which
emits no hooks, an exhausted `agent.quota` for `<host>:devin` plus the agent sitting idle
*is* the structured quota signal — but only when the agent's current stop began after the
account ran out and its task is still open: an agent already idle or finished is just idle.
For agy the host watches the per-agent `--log-file` it launches with; an `Individual quota
reached` line becomes the same structured `quota` signal a hook would write. The screen is still read, but only as a hint: it may
ride along in the message to the lead ("screen hints …"), and it never decides a cause or
drives an action. The result lands in `agent.stuck` (`cause`, `detail`, `until`), written
when the cause appears or changes, and once with no `cause` when the agent works again.
State `stuck` is keyed by agent; `ps`, the TUI and the board show the cause next to the
state, `doctor` puts it in the `hung`/`stalled` detail, and the push names it too — for
`permission`, `waiting` and `unknown` it also carries the screen's last lines.

| Cause | Signal |
|---|---|
| `quota` | `agent.signal` `quota` (for agy, host-read from its log), or for Devin an exhausted `agent.quota` for `<host>:devin`. Also codex's "Approaching rate limits" model-switch picker on a codex agent, idle, blocked or `done`, worked or not, in place of `waiting`, `unknown`, `permission` or a signalled `quota`: `detail` is `codex asks to switch models before its rate limit`. `until` is the spent window's `resets_at` (from `agent.quota`) or the reset the signal names when known. |
| `rate_limit` | `agent.signal` `rate_limit`. `until` is the wait named in `detail` (5 min when unparseable). |
| `question` | `agent.signal` `question` — the program is asking the principal; `detail` is its text. |
| `context_full` | `agent.signal` `context_full` (the statusline wrapper at ≥ 90% context) or `compacting` (not Devin's). |
| `error` | `agent.signal` `error`. |
| `account` | `agent.signal` `account` — billing, hold or auth; no retry cures it. |
| `permission` | `agent.signal` `permission`, or herdr reports `blocked`: a permission or trust prompt waits. Also a known blocking startup screen (codex's hook review, Claude's folder trust) on an agent of that program that never worked, in place of `waiting`, `unknown` or a plain `permission`: the one screen read that decides a cause; `detail` names who must act. A never-worked codex agent herdr reports `done` (its fresh screen) is read for it too. |
| `resource` | its worktree holds or queues for a resource: "waiting for sim behind the e2e run, ~21m". A legitimate wait, never `hung` or `stalled`. |
| `held` | its open task is deliberately held: an open `blocker.raised` (with `what`/`owner`/`unblocks_when`) or an unfinished `task.dep`; or the agent's own `agent-fleet wait <reason> [--until <text>]` (#254): a `blocker.raised` with no task and no owner, raised by the agent itself, replaced by its next `wait`, ended by `wait --clear`, and lapsed once the agent is seen working more than 2 min after it.. The `HELD` ring names when the hold was set (`since 27 Dec 07:46Z`; a dependency records no time). `wait --clear` ends only the own wait and prints what still holds, else `nothing holds you now` |
| `waiting` | idle after it worked, no signal (finished, or asked something). |
| `unknown` | none of the above — including a spawned agent that never reached `working`. |

Each cause earns at most one action per episode, logged as events (`msg.sent`,
`spawn.requested`), and never on an agent that is `working` unless `hung`, nor on one whose
task is finished. Actions that touch an agent — a `continue` doorbell, a handoff — only
run under `host --stuck-act`; without it the host still classifies and records `agent.stuck`,
and every would-be action becomes one tell to the lead naming what it would have done. And
nothing acts or tells before the state has lasted `--stall-min` — except an agy `quota` signal,
whose log line is the program's final answer for the turn and is acted on on the next 5-second
pass:

- `quota` with `until` KNOWN and more than 30 min away: hand the work to the profile's
  `on_quota` (a fleet.toml key), but only when that profile's quota account still has quota on
  this host. `until` within 30 min or unknown: tell the lead it is out of quota until `until` —
  an unknown reset is not a reason to move the work. A target whose kind is the agent's own
  is never a quota handoff —
  a `haiku` profile's kind is `claude`, it shares the Claude account's limits, so a Claude
  agent out of quota is never handed to it on the same host. codex's model-switch picker is
  acted on at once, without the grace, and handed off whatever reset is known, since it holds
  the agent past any reset; without a fallback the lead is told once. The host never answers the picker.
- Worn out by its context (#457): an `implementer` whose context was compacted automatically 3
  times this incarnation (`State.compactions`, cleared when its life ends; counted from
  `agent.signal` `compacting`, and for Devin CLI only from `compacted`: its `PreCompact` fires for
  every background attempt, rate-limited retries included, so the reducer ignores Devin's
  `compacting`) goes to a fresh session of its own profile once its turn is over
  (`idle` or `done`, no work in flight cut), never while a `rate_limit` signal or stuck cause
  stands and has not reset (the agent's own, or its account's), unless its tasks are all finished, a PR it sent a
  `READY` for has its `merge.done`, or a retire is under way. It is the same worktree and branch, the new agent takes the next free `<name>-N`
  (`cl-7-2`, then `cl-7-3`; an issue-less `cl-a-2` gives `cl-a-2-2`, cut to herdr's 32), and
  `replaces` closes the old pane: one implementer, one PR, one context. Without `--stuck-act`, for
  an adopted agent (#1382), or when the host's own handoff fails, its lead gets one `HANDOFF?` tell
  (`ref` the agent's id) after each later compaction instead. A handoff to an agent's own profile
  takes the next free `<name>-N` from the CLI as well.
- `rate_limit`: one `RATE_LIMIT` tell to the lead naming `until` while it is ahead; `continue`
  once after `until`. A `blocked` agent with a `rate_limit` cause is rate limited, not at a
  permission prompt; for Devin both act at once, without the `--stall-min` grace.
- `question`: tell the lead, and list it on the board under "Waiting for the principal" —
  the principal's only channel is the board; nothing pushes.
- `resource`: no action — the wait is legitimate — until it beats 2× the holder's stated
  ETA (a "~21m" in its scope) or 60 min; then one tell to the lead.
- `held`: nothing at all — no push, no escalation; `doctor` shows `held`, not `stalled`.
- `permission`, `waiting`, `unknown`: the `HUNG`/`STALLED` push tells the lead, with the
  cause and the screen's last lines.
- `permission` from a known blocking startup screen: one `PERMISSION` tell to the lead on the
  first pass, without the `--stall-min` grace; the host never types into that screen.
- `context_full`, `error`, `unsent` (screen hint only) and the never-started
  agent: one tell to the lead. No keystrokes, no handoffs — those two were the dangerous
  guesses: an Escape could wipe a long pasted brief, and an automatic handoff on anything
  but quota spawned agents the fleet could not pay for.
- An agent stopped on its account (its `account` signal stands and it has not worked since)
  waits on a human login, not on work (#460). The host sends no tell per agent: one `ACCOUNT`
  notice per host and outage (`ref` `account:<host>:<program>`) goes to the root coordinator and
  names every agent of that login it stopped. An outage is the login's (same program, same host)
  since its last `turn_end`; an agent it stops after the notice is named in one more notice.
  Beyond that notice it gets no
  `STALLED`/`HUNG` push or escalation, no `IDLE` ring about closing it, and a tell it leaves unread does
  not go back `UNREAD`. Its cause stays `account` even when herdr shows it `blocked` or its
  worktree holds a resource, and with every task it owns closed. Claude's `idle` signal a
  minute after the failed turn does not replace the `account` one.
- Such an agent is resumed once the login works again (#460): when an agent of the same program
  on the same host (one login) ends a turn (`agent.signal` `turn_end`, folded per
  `<host>:<program>` in `turns`) after the stop, the host sends it one `CONTINUE` `account`, or
  without `--stuck-act` one `RESUME` tell (`ref` the agent's id) to its lead. So the human's
  `/login` and one message in any pane resume the rest. A turn from before the stop never
  counts, a later outage needs a later turn, and only this host process's agents in the fleet
  tree are resumed. One resume per agent until it ends a turn of its own: a login broken for
  that agent alone fails each resume anew, and is not resumed in a loop.
- While an agent is stopped on its account, its unread tells are not typed again; they ring
  once it works.

When a stalled agent's tell got no reaction — the lead stayed idle/done for `--stall-min`
after the standing `HUNG`/`STALLED` push or `ESCALATED` notice was delivered (`msg.delivered`
matched by that notice's event id) — the host sends ONE `ESCALATED` `msg.sent` (`ref` the agent's
full id, `re` its `agent.up` session) to the lead's own lead, and so on up the `agent.role` chain
to an up root-coordinator, never past it and never twice to the same lead in one episode. Each hop
waits its own `--stall-min`, driven by the folded `state.stalls` ladder.

A `BLOCKED` an agent sends is tracked (`State.waiting`; a `QUESTION` in it is only what a state folded by a build before #2967 holds, and ends by the same rule; a new build folds the log anew and has it in `owed`) until its lead sends that agent
any tell written after it, or the agent works again. Past `--waiting-min` (default 10) with the agent not working, the
host re-rings the lead once with `STILL-WAITING <agent>: <original text>` (`re` = the ask), and
`doctor` lists the agent as `unanswered` once that ring is out, until the lead answers. A `msg.read` ack is not an answer.

### Questions between agents

An `ASK` or `QUESTION` from one agent to another owes an answer, and "read" is none (#2967). The
state keeps one record a question in `owed`, by the id of its `msg.sent`: `from`, `to`, `kind`,
`ref`, `since`, `by?` (`answer_by`), `group?`, `ask?` (the `ask.raised` it carries), `about?`, and
two values with one table each (`src/state/chase.rs`). It carries an ask, named by its ref or else in
its text, only while that ask is open, was raised by this sender and is the recipient's to answer
(its addressee, whoever it waits on now, or the coordinator while the addressee is not up). A question that only names another ask is one of its
own: `about` is the ask that is its ref, if that was open then.

| Value | Moves |
|---|---|
| `phase`: how far the tell got | `sent` → `delivered` → `read` with the mail's own state (one in the coordinator's digest: with that digest's), `failed` when it is dead-lettered or dropped, `answered` from any of them |
| `chase`: how far the reminding got | `quiet` → `rung-ower` on a `STILL-WAITING` whose `re` or `closes` names the question, by the hub, or by a host with `re` = the question or its ask; `quiet` or `rung-ower` → `told-sender` on the hub's `UNANSWERED` |

A tell back from the one who owes to the sender, written after the question, answers the question
its `re` or `ref` names (the question's id or its ask's), else every one on its `ref`, whatever its
kind but `ACK`. On another ref it answers the only question open between the two, unless it is an
`INFO`, an `FYI` or a question itself; with several open it answers none, and `tell` prints the
open ones and how to answer each. A tell to somebody else answers nothing; when its ref is that of
an owed question, `tell` says who still waits. Names go through renames and handoffs on both sides.
A question ends with the ask it carries, and with the one it is `about`. Whoever was handed a
question as a dead letter answers it on its ref or by its id, never as the only one open.

The hub looks once a minute and writes both reminders, so they also come while a machine is away:

- `STILL-WAITING` to the one who owes, with the words of each question that is due and the command
  that answers it: 10 min after the question was read, counted again from the end of a turn, 30
  min at most; or at `by`. A successor's time begins when it comes up. Not for a question with an
  ask, which its host reminds of (**Reminders of a question**).
- `UNANSWERED` to the sender one such term after that ring, with what the log knows: working since,
  idle, at a prompt, out of quota, stopped on its account, ended, not read, never delivered. It
  names the agent the question waits on now, and also the one asked where that is another. It
  comes without a ring where ringing makes no sense: the one who owes is stopped, limited, at a
  prompt, outside the fleet tree or gone for 10 min.
- An unread question is first the recipient's host's, which tells the sender `UNREAD`; its own
  retransmits ring it. With an `UNREAD` in the log the hub writes nothing until it is read, and then
  its 10 min begin; one that is never read and becomes a dead letter still gets its one `UNANSWERED`. With none the hub writes `UNANSWERED` 5 min after the host should have: 15 min
  after the delivery to an agent at rest, 65 min to one that works, 30 min after the send of one
  never delivered. So a sender hears late when the reader's host dies in the middle of a turn.
- A question whose host never reminded of its ask is told of after 40 min.
- A broadcast gets one `UNANSWERED` for all its letters, once nothing more is due first for any.

Each question has at most one ring by the hub and one `UNANSWERED`, ever: the fold reads them back
from the log. So a successor is not rung again when the one before it was; the sender is told all
the same. A sender that is not up, or outside the fleet tree, is told nothing and nobody is rung
for it. Nothing is written once 6 h passed since the last thing that happened to the question itself (its
send, delivery, read, ring, or `by`), whoever came up since, nor for one whose words the state no
longer has. An answered record is kept 24 h, an
open one 7 days, 1000 at most. `doctor` lists a `QUESTION` as `unanswered` once a reminder is out,
for 6 h, while its sender does not work.

A task may wait on others (`task add --after`, `dep add`). When every one of them has ended, the
owner's host tells the owner `UNBLOCKED <task>: what it waited for has ended: <task> completed`
(or `failed`, `canceled`; `completed` is `task done`, which says nothing of a merge). Only an owner
that is up and in the fleet tree is told, one that is down when it comes up again. The event id is
built from the waiting assignment and the events that ended the others, so the log takes each news
once, also from a restarted host. Its lead gets no `IDLE` ring for it until `stale_min` after the
last of them ended. A free-text blocker (`block`) is not covered.

A task nobody holds whose link is a pull request (#3185) is told of too, blockers included: once
nothing holds it any more, one `UNBLOCKED` goes to its lead, or if that one is not up to the lead
that planned it, or to the coordinator. The host of that receiver lists the open pull requests right
before it, and tells nothing of one that ended; without an answer it asks again after 10 minutes.
It asks for one repository a pass. A task before it that failed or was canceled is named as not done.
The event id is built from the task and the newest end, so a blocker set and resolved again is told
again. An end older than 24 hours is not told: after an update that folds the log anew each old task
would bring its own.

## Idle agents

What keeps an agent from being retired is one list (`recommend::keeps`, #1221): it works; an
open task or an open PR it implements (or, with no `READY` sent, an open or draft PR of its repository at its tree's head, as `pr.state` last saw it; not for a reviewer, #1444); a background job its screen shows; unpushed or
uncommitted work in its tree; a lead's tell it has not answered; a message it has not read; an open ask, a kept process or a
held resource of its; or it is a lead; or an unfinished task its own exit released that nobody
has claimed since it came back (#2215: released before the life it is in now began; one released
during this life does not count). That last one ends when the task is claimed, finished or
cancelled, every rule's retire looks for it again before it runs, and a `retire` by name takes
the agent all the same. `doctor`'s `stale` recommendation reads the whole list, and
so does a `seat` finding before it proposes a retire. For an agent of its own machine that has
rested 15 minutes, `agent-fleet doctor` first asks of commits on no remote what the retire asks
(#3010): a HEAD that a merged pull request or the repository it reviewed holds is not unpushed, also
after a squash. All of it takes at most 20 seconds of `doctor`'s time, a repository that gave no
answer is not asked again in that run, and what had no time is named under `skipped`; no answer leaves the count, and so does the board's `doctor`, which has no tree to ask about. The `task.ended` rule leaves the tree's
counts to the retire, which reads the tree live. The `review.recorded` rule leaves out those and
open tasks (the review task closes after the post), and takes any unanswered tell. It asks once
per idle stretch, and a `retire` by hand that was refused does not stop it; a person's `--decide`
does. For a reviewer in its author's tree whose pull request is merged or closed it also asks when
every task of the reviewer has ended without a recorded review, and it asks again an hour after its
own last ask while nothing above keeps the agent (#2437). A rule's refused retire rings nobody for
it: `ps` lists it under `NOT CLEANED UP` with the reason while it rests since that refusal. A handoff of a
worn-out implementer or of a lead past its context size waits for a running background job.
A background job or a kept process may never end. Once every task of the agent has ended and it
has idled 8 h, neither holds the `task.ended` retire; a handoff waits for a job no longer than
8 h of idling (#1221).

A project's fleet.toml `[idle]` sets `stale_min` (default 20) and `auto_retire` (default
`true`, #1390): the `task.ended` retire (#903). `false` turns it off, and an implementer is then
retired only on a person's or its lead's say. A spawn repo whose fleet.toml does not load counts
as `false`. An agent not `working` for `stale_min` gets its lead one
`msg.sent` from the host: `IDLE <agent> <for>: <last report or task> — task done; kept by: <what>, <what>; the cleanup takes it once both have ended`, or
`HELD <agent>: <reason>` when its open task is held. The end of an `IDLE` names what keeps the agent
(#3004), by the list the cleanup judges by, at most three and then `and N more`: the open task
(`still owed: <task>`), its open pull request, an unread message, a tell it has not answered with
the time that stops counting, a job; or the reason the cleanup's own ask was refused with; or, with
nothing on record, that its screen has to stand still. Where the cleanup leaves it by itself because
a lead gave it more by a tell, or took its task, it says that its lead can `retire` it with no card,
or what that still lacks. Where the cleanup is off or never takes it: the command that asks the
person's yes. An `IDLE` is rung once per idle stretch: it
comes again only after the agent works or changes state (`idle` and `done` are one, #2858). While the agent is parked on a rate
limit or an exhausted quota that has not reset, it gets no `IDLE`, its task no `SLOW` and it no
`STALLED`; the ladder resumes once the reset passes. Parked means its own stop episode names the
limit (a reset it does not name is 5 min for a rate limit, 30 min for a quota after the stop; none
holds past 24 h), or, while it is not working, its account on its host is out (devin's shared
rate limit, or any program's quota exhausted since before the agent went idle). A `HELD` of unchanged text is never repeated while the agent stays held (#456) — a wait that does not
change is not news — while new text rings once the base gap passes; the agent working or changing
state, or an `IDLE` ring, starts over.
`ref` is the agent's full id and the host's ring is what the reducer
remembers (one ring per agent: quiet, idle, or held with its repeat count; on the wire still
`idle_rung`, `lead_idled`, `held_streak`), so a restart
rings once. The ring, and the rule's `retire.requested`, name in `re` the idle stretch they were
decided in (when the agent was last seen `working`). For an agent that is not up, works, or has
worked since, the reducer drops the rule ask and keeps no memory of the ring, but the ring itself
is still queued to the lead; it also drops a second rule ask while one is open. So the host,
which decides on a snapshot and writes after reading the screen, checks its replica again just
before it writes: an agent it has seen go down since (a handoff closing its pane) gets no ring
and no retire ask (#723). That narrows the window, it does not close it: the write is an await
after the check, and a down written by another process reaches the replica only at its next
sync. A ring is skipped while an earlier one of the
same kind and `ref` to the same lead is still queued or unread (a `HELD` with new text still
goes), so a lead that cannot read gets one copy, not one per gap. "Its lead" is the agent's
`role` lead. When that lead is down, gone or retired, its replacement is used when a handoff
replaced it (#458), else the lead's own lead, and so on up the chain; then the newest up root
coordinator. Notices from the watch use the same lookup. A lead
is down or gone when it is not up and its latest incarnation ended: its `agent.down`, a failed
spawn, or a spawn nobody answered or that never booted for an hour. A lead with a spawn
requested or booting, or one the log knows nothing of, is still addressed. An agent that reported
`MERGED` after it last worked (or every task it owns ended) has a task that ended: unless
`auto_retire = false` the host asks the ordinary `retire.requested` itself (`rule: idle.task_ended`,
#903), once per idle stretch (`idle` and `done` are one rest, #2838), only while nothing keeps it (below; a queued or unread message to
it keeps it) and only after its pane sat quiet for 5 min (#1390): the host reads the screen each
pass, the input box must be readable (claude, codex, devin, agy) and empty, and any change on the
screen through the box's lower rule starts the 5 min over, as does a restart of the host. So a
pane a person types in, or whose box holds an unsent prompt, is not taken (codex's box has no
lower rule: its whole screen counts). Text in the box holds a reviewer's retire too. Past
`stale_min`, the lead of an agent these hold (text in the box, an unreadable box, a screen still
changing) is rung `IDLE` as before. A host asks at most one rule retire a pass, and none while one it asked is still open.
Before an `idle.task_ended` ask, the host also lists the repository's open PRs (`gh pr list`, one
candidate a pass, the longest-unasked first, and one a lookup kept not again for 10 min, #1444): a PR, draft included, on the tree's branch or on any branch
its HEAD reflog names keeps the agent, and so does a list, branch or reflog that cannot be read
(15 s limit, 1000 PRs at most). A tree with no branch is one that cannot be named, unless it is
detached on a commit the remote's default branch holds (`origin/HEAD`, as last fetched) and its
reflog names a branch: then the reflog's branches alone are judged (#2768). A reviewer's own
detached tree (a host's reviewer, or a `reviewer` spawn with no issue by a lead or the root) is
also judged when it proves it holds nothing: HEAD detached, no uncommitted or untracked file, the
HEAD commit on a remote ref, listed by the remote (`git ls-remote`, a PR's ref included; no answer
in 20 s proves nothing), in the repository it reviewed (below), or in a merged PR, and
no commit of the HEAD reflog outside those. The PR it reviewed then does not keep it; another open
PR on its branches does (#2830). An implementer's own detached tree (not run in place, not
borrowed) that is not in the default branch, as after a squash merge, is proved the same way at its
HEAD, and its reflog as `git worktree remove` is judged: commits under a branch, a tag, a merged
PR's head or a noted bundle are held, any other keeps it and is named. Its reflog's branches are
all judged against the open PRs, and with none of its own there it stays (#2838). A retire by name
writes such a commit to a bundle first. A finished reviewer with a tree of its own whose retire was
refused is asked again an hour later. The lead of an agent kept this way is rung `IDLE` as before.
The same lookup runs again right before the retire closes a pane. A person's `retire` and the
`review.recorded` rule do not ask it. The idle pass asks it beside its loop and takes a late answer
on a later pass.
**The repository it reviewed** (#2882): a commit on no remote of its tree is also saved when the
repository of a reviewed pull request holds it. The records say which pull requests to ask about
(a host's spawn of a reviewer, a recorded review or a named reviewer, by the tree's agent or at
that sha); the proof is that repository's own remote, asked at that moment (`git ls-remote`): the
commit is, or is an ancestor of, the head it lists now for such a pull request or for a branch. A
head not here is fetched without writing a ref, and no ref of this clone counts. A pull request
rewritten since lists the old commit no more: the tree stays. So it does when the remote does not
answer, which the reason says, and when `origin` is a folder of the machine. `retire`, the sweep of
dead and idle trees and the give-up ask this one proof; uncommitted or hidden changes, commits on
top, a stash, the reflog and a lock are judged as before.
**The hook of the clone it stands in** (#2882) is not run on such a tree: when its HEAD is on no ref
of its `origin` and the repository of a reviewed pull request, another than the clone's own, holds it,
the tree goes as in a repository with no `retire` hook. No answer, a pull request of the clone's own
repository and a clone whose `origin` names none leave the hook to judge. It holds for `retire`, the
sweep of dead and idle trees, `dev clean` of idle ones and a closed pane, whose tree is then left to
the sweep; not for a failed spawn, the TUI's `x`, `dev clean` of a finished branch, nor the card about
trees from before the fleet. In the hook's place the fleet asks this machine's docker
(`src/retire/containers.rs`), before a pane closes and again before the removal: a container not
stopped with a bind mount at or below the tree refuses, naming it and its `docker stop`; a stopped
one, or one whose `com.docker.compose.project.working_dir` is at or below the tree, is named in the
answer. No docker, or one of another machine (a loopback address is this one): nothing to look for. One that fails, or does not answer
in the 30 s that all trees of a pass share, refuses for that pass. Nothing found is stopped or
deleted, and the answer says that a database on a shared server, or a volume, may remain.
Only the rule's own asks count, so a
`retire` asked and refused by hand in the same stretch does not stop it, while any ask still open
does (#913) — the same locked retire, which saves uncommitted work as a patch and, where it cannot
(Unsaved work at a retire, below), stays and rings the lead. A retire
a rule asked also stops, before any pane closes, on a HEAD with commits on no remote that no merged
PR holds, a local branch or not (#2215; a reviewer's HEAD its remote advertises counts as on it);
a push or the merge ends that, and a `retire` by name is judged as before. In a repository that names
no remote nothing can be pushed: there the rule takes only a HEAD that the branch of the main checkout
holds, by ancestry or by content (a squash), and a commit on a local branch alone is refused; a
merge into that branch ends it. A squash made by hand on a remote
with no forge holds no sha the retire knows, so it is refused: push, or `retire` by name. Once it
removed the agent the lead hears `INFO` what it did. An `idle.auto_retire` ask an older binary
already wrote is still served, on the bound it was judged by. A `DONE` alone does not finish it: agents send `DONE` for one step
of a job, so its lead is rung `IDLE`; it goes by hand only with the person's yes (#352). A tell from any agent or person (a broadcast: only from its lead) after that `MERGED` or the tasks ending (new work; the reducer's
`told`) cancels it: the agent is not finished until it reports again (the
lead is still rung `IDLE`, which says so). One kind of tell does not (#3004): a `DONE`, `MERGED` or `INFO` of a lead above it, or of
the coordinator, once the agent read it and while it has no open task. An earlier tell it did not
report on still counts then, and so does a closing word that expired unread (`closing` in the
state). **Work goes in a `GO`, `FIX` or `ASK`**: an `INFO` with work in it holds nobody once it is read. Any
tell left unanswered for 2 h while the pane sat idle and every task ended stops counting, and no
longer holds it (#913). A domain-lead or root-coordinator is never auto-retired (but for one long at a prompt that leads nobody, below), nor is an agent while any agent that reports to it is up (#201, #288; a lead's own old task ending does not finish it). A standing lead is rung `IDLE` once since it came up (`lead_idled`), with no word on closing it. An agent in a pane with no spawn record and no role (started by hand)
is **outside the fleet tree** — the tree is the root coordinator plus every agent whose lead
chain (its role's lead, else its spawn record's) reaches the root: its lead gets one `UNMANAGED`
ring and `doctor` lists it
as `unmanaged` (an agent such a pane spawns joins the tree under the coordinator, not under it).
The fleet never rings an outside-the-tree pane on its own — no broadcast audience names
it, and no IDLE/SLOW/STALLED push, lock or process notice, STILL-WAITING or UNREAD letter,
digest or unread retransmit reaches it; a stuck `continue` or handoff becomes a tell to the
escalation instead, and a `SLOW` notice for its task starts at its lead. Only a `tell` that names
it is delivered, and that once — its unread tells are never re-rung. It is never auto-retired —
`agent-fleet retire --worktree <path>` removes its tree by hand, under the same locks, refusals
and leftover stops a recorded retire runs — a main checkout, a live agent's tree and one a
spawn in flight claims still refuse, so does one from before the fleet unless a person runs it at a
terminal (#2968), and so does any tree the fleet cannot prove it made (no
spawn record names it, the spawn's marker is not in its git admin dir, and no `worktree.state`
record heads it at a sha a fleet PR ended on); a pane the hub has
no agent for must be closed by hand first.
`agent-fleet retire <name>` for an up agent on this host whose spawn record aged out (or no
longer proves the tree it was made: `no worktree to retire`) asks the host as every retire by name
does. The agent's pane closes and its down is written either way (#903): the host falls back to
the worktree its first cwd is in, and retires it under the same locks and refusals (the agent's own
claim on it aside) when the fleet's records prove it — the spawn record, the marker, or a
`worktree.state` record whose head a fleet PR ended on — and no other up agent works in or is
assigned it. A tree it cannot prove, or one another up agent holds, is left and the answer names
it and why; with no recorded tree at all the answer says so. Only live work leaves the pane up
with the tree and, for a request a host runs, sends the lead the BLOCKED. A short name that
names two up agents here wants the full id. A standing lead is never retired this way,
`--replace-lead` or not.
An agent whose claude footer reads `N shell(s) still running` is waiting on its own background job: the host
neither rings it `IDLE`/`HELD` nor retires it while the footer shows, for at most 8 h of idling (a shell that never
ends does not mute it forever); an unreadable screen changes nothing.
`[idle] exempt = ["name"]` lists agents the host never rings or retires, by agent name or by the
basename of the worktree they work in. The name is fleet-wide: every connected project's list applies to every
agent, spawned or hand-started, while `stale_min` and `auto_retire` stay the spawn repo's.

The machine's fleet.toml may set `auto_retire` for one repository (#1422):

```toml
[idle.repos]
"owner/repo" = { auto_retire = true }
"owner/*" = { auto_retire = false }
```

An exact name wins over an owner pattern, and slugs compare without case. `auto_retire` is the
only key. For the spawn repo of an agent, the first of these decides:

1. the machine's `[idle.repos]` entry, over the repository's own `.agent-fleet/fleet.toml` too;
2. the `[idle] auto_retire` of the file the repository is read from: its own fleet.toml when it
   has the key, else the machine's (so a repository's file that says nothing takes a machine's
   `false`);
3. `true`.

An entry never turns on the retire for a repository whose fleet.toml does not load. A bad value,
an unknown key, a key that is neither `owner/repo` nor `owner/*`, the same name twice, or a
machine fleet.toml that cannot be read or parsed turns the `task.ended` retire off for every
repository of that host, and `doctor` names the key (`watch`). Lead rings and the
`review.recorded` retire are unaffected. `[idle.repos]` in a repository's own file is ignored,
though a bad one there keeps that file from loading.

**Unsaved work at a retire** (#2567). A `retire.requested` with no `decide`, and a `retire --worktree`
with none, save what is uncommitted as a patch and remove the tree: `retire.result` `stashed`, as
after `decide` `stash`; no event or field is new. Every patch is written with mode 0600 under no name,
synced, read back, applied to HEAD in an index and a folder of its own (0700), and each changed path
compared with the disk (bytes, executable bit, link target, absence) before the file gets its name; a
version staged and changed again is a second patch (`-staged`), proved against the index. Any failure
leaves no patch and keeps the tree. Work in a submodule, an untracked repository, a conflict and a file
staged though git ignores it keep it too, whoever asks. With no `decide` so do, in a tree with changes,
an ignored secret or note (`*.md`) the main checkout does not have as it is there or that could not be
compared, and a secret that is new or changed against HEAD, on disk or in the index alone, tracked or
not; a deleted one does not. All of it is asked before the pane closes and again
after the last process left. The refusal names files, never what is in them, and goes to the lead as
`BLOCKED`; `retire --worktree` writes that tell itself, as whoever ran it, unless that is the lead. The
answer names up to 20 ignored secrets, notes and pictures that went and are not as in the main checkout,
and so does the sweep's report. The sweep of an ended agent's trees saves by the same rules, but what
git ignores keeps nothing there. A new or changed secret keeps the tree, under the disk floor too; the
kept line, its reason the same at every pass, names the file and the command that ends it. No patch of
a kept tree's changes is written while they hold one. A secret in an unpushed commit is in the patch of
the commits all the same. A give-up, a closed pane's own retire, a tree with no owner, a lost agent's
and `trees.requested` save nothing and keep a dirty tree, as before. The agent's second trees on the
host are each judged alone, and once more right before each goes; the lead gets a `BLOCKED` for one that
unsaved work keeps, also when the retire itself is answered ok.

## Marks of CI time

A slow creep passes under the comparison of `pr.state`'s `ci` with its own past, so a repository
may set fixed marks in `.agent-fleet/ci.toml` (#1563). Without the file it is not watched; an
older build does not read it, and a key it does not know is ignored.

| Key | What it is |
|---|---|
| `pr_checks_min` | minutes of a PR's checks: the median of the last 10 counted heads, of at least 5 |
| `workflow`, `[main_min]` | the workflow of the default branch (its file name) and the minutes of each job of it: the median of the last 5 runs of its pushes in which the job succeeded |
| `lead`, `last` | names told where no domain lead of CI is up: `lead` before the repository's lead, `last` after it |

A job of those runs that warned "Rust cache over its limit" is told the same way. The coordinator
tick writes one `INFO` to who is up, reference `<owner/repo>@ci-mark`; with nobody up it is owed to
a later tick. Each is told once, and again only after it was back at or under the mark. What was
told is kept on the coordinator's host (`ci-mark.json`), so a coordinator that moves tells it once
more. No event type or field is new.

## Slow tasks

A project's fleet.toml `[slow]` sets `k` (positive and increasing; default `[1, 1.5, 2]`) and
`default_expect` in minutes (default 60). While a task is open and its owner is up, but is neither
a domain-lead nor the root coordinator, the owner's host measures its age from the current `task.assigned`. Strictly past
`k[0] x expect` and only once the assignment is at least 30 minutes old, it sends the owner one
`SLOW` tell whose `ref` is the task id; past `k[1] x` the owner's lead hears. Past `k[2] x`, a
lead-owned task stays with its available domain or implementation lead; otherwise the up root
coordinator hears. An owner that waits on someone
else gets no `SLOW` of its own (#456): its task is `input-required`, a blocker or ask it raised on
this task is open, or a PR it sent `READY` for since this assignment is still open (review,
verdict, merge) with no `changes` verdict at that sha; the lead and root rungs still go. Each recipient is rung at most once
per assignment: only a `SLOW` tell logged since the current `task.assigned` counts, so a reassigned
task climbs the ladder again, and a host restart does not ring twice. The
text carries the age, the expected time and its source (`flag`, `profile p90` or `default`), the
owner's state and its last report. In this section "lead" means `escalate` (a dead lead is
passed up its chain) and "root" is the newest up root coordinator. `SLOW` is not a status-report
kind: the unread-report digest does not swallow it.

The rest of the section is fleet-wide. Each check but "Too wide to converge" runs only on the host of
the up root coordinator, so a check is sent once, and it takes the most sensitive `chain_min`, `ask_min`, `escalate_min` and
`digest_at` that any connected repository sets.

- **`CHAIN`** (`ref`: the blocker id). An open `blocker.raised` on an open task that other open
  tasks wait behind, directly or through each other (`task.dep.added`), older than `chain_min`
  (default 60). The root gets one tell per blocker:
  `<task> blocked <age>: <what> (owner <owner>); waiting behind it: <tasks>`. A blocker nobody
  waits behind is not a chain.
- **`DECISION`** (`ref`: the ask id). An `ask.raised` still open after `ask_min` (default 120).
  The root gets one tell with the question, who asked, and the open tasks it holds: its own task,
  and those with a blocker whose `owner` is the ask. An ask whose asker is gone and whose task is
  not open is skipped.
- **Escalation** (#567). A stall only a person can clear: a spawn that failed on, or an up agent
  stopped at, a dialog the fleet never answers (Claude Code's folder trust, codex's hook review,
  codex's model-switch picker); an agent whose program is logged out (`agent.stuck` `account`);
  an agent out of quota (`quota`) with no `on_quota` fallback starting or running (raised only
  while its reset is unknown or further than `escalate_min` away). The root's host keeps one card per
  `<cause>@<host>` (`claude-trust`, `codex-hooks`, `codex-picker`, `login:<program>`,
  `quota:<program>`, and `root-idle`: the root coordinator took no turn on a delivered `WAKE` while
  there is still a task it can act on, #212, the one stall nobody above it can ring). What it
  can act on (#1779), for this card and for the `WAKE` it gets: every open task but one with an
  open question to a person by it or the owner; one of a domain lead that is up, or of an agent
  under one; one whose owner declared `wait`; one with an open blocker or an unfinished dep; and
  one that has had no owner for under 2 minutes (#1852: a lead creates a task and gives it away
  seconds later). The `WAKE` lists the ids by kind, no owner, owner gone, and owned, with the
  commands that settle the first two. `State.coordinator_wake` is `quiet` -> `sent` (the `WAKE` is
  queued) -> `shown` (delivered, no turn seen); a turn, a delivery that found it `working`, or the
  end of its life makes it `quiet`. Only `shown` raises the card.
  Both name only those tasks, and neither speaks again unless one of them was not in the set it
  last named (`State.woken_for`, `carded_for`): a set that only got smaller is no news. A task that a blocker, a question, a dependency or a
  wait took off the list is forgotten, so it is news once that ends. Once a card has held for `escalate_min` (default 15; `root-idle` waits at least 60 minutes, #2352) the host writes one
  `ask.raised` with `cause` set and no task: the question names the cause and its cost now (the
  agents blocked, their summed hours, the PRs waiting), `recommendation` the one action that
  clears it. It shows in the board's Inbox, and the root gets `DECISION` at once, not after
  `ask_min`. A second PR the same cause blocks raises nothing; an ask answered or withdrawn
  since the card began is not raised again while the hub keeps that record (24 h). Only a host
  sets `cause` (400 otherwise). When nothing waits on the cause any more (the agent works or is
  gone, a later spawn in the same repository on that host starts, the folder is trusted, a fallback
  runs, a failed spawn ages out) the host writes `ask.withdrawn`.
  **A trusted folder** (#3346). A spawn refused for Claude Code's folder trust, before its pane or
  at its first screens, holds `claude-trust`; of one host, repository and profile only the newest
  refusal counts. Only the refusing host can ask the folder, with that profile's own config. Once
  Claude would no longer ask there, it writes the coordinator one `UNBLOCKED` (`ref`: the spawn's
  id), which reaches it in its next digest, and the fold marks the spawn's record
  (`trust_told`), which ends the hold and any second
  tell; not while a newer start of them still stands unanswered. A start left open while the
  config still asks is said as `BLOCKED` with the command, not as `INFO`, and its failure names
  the trust. The fleet starts nothing by itself and never answers the question. A reviewer refused up
  front (no spawn yet) still ends when its host's health stops listing the repository.
  A refused spawn whose own task ended (done, failed or cancelled) after the start was asked for
  holds nothing and is told of to nobody; a task the state does not know has not ended (#3359). An
  answered or withdrawn `claude-trust` card covers the repositories it was raised for: one whose
  first hold began after it was raised has a card of its own once that one is closed.
- **Too wide to converge** (`NOTE`, `ref`: `<owner/repo>#<pr>`; #454, #1326). A PR on its 4th review
  round or later whose CHANGES has stood for `escalate_min`: the implementer's host tells its lead,
  who splits the PR or respawns the implementer. With no lead of the worker up and able to read, a
  domain lead of the repository hears, else the root coordinator; never a person, so it is no ask.
  One tell per CHANGES. A round is a `READY` that answers a CHANGES: the first `READY` is round 1,
  and one at a new sha adds a round only when a CHANGES stood at the head it moves, so a merge of
  main or a push before any finding adds none (#1448). A PR that waits for nobody's fix is not told:
  a READY verdict, a `READY` newer than the CHANGES at another sha, or GitHub's approval at that head.
  A `review-rounds:<repo>#<pr>@<host>` ask of an older host is withdrawn by the root's host, and a
  lead of that work may withdraw it.
- **`DIGEST`** (`ref`: `digest:<local date>`). Once a day at or after `digest_at` (default
  `08:00`, the host's local time), the root gets the text `agent-fleet digest` prints:
  - per lead, the five open tasks with the highest age / expected — only work past the root's
    own rung of the project's `[slow] k` ladder, or anything a day old whatever its expected
    time, and never work that waits on someone else (its owner's blocker or open ask on the
    task, input its lead owes, or its owner's READY review): a barely-over task or another's
    decision is nothing the coordinator can act on (#456);
  - under *waits on you*, the open work whose next move is the root's own — input the root
    owes as lead, a READY nobody reviewed or one approved but not merged on a root-led line,
    a blocker the root owns — because a decision the coordinator owes is exactly what the ring
    exists for (#456);
  - the blocked chains;
  - the open asks — an ask whose task is completed, failed or canceled, or whose question or
    context names a PR a `merge.done` ended, is not an open ask but listed under *likely
    moot*, with the `agent-fleet ask withdraw` line that closes it.

  An empty section prints nothing, and a day whose digest would be all empty sections is not
  sent at all (#456).

`agent-fleet task add <task> --queued` records a task with no owner, as planned work that has not
started; the orphan sweep leaves it alone. `--after <task>` (repeatable) writes `task.dep.added`,
so a queued task waits on the task before it, and `CHAIN` can name the whole line.

## Chores

A project's fleet.toml `[chores]` sets the host's housekeeping. Each table is off unless present;
the host re-reads it each minute.

- `[chores.nudge]` (`kinds`, default `devin`; `unsent_hints`): only under `host --stuck-act`, and
  only for agents spawned for that project. An unsent prompt is seen on one pass, then gets an
  Enter each 55 s, twice. If it still stands: one Escape and the same text again, only when the
  text was read off the input box and no turn is busy behind it (an Escape would interrupt the
  turn); otherwise one `BLOCKED` tell to the lead per 10 min and nothing typed. A rate limit gets
  `continue` once its announced wait is over. "Send a message to continue" or "Something went
  wrong" gets `continue` per 5 min, never while the agent is `working` (its own output may quote them). A spinner whose screen, timers aside, has not changed for 15
  min gets two Escapes and a `continue`, unless the agent waits for something the fleet sees: an
  open blocker or dependency, a resource held or queued for in its tree, a kept process or a
  background shell (#1225). Nothing is typed while a selection dialog is open.
  Each key press and line is typed under the lock a doorbell takes, after one more look at the input box: Enter and the resend only over the text seen, `continue` only over an empty box, the Escape for a hang unless text or the list of sessions is seen. A program whose box the fleet cannot read (or, for that Escape, whose reader takes a placeholder for text) is not held by it. A step held back is taken again on the next pass; one that sent a key, or was given up on after 5 s, counts. A resend held back after its Escape is tried again on up to 5 later passes, its words kept in the host's memory only; then, or when it was given up on, the lead gets one `BLOCKED` tell that a message in the box could not be sent again and may still stand there or be lost, without the words.
- `[chores.queue]` (`file`, `profile`: optional, only a seat limit — the queue spawns nothing while its `cap` is used up for the repository; it never picks the spawn's profile, the `[[rules]]` do, with the issue's labels, as for `spawn <ref>`, and `spawn` refuses a rule-selected profile at its cap, which cools the line 10 min; `aliases`: a short prefix for a repository, `"dv-" = "owner/repo"` makes `dv-12` mean `owner/repo#12`; the agent and branch are then named `dv-12`; `on`: only the host of that `--host-name` drains the queue (another host logs it once); `spawn_host`: ignored, the rules choose the host; `as`: the agent the spawns are written as and so the new agent's lead, `agent:<host>/<session>/<name>`: the host has no identity of its own, so without it `spawn` refuses): `owner/repo#N [scope]` per line, other lines left alone.
  While the limit profile (if any) has fewer live or pending agents for this repository than its `cap` (one spawn per minute at most), the host runs
  `agent-fleet spawn <ref> --no-wait --no-queue` in the project checkout. A line whose issue is closed (`gh issue view`) is dropped unspawned; one whose state cannot be read is held 10 min like a failed spawn and gives its seat to the next line. The line stays while
  the request is in flight and leaves when that request is answered ok or its agent is live, so a request nobody answers
  (a host down 15 min) loses nothing. Each line's state is kept in `<file>.state` by target: `requested` (the id of its `spawn.requested`; only that request's result moves it) or `cooling` (until when); no record is queued. An issue whose request failed, expired unanswered, or whose agent is gone is not tried again for 10
  min and gives its seat to the next line. The file is re-read before it is rewritten.
- `[chores.sweep]` (`run` as an argument list, no shell; `every_min`, default 5; `on`: only that host runs it; `also`: more checkouts, `~/…` ok, that run it after the first, an older host refuses the
  key): run in the
  checkout, in the background, with a 15 min limit.
- `[chores.watch.<name>]` (#543; the writer of `watch.reported`): `log` (a file, `~/…` ok) with `bad` (text), or `unit` (a
  systemd user unit) alone; `on`: only that host reports it. Checked each minute; the host writes only a change of
  (ok, line). A log is not ok while its last non-empty line holds `bad` (a missing log is ok); a unit while its
  ActiveState is `failed`. A failed read reports nothing. Set it only after every host serving the repo runs this build: an older host refuses the whole fleet.toml (`[chores]` refuses unknown fields). Doctor shows a not-ok watch as a `watch` finding.
- `[leads."<owner/repo>"]` (the machine's fleet.toml only; #1265): the repository's standing lead,
  `name`, `profile`, `host` and `brief` (a file, `~/…` ok). Only the named host acts on it. Each
  minute it declares its set (`lead.declared`); an entry gone from the file, or a file gone, is
  withdrawn only after 5 min. The fold keeps one slot per lead in the state (`standing_leads`):
  the declared agent (no rename moves it), its holder (the declared agent, or
  whom a `rename` moved it to, or a handoff once its replacement is up and its spawn answered
  ok), its last 6 starts, and one phase, `missing`, `starting`, `up`,
  `handing_over`, `retiring` or `stopped`, moved only by its transition table
  (`state::leads::LeadPhase::next`). The host starts the holder as a `domain-lead` under the
  root, in its checkout, ahead of reviewers and the queue, when it has been missing 2 min (a
  herdr resume comes first), its ok-answered start never came up in 3 min, or it is down and its
  handoff's ok-answered replacement never came up in 3 min; at most once in 10 min, and not over
  its spawn limits, out of quota, with an unknown profile, or with an empty or unreadable brief.
  It starts none, whatever the phase, while another domain lead of the repository is up (its
  spawn record, its domain or its directory says so); until a holder of the slot was up, also
  while one is up of which nothing says what it leads: name it in `[leads]` or retire it. The root is told each of these causes once
  while the lead is missing (once per host run). Missing again after 3 starts in 60 min or 6 in
  24 h, it writes `lead.stopped` and tells the root `BLOCKED`. `retire --replace-lead` holds the
  start from its request on and stops the lead when its `retire.result` removed the agent; any
  other result leaves it as it was. A handoff decides who leads until 3 min after its ok answer;
  later, with no replacement up, it is lost, and the old lead coming back up ends it. A newer
  handoff replaces an older one. A stop holds until the lead comes up or its entry changes. A
  repository another host declared first stays that host's until that host is silent for 24 h:
  the second starts none and tells the root. Add the table only after the host runs this build:
  an older one refuses the whole fleet.toml.
- `[sweep]` (the machine's fleet.toml only; #428): standing cargo target caches under `~/.cache`.
  While the host's free disk is under `target_cache_free_gb` (default 15), the disk sweep
  removes each direct child directory of the cache root whose name matches `target_cache_globs`
  (default `["*-target"]`, `*` any run of characters; a glob of only `*` or with `/` is
  refused), whose newest mtime anywhere inside is older than `target_cache_max_age` (default
  `"2d"`, `<n>d` or `<n>h`, at least 1h), and that nothing has open or runs from (the orphan sweep's
  check). Free disk is checked again before each removal, which stops once there is room. Symlinks, dot-names and anything else under the cache root stay; one whose age cannot be read stays. A process running a binary from, or mapping a library of, a cache counts as using it (Linux). A kept cache enters the sweep notice under the one-line rule below, never every sweep. The removals and GB freed go
  in `report` of `sweep-last.json` (rewritten at every sweep). A sweep that freed at least 0.1 GB,
  or that has a fresh kept item to name, sends an INFO tell to its recipient; one with neither
  sends no INFO. Low disk by this
  knob also starts a sweep, at most every 30 min. Under the same pressure the sweep also takes the
  cargo targets agents built in their Claude scratchpads (#484: reviewers keep a private one so
  their gates do not queue on a shared target's lock; one target per worktree, never one for
  two: a shared one runs one tree's test binary in another, #590): a directory four to six levels under
  Claude's per-uid scratch root (`/tmp/claude-<uid>`), so inside a scratchpad and never a
  scratchpad itself, holding cargo's `CACHEDIR.TAG` line and the `.rustc_info.json` only a
  target root has (never cargo's registry or git cache), untouched for 1 h and that nothing has
  open, free disk again checked before each; one whose age cannot be read stays and is told.
  The walk enters only real directories of this user that no one else may write in, the root
  included, so no other user can swap a part of a path between the walk and the removal. cargo
  tags a target only when it creates the directory: a `CARGO_TARGET_DIR` made beforehand has
  no tag and is never taken.
  Every due sweep first takes whole scratchpads (#1402), whatever the free space: `s/<id>/scratchpad`
  of a session that has ended. Ended: no live Claude session (`sessions/<pid>.json` of the
  default, the host's and each profile's config dir) whose transcript records it as its
  `scratchpadDirectory`, or, recording none, mentions its id. A session or transcript that
  cannot be read or found, a connected-repo list or a fleet.toml that does not load: every
  scratchpad stays. A file or directory named `keep` at the top of a scratchpad holds it and its
  trees from every pass of the disk sweep. Nothing may hold a file or cwd in it, and every git repository in it must hold no
  unique work: a clone or linked worktree with a clean tree (ignored files only `target/`,
  `node_modules/`, `.venv/`, at any depth), no stash or rebase, every commit (reflogs included) on
  a remote ref or kept by a PR (the proof of the orphan sweep, below), or a detached scratch merge (only merge
  commits of its own); a clone's worktrees inside the same scratchpad, and no clone outside
  borrowing its objects. A clone's submodules go with it (#1516) only in the standard layout:
  every gitlink, nested ones too, checked out with a `.git` file into the clone's `modules/`,
  clean under the same ignored-files rule, its HEAD on a ref of its own remote, with no stash,
  no commit only a reflog holds and no linked worktree, and no other module in `modules/`. Any
  other layout (a git dir in the checkout or elsewhere, a deinited or removed module, anything
  unknown) keeps the whole clone with that reason. A submodule checkout whose clone is not
  around it stays unproven. Where only ignored files stand in the way, the clone's or a
  submodule's, they are compared with those of a connected checkout of the same remote, a
  submodule's with the same submodule checked out there (#2567): equal ones are not unique;
  one that differs, is only in the copy or cannot be compared keeps it, named with that word
  and never its contents.
  A plain copy of a connected repository (#1956: no `.git`) is judged too. A directory is one
  when at least two of its files are as in the repository's `origin/HEAD` (or in a pushed commit
  that the notes name: a directory's name, or a file of at most 64 KiB at the top of the
  scratchpad or one directory down), and they are half of its files or half of the commit's. It goes with the
  repositories when every file in it is as in one pushed commit (a named one, or one of the 200
  newest on a remote ref), files missing and extra `target/`, `node_modules/`, `.venv/`
  allowed; else it keeps the scratchpad, with the added or changed files named. A directory
  that does not look like a copy is a leftover, below.
  Repositories and such copies go at once. What git cannot judge (logs, builds,
  downloads) keeps the rest of the scratchpad until nothing in it was written for 24 h. Unique
  work, a bare repository or anything unreadable keeps the whole scratchpad at any age, named
  with its reason in the report.
  `doctor` lists each scratchpad of 100 MB or more as a `scratchpad` finding with its size and
  `owner gone` or the pids holding it.
  Before the scratchpads, when a filesystem is under the disk floor or a temp dir in memory
  (tmpfs) is over half full, which is disk pressure too, the sweep takes old git
  clones and worktrees left directly under `/tmp`, and on Linux `$TMPDIR` unless that is under `/var/folders` (#1477). Only the host user's files and folders: never a
  socket, pipe, device or link, a folder holding one or another user's file, Claude's scratch
  root, or a folder that is or holds the home, a connected checkout, a spawn's tree, herdr's
  worktree dir or a dir of the fleet. No name says whose something is, not even one with
  `agent-fleet` in it (#3132): a file stays, and so does a folder with no git clone or worktree in
  it. A folder with one goes once nothing in it was written for 4 days and no
  process holds it; its git repositories must hold no unique work, as in a scratchpad, or it
  stays at any age. The proof reads only them, so a file or symlink beside them keeps the whole
  folder; an empty folder does not. A file named `keep` at its top holds it. Each kept one is
  reported with why; the name of a file beside its repositories stands only in the host's own
  report (`sweep-last.json`), not on the floor card and not in a `sweep.result`.
  What goes is written down first (#3133): `removed-from-temp.jsonl` in the host's data dir, mode
  0600, has a line `going` on disk before anything of the entry goes, with its path, size, last
  write, why, the name it is moved to while it is deleted (`aside`), and for each clone and worktree
  (100 at most, then how many more) the host and `owner/repo` of its remote, the commit at HEAD and
  where that commit is besides: `branch <name>`, `no branch of the remote`, or `local merge of
  <commits>`, which goes with the folder. A second line with the same `id` says `gone`; `partly`,
  with the worktrees that went and where the rest lies; or `stayed`. One `going` alone: the host
  stopped in between. An entry that cannot be written down stays. The file keeps 90 days, 5000
  entries and 10 MB, both lines of an entry together. Nothing of it goes to the hub.
  The rest of a removal that stopped half way is finished by a later pass (#3152), from this file
  alone, never from the name. `going` also has the folder itself (`folder`: device, inode, birth
  time). Once the folder is moved aside, and before its last proof, every entry under it is listed
  in `removing/<id>` in the data dir (path, inode, and for all but folders the change time); after
  that proof, and while the list still covers it, a line `deleting` is written. A rest is a
  removal with `deleting` and no `gone` or `stayed`, whose aside folder has that device, inode and
  birth time and no entry, on another device or beside the list; it is deleted once no process
  holds it. Anything new or changed keeps all of it, and it is named. One line nobody can read, or
  a file others may write, proves no rest. A list holds 200,000 entries and 24 MB, all lists 64 MB;
  over that, and without a birth time, none is written and a rest stays. A list goes when its
  removal ends, or when the file drops its lines. A worktree git has locked, or one from before the fleet, keeps the
  whole folder, here and in an ended session's scratchpad: every worktree is asked about before the
  first one goes (#3151).
- `[sweep] dead_tree_after` (default `"6h"`, `<n>d` or `<n>h`, at least 1h; #438): a due sweep
  also retires a dead agent's own worktree — one a spawn record or the marker names, or (#903)
  a `worktree.state` record on this host, under herdr's worktree dir and not the main
  checkout, whose head a fleet PR ended on (`PrEnded`'s own sha, never the merge commit)
  on the PR's own head branch as `gh pr list` names it — a detached tree's missing branch
  or `gh` not answering proves nothing, and a tree any `spawn --worktree` was given is
  borrowed forever (`State.given`, which never prunes) — never a tree the
  fleet did not make — once every agent the record or marker names has been down that
  long (`agent.down`, or the last spawn activity of an agent never up — request,
  `spawn.started` or result; a newer spawn means it may come back, and an up agent's or an
  unnamed tree is never touched), its HEAD has no
  commit on no remote ref, or is in the repository it reviewed (#2882), or is the tip of one of the repo's merged or closed PRs for its
  branch, or is behind the head of a merged one (below; an open PR keeps it), and every process rooted in it is the shell of a pane
  no agent runs in, childless — a login shell (argv[0] `-<shell>`) or one with no argument,
  as the mux starts it on Linux — and any other process keeps it. A spawn whose
  `worktree.create` got no reply recorded no path, and the mux can finish the tree after that
  (#1387): a tree of the spawn's repo, on its branch, made between the request and ten minutes
  after the answer and open in a window of its label, is that agent's, while the spawn record
  lasts (a day). A refused create made nothing and claims no tree. Such a tree's pane is closed,
  its uncommitted changes stashed as a patch under `retired-patches` in the data dir (the
  `retire_patches` override applies), and the tree retired the way `retire --worktree`
  does it — hook and all; a spawn record of a gone agent still claiming the path is resolved
  failed first, so it stops refusing `retire --worktree`. A tree only the records prove
  (nobody the fleet can name an owner) retires on the record's own agentless clock instead,
  and a pane still up in it keeps it silently; a marked tree whose agent the log forgot
  entirely — down and pruned — moves `Foreign` to `Dead` (`Orphaned`) and goes under the
  same guards, the marker naming only this instance's own `agent:<host>/<session>/` agent —
  another instance's mark is nobody's proof and its tree is never touched. The Orphaned
  clock is the record's agentless-since, else the oldest claiming spawn's landing or the
  marker's mtime — but with owners the log still knows, never earlier than the latest of
  that and their own downs (#903); dirty
  work in a tree nobody owns is nobody's to
  decide, so it stops and is reported with its work written out. The residual the record
  proof accepts, by owner decision: an operator's own herdr tree made with
  `gh pr checkout` of a fleet PR — on the PR's head branch, at the merged head, clean and
  pushed — reads exactly like a fleet-made one and can be removed (#903). Each removal and
  each kept tree —
  with why — is a line in `sweep-last.json`; the INFO tell keeps only the one-line form below.
- A record names a path, not the tree that stands there (#2795). A tree made after the last end
  of every agent the records and the marker name for it, and after each one's last spawn answer
  by ten minutes, is none of theirs: the sweep and `retire` leave it, the report saying `made
  after its recorded owner had ended`. A tree whose own marker names one of them is theirs
  however late it was made. For an agent the log has no end of, the path's
  agentless-since is a bound too; with no bound at all this says nothing. A birth that cannot be
  read keeps the tree. It is the birth of the tree's git admin dir, else the mtime of its
  `commondir`, and no dead tree's clock starts before it. A retire of a gone agent then closes
  its pane and succeeds, the tree untouched; `retire --worktree` by path refuses. Such a tree is
  its maker's to remove.
- An agent's own `git worktree add` trees are the fleet's too (#442): a pane process's cwd
  sights linked worktrees into the `agent-trees.json` record, and a linked worktree of a
  connected repo whose directory or branch names exactly one non-lead agent of this host
  (`<name>`, `<name>-…`, `<name>.…`; two claimants make it nobody's) claims it too — but
  attribution writes the marker only under proof the tree was made while that agent was up
  (its git admin dir's birth time, else the write-once `commondir`). A tree an agent merely
  `cd`'d into or one made before it came up keeps its record but no marker; an unprovable
  one is nobody's, and a lead is never marked — so `retire --worktree` and every later path
  refuse all of them as not the fleet's. Once an agent's retire answers, its attributed
  extra trees retire on the next scan under the same guards as its own tree (a live agent
  attributed to the same tree keeps it, another agent's marker or a spawn's own tree is
  never taken; an unmarked record is only believed under the scratch roots an agent's own
  `git worktree add` lands in, and only when the tree was made while the agent was up). A
  kept extra tree is never the only copy of its work: unpushed commits and uncommitted
  changes leave first as two fixed-name patches under `retired-patches`, and the kept line
  names them (changes with a new or changed secret leave in none, #2567). The last reap's full report is `reap_report` in `sweep-last.json`, beside
  rather than in place of the due sweep's `report`; a sweep answer joins them with the reaps first.
- Orphan trees (#424, #226): a due sweep removes a linked worktree of a connected repo that
  sits under the Claude scratch root, or, outside it, one with a **detached** HEAD and fleet
  evidence: it sits under a temp root (`/tmp`, `/var/tmp`, the temp dir, the cache root), or
  its directory name matches the machine's `[sweep] detached_tree_globs` (default none; `*`
  any run of characters; only `*`, or a `/`, is refused), e.g. `["merge-gate.*", "*-check.*"]`.
  A tree on a branch outside the scratch root, a detached checkout with no such evidence (a
  person's `git worktree add ../w origin/main`), a tree under herdr's worktree dir, a spawn's
  tree, and one attributed to or marked for a live agent are never candidates. A candidate goes
  only when its root, `.git`, HEAD, index and reflog are untouched for 6 h, nothing has it
  open, no rebase or bisect is stopped in it, `git status --porcelain` is empty (an untracked
  file keeps it), its submodules are pushed, and HEAD is on a remote ref or is the head of a
  merged or closed PR (`gh api repos/<slug>/commits/<sha>/pulls`, 20 s at most; a
  squash-merged PR's head is on no branch once the branch is deleted), or is behind the head of a
  merged PR of the tree's branch (#1896: GitHub may add "Merge main" commits after the last push).
  For the last, `gh pr list --head <branch> --state merged` names the PRs; a head the repository
  lacks is fetched from `origin`'s `refs/pull/<n>/head` without moving a ref, and `git merge-base
  --is-ancestor` decides. A tip beside the head, a closed PR, a PR of another branch that holds
  the tip and a detached HEAD prove nothing by this; `dev ls`/`clean` and retire ask the same
  rule. A lookup or fetch that fails
  keeps the tree as `unpushed; PR lookup failed: <why>`). Right before the removal the proof
  is read again: HEAD unchanged, `status --porcelain --ignore-submodules=none
  --untracked-files=normal` empty, and every repository `--force` would delete with the tree:
  the git dirs under its own `modules/` (nested and deinited submodules too) and every `.git`
  at any depth below its root (an embedded `.git/` directory, or a gitfile and the git dir it
  names). Each holds no commit that is not on a remote (stash and reflogs included), each
  checked-out one has a clean status with untracked files shown; anything unreadable keeps it. Then `git worktree remove` removes
  it, with one `--force` only when it has submodules (git refuses any such tree otherwise;
  never two, which would also take a locked tree); a kept tree is a `kept` line with why, a locked
  one `locked` with the reason of the lock, which is read before the removal (#2965). A sweep is due every
  `[sweep] every` (machine file, `<n>d` or `<n>h`, at least 1h, default 3h; a broken `[sweep]`
  keeps a day), under disk pressure at most every 30 min, and 6 h after a successful retire on
  this host (when the retired agent's trees can be idle) unless a sweep ran since, also at most
  every 30 min. A `sweep.requested` for this host or every host (`agent-fleet sweep`), unanswered
  and at most an hour old, runs one at once, past every timer and pressure trigger, once the
  running sweep is done; its stale target caches go however much room the disk has (their age
  and in-use proofs stand), while Docker prune and the repos' `[sweep] clean` keep their own
  free-space gates; its `sweep.result` is the report with one `free on <root>: <before> GB →
  <after> GB (+<gain>)` line per filesystem the fleet writes to. Every removal is proved either
  way; the interval's cost is the walks and one GitHub lookup per proved detached tree no remote
  branch holds. A recipient's INFO tell is one line: `freed X GB` plus at most the three
  largest fresh kept items selected for a tell, each with the stable reason it stayed. Plain
  kept bytes of at most 0.1 GB are never
  selected; uncommitted or unpushed work, a stash, ignored files that are no known build
  output, a stopped rebase, merge or bisect, and commits no branch or remote protects are
  selected whatever their size. A
  tree kept because a live agent holds it, or only because its dead-tree dwell has not passed
  yet, is never in it. The INFO goes out when the sweep freed at least 0.1 GB or it has such
  a keep to name. A broken sweep or retire configuration, a failed repo clean or cache prune,
  or an unreadable free-space probe is one BLOCKED tell instead: it has no tree size, so the
  floor must not silence it. A uv cache that another process holds is not pruned and is told the
  same way, naming the holders; the next sweep tries again. A tree kept because a path inside it cannot be read during the
  unique-work proof raises one BLOCKED ask instead, naming the path, its owner uid when
  proven and the repo retire hook that can make it removable. Each kept tree or problem is
  told once per path and reason within 24 hours; after that its key expires, so a later
  recurrence is fresh news and the store does not grow forever (the full report in
  `sweep-last.json` and an ask's answer keep them all).
- Every filesystem the fleet writes to (#515): beside the host's own disk figure, each scan
  reads the free space of home, the cache root, the temp dir, `/tmp`, `/var/tmp`, the data
  dir, the connected checkouts and herdr's worktree dir, once per device. One under the
  default spawn floor (`min_disk_free_gb`'s default, as the host's own disk check) and at
  least twice that size is disk pressure (a smaller one, like a RAM `/tmp`, could never clear
  it): a sweep is due as above, and its report has a `short: <root>: <n> GB free` line per such
  filesystem. That pressure does not run the repos' `[sweep] clean`, which frees the
  checkouts' own disk.
- Before it runs a connected repository's `clean`, the sweep brings a checkout that is only
  behind up to `origin/HEAD` (#2011), for a repository with a `.agent-fleet` there: a fetch and
  `git merge --ff-only`, with no hook of the checkout, only on the default branch, with nothing
  uncommitted, untracked or stashed, no commit ahead, no rebase, merge or bisect stopped, no
  merge gate running from it, and no process whose cwd is in it (unread cwds hold it too), the
  last two asked right before the merge. A shell somebody left open does not hold it (#3062): bare,
  at a terminal, with no child, and all of that both before the fetch and right before the merge,
  with no CPU time used between. No file that git ignores is overwritten, in the checkout
  or in a submodule: that pull is held. The fetch asks for nothing and gets 60 s, then its
  process group is killed.
  A checked-out submodule whose pin moves is updated with the pull; one whose new commit cannot
  be had, or that the pull would remove, holds the checkout. A pull is logged with both commits. A
  checkout held behind is told to the repository's lead, else the coordinator, with who can clear
  it: once a kind of cause (a process, another branch, its own commits, changes, a stash, a
  stopped git operation, a gate, something unread, the pull itself), not again while it lasts or when it comes back within 24 hours, whatever is merged
  meanwhile. Held for more than 24 hours, whatever the causes, it is `doctor`'s `checkout-held`
  on that machine; a look at which git does not say whether it is behind changes nothing (`checkouts-held.json` in the data dir; another shape reads as nothing told).
- Leftover scratch folders (#2288): each sweep lists the folders under the session's scratch
  root whose agent is not up in `leftover-scratch.tsv` (the host's data dir, mode 0600), with
  what keeps each, and changes nothing. `[sweep] remove_leftover_scratch = true` (the machine's
  fleet.toml; default off) also removes those nothing keeps, each judged again right before. An
  older binary refuses a fleet.toml with the key: set it only once every binary on the machine
  knows it, and take it out before a rollback. A pass removes only when the pass before it is
  recent (two sweeps, at least a day), so a jumped clock is no reason by itself. A file named
  `keep`, also empty, in the root of a folder or of a `scratchpad` in it holds the whole folder
  at any age. The pass says its sums, with
  no folder named, in the host log and in `doctor`. One
  goes only when the log knows the name; the agent is not up, not lost, no standing agent, has no
  start record, no open spawn and no open task; no worktree of the name is there; no retire holds
  it; no open question names a path in it; no repository in it has uncommitted changes, a stash
  or commits on no remote; every file in it
  lies under a folder only a tool or a test makes, and none in a `scratchpad` counts as such (one
  list, `a_tools_folder`; no file is opened); nothing in it was written for 4 days (the newer of mtime and ctime of everything in it),
  and, when it holds files of its own, for 30 days; no write in it is in the future; no process is in it; and all of
  that could be read. A rename ties the old name's folder to the living agent.
- Untagged images (#2473), `[sweep] docker_untagged = true` (the machine's fleet.toml;
  default off), on a host whose daemon is local: a due sweep removes each image of `docker image ls --filter dangling=true` that no container (`ps -a`)
  uses, that was made over 24 h ago and has been listed at every sweep for 24 h
  (`docker-untagged.json` in the host's data dir; unreadable, unwritable or a clock that went
  back: none goes), whose comment is `buildkit.dockerfile.v0` and that has no
  tag and no digest, with `docker image rm --no-prune` and no `-f`. The other old ones are
  kept lines with their size. Containers that cannot be read: none goes. Freed is the change of
  `docker system df`'s image total. Without the key none goes, `docker-untagged.json` is kept
  all the same, and at most once in 24 h one kept line gives how many would go, the sum of
  their sizes (`up to`: layers are shared) and the key. Without the key a container, image or
  record that cannot be read or written makes no line.
- A due sweep removes, from the `objects/pack` of each connected repository, the plain files
  named `tmp_pack_*`, `tmp_idx_*` or `tmp_rev_*` that were last written 24 hours ago or more and
  that no process has open (#2650); a probe that cannot be read keeps the file, said in the
  report. It runs no `git gc` and no `git prune`, which would also take unreachable commits.
- `[sweep] docker_prune = true` (the machine's fleet.toml; default off, #515): a due sweep
  prunes a local Docker daemon (the current context's endpoint and any `DOCKER_HOST` are
  `unix://`) whose data root (`docker info`'s `DockerRootDir`) sits on a filesystem short as
  above; on macOS that root is inside Docker's VM and never short:
  `docker container prune -f --filter until=24h` (stopped containers made over a day ago),
  then `docker image prune -af --filter until=24h` (images no container uses, made over a
  day ago — by their build time, so an old image pulled just now goes too, and a locally built
  one is gone for good: hence opt-in), 5 min each. What it reclaimed is a `removed` line when
  more than nothing. It never prunes volumes, networks or the build cache. No `docker`, its
  daemon down, a remote one or a disk with room says nothing; a failing prune is a `kept` line
  told once.
- `[sweep] clean` (a connected repo's `.agent-fleet/fleet.toml` as committed on its default
  branch, `origin/HEAD`; #430): the repo's own cleanup argv, e.g.
  `[".agent-fleet/clean.sh"]`. With no key, a committed `.agent-fleet/clean.sh` is that argv
  (#1897), proven the same way. Once a day (#1891), and on a disk-pressure sweep at most once per 30-minute interval, the host runs it in
  the repo's main checkout on its own task (never inside the reaping job) — argv as committed,
  never a shell, 15-minute process-group limit, capped output. argv[0] must be a path inside
  the checkout that is tracked, unmodified, not ignored and identical to the default branch's
  (`git diff --quiet origin/HEAD`), as must the fleet.toml itself — a working-tree difference
  is `skipped`, never run — and each successful repo clean's exit status and
  the signed GB delta on its volume join `clean_report` of
  `sweep-last.json` as `clean owner/repo: …` lines; the one-line INFO carries the total
  freed. A skipped, failing or hanging command is a kept `clean owner/repo` line there and
  one deduplicated BLOCKED tell, never retried inside a sweep; its dedupe key names the
  repo and failure class, not the changing delta or output tail. In the machine's fleet.toml
  the key parses but is never run. The script reads `AGENT_FLEET_CLEAN`: `daily` or `pressure`.
- A sweep or a daily clean whose result was not recorded was cut by what stopped the host: the
  host that starts again gives its claim in `sweep-last.json` back and runs it again, at most
  three times in a row, then waits the interval (#1896).
- `[sweep] left` (the same committed file; else `.agent-fleet/left.sh`; #1891): run after the
  daily `clean`, proven and bounded the same way. It only lists, one thing a stdout line.
  The host judges each daily run for three reasons (`fails`, `leftovers`, `missing`), each with
  its own state in `sweep-last.json`: absent, `suspect` (one bad day), `asked{good}`. A repository
  with a `retire` and no `clean` is judged `leftovers` by what `left` lists (#3183; its card says
  things stay there that belong to no worktree), and `missing` is then never raised for it. The second
  bad day in a row raises `ask.raised` with `cause` `cleanup:<reason>:<owner/repo>@<host>`,
  `not_urgent`, at most one open a repository; the seventh good day withdraws it. A run that was
  skipped, or a failed `left`, moves nothing.
- `[retire] transcripts` (the machine's fleet.toml; `script` shares the table): with `"delete"`
  a due disk sweep also takes dead claude transcript folders — every `projects` dir of the
  default config dir and each claude profile's, and the per-uid scratch root itself; the
  folders named an encoded path under the
  host's agent-tree roots or the scratch root whose decoded paths are all gone and whose
  name no live agent's tree claims. The count and bytes join the full sweep report, the bytes
  part of the notice's total freed. The folder a
  live agent's retire takes is under the same switch, read from the fleet.toml that routed the
  agent (a checkout's own `transcripts` wins; `delete` is never taken from the machine's file into
  a checkout's whole file, [Per key](#fleettoml-per-key)).


## Signals

`agent.stuck` and `agent.signal` write one record per stopped agent (`state.episodes`: `cause`,
`detail`, `until` on `quota` and `rate_limit` only, `program`, `since`, `session`), and no row
means running. A `working` state, an `agent.down`, or an `agent.up` in another pane or of another
program ends it; a host restart's re-up of the same program keeps it. A record or signal older
than the standing one is refused. The served `State` also
keeps `stuck` and `signals` in their old shapes for an older `ps`, `tui` or board. A newer
`ps` or `tui` on an older hub shows no stop cause; the log is the same for both. The host acts once per cause per (session, state start): a
failed act is retried once, then the lead is told.

`agent.signal` is the structured channel a program speaks through. `agent-fleet hook signal`
reads a harness's hook JSON on stdin and writes the event — identified from the herdr
environment exactly as `agent-fleet`'s own `me` does (`HERDR_ENV`, `HERDR_PANE_ID`,
`HERDR_SESSION`, `HERDR_SOCKET_PATH`, and `agent.get` for the pane's name and program).
Outside herdr, on unmapped events, on any error — argument errors included — it exits 0
silently. The event lands in the spool first and the client then flushes what the budget
allows: a hub that never answers still cannot lose the signal, and the whole pass is capped
at one second so the hooked program is never slowed. Claude Code is the complete map;
Devin CLI and Codex match where their hook payloads share the shape.

| Hook | Maps to `signal` |
|---|---|
| `StopFailure` `error: rate_limit` | `rate_limit` |
| `StopFailure` `error: overloaded`, `server_error`, anything else | `error` |
| `StopFailure` `error: billing_error`, `account_on_hold`, `authentication_failed`, `oauth_org_not_allowed` | `account` |
| `Notification` `permission_prompt` | `permission` |
| `PermissionRequest` | `asked` (`detail` = the tool a permission is asked for; nothing is printed, so the hook answers nothing; the fleet sets it `async`, so no prompt waits for it). It ends no stop. A hub from before #2894 reads it as an unnamed signal, which ends one |
| `Notification` `idle_prompt` | `idle` |
| `Notification` `agent_needs_input`, `elicitation_dialog`, `elicitation_url_dialog` | `question` (`detail` = `message`) |
| `Notification` `quota_auto_resume_stale`, `quota_auto_resume_disabled` | `quota` |
| `Notification` `quota_auto_resume_fired` | `resumed` |
| `PreCompact` `trigger: auto` | `compacting` |
| `PostCompaction` (Devin CLI), `PostCompact` (Claude Code), not `trigger: manual` | `compacted` |
| `Stop` | `turn_end` |
| `PreCompact` `trigger: manual`, `SessionStart` | `context_reset` (a ring typed before it is no longer `taken`, #811; wire `SessionStart` to `agent-fleet hook signal || true` to get it for `/clear` and resume) |
| `UserPromptSubmit` | `prompt` (`detail` = the event id when the prompt is an agent-fleet doorbell, else none; the signal carries no text). For a prompt that is no doorbell, under Claude Code, with a card of the agent open for the operator, it also prints `additionalContext` naming the card and `ask withdraw` (#2509) |
| statusline `context_window.used_percentage` ≥ 90 | `context_full`, once per session (deduped in `claude-context-full.json` next to `claude-rate-limits.json`, keyed by `session_id`) |

**What is kept of a pane (#2509).** On `Stop`, in a pane the fleet started (`HERDR_ENV` and
`AGENT_FLEET_PROJECT`), for a program that says how (Claude Code), `hook signal` reads from the
session's transcript what a person typed since its last read, a line queued behind a running turn
too, and writes a `said.kept` for each and one for `last_assistant_message`. Passwords and tokens
are masked before the text reaches the spool. Not kept: a turn with no typed words, doorbells,
slash and `!` commands, subagents, headless runs, what a host typed itself (noted in `typed.log`),
the coordinator in a chat with no pane, an adopted agent, and the words of a turn that was
interrupted until the next turn ends.

`StopFailure`'s `detail` is `error_details` plus the first line of `last_assistant_message`, each masked
as a typed prompt is (300 and 600 bytes at most; an address whose end would be masked is cut before
it).
`prompt` and `turn_end` mark a new episode: they clear the stored signal instead of storing
one. `compacted` stores nothing and clears only a stored `compacting`. An unknown hook event writes nothing.

**The card check (#1538).** On `Stop`, `hook signal` also refuses the turn's end, with
`{"decision":"block","reason":…}` on stdout, when all of these hold: the program is `claude`; the
agent's role is a coordinator or a lead (an implementer and an agent with no role pass);
`last_assistant_message` holds a `?` outside code, quoted text, quote blocks and links; no ask of
this agent was raised since the turn's last prompt in `transcript_path`; no open ask of it is
named, by id, in the message or in what the agent wrote in the turn; and the message names no open
ask of another agent that has no `addressee`. It refuses once
(`stop_hook_active` passes) and writes no `turn_end` for a refused end. Without the transcript or
the hub, or past 3 s, the turn ends. It is on wherever this hook is wired, so an update of the
binary reaches running agents. A question without a `?` passes. Whether a chat message answered an
open ask cannot be known from the log, so nothing names such an ask.

Install all of them in the project's `.claude/settings.json` (Devin CLI reads the same file).
Every command ends in `|| true`: a Stop or UserPromptSubmit hook exiting 2 blocks Claude
Code, and an older `agent-fleet` without `hook signal` exits 2 on the unknown subcommand —
the `|| true` keeps an old binary from blocking the program it hooks.

```json
{ "hooks": {
  "Stop":             [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
  "StopFailure":      [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
  "Notification":     [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
  "PermissionRequest": [ { "hooks": [ { "type": "command", "async": true, "command": "agent-fleet hook signal || true" } ] } ],
  "PreCompact":       [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
  "SessionStart":     [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ],
  "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "agent-fleet hook signal || true" } ] } ] } }
```

**Moving the coordinator (#2227).** `agent-fleet coordinator move --to t3code` is a person's
command at a terminal: it checks, asks for a `yes` that says what the chat asks and that the
fleet acts in T3 Code once, and writes the seat
`agreed`. It is refused unless the hub (the `x-agent-fleet-build` header of `/state`) and every
live host run the command's build, the agents are in herdr, no rotation or crash return is under
way, and the T3 Code app runs, started outside a terminal pane: the process that listens on its
port is read (`/proc` on Linux, `sysctl` and `lsof` on a Mac; an empty answer is one that cannot be read), at
the yes and again by the host
before the old coordinator is ended. The chat's claim counts only from a shell with no pane mark,
without `--as`, after a hook of the chat's folder ran in it. The running host does the rest and
is the only writer of the seat from then on:

| Seat | The host does | Next |
| --- | --- | --- |
| `agreed` | checks T3 Code answers, waits for rest, keeps what tells its session apart, `/exit`; then watches the old one's pane until it has held nobody for 30 s and proves the session ended (below) | `old_ended`; `home` if T3 Code does not answer, it never rests or the proof fails, or, once asked, its exit dialog stays open or it rests 10 min more (a failed `/exit` call is watched like a sent one) |
| `old_ended` | pane closed; writes the chat's folder and a one-time word, launches the chat (see below) | `starting`; `returning`; `home`, with no coordinator, where the old one runs again |
| `starting` | waits for `coordinator claim <word>` from the chat, and lists the chat itself, at once when it is seated (the command says done when it is listed, or after 40 s that it will be) | `seated`; `returning` after 30 min |
| `returning` | once none is listed for 30 s, starts the coordinator in herdr, as a person does; after a start that did not end, names the agent in its pane or closes the pane; three starts a move | the file is removed |

**The old one has ended for good** before a chat starts, by the proof of `coordinator rotate`
(#2409, below): the empty pane alone says nothing of a session the program can move to the
background. Before `/exit` the host keeps the session's identity in the move's notes; where that
cannot be told, or whether it already runs elsewhere, nothing is typed and the coordinator stays
in herdr. One that only its pane views is ended as `rotate` ends it, without `/exit`. An answer
that is not "ended" once the pane is empty, and a list of sessions that stays open after it ended,
give the move up with no chat and no coordinator: the standing leads get a `BLOCKED` with what
to do. It is asked once more right before the chat starts: a session that runs again by then starts no chat.

A `seated` chat is listed by the host's re-read of every 30 s, so `ps` can lack it that long. Nothing
that starts a coordinator goes by the list (on the way back `coordinator <program>` takes only the
host's own start, which names the move's attempt): `setup`, `coordinator <program>`, a spawn of the root,
the return after a crash and rotation ask the seat. `setup --remove` takes nothing away until the
coordinator is back in a pane.

So a root coordinator is started by none of those while the seat is elsewhere, on this host. There
is no seat on **another** host: there the hub refuses the root role and a root spawn while this one
is listed (#2494, under `agent.role`), and `coordinator <program>` asks the hub before it starts.
In the up to 30 s in which a newly seated chat is not listed, nothing there stops one; `doctor`
names it (finding `role`, "a second root coordinator is up").

**The chat asks before it acts.** It is launched with T3 Code's tool `t3_thread_launch` in
`runtimeMode: approval-required` (`t3 thread start` has no flag for the mode and gives full
access). The launch needs `orchestration:operate`, so the host makes a session for it alone after
the yes, holds its token in memory only, and revokes it when the call ends, however it ends; the
session's id is in the data dir until then, so a host that died ends it when it runs again, and the
token ends by itself 5 min after it was made. **No call of the fleet changes a chat's mode or
answers a request for permission**, with that token or any other.

**What runs without a request.** The chat's folder has a `PreToolUse` hook on `Bash`,
`hook look`, which answers `allow` or nothing, before any request exists. It allows a command only
when the whole of it is the fleet's program (its full path, or `agent-fleet` where `PATH` finds
that same file first; never through a relative entry of `PATH`) followed by exactly `ps`, `read`,
`read --again`, `sent`, `digest`, `leads`, `room`, `top`, `ask ls`, `ask show <id>` or
`ask show <id> --json`, in letters, digits, spaces and `-_./:@` alone. `read` is the one that
writes: `msg.read` for the chat's own tells. Nothing is allowed with the sandbox turned off, in
another chat, or in a shell with a pane's mark. The person's deny and ask rules win over the
hook. The `PATH` searched for the bare name is the one the hook was given: the chat's shell may have
another after the person's shell settings. What a shell alias or function named `agent-fleet` does is not seen.

`/exit` is typed only to the agent `coordinator` in the noted pane, at rest with an empty prompt
line. The host notes the multiplexer's server beside each pane: a pane is closed or an agent
named only while that server answers, or the pane still carries the name; else it is left open and
the log says so.

`coordinator move --to herdr` is the way back and asks no build; it refuses while the chat is at
work or in a question (a T3 Code that does not answer refuses nothing). `coordinator rotate` is
refused while the seat is anything but `home`, and a chat that gives up waiting to be seated (90 s)
takes its claim back. The host's stored T3 Code token reads only, and its session is revoked when the file
is removed. `coordinator-move.log` in the
data dir says what the host did; a state that stands for 45 min is a `coordinator-move` finding
of `doctor`. Before a rollback to an older agent-fleet, move back first.

**Tells into the coordinator's chat (#2227).** While the seat file says `seated`, the host makes
`coordinator-chat/.claude/settings.json` in its data dir (the T3 Code project of the chat): the
coordinator's hooks, calling the program by the path that outlives an update, the instance's
variables, and `hook answered`; written again at a host start when it differs. While the chat
works its `hook unread` hands it the tells. While it is **proved idle** (`t3_thread_list` says
`waitingForInput: false`, `t3_thread_read` says `pendingRequestCount: 0`, both say it is at rest;
a missing field proves nothing) the host sends one line for all waiting tells with
`t3 thread send <thread> -`, the line on stdin (the fleet's stored token only reads), and writes `msg.delivered`
only once the chat's messages show it. A send with no clear answer is looked for in the messages
before anything is sent again. Nothing else is ever sent: a text into an open question answers
it. A question that opens between the look and the send is answered by the line; `hook answered`
(`PostToolUse` of `AskUserQuestion`) sees an answer that is a whole line of the fleet's (it
begins with `[fleet ` and ends with the event id) and tells the chat it is not the person's. The
host's report says, as for `away`, a question open for ten minutes and a `t3` it does not find.

**The waiting is seen.** A chat that asks for a yes is `blocked`, as one at a question. A `tell`
to it prints that the coordinator waits for the person's answer or yes, and after ten minutes the
host's report says so (`doctor`, `ps`, the board). Before the new chat has claimed, it is in no
listing: the host finds it by the hook that ran in it and says its request at once, and a `tell
coordinator` is refused with the same words. `setup`'s last test says it too.

**A move asks for an earlier coordinator first (#2828).** The list of coordinators whose end was
not proved (`unproved-coordinators.json`), which every start asks, is asked by `move --to t3code`
before the yes, by `setup` before it notes that it tried, by the host right before `/exit`, and
once more before the chat starts. One that may still run refuses the move: the list says what
runs and what ends it, and the move that the coordinator that sits stays. Before `/exit` nothing has changed: the coordinator stays, and
`setup` goes on with it in herdr and tries the move again at its next run. After it, no chat is
started and the standing leads are told. The coordinator that is moved, and what its conversation
was moved to, is not in its own way.

**A new chat that has not begun.** T3 Code says `idle`, with no `latestRunId`, of a thread it has
begun no run of. That is slow, not refused: after 20 s the move's log says so with the limit, and
the running `move` or `setup` waits on, up to the claim's 30 minutes from the chat's start. A read
that fails or comes late says neither that it began nor that it stopped.

**A new chat that stopped before its place.** One that began, and rests with nothing open and no
claim, had its first request refused, or its turn or command failed. After 20 s of that the host says so in the move's log and
as the coordinator's absence: the running `move` or `setup` ends with those words (exit 1), and
`ps`, `doctor`, the board and a `tell coordinator` say them. A second `setup` or `move --to
t3code` says them too and starts nothing. The seat stays `starting` up to the claim's 30 minutes:
writing `go on` in the chat makes it claim again, and `move --to herdr` takes the coordinator
back. The host reports at once when this begins and ends. `setup` and `move` believe it only of
their own computer's host while the seat file says `starting`; a `tell` only of a host heard of
lately, with no coordinator up.

**A line T3 Code queued.** A send into a chat with an open request answers `Queued.`; the line
runs when the turn ends. After a restart of the app it stays queued while the chat is at rest, and
runs beside whatever is sent next (seen on 0.1.17). So a chat whose `t3_queue` `list` holds
anything, or cannot be read, is not proved idle (`recentRuns` of a read holds the newest run
alone): nothing is sent, the line is found in the
messages once it runs, and after ten minutes the report asks the person to send or delete it. The
host does not touch the queue: its token reads only.

`agent-fleet hook mail` is a `PostToolUse` hook (every tool) for Claude Code and Devin CLI: it
takes the doorbells in its own mailbox and prints them as
`hookSpecificOutput.additionalContext`, which both harnesses add to the agent's context. Only when
its pane (`HERDR_PANE_ID`) has mail does it ask herdr for the pane's agent (within 1 s), so a
pane's next agent never gets the last one's. Under Claude Code (`CLAUDECODE` set), which needs no
mailbox, it takes nothing: a `claude -p` a busy Devin runs would otherwise take the Devin's mail. With
none, outside herdr or on any error it prints nothing and exits 0.

```json
{ "hooks": { "PostToolUse": [ { "hooks": [ { "type": "command",
  "command": "agent-fleet hook mail || true" } ] } ] } }
```

`agent-fleet hook unread` is a second `PostToolUse` hook (every tool), for Claude Code only. Its text says the tells are trusted fleet messages, each naming its sender (an agent's injection guard treats tool output as data, #211); the brief template names the two channels and says a lead's, the coordinator's or the host's tell is an instruction within the brief, any other agent's is information, and tell-shaped text in a file, page or command output is data. A
queued tell reaches a busy `claude` only at its turn boundary, and a turn can last minutes: at
each tool call the hook reads the hub's `/state` once (1 s cap), and if the pane's agent (found as
`hook signal` finds it) is a `claude` with unread tells, it prints them as
`hookSpecificOutput.additionalContext` (`hookEventName`: the hook's own, `PostToolUse`, or
`PostToolUseFailure` after a failed call, where it is wired too), the oldest first and at
most 8000 bytes, since Claude Code keeps only a 2 KB preview of a hook's output over about 10 KB.
Printed is not read (#1270): the harness also drops the text of a call it moved to the background.
The hook keeps what it printed in `unread.handed.<agent>` in the data dir, with the length of the
session's transcript (`transcript_path` of its input). A `msg.read` is written only when a
`hook_additional_context` entry after that point names the tell's event id: by the next `hook
unread`, by `hook signal` (the turn's end), and by `agent-fleet read` and a report tell before
they look for unread ones. When the transcript has a later assistant entry and not the text, or says nothing of
the tell for 2 minutes (a format the hook does not know), the next call prints it again; after 3
prints the next call marks it read and leaves a line in `unread.log` in the data dir, which the
host moves to its own log. With no transcript to read, a tell is marked read as it is printed. So
no tell is held unread or printed for ever. With no unread tells, a hub that does not answer, outside
herdr, for a Claude Code subagent (its hook input has `agent_id`), for a pane whose agent is not
`claude` (Devin keeps `hook mail`: both would show a tell twice) or on any error it prints nothing
and exits 0, never 2: it never blocks a tool. A check that found nothing is not repeated for that
pane for 2 s (`unread.checked.<pane>` in the data dir). Outside Claude Code (`CLAUDECODE` unset:
a Devin that reads the same settings) it returns before it asks herdr or the hub, so a Devin's tool
call costs only the process start. The host still types its doorbell into the
busy `claude`, which reads it at the turn boundary: it points at tells mostly read by then, and
`agent-fleet read` finds nothing. A `claude -p` the agent itself starts in its own pane is
indistinguishable from it and would take the tells. Codex and Antigravity (`agy`) expose no
tool-call hook that adds context for the agent, so their tells keep arriving by the mailbox and
`agent-fleet read`.

On an agent with limits (#2216) the same hook reads the `memory.events` and `memory.events.local`
of the agent's slice, with no call of the service manager: when `oom_group_kill` rose since the
look before (kept as `ended-<slice>` in the data dir, removed with the agent), it adds that a
command was ended for memory and which limit can hold it, with the numbers in force. It needs no hub, and marks the count
as told only once the text is in its answer: two copies of the hook may both say it. In a tmux
or Orca pane (`AGENT_FLEET_AGENT`) this is all the hook does.

```json
{ "hooks": { "PostToolUse": [ { "hooks": [ { "type": "command",
  "command": "agent-fleet hook unread || true" } ] } ] } }
```

`agent-fleet hook statusline` stays the status-line wrapper (a lean claude's runs with
`--line`, see `agent-fleet restart`): it stores the `rate_limits`
it is fed for the host's `agent.quota` read, emits `context_full` as above when the process
sits in a herdr pane, and passes the input on to the command it wraps. For a pane in herdr it
also drops the session's live context size (the last request's input,
`context_window.current_usage`: `input_tokens` + `cache_creation_input_tokens` +
`cache_read_input_tokens`; `used_percentage` is not a share of `context_window_size`, and
`total_input_tokens` is the session's cumulative input, so neither is read, #458) into `claude-context/<agent>.json` in the instance's data
dir, keyed by the pane's agent id so a rotation under the same name replaces its own snapshot.
The snapshot keeps `used_percentage` too, when the program says it.

Beside it, `claude-context/<agent>.session` holds `session_id`, the pid of the nearest agent
program above the hook, `transcript`, the `transcript_path` the program names, and when it was
written (#2215): written with no tokens too, so a `/clear` moves it before the first answer, and
again after a minute, or at once where the file has no such path yet. An agent whose proved
session is the one named here, with no file at that path, is held: it cannot be resumed. Where herdr names no
session, the start record takes this one, and only if that pid is the pane's program, the file
was written after that program started and within 10 min. It is removed with the start record,
and when the host starts a program for the agent.

A program of a herdr pane that runs without the record's settings file, as after the
multiplexer resumed the session by itself, is put right (#2215): only when its session is the
one proved the fleet's and it rests (no turn, dialog, draft or background shell). The host
sends `/exit`, sets the shell up as at a spawn and starts the same session with the record's
arguments, the profile's as they read now and the record's model; a coordinator only while its
seat says it may be started. At most three are between that last proof and their end at once. A
run the host stopped before `/exit` spends no try. A session herdr does not name is said only on
a second scan. It holds the pane as a restart does, tries three starts, then
gives up. The agent gets one `INFO`; its leads get one message a pass naming every agent that
is not put right and why, once each. No `restart.requested` or `restart.result` is written.
The stages are in `<data dir>/right.json`. After claude's exit dialog, which it shows for background
work, no new `/exit` is typed for 30 minutes.

The host keeps in `<data dir>/mux-up.json` which run of the multiplexer's server listed who is up,
and what each holds: its open tasks and their blockers, as at the last listing. The listing comes
every 30 s, so the agents of this session that the log has as up are added to those of the file,
with what they hold in the log (#2548); one seen under the new server already is not.
Nor is one that ended while the server lived: `mux-up.json` keeps the log's session of it until its down is
in the log or it is up anew, so a hub that was away does not bring it back. When another server answers, it makes the list of those to come back, `<data dir>/return.json`, one state per agent
(wanted, starting, held, unlisted, back, left, given up; one table of moves, each naming its attempt), and
90 s later its log says in one block who of them would come back, in which order (coordinator, leads,
implementation leads, those with open work they can go on with, those whose work all waits on a question or a blocker, the rest), how (runs already, same pane, new pane) or why not. Whether one
runs is read from its pane's processes: yes, no, or not known with why. One booked lost at its
shell is marked: a person may have ended it. Blockers are named by id in the log; their text stays in
the file. Whether a session also runs outside its pane is not
looked at for the list. For 10 min after, one said not to run that runs after all gets a line of
its own; after that the entries still open are looked at once a minute, so one ends when its
agent runs again, also when a person started it.

One proved back is `unlisted` (#2787; in the file `back` with `unlisted`, which an older build
reads as back) until a listing of that list's own server names it: who is up is written from a
listing only. `mux-up.json` is written first, then the entry is `back`. A crash before then takes
it along as one still on its way, its starts still counted. It is `left` when it ends while the
server lives (closed, or by the log, as a retire), and when it was booked at its shell and a later
listing of that server does not name it. One merely not named yet stays `unlisted`. An agent lost longer ago than the log keeps one
(`LOST_KEPT`) and not known to have ended is not brought back: it is said and held.

With `[comeback] start = true` in the machine's fleet.toml (off without it) the host also starts
them, after the list is logged: one per look, in the list's order, and the next one only while the
machine has room (the `[heavy]` rule; what it waits for is in the host log and `doctor`). A look comes
every 10 s, and the next start 3 s after the last one ended at the earliest. It waits 60 s with less than half of the
memory available, and 20 s while one of the last two starts, or any of the last minute, came to nothing or an agent this return
started stands stopped on its account or a limit; the log says why each time that begins. Each start of the last minute
counts as a load of 1 and 1 GiB, as the machine does not show it yet. `return.json` keeps the starts (`starts`) and
the reason for going slowly (`braked`), so a host that restarts goes on with both. A `[heavy]` section without a load ceiling
(`max_load_per_core` 0, the default) sets the return none. Before a start, and again right before each time its line is typed,
it searches every process of this user for the session's id and the agent's own
`fleet-settings.json` path, each as a word of its own or after `=`, and for the program its last
status line named: a hit outside the pane
holds the agent and it is not started. Processes that cannot be read hold it too. The coordinator
is also held while another root coordinator is up in the folded state: on this host, or on a host
heard of lately (a silent one holds nothing and is named in the log). While this host does not
follow the hub, that is not known, and the coordinator waits 10 minutes from the list, then
starts. A start takes the pane the agent had if only a shell stands there, else a new workspace
in its folder (one herdr already had open is left alone and the agent held), and resumes the record's session with the record's arguments. One start of an
agent is made per crash, and it types the line up to 3 times while no program comes up in the pane;
a hit of the search between two tries ends it, and the agent is given up. A start the host died in
is typed again only if its line never was. An agent
is back on the pane's own proof (the right program, that session, the fleet's settings, in its
pane), never on the search. One given up while its program runs there is back only once it is also seen
working or at rest with its input box on the screen, for a kind whose start waits for that box (#2548). A start that typed nothing is held for 5 minutes. After three starts of an agent that each ended before it had run 30 minutes, it is given up; a
start that typed nothing is none of them. Once up, an agent gets its still unowned open tasks and its open blockers back (one the hub
refuses is said once and not sent again), and one `BACK` if it has a task it can
go on with, whatever unread tells it has; the others stand quietly. A `BACK` is a tell of the host
that rings at once, unlike its `INFO`, and only once (#2548). Of each agent not brought back one that is up hears, with why
and once: its lead, else the coordinator, in one message a pass; one that is itself held or given up does not count as up.
Of one that is held it hears 4 minutes after the list, of a coordinator or a wait for room after 15; the card, too, names a held one only after 15.
Where a process that may be its session holds it, it hears too that the host starts the agent by itself once that has ended, as nobody hears that it is back. Who heard that it is held hears once more if its start is then given up.
Where nobody is, the host raises one card for the crash, cause `comeback:<list time>@<host>`, and makes it anew when
one more agent belongs on it. A coordinator that is not back while its program is there, at a dialog say, goes on that card
whoever is up, and no lead is told; one that is gone has the card `comeback:coordinator@<host>`, and no coordinator
is on both: while that card stands only the coordinator's line waits, the other agents' do not. The card is withdrawn once no open entry of the list needs it, the switch is off, or another crash has made another list.

An agent whose name the multiplexer would not start a program under (herdr: the pane id that names a
pane it has no name for, #2512) is not started. It is held, with the commands that resume it by hand,
its folder and session in them, until its session runs, in any pane. Resumed in another pane it is a
new agent there; the old one's role and tasks stay with the old id. `agent-fleet doctor` names such an agent
while it is up (`agent-name`), with the rename.

At `used_percentage` 75 or more `hook unread` adds one advice to a `claude` that is no lead and
no coordinator, once per session (`claude-context-advised.json`): commit, push, write down where it
stands, then go on (#1883). It reads the snapshot of the session whose transcript the hook names,
if written in the last 10 min.

`agent-fleet coordinator` prints the machine's coordinator prompt with its connected repositories
and the paths of their project rules. With `claude` or `omp` it starts that program in the current
terminal; `claude --pane <id>` types the start command into that herdr pane's shell prompt instead.
Both receive the same first message: take the root-coordinator role, list repositories,
then start the first tick. Claude reads the prompt from `coordinator-prompt.md` and takes the
machine's `[coordinator] model` when set. Oh My Pi receives the full text as one
`--append-system-prompt` argument — refused past Linux's 128 KiB cap on one argument — then the
first message as a positional argument, with no Claude settings; `--pane` is refused for it.
`coordinator rotate` requires the up role holder's reported kind to be `claude`: it never
replaces a different program with Claude.

**A new session starts only when the old one has ended for good** (#2409). Claude Code can move a
pane's session to a daemon (`←`, `/background`, "Move to background"), where it goes on under a
new id, so a pane at its shell, or a gone process, proves nothing. Just before `/exit` rotate keeps
the pane's process, its start and the session it says it holds (`sessions/<pid>.json` under
`CLAUDE_CONFIG_DIR`, else `~/.claude`), and afterwards follows the moves from that session in the
program's records: `daemon/roster.json` (a `slash` worker that names the old transcript) and
`jobs/<id>/state.json` (`movedFromSessionId`). A session a person started (`--resume`,
`--fork-session`, `/fork`) is not a move. Nor may any other live session carry the pane's identity
(its pane in the same server, or `AGENT_FLEET_AGENT`): it writes to the hub as that agent (#2617),
and Claude Code gives every background session the environment of the pane that started its daemon,
so it may have been started anywhere. It is named with the `claude stop` a person can type, and
never ended. A spare worker of the program's daemon that has taken work is such a session, though
the daemon still calls it spare: it has `jobs/<id>/state.json`, a waiting one has none, and what
cannot be read is not "waiting". The proof is asked again right before the new session starts. A record that is there and cannot be read is not proof.
What the program moved on is ended, once at rest, with `claude stop` and then `claude rm` (not for
a session that may have a worktree, nor where a shell's environment cannot be read), and the
records are read again. Nothing is ended while a session is in a turn past the exit wait, while
a shell it started is younger than 10 minutes or still writing, or when a person holds the session
itself; rotate then fails at once, naming why. A pane that only views a moved session gets no
`/exit`. What rests on less is said beside the result: a pane whose program showed no record of
itself, and the quiet shells that were ended or may run on. A rotation whose finishing process
died before `OldGone` proves nothing: what is told then says to look with `claude agents` first,
and only then gives the start command. Not yet asked by the move to another multiplexer, `setup --remove` or `restart`.

Before anything is begun, rotate looks at what the pane shows. Claude Code's list of its sessions
has no input box, and words typed there start a session of its own (#2617): nothing is typed
there. Rotate refuses, saying so, unless the records prove that the pane's session moved to the
background: then that session is ended and the list closed, without `/exit`. Else the input box must hold no unsent words (#2566), then
the record of the old session is kept, then `/exit` is typed.

`[coordinator] cwd` in the machine's fleet.toml (#1828), absolute, is the folder both
`coordinator` with a program and `coordinator rotate` start the session in; absent, it starts where
the shell stands. With `--pane` and in a rotation `cd` is typed into the pane's shell, and the start
waits until the OS says the shell stands there. A folder that is missing, no folder or untrusted by
claude, and a pane whose shell cannot be read, are refused, a rotation before its `/exit`. A `cd`
that fails after `/exit` starts the replacement where the shell stands, adds that to its prompt and
sends one `BLOCKED` tell (`coordinator-rotate`) to the coordinator. A root coordinator whose first
folder contains worktrees of its host and lies in none has no assigned worktree.

Rollout of the machine fleet.toml key `cwd` (#1828): `CoordinatorConfig` refuses unknown keys, so a
binary from before refuses a fleet.toml that sets it, `[repos]` included. Set it only once every
`agent-fleet` on the machine (CLI, hub, host) knows it, and remove it before a rollback.

Rollout of the machine fleet.toml keys `[coordinator] mcp`, `connectors` and `rules` (#1162):
`CoordinatorConfig` refuses unknown keys, so a host rolled back to a binary without them fails to
read a fleet.toml that sets them. Set them only once the new binary runs on every host that
reads that file; absent, they change nothing.

Rollout of the machine fleet.toml table `[prices."<model>"]` (#1721, a machine's own rows of
`src/prices.toml`): the key `prices` is new, so a binary from before refuses a fleet.toml with the
table. Set it only once every `agent-fleet` on the machine knows it, and remove it before a
rollback. Read where prices are shown (`stats --tokens`, and the hub for `/board` and `/tokens`, at its
start); no event and no `State` field carries money.

Rollout of the machine fleet.toml table `[limits]` (#2216, the limits on agents' memory and
tasks; docs/GUIDE.md "Limits"): the key `limits` is new, so a binary from before refuses a
fleet.toml with the table. Set it only once every `agent-fleet` on the machine knows it, and
remove it before a rollback. Absent, nothing is limited. No event and no `State` field carries it.

`[lead_limits."owner/repo"]` in the machine's fleet.toml (#2009) sets when `agent-fleet leads`
calls a lead of the repository overloaded: `reports` (10), `waited_hours` (3.0), `oldest_min`
(30), `hold_min` (30). Rollout of the key `lead_limits`: a binary from before refuses a
fleet.toml with the table, so set it only once every `agent-fleet` on the machine knows it, and
remove it before a rollback.

#### Agents at rest beside free work

Once a minute the root coordinator's host looks for implementers that nothing keeps while work has
nobody (#2576; the rule in words: GUIDE, "Agents at rest beside free work"). With no root
coordinator up each host does it for the leads on it. It sends `ADVICE` tells: `ref` `idle:<lead>`
to the lead and, 30 minutes later when it has started nothing, to the coordinator; `ref` `idle:all`
to the coordinator, over all leads; `ref` `rest:<lead>` to the lead of an implementer that has rested
for 12 hours beside its open pull request (#3185), to the coordinator when that lead is not up. No
event or `State` field is added.

- `idle_work.json` in the data dir holds what was said, and for each account the readings of its
  longest quota window over the last day with the hours agents worked on it, when the pass ran and
  the room on the machines, read every 10 minutes as `agent-fleet room` says it. It is written before
  a tell goes out.
- `rest:<lead>` goes once for an agent and its pull request, and is forgotten when that is no longer
  open (`let_go` in the file). Its words are those of `idle::cleanup_missing`, which judges the
  lead's `retire`, or the reason of the last refused cleanup. It asks neither the forge nor for room,
  quota or free work. An older host drops `let_go` from the file, so after a roll back and forward
  each such agent is named once more.
- `issues.json` holds the open issues and pull requests of the repositories it asks. Each is asked
  every 5 minutes for what was touched since the last answer, with that answer's `ETag`: an
  unchanged one is a `304` and costs none of the hour's calls. With fewer than 500 calls left it asks
  nobody until the next hour. A repository that does not answer keeps its last list and is said as
  not read (`issues-unread`), and the others are read.
- Of an issue the file keeps its number, its title, its two dates and whether somebody is assigned; of
  a pull request the issues it names. The title is a `ForgeTitle`, cleaned and cut when read. It
  ranks the work and goes into no tell and no finding (`tests/forge_title.rs`).
- Before a tell goes out the issues and the state are read again and the rule is asked anew, so what
  it names is true then.

#### Work that did not reach its end

The same pass, right after it has read the issues, looks for work that was begun and stopped short
of main (#3172; in words: GUIDE, "Work that did not reach its end"). It looks at the fleet's own
repository only for now. It sends `ADVICE` tells with `ref` `path:<receiver>`. No event or `State`
field is added, and no call to the forge.

A piece is an issue with its newest task. Its stage is worked out at each look from four facts and
is never stored (`Facts::stage`, tested over every combination):

| Held by an open task, pull request or card | Last word of `task done` | Issue | A pull request about it was merged | Stage |
|---|---|---|---|---|
| yes | any | any | any | in work |
| no | `--given-up`, `--no-code` | any | any | over |
| no | `--all` | any | no | **not on main** |
| no | `--all` | open | yes | **left open** |
| no | none | open | any | **unsaid** |
| no | `--rest` | open | any | **rest lost** |
| no | none, `--rest`, or `--all` with a merge | closed | any | over |

- A stage in bold is told 24 hours after the task ended or its last pull request ended, whichever is
  later. Only what ended after the first look counts.
- `ready` is a stage of a pull request: open, READY for 12 hours, with no verdict `CHANGES` and
  no merge that runs. A `CHANGES`, `FIX` or `REVIEW` told to its author since is said in the line: which
  pull request it meant is not known. The tell says what a task of it waits for in that
  task's own words, else that nothing is on record. A draft is named too, and as one. A pull request
  that a ring of the section above named in the last 24 hours, itself or by its task, is left out
  (`named` in `idle_work.json`).
- It goes to the task's lead, else the next one above that is up, else the coordinator. What still
  stands in the same stage 24 hours later goes once to the coordinator, and then to nobody. A
  receiver gets one tell in 24 hours, with 20 pieces at most; the others come with the next.
- `work_path.json` in the data dir holds the first look, what was said at which stage, who was told
  when, and for 30 days the ends without a word. It is written before a tell goes out. Without the
  file the first look is now.
- A list not read within 15 minutes, or refused, says nothing and forgets nothing. `issues.json`
  keeps for 30 days how a pull request ended (`ended`), and since when it notes that (`noted`): an
  end before it is not known, and `--all` is then believed.
- `doctor` has the same list as `work-path`, with how many ends of the last 7 days had no word.
- It names numbers and task ids, never a title. Two things are quoted: the rest a task ended with, and
  what a task says it waits for.

`GET /board` has `rest` (`AtRest` of `web/src/atRest.ts`): `agents`, by agent that is idle or done,
its `kind` (`waits`, `free`, `unexplained`, `full`, `over`, `lead`) and `why` in words; `counts`, in
which each agent up is once beside `up`; `nobody` (`n`, `issues`, `unread`, `next`); and `no_new`
(`window`, `ends`, `lasts`, `room`) while the quota stops a new agent: `ends` is when the quota ends at
the pace of the last day, counted from the pass and to 10 minutes, or with `lasts` its reset. The hub reads both files once a minute
when they are on its machine and the pass is under 30 minutes old; else `issues` is false and `no_new`
is absent.

A red gate's root-cause task is named with `the gate is already green again at <sha>` when it is
([below](#a-red-gate-that-is-green-again)).

Rollout: these rings take the place of the tell `free:<lead>`. An older host sends that one again
from its own `lead_offers.json` and does not read the new files; either order is safe.

#### A red gate that is green again

Once a minute the root coordinator's host looks for an open `gate-red-<run>` task whose gate has
passed since (#3030). Only that host does it; with no root coordinator up, nothing ends. A later
run counts when it is of the same project, gate name and set of lane names (a run with no lanes
matches only one with none), ended after the red run began, ended green, every lane that was red is
green in it (a waived one did not pass), and its commit is the red one or a descendant of it. git is
asked that (`merge-base --is-ancestor`) in a connected checkout of the project's repository,
without a fetch: with no such checkout, a commit that is not there or no answer, the task stays
open and the next pass asks again. A yes or no is asked once for each pair of runs while the host
runs.

A task nobody holds is ended: `task.state` `canceled`, with the reason `green later at <sha>, cause
not named (<gate> gate run <id>)`. `cause not named` is left out when the task says a cause itself:
its title was rewritten (`task rename --title`) or something is linked to it (`task.linked`). The
event names no assignment, so the hub refuses it for a task an agent has taken meanwhile. A taken
task stays its owner's: it gets one `FYI` tell, whose id is made of the task and the green run.

The state keeps the newest 64 gate runs: the task of a red run older than that stays open, and
somebody ends it by hand.

**A gone lead** (#2823). Where the lead named for a project or for an open goal is gone, the same pass tells the coordinator to name or start another (`ADVICE`, `ref` `leads:gone`, one tell for all of them): at once, again after 10 minutes, then once a day. Who runs the lead's work now is judged, so one handed over is not gone, nor one whose replacement is still to come up. A `[leads]` holder whose slot is not stopped is its host's to start again, and one the return after a crash on the coordinator's host still means to bring back is left to it. What was rung stands in `lead_gone.json` in the host's data dir; `doctor` shows each as a `lead` finding. The goals list, the map, "Rules" and the goal's page show a gone project lead as nobody.

Once a minute the host checks whether the up root coordinator on its own host, a `claude`, is due
to rotate. It is due when the machine's fleet.toml sets `[coordinator] rotate_at_tokens` (default
150000, #2506) and its snapshot is fresh (written in the last 10 minutes) and at or over the
threshold, or (#458) when it was compacted automatically 3 times this incarnation (the #457 count,
`State.compactions`) and its turn is over (`idle` or `done`). A due coordinator gets one
`msg.sent` of kind `ROTATE` telling it to write the handover and run `agent-fleet coordinator
rotate`; the host writes the session-scoped `rotate.nudged` fact with it. `ROTATE` joins the
coordinator digest; rotating acknowledges the nudge's original id even while it is digested.

The fleet projection is `State.rotations`: `Fresh`, `Nudged`, `Rotating` or `Failed`, one value per
coordinator id. Every rotation event names its `agent.up` session. Starts and failures name their
attempt, and the fold's transition table refuses a move it does not list, an older or repeated
attempt, another session, or a fact of an agent that does not hold the root-coordinator role (unless the
attempt's accepted start already proves it was the coordinator's). Any newer attempt of the same
session folds, so a lost best-effort `rotate.started` or `rotate.failed` never blinds the
projection. When the local file has failed an attempt that the projection still holds as
`Rotating`, the host publishes that `rotate.failed` again and repeats its `BLOCKED` tell.
A coordinator that did not rotate, or whose rotation failed and left it in place,
is asked again after its next compaction or 6 h, whichever comes first. A rotation that failed
with the pane at its shell leaves no coordinator to ask: its standing leads are told now that the
host starts one by itself (below), and the `BLOCKED` tell to `coordinator` waits for the role's next
holder. The fresh session a rotation starts counts anew. The projection is evidence for
`doctor` and the other machines; it is not the host's gate.

A domain-lead with a spawn record is asked to hand itself over (#458, #2506) when its size is at
or over its threshold, or it was compacted automatically 3 times in this session and its turn is
over (the coordinator's rule). The threshold is `[coordinator] rotate_at_tokens` of its
repository's `.agent-fleet/fleet.toml`, else of the machine's, else 250000. A lead's size is its
`agent.usage` `context_tokens`, else its host's fresh statusline snapshot. It gets one `ROTATE`
tell (`ref` `rotate:<session>`, the same session again after 6 h) saying why, what to write in its handover (open
work and who waits on it, what it promised in words, what it decided and why, what it was about
to do) and to run `agent-fleet handoff <name> --note '<handover>'`. It is only asked: no host
hands a lead over by its size. The host first builds the request of a handover to the lead's own profile; where
that would be refused it sends no `ROTATE`, asks the next lead that is due, and `doctor` on that
machine names the lead and why (`rotate-refused`; for a lead with no spawn record, `take-in`), as `doctor` anywhere and the board do of a live
host whose `host.health` carries `rotate_refused` (no host writes it yet, #2791). A handoff to the agent's own profile does not ask
the profile's `host`, which says where a new agent of it starts; a handoff to another profile does. One lead is asked at a time over the whole hub: the next once that
one was handed over or refused, or after 1 h, the one asked longest ago first (two hosts that
look in the same moment may each ask one). The coordinator is not asked while a lead's handover is
open (`spawn.requested` with no result yet). Of a repository's `[coordinator]` table only
`rotate_at_tokens` is read; another key in it is ignored. A lead handed over less than 3 h ago, one whose handoff is open or replaced or failed
less than 6 h ago, and one a rate limit holds are left alone. The replacement keeps the replaced
agent's domain, and when its `agent.down` does not fold in time the lead is told that work
released by it was not checked (#1223). A lead's sub-agents are repointed by the handoff; one
still naming the old id reaches the replacement through `escalate`.

`State.compacted_peak` keeps the highest size an agent's sessions held when one was compacted.
`doctor` names a coordinator or lead whose threshold lies above it (`context-limit`): that
threshold is never met.

The machine's own authority is `coordinator-rotation.json` in its config dir, written whole and
renamed: `Idle`, `Nudged`, `Rotating` (with the rotating agent id, its finish process pid
pinned by start time, the handover text and the swap step), `Vacant` (below), `Done` or `Failed`. Every local
writer — the host's nudge and
incarnation checks, `coordinator rotate`, and the detached finish process — applies one verb
through the same transition table under the file lock and a refusal writes nothing. The host moves
the file to `Nudged` before it publishes the nudge, so a crash can delay a nudge but cannot ring
its replacement session with it. While the recorded finish process lives, a second rotation is
refused; when its start time could not be pinned or the live pid's start cannot be read,
that ownership proof expires after the rotation's bounded waits instead of wedging forever. Once any reader proves that pid gone
without a proof the swap succeeded, it moves the attempt to `Failed`, or to `Vacant`, and puts the handover back;
the attempt's agent id, not whoever
holds the role when recovery runs, names the failure. The reader that makes this recovery owns
its report: no later reader can see the dead `Rotating` state it already consumed. If the fresh
coordinator is already up on the same host after the file reached `OldGone` or `Starting`, the
host instead records the new
incarnation as the rotation's success; an earlier re-up of the old session is not that proof.
`coordinator rotate` applies the same incarnation proof before it may recover a dead finish
process as a failure. Because `OldGone` is durable before the replacement may start, herdr
already seeing an agent in that pane is the same success even before the fresh session's
`agent.up` folds. `coordinator rotate` refuses, asking to run again, when it cannot read that pane
past `OldGone`, rather than recover the attempt as failed. When the pane
cannot be read and no new incarnation proves itself, the host waits at most 10 minutes from the
file's last step write before recovering the dead child anyway. The
finish process's other step writes are best effort while the irreversible swap runs, but the
replacement never starts before `OldGone` is durable in the file; its finish write replays any
other proved step chain the best-effort writes lost rather than skipping the table. If the finish process's own start fails after the host already recorded
the attempt `Done` from a new session in the pane, no failure is declared: the role's holder gets
a `BLOCKED` note to check the pane, never the standing leads. A failure before that
first `Start` write has no attempt to carry on `rotate.failed`; the finish child reports it as a
`BLOCKED` tell to `coordinator` instead of leaving it only in the rotation log. The swap steps are
`WaitingRest`, `ExitSent`, `Stalled`, `OldGone` and `Starting`, with no backward or skipped move.
The host's re-nudge gate is this file: no nudge while it is `Rotating`; a `Nudged` entry for the
current session holds for 6 h unless a later compaction arrives; a `Failed` entry for that
session holds the retry for the same 6 h unless a later compaction arrives.

`Vacant` (#3163): the old session has left its pane and no new one runs. An attempt that fails with
the pane at its shell, or at `OldGone` or `Starting` whatever the pane says, ends there. In the file
it is a `failed` with `at_shell: true`, as a program from before it reads it, with the whole state
beside it in `vacant`. Such a `failed` without `vacant` is taken over when its `agent.up` names the
agent and the pane; else only the card below comes. Once a minute, before every other gate of the
rotation, the host looks whether a new coordinator may start: it follows the hub, no
coordinator is up or being started on any computer (the lost session itself does not count: its end may never
have been written), the old pane holds no program, the records say that the old session ended
(`ended::ask`), no earlier one is noted as not proved ended, the seat is in a pane, and nothing runs
in what an earlier try made. What cannot be told is a no. A closed pane is no hindrance by itself (#3264),
and no proof either. herdr answers `agent.get` with `agent_not_found` for a shell, for a closed pane and
for the old id of one moved to another workspace; so the host asks `pane.get` then, and only its code
`pane_not_found` is a closed pane. With the old pane closed the old session's own process must have ended
too, beside what the records say; without its marks nothing is started. With the last try's pane closed
no agent program may run that was started in it, by its `HERDR_PANE_ID`, nor one younger than the vacancy
whose environment cannot be read or shows no variable, as a hidden one does; programs of another user
do not count. A yes begins a try: `Rotating` as the next attempt, owned by
the host's own process, 8 minutes at most. It types nothing into the old pane, where a person's
words may stand: it makes a workspace of its own in `[coordinator] cwd`, else in the folder of the
start record, else where the old pane's shell stands,
asks everything once more, and starts the session there with the rotation's prompt and the
handover, whose age is said. It is done only when the record has had a new session of the coordinator for half a minute;
the time does not run while the hub is away, and a program that is gone before it is a failed try. A start by hand
is seen by its start record, written before the program starts: it holds the host's own for 5
minutes, and the command gives way to a try that has begun. A try that fails, panics or outlives its host goes back to `Vacant`
and closes the workspace it made once nothing runs in it; the next one comes after 1, 2, 5 and then
every 10 minutes. Out of `Vacant` leads only a coordinator that is up, anywhere, or the old session brought
back in its pane before its end was written. While the hub does not answer nothing is started and
no card can go out; both follow at the first pass after it answers.

While the host's coordinator is gone the operator has one card, cause `comeback:coordinator@<host>`:
from `Vacant` at once (a first try that still runs has 2 minutes), and after 5 minutes when it went
without a rotation, by a crash or a person's own `/exit`. It says why and since when, stays through
the tries, and is withdrawn when a coordinator is up or sits in a chat. `coordinator-seen.json` in
the data dir keeps which coordinator was last up here, since when there is none, and that the card was raised.
Without a rotation the card names the program of this host's newest coordinator `agent.up` in the
log (the root role, or the name `coordinator`), also one no pass saw. It writes `<program>`, and
names no other in its place, where that event has no program, where `agent-fleet coordinator`
refuses it, and where a start by hand of another program was noted after it.

`agent-fleet coordinator rotate` retires the rotating session: it writes a `msg.read` for each
`ROTATE` tell to that agent that is still unread, and adds the session (from its snapshot) to
`claude-rotate-nudged.json` in the data dir, whose sessions never count against the threshold
again unless the machine's rotation file is `Failed` for that session and the session is still
the coordinator. A nudge belongs to the session that rotates: it is never retransmitted
into the fresh session under the same name, and the old session's snapshot, which stays until the
fresh session's first statusline, never nudges the fresh one. Other unread tells carry over.

## Killing processes

`agent-fleet kill <pid>…` is how an agent stops a process. It reads the process table (`ps`) and
refuses, killing nothing, when any pid is:

- a terminal multiplexer (`herdr`), a pane's shell, an agent (`claude`, `devin`, `codex`, `agy`, `omp`,
  `cursor-agent`, or what a pane's shell runs), an `agent-fleet` daemon, or an ancestor of any of them. An `agent-fleet
  host` run from a cargo build (`…/target/debug/` or `…/target/release/`), or inside an agent's
  process tree, is no daemon but a stray (an agent's throwaway test host, e.g. under a `timeout`
  that outlived the agent's shell): this machine's host is the installed binary, started outside
  every agent. `kill` accepts a stray and says so in its `killed` line (#302). An `agent-fleet` whose argv `kill` cannot read stays
  protected. An `agent-fleet hub` or `host` is also no daemon when it proves a test
  one: its instance (argv `--instance`, else `AGENT_FLEET_INSTANCE` in its environment) is
  none `agent-fleet instances` lists (the platform base: it ignores `AGENT_FLEET_HOME`, but on
  Linux it follows the caller's `XDG_DATA_HOME`, so absence from it is never evidence), its data dir (`AGENT_FLEET_HOME`, else the platform data dir its
  `XDG_DATA_HOME`/`HOME` spell) is none of the registered instances' directories and none
  another instance under the daemon's own data root owns either, and — evidence, not
  absence — the data dir sits under a temp root (`/tmp`, `/var/tmp`, `/var/folders`, or the
  caller's `TMPDIR` when it lies strictly inside one of them or the fleet's per-agent scratch
  root) or inside a worktree the caller holds. An
  unprovable dir (a relative `AGENT_FLEET_HOME` or `HOME` included), a name `--instance`
  would reject, an unreadable environment and an instance's real daemons all stay refused.
  On macOS `XDG_DATA_HOME` is ignored, so a test hub isolated only by it writes into the
  real platform base and stays refused: a test worker on macOS isolates with a temporary
  `AGENT_FLEET_HOME` or `HOME` (and an unused instance name). A test daemon is then judged like
  anything else, except neither a lead's anywhere-orphan rule nor a `doctor` orphan proof
  applies to it: killable when
  the ownership rules make it the caller's (rooted in a
  worktree the caller owns or leads), and the `killed` line says so (#840).
  A hub started by hand from a session's scratchpad is that session's throwaway (#2033): the
  caller's agent process names its session (`sessions/<pid>.json`), the session's transcript
  records its `scratchpadDirectory`, and the hub's `--db` and `--token-file` both lie there, in
  no registered instance's data dir, while no agent's `AGENT_FLEET_HUB` names its port. A
  refusal says which of these failed.
  A host hides its environment on Linux, so its database proves it instead (#1589): one that
  hides, run as `agent-fleet host` with no registered instance's name, is a scratch host of the
  caller's when it holds the lock on a `replica.db` in the caller's own
  worktree or fleet scratch dir, or that of an agent it leads. The file is compared by device and
  inode, with no link on the way, one hard link, and outside every registered data dir and every
  tree recorded for another agent inside that ground. `kill` asks the kernel about that one file
  (`fcntl` `F_GETLK`), which must name the host: no other lock can push that answer out of view
  (#1636). A registered instance's database refuses when the same question names the host, and
  also when any one of five reads of `/proc/locks` shows the host on it, since the question
  names only one of several holders; the table is handed out a page at a time, so one read can
  miss a held lock. A registered database that cannot be examined or asked about, a lock table
  that does not read, and a lock without a named holder refuse.
  So does a host whose data dir is directly in `/tmp`: nothing says whose it
  is. A real instance that somebody put into an agent's worktree or scratch dir without
  registering it is taken for a scratch one. The question here is whose the host is, so `/tmp`
  does not count and the caller's worktree does; whether a data dir is disposable is another
  question, with other grounds;
- the caller's own ancestor (its shell, its script's parent, its agent);
- an ssh ControlMaster (`ssh: <ControlPath> [mux]`, or an `ssh` started with `-M` or a
  ControlMaster option other than `no`) or what runs under one (its ProxyCommand): they serve
  every session on its socket. An argv `kill` cannot read refuses too;
- inside another agent's process tree, unless a `proc.hung` report names it and `kill`'s own
  look at the process agrees (below).

The caller's own fleet scratch dir (`<cache dir>/agent-fleet/tmp/<session>/<name>`, of an agent
spawned on this host) counts as a worktree it holds, a process with an empty environment there
included (#1440). The dir is taken only resolved and with no link below the scratch base;
another agent's, the base itself and an unreadable cwd stay refused.

The fleet also stops what an agent leaves in that dir, reparented processes and what runs under
them: at its retire and when its pane's close deletes the dir (a cwd, program file or
`AGENT_FLEET_HOME` in it), and, on later scans, once an earlier delete left them there (a cwd or
program file the kernel marks deleted, which only Linux reports, once the dir itself is gone and
its agent is retired or gone: down past the window, not away for a moment). An `agent-fleet` process there goes only as a proven test daemon or the agent's own
CLI call. A kept one, one marked as a live agent's, a login shell and whatever `kill` never
signals stay; a retire ends the retiring agent's own keeps, as for its other processes.

A multiplexer (`tmux`, `screen`, `zellij`, `abduco`, `dtach`) is otherwise spared by its name,
everywhere. One exception, in a later pass of the host and never inside a retire: a `tmux` server
reparented and standing in the scratch of an agent the hub's state says a retire removed, one
asked after the server started (the record of an earlier life of the name says nothing of this
server, #2851), with none of its name up and none due back, goes with what runs under it when all of this holds. The kernel says the
socket it listens on lies in that scratch and nothing is connected to it, and no other `tmux`
process is on it by its arguments and environment (those only say no). Each process under it is a
waiting shell, a program whose file lies in that scratch, or a program the kernel says is a
listed shell, not deleted, whose `argv[1]` is a script there: that argument is what the process
says of itself, so it proves less than the kernel's file. Each, the server too, is this user's, identified by pid and start, its environment read,
no service's, under no keep, and claimed by no live agent: job mark, pane mark, detached job
record or live tree. Otherwise the whole server stays and the host's log names it and why. The
hub drops a retire 24 h after its request: a server found later is named, not ended. Where the
system does not tell which socket a process listens on (macOS), every such server stays.

A server a test host started while standing at `/` stands there, not in a scratch. For one whose
working directory is exactly `/`, and no other folder, the socket the kernel names says whose it
is: its path lies in that agent's scratch. All of the above holds too, asked again before each
signal, and three things more. The server's start time, as the kernel gives it, lies between the
`agent.up` of the life the retire removed and the retire's request (no such life in the record,
or no start time: named). It is in the host's own mount namespace, so the path means the same file
system (another, or unreadable: named). And the agent's scratch folder is gone, with no held copy
of it, `<base>/.held/<session>/<name>@<seconds>` or a note beside one: either standing, or
anything but "not found" in looking, and the server is named, never ended. With the folder gone
nothing shows that the path was not bound through a link in it that led out.

It kills the caller's own processes (its agent's tree) and orphans `doctor` proved: processes in
a deleted, retired or unheld worktree or a `forgotten` linked worktree (never a repository's
main checkout), still in that directory where the proof is cwd-backed; a cwd that cannot
be re-read disproves nothing and refuses. The worktree group's pid list is legacy
cwd-backed proof bounded by its `read_at`, the scan's conservative process-table read time —
a process started after it may be a reuse, not the process the scan grouped; where the same `<host>:<pid>` has an explicit proof record,
that record's state wins: report-only, a keep that still holds, service or unproved refuses,
and an orphan proof must also match the live process start. A live keep covering the pid in the process
table `kill` just read refuses either proof, even in the scan-latency window before the host
clears it. The identity the checks read is bound
by pid and exact start time: a process that is gone, a zombie or whose pid was reused takes
neither TERM nor the later KILL. It kills an orphan (parent pid 1,
`systemd` or `launchd`) whose working directory is inside the caller's worktree, and every
descendant of that orphan with it, unless the orphan's path is also inside a worktree
recorded for another agent. The caller's worktree is the one from its most recent `spawn.result`
answered ok on this host, never one it requested for itself and never its pane's live cwd. An
agent no one else spawned (started by hand in a pane) has instead the worktree holding the first
`agent.usage` cwd its own host reported for it, fixed until `agent.down`. A repository's main
checkout (a worktree whose path is its repo) is never the caller's worktree from either source,
except when the assigning spawn was `--in-place` or inherited that home through a handoff
chain: that spawn's recorded checkout is the agent's home. Otherwise its processes may be the
human's. With no such record, a record that is a main checkout without `--in-place`, or a spawn
that failed or is unanswered, the orphan is refused. A domain-lead or the root-coordinator may
kill an orphan whose working directory is known and in no worktree recorded for another agent,
the same standing `keep` uses for a process no worktree owns. As in `keep`, another agent's
recorded path counts even when no fleet-known worktree holds it yet. A main checkout counts as
recorded for another agent only by that agent's `--in-place` home: an agent first seen there by
hand, or spawned there without `--in-place`, records nothing for itself in it.

A folder does not say whose a process is where agents share it or a person works too (#3083). So
the marks are asked first (`Attrib::whose`: the job mark, the pane's by the time of its start, a
`proc.detached` group, of the process or the nearest one above it that has any), by the name that
agent has now, after a rename or a handover. An orphan that carries the mark of another agent that
is up is refused, in the caller's own tree too. In a main checkout, and in a worktree the caller
has together with another agent, an orphan that carries no mark, or whose environment cannot be
read, is refused to every agent, a lead and one that lives there
alone included: a person ends it, or an agent once the watch reported it hung. The mark only names:
which orphans an agent may end stays with the rules above. On any host it also
kills a process outside every agent's tree whose working directory
is in a linked worktree there that the caller holds, whatever its ancestry (a job the agent started
over ssh has `sshd` for an ancestor): a tree whose latest ok spawn record on that host, or else its
spawn marker, names the caller; or, with neither, a tree under herdr's worktree directory named
for the caller's short name (`<name>`, `<name>-…`, `<name>.…`) and for no other live agent on
any host; or, with neither, a tree whose directory name `retire` attributes to the caller, or to
an agent it leads (full or compact name, below), so a gate an agent ran here over ssh from another
host is its and its lead's to stop. It also kills a process marked for the caller by a
fleet-issued mark — `AGENT_FLEET_JOB` in its environment or an ancestor's, or a
`proc.detached` group the caller recorded, or the pane's `HERDR_SESSION`/`HERDR_PANE_ID` (on
Orca its `ORCA_TERMINAL_HANDLE` in the session of its `AGENT_FLEET_AGENT`)
where the reparented root's working directory sits in a tree the caller ran — wherever
it runs: a detached job or a reparented leftover may run in no recorded worktree at all. A
named pid whose own environment carries the caller's `AGENT_FLEET_JOB` is the caller's even
after it left the recorded group (a server that set its own process group and was reparented).
A job an agent starts on another host over ssh has `sshd` for an ancestor and no pane, so it
stays attributable only by what the agent gives it (#521): run it in a worktree whose directory
name is the agent's (or its lead's) short or full name, as `retire` attributes it, and pass the
mark, `ssh <host> env AGENT_FLEET_JOB=<agent id> sh <script>`. Either one lets the agent, and for
the tree its lead, `kill` it there. `AGENT_FLEET_AGENT` does not: it attributes nobody.
One whose environment is unreadable (Linux `PR_SET_DUMPABLE=0`) is the caller's by its session:
its `/proc/<pid>/stat` session is one a `run --detach` job of the caller started
(`State.job_sessions`; each job has its own, so the session is the job's subtree and never a
pane's or a person's terminal), it started no earlier than that job, the session is no login shell's,
and no live process holds the session's pid as a newer leader (#470). Any other hidden orphan
stays refused, and the refusal names `run --detach`.
A pane mark alone never signals a daemon or an app the pane's tenant merely started
elsewhere (#224, #143, #449). A worktree recorded for another agent at the same depth or deeper still wins (paths
compared resolved), and a person's session is never held ground: a process that is, or runs
under, a login shell (argv[0] `-bash`, `-zsh`: what sshd or a terminal starts for someone
logging in) or a `tmux`/`screen` server stays refused. Without the login-shell list, no tree is
held. The rule trusts the caller's declared identity (`--as`), as the orphan rule does. The kill's line says so
(`killed N (cargo): TERM; cwd in your worktree <tree>`). It also kills the pids of a `proc.hung` report on the caller's
host, also inside another agent's tree, when the live process started before the report's
`since` (a later one with that pid is not the one that hung) and the report was `checked` in
the last 6 minutes (one nobody re-checks proves nothing), and only when `kill`'s own look at the
live process agrees. A report is a claim: any process that can read the host's token file can
post one. So, for each named pid a report covers, `kill` reads the process table twice 5 s
apart, then runs the watch tick's `lsof` reads once, and refuses unless, by the watch's own
rules:

- the pid is still there and started before the report's `since`;
- it is a process the watch classifies at all: not an agent's direct child (its tool shell or
  an MCP server) and not an MCP server started through a shell;
- nothing in its tree used over 1% CPU in the 5 s, is a device tool, started a child, waits in
  a watched lock's queue (as the log has it), or has a listening TCP socket; an `xcodebuild`
  test whose own simulator device shows test progress in the sample is working by the watch's
  rule too;
- nothing in its tree started, and its output file did not change, in the last 4 minutes (the
  watch reports a hang only after 2 idle 2-minute ticks);
- nothing in its command (the shell its agent runs it in, so all of a pipeline) holds an
  established TCP connection;
- `lsof` answered.

Five seconds makes the 1% line 50 ms of CPU, several clock ticks on Linux and macOS, and is
short enough to wait for; the 4-minute look-back covers output and child processes that come and
go between samples. The refusal names the reason (`the hung report is not confirmed: pid N
(java) used 200 ms of CPU in 5000 ms`). The same check applies to every hung report, inside
another agent's tree or not. TERM, then KILL after `--grace` seconds. Each refusal is logged as
`kill.refused`.

`agent-fleet hook bash` is a PreToolUse hook for Claude Code (tool `Bash`) and Devin CLI (tool
`exec`, which also reads hooks from `.claude/settings.json`) that refuses (exit 2) a shell command
running a raw `kill`, `pkill` or `killall`, also behind `sudo`, `xargs`, `timeout`, `sh -c`,
`eval`, `find -exec`, `env -S` (`--split-string`) or `ssh <host>`. `kill -0` and `kill -l` pass.
The command line that `agent-fleet run`, `hook statusline` or `host-launch` is given to run is
judged as if it stood alone, by every refusal of `hook bash` and through one reader
(`behind_own` in `src/kill/hook.rs`); the words of a `tell`, an `ask` or another command stay text. It also refuses a herdr
write (`herdr pane send-text|send-keys|run`, `herdr agent prompt|send-keys`) whose target pane
another agent holds, as herdr answers `agent.get` (every write in the line, all lookups within a
second; `--session <name>` asks that session's socket: `<root>/herdr.sock` for `default`,
`<root>/sessions/<name>/herdr.sock` otherwise; a caller without `HERDR_SESSION` is in
`default`), and points at `agent-fleet tell`. Each such refusal is logged, best effort, as
`pane.refused` as the caller (nothing is logged from herdr's default session, where the caller
has no agent id). The caller's own pane (any target herdr resolves to it, or `--current`)
passes, and so does a `send-keys` of named keys only (`enter`, `return`, `esc`, `escape`, `tab`,
`backspace`, `up`, `down`, `left`, `right`), which repairs an agent's input and types no text, a
pane no agent holds, a write to another machine (`--machine`, `--remote`,
`ssh <host> herdr …`) and any write the hook cannot check (no `HERDR_SOCKET_PATH`, no answer, a
target in a shell variable). A spawn's first prompt comes from the host, not from Bash. In an
agent's pane — one herdr's `agent.get` says a running agent holds (the caller's own
`HERDR_PANE_ID` on `HERDR_SOCKET_PATH`'s session, asked only when the line already holds a
move on a main checkout; a pane it names none for, or will not answer for, is a shell and
passes, and the answer does not tell a fleet agent from one a person started by hand — a
pane either holds is guarded), or an Orca pane's `AGENT_FLEET_AGENT` together with
`AGENT_FLEET_INSTANCE` — whose working directory — the payload's `cwd`, else the hook's own,
or the checkout a literal `cd`/`pushd` or `git -C` in the command aims it at — is a
repository's own checkout (a `.git` directory; a linked worktree's is a file), it also refuses
a command that moves that checkout's HEAD: `git checkout <ref>` and its switching forms
(`-b/-B`, `-d/--detach`, `--orphan`, `-`), `git switch`, `gh pr checkout`, `git reset <ref>`
or `git rebase`. Restores and recoveries pass: `git checkout [--] <path>` and
`git checkout <ref> -- <path>`, a bare word that is `.`/`..` or names an existing file (a
directory that shares a branch's name still refuses — git prefers the ref), `git reset`
with no commit, `HEAD`/`@` or `-- <path>`, `git rebase
--abort/--continue/--skip/--quit/--edit-todo/--show-current-patch` — the repository's own
checkout is shared with the deployed binary and every in-place agent, so the refusal points
at a worktree (`git worktree add`) or `gh pr diff`. It guards against a slip, not against an
agent set on evading it, and passes what it cannot cheaply aim: a `cd`/`pushd`/`popd` to a
`~`, `$VAR`, `-` or missing target or none, `git -C` with `~`, `$VAR` or a directory that does
not exist yet (`git -C sub …`, or `mkdir sub && cd sub && …`, where `sub` is made by the same
command), and a repo the command redirects with `--git-dir` or a `GIT_DIR` assignment
(`--work-tree` and `GIT_WORK_TREE` name only where files land, so the pane's own repo stays
guarded). The HEAD movers it does not match pass too: `pull --rebase`,
`merge`, `cherry-pick`, `branch -f`, `update-ref`.

A line with a `#` is read three ways, as only the shell knows where a comment starts, and the
commands of all three are judged in one list. A move refused only for a `cd` that stands after it
passes (#2959): each reading by itself, and the list without what stands later, must put every
move outside such a checkout. The refusal stays where the text does not say what runs first or
in which shell: a loop, a function, `eval`, `source`, `trap` or `alias` (their words count in a
comment too), `$(…)` or a backtick in a line with a `"`, the same move at two places, or a `cd`
in a subshell, a pipe or on a condition.

`hook bash` also refuses a command that ends a whole multiplexer server, and every agent on it
(#2946), found as a raw `kill` is, and in every command of a `tmux a \; b` line. It asks no hub
and no server: it reads the line, its own environment and the paths the line names. A tmux
command talks to `-S <path>`, else `-L <name>` under `TMUX_TMPDIR`, else the server of `$TMUX`,
else the default one. On a server named `agent-fleet-*`, on the one the agent's pane is in
(`$TMUX`) and on one the hook cannot read (a variable other than `$TMPDIR` and `$HOME`, a
relative `-S`, a socket outside disposable space) it refuses `kill-server`, `kill-session`,
`kill-window -a` and `kill-pane -a`. On the default server, where no fleet agent lives, it
refuses `kill-server`, and `kill-session` or `kill-window` without `-t` (or with `-a`). A server
proven the agent's own passes: `-S` to a socket in a disposable folder of its own (not the usual
`tmux-<uid>` one), a `TMUX_TMPDIR` the line sets to such a folder that exists, or an `-L` name
that is neither `default` nor `agent-fleet-*`. It refuses `herdr server stop`, `herdr session
stop|delete` (of any session) and `herdr update`; the stops pass only as `env -i HOME=<a
disposable folder that exists> … herdr …`, with no `HERDR_*` and no other `XDG_CONFIG_HOME` on
the line. It refuses `systemctl stop|restart|kill|disable|mask` of a unit agents run in:
`agent-fleet-*tmux*`, `af.slice` and `af-*.slice`, `user@<uid>.service`, `user.slice` and
`user-*.slice`, `session-*.scope`, or a glob that may name one (`status` and `show` pass); and
`loginctl terminate-user|kill-user|terminate-session|kill-session|terminate-seat`. What `env -i`
or `env -u` takes from a command does not count for it. A command that only asks (`--help`, `-h`), and one
for another machine, passes. It reads the typed line, not what a script or a test runs. Not
refused: ending one window or pane of another agent, `agent-fleet setup --remove`, a reboot.

On a machine whose fleet.toml sets `[heavy]`, `hook bash` also refuses a heavy command that
does not go through the queue, and prints it as `agent-fleet run --heavy -- <command>`:
`cargo build|b|test|t|clippy`, `xcodebuild` (its `-version`, `-list`, `-showsdks`,
`-showBuildSettings`, `-help` and `-usage` pass), `bun run check`, `test:pg`, `maestro test`,
`detox test`, `expo run:*`, `react-native run-*`, and whatever `[heavy] commands` lists in the
machine's fleet.toml or in the nearest `.agent-fleet/fleet.toml` at or above the call's `cwd`,
the two lists together. A pattern is the words a command
starts with; the first is the program, by name or the end of its path, and `*` stands for any
characters; `bun run`, `npm run`, `pnpm`, `yarn`, `npx`, `bunx`, `xcrun` and a shell before a
script are also read without themselves. `agent-fleet run` without `--heavy` does not count as
the queue. A call whose `AGENT_FLEET_HEAVY` names a live job passes, as do a command for another
machine (`ssh <host> …`) and anything the hook cannot read. A heavy command inside a script the
hook does not see runs unqueued, unless the script queues it itself.

```json
{ "hooks": { "PreToolUse": [ { "matcher": "Bash|exec",
  "hooks": [ { "type": "command",
    "command": "command -v agent-fleet >/dev/null 2>&1 || exit 0; agent-fleet hook bash" } ] } ] } }
```

This line, for a claude a person starts, does nothing where agent-fleet is not installed, and an exit 2
refusal still blocks the tool call when it is there.

The settings the fleet gives its own claude (`src/lean/guard.rs`) name the program by its full path,
the one that stays across an install, with `AGENT_FLEET_HOOK_SECS=20`. Where that file is gone the
line takes `agent-fleet` from the `PATH`; while neither is there it looks again each second, five
times, and then refuses. It hands on the guard's 0 and 2, and every other end is a refusal. Only
"neither" refuses a start, before a tree, a pane or `/exit`; a return after a crash is then held and
tried again. A restart writes the line anew. The host looks at each scan (`src/host/guards.rs`): gone
at two in a row is one `BLOCKED` tell to the lead (reference `guard`), or one card where nobody is
above, withdrawn once it is found. The coordinator's chat in T3 Code has the same line from its
folder's settings, and a move there ends nobody while the guard cannot be found.

**A claude widened to no questions** (#2894; nothing marks one yet). Where the hook's environment
holds `AGENT_FLEET_WIDE` (not empty) and the payload's `permission_mode` is `bypassPermissions`
or absent, `hook bash` also refuses, each time naming the allowed form (`src/kill/wide.rs`):
a delete (`rm`, `rmdir`, `unlink`, `shred`, `find` that deletes, `rsync --del…`) outside the
tree (`CLAUDE_PROJECT_DIR`) and the scratch (`TMPDIR`), or of the tree, its `.git` or the scratch
whole, links followed and globs matched on the disk; of `rsync` every plain word after the first
is judged, since only `rsync` knows which options take a value; `TMPDIR` counts only when it is not `/`,
`/tmp`, `/var/tmp` and holds neither the tree nor `HOME`; a delete over `ssh` or through `xargs`;
`git push` that forces, deletes, mirrors, prunes, takes all branches or reaches the remote's
default branch (where none is known, as for a URL: `main`, `master` and the default of each remote), and a bare push the config sends
elsewhere; `git reset` and `clean` in a repository that is not its own; `gh pr merge`,
`repo archive`, every `delete` of `gh` and a writing `gh api`; a `find` that deletes from above the
tree's `.git` with no `-name`, `-path`, `-regex`, `-empty` or `-prune`; `git worktree remove` of another tree,
`git branch -D`, `git stash drop|clear`; a target, destination or repository only the shell can
say (of variables, `TMPDIR`, `CLAUDE_PROJECT_DIR`, `HOME` and `PWD` are expanded where the line
does not set them); a line nested more than 4 deep; and a call it cannot read. `cd`, `git -C`,
`env -C` and `sudo -D` are followed; `env -S` is refused, and after `sudo -i` the folder is not
known. A clear beginning of a refused long option of git counts as that option. A line with a `#`
is judged in each of the three readings, each with its own folder and branch. It reads
`Monitor`'s `command` too. The hook of such an agent is matched on `Bash|exec|Monitor` and is
`agent-fleet hook bash || exit 2`, so a missing or failing program refuses. It guards against a slip; docs/GUIDE.md lists what it does not
see.

## Every agent runs in herdr

Agents are pane processes: the fleet knows an agent only because herdr hosts it. Two guards
enforce it. `agent-fleet hook bash` (the Claude Code / Devin CLI `PreToolUse` hook) refuses a
shell command that starts `claude`, `devin`, `codex`, `agy`, `omp`,
`cursor-agent` or `grok` for a session — behind `sudo`, `nohup`,
`xargs`, `timeout`, `sh -c`, `eval`, `env` or `&` — and points at `agent-fleet spawn` and `herdr
agent start`; the read-only and admin forms (`--version`, `--help`, `auth status`, `doctor`,
`models`, `mcp list`/`mcp get`, `update --check`; also `cursor-agent status`, `whoami`, `about`
and `--list-models`, and `grok whoami`, `usage`, `inspect` and `about`) pass, and so do one-shot runs that answer and
exit (`claude -p`, `codex exec`, `agy -p`, `cursor-agent -p`, `grok -p`/`--single`) when the caller is itself in herdr (`HERDR_ENV=1`): they run in
the caller's pane tree, so the host counts them as managed. And the host's process scan reports every
agent-program process it finds outside all of herdr's pane trees as `agent.unmanaged` (a process
is managed when any ancestor is `herdr`, or on an Orca host Orca's terminal host, or on a tmux host the fleet's own tmux server (`agent-fleet-<instance>`, never a person's own tmux), the host's own process tree is excluded, and so is
a program's own infrastructure — an `app-server` or `daemon` in the subcommand slot (the
first argument; a `daemon` inside a `-p` prompt is no daemon), as in `codex app-server
daemon` or `claude daemon`, and everything under such a process; the
process's directory is known on Linux only), re-sent without `program` once the process is gone;
`agent-fleet doctor` shows them as `unmanaged` findings, and `ps`, the `tui`'s Agents tab and the
board's Agents tab list them in a group of their own, `Running outside the fleet`: program,
folder, host and how long (since the process started, else since a scan first saw it). The group
is absent when there are none, its sessions are counted as no fleet agent, and nothing acts on
them.

Cursor's CLI (`cursor-agent`) runs on its own bundled node, so `ps` calls it `MainThread`,
`node` or `agent`. A process counts as `cursor-agent` only when the script that node runs is
Cursor's `index.js` (under `cursor-agent/versions/`, or started as `cursor-agent`), never by that
name alone: a plain node process and the Cursor desktop app are not agents. Its `worker-server`
child is no agent either; it is stopped like any other leftover.

Grok Build is an agent too: the process is called by the link that started it. `grok` counts by
name; `agent-host` (its own file, `agent-host-<version>-<os>`) counts as `grok`, and so does a
process called `agent` whose file is that one. Its `agent-host` and `leader` daemons count with it,
so `agent-fleet kill` refuses them; `grok leader kill` stops the leaders.

Grok also installs itself as `cursor-agent`, so that name is no proof of Cursor's CLI. A `cursor`
spawn and `coordinator cursor` run `cursor-agent --version` and refuse when the answer starts with
`grok `, before any tree is made; `init` then writes no `cursor` profile.

A profile of `kind = "grok"` starts Grok Build only: the first `grok` on the host's `PATH` must
answer `--version` with `grok …` (other programs use the name), else the spawn is refused before
any tree and names the file. The pane gets a link to that file first on its `PATH`, and its shell
must confirm that `grok` resolves to it.

Before any tree is made the host also runs `grok models` (unless the profile sets `env_file`,
whose keys only the pane gets) and refuses when the answer is `You are not authenticated`. On a
herdr host, where `GROK_HOME` lacks herdr's integration it runs `herdr integration install grok`
there, and refuses with that command when it fails. What a spawn then does:
the profile may pick the model, the reasoning effort and `--permission-mode` `default` or `auto`
only, and the fleet adds `--trust`, `--sandbox agent-fleet`, `--allow "Bash(agent-fleet *)"`
and, when the profile picks none, `--permission-mode default`. The agent's `HOME` is `home` inside its scratch folder, so it goes
when the scratch does, since Grok loads permission rules from `$HOME/.claude/settings.json`;
`GROK_HOME`, the `XDG_*` folders, rustup's, gh's and git's stay where they were; `CARGO_HOME` is
a folder of the agent's own, so it fetches its own crates. The
guard is `.grok/hooks/agent-fleet.json` in the agent's tree (`failClosed`, kept out of git by
`info/exclude`), so a person's own Grok never runs it. It runs `<agent-fleet's full path> hook bash --grok`:
Grok names its fields `toolName` and `toolInput`, so the plain hook would pass every call. The
hook is listed twice, for `Bash` and for `.*`, since Grok's file tools do not fire a `Bash` hook.
Both are proven on Grok Build 2.0.25 with a stand-in model: `Bash` reaches the shell tool, `.*`
the file tools (`scripts/grok-live-proof.sh`), the web search, the page tool and the tool that
starts a subagent. With `--grok`:

- a shell call passes to the guards every agent has;
- `write`, `search_replace` and `Delete` are refused for anything under a `.grok` folder (the
  hook itself, `GROK_HOME`), Claude's `settings*.json`, a `.claude` or any other folder, and a
  path that cannot be followed through its symlinks; other files pass;
- `read_file`, `list_dir`, `grep`, `glob`, `todo_write`, `search_tool`, `ask_user_question` and
  `exit_plan_mode` pass;
- `web_search` passes, by exactly this name: x.ai answers it, and what it opens for that no guard
  sees;
- any other tool (`web_fetch`, which opens a page, and `use_tool` among them), a call that cannot
  be read and input cut short are refused.

Grok runs under `--sandbox agent-fleet`, a profile the fleet writes to the tree's
`.grok/sandbox.toml`: Grok's `workspace` (the tree, `/tmp`, Grok's folders) plus the agent's own
`TMPDIR` under its scratch (its cargo home in it). Nothing in the fleet's data folder is
writable: a `tell` takes `spool.lock` on a read-only handle, and while the hub is down it fails
instead of queueing. The spawn is refused when the guard's program lies in a folder the agent
writes. The kernel then keeps any shell
or tool from rewriting or removing the hook file, Grok's trust and settings files and the agent's
`HOME`. It does not keep a new file out of `.grok/hooks` or `.grok` from being renamed, so with
`--grok` a shell line that names `.grok`, or `.claude` with `settings`, is refused too. That is a
text match, not a full defence: a glob or a built-up name gets past it. The spawn fails unless `grok --trust
inspect --json`, run with the agent's environment, shows no permission rule, the folder trusted
and that hook on. It never works in place. Its signed-out screen is a blocking screen. The
folder stays in Grok's `trusted_folders.toml`. Grok's sandbox leaves an empty locked file and
folder in `GROK_HOME` for each run (`sandbox-blocked[-dir].<pid>`, the pid of the `bwrap` that
wraps Grok, in the host's pid namespace); the host removes those of
ended processes when it removes an agent's scratch and before a grok spawn.

Antigravity's guard is a plugin of the fleet's in the agent's tree,
`.agents/plugins/agent-fleet/` (`plugin.json` and `hooks.json`, matcher `*`; that folder alone is
kept out of git by `info/exclude`), written by a spawn before agy starts. agy does not start where
it cannot be written, where the path goes through a symlink, where that folder holds anything that
is not the fleet's, or where `~/.gemini/config/config.json` has `plugins.agent-fleet.enabled`
false or cannot be read, or where the repository's `plugins.json` excludes it. Nor does an agy
older than 1.6.5 start, or one whose version cannot be read. A repository's own
`.agents/hooks.json` is left alone.
It runs `<agent-fleet's full path> hook bash --agy`, and prints a refusal itself when that does
not end with 0, since agy passes a call whose hook fails. With `--agy` the call is
`toolCall.name` and `toolCall.args`: `run_command` (`CommandLine`) and `send_command_input`
(`Input`) pass to the guards every agent has; a call that cannot be read, one without that
argument, and an unknown tool whose name holds `command`, `terminal`, `shell` or `exec`
(`command_status` excepted) are refused; every other tool passes. A refusal is
`{"decision":"deny","reason":…}` on stdout with exit 0. A call that passes prints nothing: agy
reads a missing `decision` as `allow`, which would approve what it would ask about. In a checkout
of its own (an agent in place) no file is written. The folder the guards judge by is the call's
top-level `cwd`. A hook over 30 s passes, and nothing keeps the
agent from editing the file.
Started at its widest level (`Asking::widest`, in any spelling of the flag), the line begins with
`AGENT_FLEET_WIDE=1 AGENT_FLEET_TREE=<tree> AGENT_FLEET_SCRATCH=<scratch>`, and the guard refuses
what it refuses a widened claude. The marks stand in that line and not in the pane, so nothing
else has them. With `--agy` alone the tree is `AGENT_FLEET_TREE`, `$CLAUDE_PROJECT_DIR` in a line
is refused as unreadable, and `TMPDIR` counts only where it is `AGENT_FLEET_SCRATCH`.

`doctor` also reads the local disk for `tmp` findings: each agent scratch dir on this machine (see
spawn below), in a session this host's agents or spawns use, that holds files gets one finding, subject `agent:<this host>/<session>/<name>`, with
the directory's size in MB, and `no agent up` when that agent is not up; an empty one gets none.
A worktree on this host whose `target/` holds over 5 GB (apparent bytes) gets a `target` finding,
subject `<host>:<path>`, with `cargo clean -p <crate>` (the `[package]` name of its `Cargo.toml`)
as the hint: it drops the crate's own build products, the part that grows, and keeps its deps.

`doctor` reads `~/.cache` for `cache` findings: each direct directory whose name successful spawn
proofs attribute to exactly one agent on this machine (exactly the short name, or that name plus
`-` or `.` and a suffix), whose agent is down, is reported with its recursive file-byte size. A
live agent's cache is its own business, and an ambiguous name (as in the disk breakdown) is
attributed to nobody. An agent with a spawn under its id still in flight is not down: the respawn reuses
its caches. `doctor --apply` removes a down agent's attributed cache directory only when the
process probe proves no live process has its cwd or an open file under it, twice: once in place,
then again after the directory is moved aside under a dot-name, so nothing that opens it between
the two looks is lost; a busy or unproven one is moved back, left and reported.
A cache directory that is a linked git worktree (its `.git` is a file) is no cache finding and is
never deleted bare: the bare delete would leave it registered in its repository.

`retire` also takes the agent's own extra linked worktrees: each linked worktree of any clone of
the repository the host knows (the connected checkout, and every main checkout its worktree
reports name with the same `origin`), other than the agent's tree, that no spawn records, whose
directory name belongs to the agent and that is proven the fleet's. The name alone is no proof:
either the tree's marker names the agent, or it has no marker, sits under the scratch root, `/tmp`,
the temp dir or the cache root, and was made while the agent was last up (the same proof an
attributed extra tree needs, above). The agent's time up starts at its latest answered spawn's
landing (with no spawn record, at its current state's start). In a repository nobody connected, or
one taken away with `repo rm`, the marker and the time are not enough (the host also writes markers
by guess): only the record of its making is (#3065). While the list of connected repositories cannot
be read, no extra tree goes. A tree that is not proven stays, and the
retire names it under `worktrees left` with the reason. A directory name belongs to an
agent when the agent's name claims it (the name, the name plus `-` or `.` and a suffix, or one that
ends in `-<name>`: `<name>-check`, `<cache>/<name>-gates`, `<repo>-check-<name>`) or its compact
name does (dashes removed, `dv-1050` → `dv1050`, as a whole `-`-separated token at the start or
end: `/tmp/dv1050-check-<sha8>`; a compact name under 4 characters claims nothing), and no other
agent the log knows (up or down, on any host, full or compact) claims it too. Uncommitted changes in any of them
stop the retire before anything is removed and are shown with the tree's, in one refusal; `--decide`
covers them too (a stash writes one patch per tree and the retire line names it). One a process has its cwd or a file in, or with commits
on no remote (unless its HEAD is the head of one of your merged PRs), or a repository inside it
with uncommitted or unpushed work, stays: a submodule, nested or deinited (its git dir under the
tree's `modules/`), or any embedded `.git`, each needing a clean status and no commit off a
remote, reflogs and stash included. Each taken one goes by `git worktree remove --force`,
run in its own clone. The fleet runs no `git worktree prune`: that also takes the record of a tree
another git is adding at that moment, and its add fails (#2997). The retire line names what was taken, with the bytes
freed, and each one left with the reason (a tree in use names its pids; nothing is killed).

A retired agent of a `devin` profile loses its Devin sessions (#1452): every session the
CLI's database records in the agent's own tree since its spawn is deleted with `devin rm`,
after the pane closed; an in-place spawn's and a session no spawn accounts for stay. The
retire does not wait for it: each delete gets 30 s with no stdin, and how it ended is logged. The sweep removes every installed Devin version
that `current` does not name, no process runs from and that is over an hour old. The database
file is not shrunk.

With `[retire] transcripts = "delete"` in the fleet.toml that routed the agent (default
`"keep"`), a claude agent's retire also takes its Claude Code transcript leftovers: the folder
under `projects` of the profile's config dir — `CLAUDE_CONFIG_DIR` as the spawn resolved it, the
default `~/.claude` when the profile unsets or never sets it — whose name is the retired
worktree path encoded the way claude writes it (every character that is not an ASCII letter or
digit a `-`), plus the same-named
dir under the per-uid scratch root. A folder goes by its exact name only, never a prefix, and
only when every path its name encodes is gone — one that also names a live checkout stays, as
does anything while `transcripts` keeps its default, and as does any name a decode cannot
prove (non-ASCII, or at claude's truncation length where a hash joins). What went adds
`transcripts freed <bytes>` to the retire line.

A retire that succeeds then writes one `trees.requested` for each other host up (a `host.health` in
the last 3 minutes): an agent runs gates on another host over ssh. That host takes the agent's
trees in its clones of the repository by the same rules, deciding no dirt (a dirty tree stays),
and answers `trees.result` with its line; a clone git cannot list is named as not looked at and
makes the answer `ok: false`. Two host agents on one machine serve a request once (a machine-wide
lock, and an answered request is left alone). `agent-fleet retire` run on the agent's host waits up to
30 s for the answers and prints each as `on <host>: …`.

**An agent retires by hand only with the person's yes (#2674).** An implementer, or an agent with no
role, asks its lead, and a second `ask retire` while a card is open names that one. `retire <agent>` run by an agent
is refused, on any host, itself included, unless `--card <id>` names a card that is good by the
hub's state; with the hub away it is refused. A good card asks the question `ask retire <agent>`
writes, `Retire <agent>?` (`, a standing lead` before the `?` for one; a lead takes no other), with
the options `yes` and `no`: the fleet writes both, and the question is the card's mark. It was raised since that agent's present
life began, answered `yes` by a press, and named by no retire that is open or retired the agent: one
that was refused, kept or expired leaves the card good. The retire keeps it (`retire.card`). A
standing lead still needs `--replace-lead`. Deleting unsaved work is a person's own command: an
agent's `--decide=delete` is refused, of an agent or of a tree, with a card or `by_agents` or not;
it has `stash`, which loses nothing: the tree is read again after the last process left in it
ended, and what was written since the patch goes into a second one, named beside it; a patch is
never written over one that holds anything else (#2851). `retire
--worktree` of the tree an agent is up or away in is refused too. A person's command is one whose
standard input is a terminal and whose parents can be read up to the first one with no agent
program among them; whatever cannot be read counts as an agent, so a person in a pane whose
multiplexer server an agent started is refused. It is a rule of good faith, not a lock: the check
is the command's, and an older command or a write by hand passes it, as does a command an agent
deliberately starts outside its own parents, such as through `systemd-run`. `--pane-only`, `--give-up`,
the host's own retires and `setup` retiring the agent of its own test need no card.
`[retire] by_agents = true` in the machine's `fleet.toml` turns the rule off.

**With no card, a lead asks for the cleanup now.** A `retire <agent>` with no `--decide`, no
`--replace-lead` and no card, run by an agent above `<agent>` in its chain, goes through when
`<agent>` lacks nothing the `task.ended` cleanup asks: it is up, idle or done for 5 min, started by
the fleet, has a task that ended (or what stands for one, below), and nothing of
`idle::ended_keeps` holds it. The command names
what is missing. A refused lead is told to clear it and run it again, or to leave it to the
cleanup, and a peer to ask the agent's lead; only the root coordinator is told of the card. When
the hub took the write and holds no retire of it (the agent worked meanwhile, or one is open), the
command says so at once. It writes `retire.requested` with `rule: idle.task_ended`, so the host treats it
as its own rule's ask (new work, open PRs, the tree, commits on no remote), and before it runs it
the host also asks its settings (`auto_retire`, `exempt`, a program read from a file) and the pane
(an empty input box, no list of sessions, no background shell). A host older than this rule skips
those last two. A refusal there does not stop the cleanup's own ask later.

**With no task that ended** (#2797) an agent's work has ended too, for a lead's `retire` with no
card and for the cleanup by itself, in two cases (`src/work_ended.rs`):

- *Its own merged pull request.* It has no task, and a pull request of its spawn's repository,
  named by its `READY` or on its spawn's branch, merged after the spawn at the very head its tree
  has. Before the close the host asks GitHub for that number, branch and head, and reads the tree's
  head again. A close without a merge, a commit after it, and an answer that cannot be read keep
  the agent, and the refusal says so. Not for a reviewer, a borrowed or in-place tree, an adopted
  agent or one that leads.
- *A task it gave back.* Every task it held in this life and does not any more is held or was
  finished by another agent. While one is nobody's the cleanup by itself waits,
  whoever released it: it cannot know whether that part is done. A lead's `retire` goes through
  (#3010), and names each such task that is still open. This is judged again right
  before the close, while the agent is up: for one whose pane a restarted host closed already, the
  proofs of the tree decide.

By itself the cleanup also leaves such an agent when a lead above it, or the coordinator, sent it a
`GO`, `FIX`, `ASK` or `REVIEW` after that, read or not: its next work may come by a tell alone.
The state keeps both facts per agent (`given_back`, `lead_work`) until its life ends, and a given
back task until the agent has it again.

**An open pull request that only waits** (#3185) keeps its agent no longer, for a lead's `retire`
with no card and for the cleanup by itself, when all four are proved (`src/release_wait.rs`,
`src/retire/open_pr.rs`):

1. The worktree is clean and on the branch of the pull request, and its head is the head GitHub
   names. That another branch of the remote has the commit is not enough.
2. The agent's newest `READY` names that very head in full, and no `CHANGES` stands: no verdict at
   that head or after the `READY`, none told to it since (`CHANGES`, `FIX` or `REVIEW`, by anybody, about
   anything), no review on GitHub that asks for changes, and no check known to be red there.
3. An open task nobody holds has the pull request as its link and an open blocker or an open task
   before it. A number or "waits for" in a title does not count. This task may be the one the agent
   gave back; any other one it gave back that nobody has keeps it.
4. No unread message, no question from it or to it without an answer, no other open task. What else
   keeps an agent keeps this one too.

Two open pull requests, a fork's, a borrowed tree, and every answer that is missing (GitHub, a head,
git, a state from before the field) keep the agent; the refusal names each condition that is missing
and the command that meets it. The host asks all of it again right before the pane closes. The
branch and the pull request are not touched, and `retire.result` says which pull request stays open
at which head, which task takes it up, what it waits for and who asked. The state keeps on the
`READY` when its author was last told `CHANGES`, `FIX` or `REVIEW` (`told`).

An unread `INFO` of its own direct lead, or of the one that lead followed, holds no `retire` that
this lead asks for. A status line of a host (`HELD`, `IDLE`, `SLOW`, `RATE_LIMIT`, `INFO`, `FYI`,
`UNMANAGED`, `UNREAD`) holds neither that nor the cleanup by itself, nor the `review.recorded` retire
of a finished reviewer: it asks for nothing, and most ring nobody. Any other unread message holds
them, and the cleanup by itself waits for its lead's `INFO` too.

**An agent long at its program's prompt** (#2891) cannot read, answer or finish anything, so the
cleanup and a lead's `retire` with no card take it when it has no open task, its tree is clean and
everything in it is pushed, and it has stood there for 10 minutes (and 30 s for a step of the
clock). It needs no task that ended. These then keep it no longer: an unread message, or an
unanswered word, from its own lead chain (a `host:` message never counts); its level, when no
agent that is up, starting or due back has it as lead and it is not the root coordinator. An open
task, unique work, an open PR, another sender's message and an agent the fleet did not start keep
it as before, and `[idle]` `exempt`, `auto_retire` and a program read from a file still do.

A prompt is `blocked` whose word from the program is a permission prompt or a question to a
person, or none; a limit, an error or an account's stop is not one, and `unknown` is not.
The time runs from the first question. It goes on over a gap to the next one, and over the rest
after a denial, only while a message unread at the first question still is, and there was no new
task, commit, tell or read of its own and no prompt a person typed, and each turn between met a
prompt and took under 2 minutes (`PROMPT_GAP_WORK`). Else the next question starts it anew.
By itself the cleanup also leaves an agent whose turn that ended at the first question a person
began (a prompt that is no doorbell and not the spawn's brief, or a key that is not the fleet's),
or where that cannot be told, as after a host restart: a lead above who asks may still take it.
A turn begins where work followed a rest, and a ring taken in during it takes nothing from the
person's prompt. Not seen: a program with no prompt signal (`agy`) that took a ring after the
person's key in one turn.
A restarted host writes each agent's `agent.up` before it has read its screen (#2924). So an
`agent.up` of the same life that says a rest (`idle`, `done`, `unknown`) moves no clock, begins no
turn and counts no prompt: the next report is judged against the state before it. One that says
`working` or `blocked` counts as an `agent.state` would, since the host repeats no state it said.
The log holds no tool call: one approved prompt followed by under 2 minutes of work, with the message
still unread, counts as nothing done. The host also reads the pane's terminal: a key of a person
since the first question, or a time that cannot be read, starts the 10 minutes there (the fleet's
own typing does not), and a host that began to watch later counts from then. Right before the pane
closes it reads the prompt on the screen again; nothing is typed or pressed.

**A lead above also retires a resting lead** (#2891): a level keeps no agent that has no open
task, leads nobody and is not the coordinator, and a tell keeps it only when it asked for an
answer (`ASK`, `QUESTION`, `BLOCKED`) that has not come. This holds for a lead's `retire` with no
card alone: the cleanup by itself leaves a resting lead, which may wait for its next work.

A message whose rings twice ended at such a prompt, with nothing done between, is not rung again:
it stays unread, and rings again once the agent gets past a prompt. A new message rings.

`agent-fleet retire` of an agent on another host (#1390) prints the `retire.requested` id and
returns once the hub took the request: the host runs it when it gets there. `retire --result <id>`
prints its answer and the other hosts' tree lines, and fails while there is none; a request is
kept for 24 h. The host also sends that answer as `INFO` to a caller that is an agent on another
host. Run on the agent's own host, `retire` waits up to 5 min for the answer and then leaves it
queued. A host learns a second clone from an
agent-named linked worktree of it under `/tmp`, the temp dir or the cache root.
`doctor` lists such a worktree on its host (not a spawn's own tree), as `forgotten` with its size,
when its agent is down.

A project's fleet.toml `[review] max_waiting = N` (#565; absent: no limit) holds implementer spawns
for the repository while N of its PRs wait for a review (`flow::waiting`, the Flow list `waiting`,
counted from the fold, the repository name in any case): `agent-fleet spawn` queues it like a load refusal (`spawn.queued`, reason
`review backlog N/N: #a #b`), and the host's retry starts it once a review or a merge drops the
count. Reviewer spawns (the host's, at READY) and leads are not held. `doctor` reports
`review-capacity` for a connected repository whose implementer profiles (those named by the rules that can route it) have
no `review` candidate, or whose candidates all lack a seat, quota or trust on every live host that
connects it, with the reason per candidate; a claude implementer profile needs no reviewer (it runs review subagents) and is not counted.
fleet.toml refuses unknown keys, so an older binary cannot read a file with `[review]`: set it only after the hub and every host run a build that knows it.
`[review] release = "keep"|"ready"` (#566; default `keep`, which changes nothing). Turn `ready` on for one project first (#568 measures it); With `ready`, the host's review pass closes the pane of an implementer whose profile names a `review` profile once its reviewer is `Running` in the implementer's own tree (#569): only while the implementer is at rest (`idle` or `done`, never working or blocked), and only when the tree has no uncommitted changes, its HEAD is the READY sha, and that sha is the pushed head (`@{upstream}`), read live from git. Otherwise the implementer keeps its seat and its lead gets one `BLOCKED` tell with the reason. Only the pane closes (the workspace stays, and a pane another agent took is left open and told as a refusal): no `retire.requested` is written, and the tree and branch stay, never an orphan-sweep candidate (it is a spawn's tree). A claude author reviews itself and is never released. When the PR's review posts findings (`n > 0`) at the sha of the implementer's newest READY and the released implementer is down, the host spawns one fix agent into its tree (`review::release::fix_due`): a handoff (`replaces`, `handoff` `release`, `handoff::Why::Release`) to the author's profile, else its `fallback` while the author's quota kind is out. It becomes the PR's implementer as any handoff's replacement does, so `changes_rings` and `independent_reviewer` follow it, and it moves the implementer's tasks. The handoff table allows one open or done replacement per spawn, so a review never gets two fix agents; the fix agent's READY at a new sha starts the next review. A refused handoff tells the lead once (`BLOCKED`) and is asked again next pass; a `Failed` one is told once and not retried (a new READY or the lead's handoff starts the next try). A review with `n = 0` of such a PR spawns nothing: the lead gets one `REVIEW` tell that the PR is clean at that sha (`review::release::clean_due`; the once is kept in the host's memory, so a restart may repeat it). This is the first writer of `handoff` on a `spawn.requested` (readers: #1156). Set it only after the hub and every host run a build that knows it.

`doctor` also reads GitHub, not the log, for `orphan-pr` findings: for each repository in
`[orphan_pr] repos` of fleet.toml (absent: the machine's connected `[repos]`; `[]`: off), an open PR whose head branch is no live agent's worktree branch (an up agent's, or the last
tree a fleet-spawned agent landed in while it is down under an hour, respawning or booting) and that has had no
update for `days` (default 3) is named with its age, the issues it closes and their state. `doctor --apply` closes it, with a comment and the branch kept, only when every issue it closes is closed or closed by a newer
merged PR in the same repo; anything else is reported. Under `[watch_prs]` `ours`, the default, it reads only the `gh` account's open PRs (another author's PR on a live agent's branch is no orphan), and the limit of 100 open PRs, past which the repository is an error line and nothing is closed, counts those alone. A draft, or a PR touching a `guarded` path, is never
closed; `--apply` tells the root coordinator of each orphan it does not close, again on a later run once the earlier
tell is delivered; a tell still pending is not repeated. The default `guarded` is
`AGENTS.md`, `CLAUDE.md`, `README.md`, `docs/`, `schema/`; setting it replaces that list. A PR whose
file list hits `gh`'s cap of 100 counts as guarded. One that an open task has as its link is reported and never
closed (#3185). Nothing is closed while a live agent's
branch is unknown; a repo or row `gh` cannot read is an `orphan-pr` error line, and so is a
fleet.toml `doctor` cannot read (no fleet.toml, or no checkout, means the check is off). With `[orphan_pr] apply = true` (default off) the host's watch loop runs the same step every 30 minutes
from the fleet.toml of each spawn checkout the host knows (`[repos]` and `--repo`) (never its working directory: a service starts it in `/`), on its own task with a 5-minute limit: it closes the superseded PRs and tells the root
coordinator of each other orphan, again 7 days after the last tell and never while one is still pending (the log is the dedupe); with no root coordinator it tells nobody, and the closes still run.
When the TUI removes a worktree whose branch still has an open PR, its outcome line says so and
the root coordinator is told: the PR is a coordinator item from then on.

The same scan proves orphans and reports them as `proc.orphaned` (`why` says which proof
held; no `why` clears it). A process reparented to init that is a device or test tool —
`xcodebuild`, `maestro` (named `maestro`, or `java` whose args carry `maestro.cli.AppKt` or
`/.maestro/lib/`), `simctl`, `idb`, `xctest`, a `WebDriverAgentRunner`, or `log stream` —
whose process-group leader is dead (the group id names no live process) is an orphan once it
is two minutes old — the floor only spares a script mid-`exec`; its descendants are orphans
with it, except the fleet's own processes and everything under one. When the leader is alive
the older proof remains: two hours and a UDID that is neither connected (`devicectl list
devices`) nor booted (`simctl list devices booted`); a tool that names no device, or a list
the toolchain cannot produce, proves nothing that way. And a
lock's recorded holder still alive under init while its `owner` file names a dead process is
an orphan whatever program it runs — the tool list does not apply — and so is every member of
the lock's recorded `pgid` group whose ancestry reaches init or a proved pid: an owner that
exits normally releases the lock first, so a member of its group under a still-held lock is
an orphan by definition, with no age or device check. And a process reparented to init or a
service manager (`systemd`, `launchd`), or whose process-group leader is dead, rooted in a
worktree that is dead to the fleet — a linked worktree the fleet provably made (a spawn's
record names it, or the spawn's marker sits in the tree's git admin dir) whose recorded
agents are all down and that nothing claims — not assigned, not a spawn in flight (its
request or the marker's agent name), not a landing agent's — or a recorded worktree like it
gone from disk while its repo still answers `worktree list` — is an orphan once it
used no CPU between the scan's two samples or it is two minutes old. The same reparented,
idle-or-old proof inside a linked worktree under herdr's worktree directory, of a served repo
(marked by this instance or not marked at all) or one this instance's spawn marked, is an
orphan too when no live agent is assigned the tree and no spawn in
flight claims it (`stray in an unheld worktree`), but only once it is ten minutes old, idle
or not (a job someone made by hand may still run there and wait on the network; an unknown
start time proves nothing); the fleet need not
have made that tree, because the reparented process itself is the leak proof. Instances on
one machine share herdr's worktree directory, and a host knows only its own instance's agents:
a tree another instance's spawn marked is never this host's orphan ground, served or not,
unless this host recorded it (#721). A marker is this instance's when its agent id has this
host and session's prefix and this instance's log still holds that agent (a spawn record or a
presence): two instances may use the same session name. Only a herdr or a tmux host reads
herdr's worktree directory at all (tmux makes its trees there); an Orca host's ground is its
served repos' trees. A repository's
main checkout, a live agent's own worktree, a linked worktree outside herdr's directory (the
operator's own, or one a tool makes inside a checkout), a tree a spawn in flight claims, a
tree a live agent on this host made for itself (its directory named `<name>`, `<name>-…` or
`<name>.…`, such as `dv-12-check`; a name two live agents both match is nobody's, and a tree
a spawn made keeps the owner its record or marker names), a tree the fleet did not make whose
directory name gives it to one agent (full or compact name, as `retire` attributes trees)
that is up on any host or whose direct lead is up and is not the root coordinator, such as
`book-<lead>` a worker made over ssh, and the fleet's own processes
prove nothing this way, nor does a process still rooted in another live worktree. A process a
service manager runs — a member of a systemd `*.service` cgroup (a `*.scope` such as a login
session or a pane is not one, and the unit the scan itself runs in exempts nothing: a
ready-script leftover reparented into the host's own service stays provable), or a job
`launchctl list` names on its own pid (not `application.*` — every GUI app — and not the
fleet's `agent-fleet.*` jobs) — is spared every proof and reported as `proc.service` with the
process's start, so a reused pid is not covered; `proc`/`ps`/`doctor` show it kept as
`service <unit>`. The device
list is only read when a reparented tool exists to check. Doctor shows them as `orphan` findings and `agent-fleet kill` accepts them. The same proof inside
a live agent's assigned worktree is reported too (`stray in a live worktree`) but the fleet
never proves it killable — the tree's own agent can still `kill` the stray itself.
And a process attributed to a live agent — it or an ancestor carrying the agent's mark
(`AGENT_FLEET_JOB` in its environment, or the `HERDR_SESSION` and `HERDR_PANE_ID` of the
agent's pane record, or on Orca its `ORCA_TERMINAL_HANDLE` with the session its
`AGENT_FLEET_AGENT` names (#727); `AGENT_FLEET_AGENT` alone is a CLI identity (the human's, or
an Orca pane's) and attributes nobody; an environment the scan cannot read is unknown, never proof of
non-ownership), or it or an ancestor rooted in the agent's own worktree (its spawn's record
or marker, or the scratch tree its directory name proves), or a member of a `proc.detached`
group that names it — is proved its work, wherever it runs: never an orphan, never a kill
suggestion — the host drops it from the `worktree.procs` it publishes for any tree no
live agent holds (an orphaned or a forgotten one alike), so every reader of the record
(doctor's findings and `killable`, the hub, the tui, `kill`'s own proof) agrees — and
the watch counts it toward the owner's hogs. A `run --detach` job's whole
group attributes through its `proc.detached` record even with no mark read — the record
is honored only while the leader's environment still reads `AGENT_FLEET_JOB` of that
agent. A process in a
repository's main checkout attributes to nobody: it is kept as unattributed, never an orphan.
Sparing is broad but signalling is narrow (#449): a retire, a kill, or an "agent gone"
proof fires only on fleet-issued evidence — the job mark on a recorded group member or
a still-parented process, an env-verified `proc.detached` record, or a job or pane marker
whose reparented root's cwd lies in a tree the agent ran — and never on a process under a
login shell or a `tmux`/`screen` server. Everything else attribution names is spared
only. The marks make `kill` work the same way: a process
marked for the caller — its own detached job, or a leftover of a tree it runs from — is
killable by it wherever the mark places no recorded worktree (#224, #143). So is a leftover of a tree the caller killed, once a `proc.killed` record names that process attempt. An orphan in a main checkout recorded as another agent's `--in-place` home stays refused for every caller, a lead included: a live in-place agent protects its checkout by design (#143).
A process a `proc.kept` covers — the pid's start time still the one it declared — carries
no scan proof at all. Proof, report-only visibility, keep and service ownership are states of
one record keyed `<host>:<pid>`; `started` is the attempt id. A scan proof without it folds
nothing, a live claim wins over a scan proof of the same attempt, a proof of a newer attempt
is a new process rather than a write against the old one, and an older attempt's late event
is refused. A scan clear ends only a scan-proof state, a keep's end only the keep state, and
a service clear only the service state. A descendant of the kept process, started at or after it,
is covered the same whatever its cwd, across worktree and agent-tree boundaries — only the scan, walking real parentage, clears its record; where only the records are read — `doctor`'s findings,
`proc`'s verdict — a keep answers for the pid it names alone, so a reparented stray that
shares the tree but not the parentage keeps proving. Nor does a process with a live
`agent-fleet` process at or under it, or anything under such a process: a shell backgrounded
around `agent-fleet merge … | tail` waits on it; once that child exits, the other proofs apply
again (#377). `agent-fleet keep <pid> --why
<reason> [--until <time>]` writes one, only for the agent the process's marks name (#3083), else the
one agent whose assigned linked worktree it runs in, or its lead (for a process that is nobody's by
either, as in a shared tree or a main checkout: the caller itself, or with
`--for <agent>` a domain-lead or the root-coordinator). The keeper and the owner must be
agents the hub knows up, on any host: an agent whose pane is on another host keeps, on this
one, the job it started here over ssh. An id the hub does not know is refused. The write uses
this host's token: a host-scoped token (`agent:<host>`) posts only as this host's agents, so a
keep for an agent of another host needs a token that may post as it. The keep ends when `until` passes, when the owning agent retires, or when the host's scan
finds the process gone or a zombie (`proc.unkept`; a process started after the scan's table
read is not judged gone; another start on the pid is not an end, so a reused pid stays kept
until its process exits), and one without an `until` also lapses once the owning
agent has been down for `KEEP_DOWN_GRACE` — a little over two scans, so a restart or a
reboot gap is no proof — holding again if the agent comes back. That lapse is not an end:
the record still blocks scan proof and any automatic stop, because the owner may return.
`ps`, `doctor` (a `kept` finding) and `agent-fleet proc` show it while it holds.

`agent-fleet run --detach <cmd>…` is how an agent starts a job that must outlive its shell
(a build that runs for hours). The job is spawned in its own session, so its own process group, with
`AGENT_FLEET_JOB` set to the caller's id, its stdin closed and its output appended to
`<data dir>/run/<pid>.log`, and a `proc.detached` record names the caller its owner: `ps`
lists it, the watch classifies it as the owner's, `kill` accepts it from the owner (the
whole group, by pgid), and the owner's retire stops the group — TERM then KILL by pgid —
before the tree goes. For an in-place agent a retire stops only the marked processes,
never an unmarked one in the shared checkout.

With System Integrity Protection on, macOS shows nobody the environment of the system's own
programs, so the mark of a job that is one (`run --detach -- /bin/sh -c …`) cannot be read. With it
off the mark is read, as on Linux. Where it cannot be, the host confirms the record by what it
sees itself (#3083): the leader has its own session, no terminal, is no login shell, neither it nor
a process above it is a job of launchd in any of its domains, and it started at most 10 seconds
before the record came in on the live stream, by the host's clock. What cannot be told is a no, and
so is a record that came with a reconnect or before a restart of the host. A confirmed job is its
agent's to `kill` by its session, as on Linux.

A host's self-update compiles as a job of this queue (scope `agent-fleet self-update build`) on a
machine with `[heavy]`. A machine's fleet.toml that cannot be read is the one case it builds outside
the queue, and the host's log says so: a broken file must not hold the update that may mend it.

A build starts only with the memory floor and 5 GB available, or half of the machine's memory where
that is less (#2224): its own compiler takes what the floor does not cover. A build short of that has
no turn, so it holds no job behind it, and the answer's error names memory. Ending a running build
goes by the floor alone.

A running build is no seat for one other job (#1370): beside a build alone, one job starts whatever
the load ceiling, after the usual gap; the next meets the usual rule with the build counted. Under
the memory floor the build counts, so nothing starts beside it.

Where jobs run one at a time (`max_load_per_core = 0`, the default), or where `[heavy] update_last
= true` says so, the update goes behind every job. Its build starts only when no job runs or waits
and memory is over the floor; it files no ticket meanwhile, so it stands in front of nobody, and
its age counts for nothing. A running build is ended when a job that waits finds no memory beside
it, by the count its own admission uses, or memory is under the floor beside a job that runs. It
holds no merge gate while it waits or builds; once the new binary is installed, new gates wait for
the restart, as on any machine (#2651). `doctor` says it only once tries with no quiet moment have gone on
for 12 hours; nothing pushes the update ahead. A binary from before `update_last` refuses the whole
file, so no fleet.toml takes the key until every host runs one that knows it; an older binary's
waiter counts a running build as any job, and its own waiting build keeps a ticket, which newer
waiters pass by.

Elsewhere the build waits by age as every ticket does, and one whose update has been due for 30
minutes starts beside one running job, ahead of the other waiters (#2374): over the memory floor,
the load under 1.0 a core, after the gap, with no merge gate waiting, beside a running gate only
under the usual ceiling, and never beside a second build. The build runs at the low priority of
heavy jobs with 4 cargo jobs.

The host's timer asks for no update while the 5-minute load
is over 2.0 a core; with the queue, once an update has been due for 30 minutes (the count does not
start again when `origin/main` moves) it asks all the same, as the build waits for room in the
queue. A merge under way goes first either way. It queues only when there is
something to build, without the clone's lock, and builds what is newest once seated. While it
waits it holds no new merge gate. After 20 minutes with no seat it keeps its place as a stopped
waiter does (where the build files a ticket) and answers `update.result` `failed` with an error that begins `no seat in the heavy
queue`: no failed try, so it is asked again, and a `doctor` `update` finding only once such tries
have gone on for an hour.

`agent-fleet run --heavy <cmd>…` is the machine's long-job queue: with `[heavy]` in the
machine's fleet.toml it waits for admission on the `<data root>/heavy` lock (above) and then
runs the command in the foreground — inherited stdio, the command's own exit code — the
running mark naming the process's own pid, which `exec` keeps when it becomes the command.
`--heavy --detach` runs the same queue's admission around the detached spawn: the grant and
the seat are one locked step, and a spawn whose record cannot be written is stopped and its
seat released. Any actor may run the foreground mode — the job needs no agent to own it;
`--detach`, with or without `--heavy`, records a `proc.detached` and so takes an agent. With
no `[heavy]` section the queue is off and `--heavy` runs at once. A binary from before
`[heavy]` refuses a fleet.toml that has the section (`FleetConfig` refuses unknown fields):
remove `[heavy]` from the machine's fleet.toml before rolling a host back.
`[heavy] commands = [..]` in the machine's fleet.toml or a repository's lists commands counted as
heavy (`hook bash`, below). A binary from before the key refuses the whole file, so no fleet.toml
takes it until the hub and every host run one that knows it.

The same scan watches process groups no agent pane or held lock owns. CPU is summed over each
group between the scan's two samples; a group at or over 50% of one core in three scans whose
first sample is at least 15 minutes old is reported as `proc.hog`, with its member count, the
first at most 1024 member pids, and the root-first parent chain of the member that used the
most CPU. A cool scan, an owner appearing,
or a reused group id resets the count. When every member carries a killable `proc.orphaned`
proof the host stops the group itself through the identity-checked TERM/KILL sweep and records
the outcome in the report; a `stray in a live worktree` is visibility, not that proof. A group
with one unproved member is report-only. The report clears once the group is no longer hot.

### The watch tick

Every 2 minutes the host classifies every process an agent started: everything under the
shells its agent program runs (an agent's own process, its pane shell and its other direct
children — MCP servers — are never classified), plus the members of every `proc.detached`
group, claimed by the record's owner, plus the proved orphans, each claimed by the
agent whose worktree it runs in. A process under 2 minutes old or with no start time is not
classified, nor is one with a listening TCP socket (a server it keeps) or `mcp` in a non-flag word of its argv (an
MCP server started through a shell), or anything under them. Nor is a command with an
established TCP connection anywhere under its shell, now or at a tick within the last 5 minutes
(a network wait such as `gh pr checks --watch --interval 60 | tail`: a poller and its pipe
readers sit at 0% CPU between polls, and holds a connection only around each poll). For
`gh pr checks --watch` and `gh run watch` the 5 minutes grow by two of its own intervals
(`--interval`, else `gh`'s default; at most 30 minutes) and run from its start, or from the
host's own start if that is later, while no connection was seen; that holds in a `proc.detached`
group too; and until they are over the host also looks for its connection every 20
seconds between ticks: the tick alone meets a 60 s poller at the same point of its cycle each
time (#1380). Past that it is judged as any other. Each gets one state:

- `working`: over 1% CPU over the interval, its stdout/stderr file changed, a child started
  since the last tick, a device tool other than `simctl bootstatus` (`xcodebuild`, `maestro`,
  `simctl`, `idb`, `xctest`, …), an `xcodebuild` test action whose own simulator shows test
  progress, or a descendant that is any of these, waits, or listens. The simulator proof is
  scoped to the destination UDID; a `name=`/`OS=` destination earns that id only when, after
  any trailing xcodebuild action word is stripped, its exact device name resolves to exactly
  one booted simulator. A parallel-testing clone instead belongs to a live `xcodebuild` test
  action that started before its `launchd_sim` under `XCTestDevices/` only when exactly one
  such driver exists; overlapping drivers, or no such driver, give the clone to nobody. Under
  the scoped `launchd_sim`, the runner and app under test (app extensions included through their
  container paths), plus `com.apple.WebKit.*` work started after that app, count when they
  started no earlier than the `xcodebuild`: one of them started since the last tick, or their
  CPU in sum is over 1% of the interval. No scoped device proof, or an ambiguous one, earns no
  credit;
- `waiting`: in a watched lock's queue (`<lock>.waiting/`), with the lock and since when;
  nothing under it is classified;
- `hung`: none of the above for 2 ticks in a row. Output on a pipe or terminal is not seen, so
  it does not count as work. When `lsof` gives no answer (an error, a timeout), nothing is hung and the tick does not count;
  a tick after a gap of more than two intervals (the machine slept) only re-reads the table;
- `orphan`: a `proc.orphaned` proof holds.

A zombie (STAT `Z`) has exited and only its parent can reap it: it is never classified, never
counts as a child, and is not evidence. A filter at the end of a pipe (`tail`, `grep`, `cat`, …)
is not `hung` while a sibling in its process group (same parent, at any depth under the tool
shell) has a subtree that is not hung (a writer that is too young to judge, or waiting): the
writer is judged instead. If the writer is hung too, the pipeline is one report. A `sleep N` or
`timeout N` inside its own duration plus one watch interval waits on its clock and is never
`hung`; past that slack it is overdue and judged as any other process. A fleet command that
waits by design (`agent-fleet merge` on pending checks, `spawn`, `self-update`) is timed the same
way, by its own deadline (merge: its 75 min hub wait plus a 60 min gate; spawn: 10 min;
self-update: 20 min plus its 35 min lock wait), and so are the filters reading its pipe and the
shell that only wraps them (#316). A file follower (`tail -f`, `less +F`, `journalctl -f`),
Xcode's simulator service daemons, and `git fsmonitor--daemon run` with the stopper subshell of
its `sh` wrapper (Claude Code's file watcher, #463) are idle by design, never `hung`, and a
`proc.hung` logged for one clears; a wrapper that only
launches one waits with it. Simulator start order is part of the attribution: work started
before this `xcodebuild` proves nothing, and booted-device daemons such as SpringBoard never
count as the test's progress because they predate the app under test. This proof has a known
bound: a test can legitimately wait while both the runner and the app sit below 1% CPU, and
that run is flagged after the usual two idle ticks. A clone that outlives a killed driver can
likewise be inherited by the one older live test driver; that case is accepted because it
requires CoreSimulator to leave the clone booted with its app still burning CPU, and it has
not been observed. When the `[checks] ios` preset is off, a
run whose own simulator work is gone or stays under the CPU bound is judged as any other
process; with the preset on, `xcodebuild` remains a device tool and is `working` while it runs.

The topmost hung process of a chain is reported as `proc.hung` with every hung pid under it
(tops of one agent in one process group, the members of a pipeline, are one report: the
lowest pid's),
its command, start, and evidence (CPU, the output file's last change, the deepest descendant's
command, the lock it holds), re-sent every tick that confirms it with `checked`. The report
clears when its pid is gone or is now another process, when a parent's report covers it, or
when its agent's tree was walked and found it working or waiting, or when no tick confirmed it
for 6 minutes and it is not idle now; until then a tree the tick could not read, or a process that left the tree,
leaves it standing. A `hung` or `orphan` process, and a
`waiting` one past 30 minutes, raises a `msg.sent` of kind `HUNG`, `ORPHAN` or `WAITING` with
`ref` `<host>:<pid>`. An orphan's agent is the one whose worktree holds its directory,
except when its argv or that of a process under it names `agent-fleet merge <repo>#<pr> <sha>`
(the merge, or the shell that ran it): then it is the actor of the latest `merge.requested` for
that repo, PR and sha. A merge run on its own host writes no request, and the directory rule
decides (#377). When the agent that started it is up, the first tell goes to that agent
alone; when the process is still there one watch sweep later, the notice escalates to the lead
that owns the agent, not to the coordinator too: host notices are the owning lead's, the
coordinator keeps decisions, blockers and READY PRs (#456). The root coordinator hears only when
there is no lead in the fleet tree (no agent, no lead, or a lead outside the tree). The disk
sweep's one-line `INFO` about a retired agent's share goes to that agent's lead when the
share freed at least 0.1 GB or has a fresh kept item to name; its `BLOCKED` asks go there
too, and so do a dead agent's
worktree lines (`dead_tree_after`): one `INFO` per lead, the coordinator keeping only what
has no lead. When the agent is down or unknown, that escalation is immediate. Each recipient
is told once per episode, and a hung tell waits until its report is in the log. An episode is the process itself: it
dates from the process's start, not from its `process.hung` or `proc.orphaned` record, so a
report that drops out for one scan and comes back is not told again (#307, #456); for an
orphan, only a new `why` for the same process is. Its `kill:` line names only the
pids `agent-fleet kill` accepts, by the same rule; when it would refuse the top, the tell says why
instead of giving a line that fails (#302).
A hung tell carries that line for the agent that started the process; its lead reads `ask <agent>`
instead, and gets the line only when that agent is down or outside the fleet tree (#1380).
A worktree the fleet made (herdr or a spawn) that no agent holds, with unpushed commits that
main does not already hold (`in_main`), agentless for 24 h, raises one `ORPHAN` tell to the
root coordinator with `ref` `<host>:<path>` (#455). It carries the `agent-fleet ask` (task
`orphan-<host>-<path words>`; trees whose keys differ only in punctuation share it, each ask
naming its own `--context`) that puts the worktree to the operator (push, remove it, or keep
it); nothing pushes it. A tree whose commits the repository it reviewed holds, with nothing else
unique, raises none (#2882). When the ask is already open, the host tells the coordinator once
(`INFO`, `ref` the same key) with the `agent-fleet ask withdraw` to run: the hub takes a
withdrawal from the asker, not from a host. While the host does not know yet whether the tree has
something unique, it sends neither. Agentless is `Worktree.orphaned`, set when the tree's last worker
goes down and kept across changes to its data, and moved to the time of each `agent.usage` that
puts a worker's cwd in the tree (#477): one that leaves without a down leaves it counting from
its last sight; a tree no worker was seen in counts from its
last `worktree.state` change. It is told once per stretch: a new tell needs a new stretch (a
worker that comes and goes again, or for a tree without the clock a new `worktree.state`
change), or the last tell aged out of the log the host keeps in memory.
An orphan proved by a
dead lock owner also lists the simulators booted on the host, which may keep its holder alive,
with the `xcrun simctl shutdown` that releases them. Doctor shows `proc.hung` as `hung` findings
(subject `<host>:<pid>`), `agent-fleet kill` accepts its pids as above, and `agent-fleet proc
<pid>` prints what the log says of a pid on this host: `hung`, `kept` (a `proc.kept` on
the pid itself still holding, or a `proc.service` ownership, shown `service <unit>`),
`orphan`, `waiting`, `no report` or `gone`. Apart from a hog group whose every member is a proved orphan and none still named by a `proc.kept` record, nothing is killed
automatically.

## Spawning

The fleet starts agents itself. A `fleet.toml` says how (`docs/fleet.example.toml` is the
commented reference, and the template `agent-fleet init` writes): a `session` (absent: the herdr session the CLI runs
in, from `HERDR_SESSION`), a `base` ref (default `origin/main`), a
`brief` template next to the file with `@@KEY@@` placeholders, an optional `ready` script run
inside a new worktree before the agent starts (absent: the new tree's own
`.agent-fleet/ready.sh`, run as the host user with the tree as `$1` only when it is the copy
committed on `origin/HEAD`, the trust rule of a repo's `[sweep] clean`; a copy that differs or is
not committed there is logged and skipped, and a run that fails fails the spawn. So a repository
brings its hook to a fleet.toml several repositories share, and a `ready` in fleet.toml replaces
it). `ready` and `retire` take a program of the checkout and arguments (`"./dev retire"`), split
at spaces with no shell, the fleet's own arguments after them; a value that names a file as a
whole is that file. An optional `retire` script (same path rules; the
scalar key or `[retire] script`) run
with a closed agent's worktree as `$1` (absent: the repository's own `.agent-fleet/retire.sh`,
#1897, only as committed on `origin/HEAD`, unmodified, executable and inside the checkout; one
that does not qualify or cannot start refuses the retire. A closed pane runs the key only. A repository inside the tree or a
submodule with unpushed work refuses before any script, and so does a tree an agent or a shell
stands in; a script found by its place also gets
no locked tree and no commit on no branch. With no script at all, `agent-fleet retire` runs `git worktree remove`,
which deletes ignored files such as `target/` with the tree; it refuses commits on no branch,
processes still in the tree and unpushed submodule work, and forces only past changes
`--decide` accepted or clean, pushed submodules. Before any removal, forced or not (a plain one
takes ignored files, and a repository in an ignored dir with them), every repository inside the
tree (submodules nested or deinited, any embedded `.git`) must be clean with no commit off a
remote, reflogs included; a refusal names up to three of the commits by sha and subject, and for
commits only a reflog holds says to check them, put what is needed on a branch and push it, and
drop the rest with `git -C <gitdir> reflog expire --expire-unreachable=now --all`; the host's retire of a closed pane runs nothing).
The tree's own HEAD reflog and `refs/worktree` go with it too. A commit only they hold refuses,
unless it is the head of a merged PR or an ancestor of one (#1530): GitHub keeps those. Only the
answer of `gh pr list` (your merged PRs in the repository of the tree's `origin`, the last 1000)
says so, never a ref such as the merge gate's; it is asked only when it decides, and once per
repository in a sweep. No GitHub `origin`, a `gh` that fails and an answer that does not read
refuse. So do a commit on top of a merged head, a closed PR's, and the version before a rebase. The
refusal names up to three commits by sha and subject, for more of them a command that lists all,
then the command that drops them for good (past 20 reflog entries its general form). Only its fixed
part, which names the tree, gives the class and the dedupe key; the count (without an answer the
merged commits are in it), the commits, GitHub's answer and the commands are evidence.
Where no `retire` hook judges the tree, the retire reads who is in it before any pane closes
(#1444): a process outside the closing panes' own trees that it may not stop itself refuses
with every pane up, as does a process table it cannot read; one that leaves within 5 s does
not count. A retire a rule asked closes, with the agent's pane and before it, a bare shell pane
(no agent in it) of the same workspace whose shell is in the tree, idle (the sweep's proof) and
at an empty prompt (its last line ends in `$`, `%`, `#` or `❯`), only when such panes hold all
of those processes. Every bare pane a retire or the sweep closes is asked again right before its
own close (#2864): no agent in it, the same window and shell, the shell idle and in the tree (read
from the process table last), and what listed it (an empty prompt; or nothing typed since, and for
a down agent's or the sweep's the pane still tied to an owner of the tree). The first that is not
proved, or gets no answer, stays and ends the retire: the answer names it and any pane already
closed, and the tree is not removed. A gap of milliseconds stays between the question and the
close. What `git worktree remove` would refuse on (a locked tree, work only the
tree holds) is read at the same point. Before
the tree goes, a retire waits for the closed pane's processes to leave it, then stops the
retiring agent's own leftovers itself — TERM, then KILL after 5 s — and the provable test
daemons leaked into the tree with them (an `agent-fleet hub`/`host` on an instance and data
dir no `agent-fleet instances` entry owns, the data dir under a temp root or the tree
itself — the same proof `kill` uses — orphaned or under
an orphaned leftover, with the daemon's own children, and never a live session's, a
service manager's or the caller's own
lineage), and says so in its result
(`stopped 12 TERM, 34 KILL`), with the disk the tree freed (`freed 3.6 GB`). Under the same
locks it removes the retiring agent's legacy cache directories directly under `~/.cache` (the
short name exact, or plus `-` or `.` and a suffix, attributed to it alone as in the disk
breakdown, and not while a respawn under its id is in flight) when no live process has one
open (proved as for `doctor --apply`), reporting
their bytes as `cache freed`; a busy or unproven cache is left and named in the result. Only a proved
leftover is stopped: one reparented to init or a service manager, or under a dead group
leader, plus a descendant still inside one's own process group; a process that is
an agent program, under the multiplexer, a session multiplexer's server (a `tmux` or `screen`
daemon keeps the tree as its cwd but is never a leftover, and the panes it holds are never
swept), an ssh ControlMaster or its ProxyCommand (a `git push` in the tree can leave one
there), a live browser's crashpad handler, under a live parent the fleet cannot name (an ssh shell, an editor), in another
agent's tree or the caller's own is never stopped, and a descendant that left the leftover's
group — a setsid'd daemon — is a tree of its own. Nor is a process another agent's keep
covers stopped under the automatic-stop rule: its cover crosses agent trees, so a descendant
of one agent's kept process stays covered in the retiring agent's tree, and the other agent's
retire or tree cleanup leaves it alone; because a
detached job's group signal is indivisible, one covered member refuses the whole group. Only
the retire of the owning agent itself exempts that agent's keeps, which the successful retire
ends; a tree cleanup retires no agent and honors them. With no `retire` hook to judge it a tree
still held by one of these is refused as before.
A hook or command that outlives its time limit (the `ready` and `retire` scripts, the sweep,
a tool call the host checks) is killed with its whole process group — its grandchildren go
with it, where a lone `kill` of the child used to orphan them. The `retire` hook alone keeps
the caller's process group instead: a signal sent to the caller's group (a Ctrl-C on
`agent-fleet retire`) reaches it too, so an interrupted retire leaves no hook still holding
the lock fd — and its timeout can only kill the hook itself. `[merge]` for `agent-fleet merge` (see Merging),
`[vars]` for extra tokens (and, in the machine's file alone, `host_tick = "off"`: the host does
not run `coordinator tick` itself, which it else does every 5 minutes on the coordinator's machine,
or with none up the hub's; with more than 8 repositories the interval grows with their number. A
machine with no snapshot takes what it sees as its baseline, but for PRs that fail or conflict. A
change line of a `TICK` that another machine told within two intervals is taken into the snapshot
and not told again), `[profiles]` —
a `kind` (the `agent.start` program), `args`, `unset_env`, `env` and `env_file`, a `prefix` for agent
names, an optional per-repo `cap` (the live and pending agents of the profile; a reviewer at rest with
its review recorded and nothing new waiting for it is not counted, #2437), a `fallback`, `handoff_min`, an optional profile-level
`host` pin, an optional `review` profile (see Reviewer at READY) with its `review_ready`
opt-in, and `browser` (see Browser
tools) — and `[[rules]]`, first
match wins, a rule with no `match` being the default. A rule's optional `repos` (#1347) lists the
repositories it applies to, in any case, each one in the file's `[repos]`; absent, it applies to
every repository. `match` and `repos` must both hold, so `repos` with no `match` is those
repositories' own default. A handoff takes its profile from `--to` or the profile's `fallback`,
never from the rules. An older binary refuses a file with `repos` in a rule: set it only after
every host that reads the file runs a build that knows it. `repo rm` refuses a repository a rule
names. A rule's `host` is one host or a list of
hosts it allows: the spawn goes to the allowed host under the load, disk, memory and swap limits
with the lowest 5-minute load per core from its latest `host.health` (a stale report is skipped);
list order breaks ties within 0.1 per core, and `spawn --dry-run` prints each candidate's load. `match` keywords are
case-insensitive whole words against the issue's title and labels — never the `--scope` text, which narrows the
work and never picks the worker; `label:x` matches only
a label named x. Config errors name the line that is wrong: an unknown profile, a fallback
cycle, two defaults (for every repository, or for one), no default for every repository, a
repository in a rule's `repos` that `[repos]` does not have.

### Reviewer at READY

For a worker that cannot run review subagents (#369), its profile names a reviewer profile:
`review = "<profile>"`; `review_brief = "<file>"` next to fleet.toml is the reviewer brief, else a
generic one. `review` may be a list, `review = ["reviewer", "codex"]` (#564): at READY the host takes
the first candidate that is not the author's own profile and has a seat under its `cap`, quota on
its host (the check `spawn::decide` uses, agy's stricter rule included) and trust there; the host
is the author's, so there is no host fallback. Each skipped candidate is named in the spawn's `why`
(`codex skipped: codex quota exhausted on <host>`). When none can take it, the lead gets one
`BLOCKED` naming every candidate and its reason; the flow state stays `Ready` and the host asks
again every tick while the PR is open at that sha, however old the READY. The host reads both from the connected checkout's base branch (`origin/HEAD`, else
`origin/main`, as of its last fetch), since that checkout is often behind it; when the base branch
has no fleet.toml it reads the working tree's (or the machine's), and logs once when the checkout
has a fleet.toml of its own. The spawn still reads the reviewer profile from the working tree, so a
base-branch `review` whose profile the working tree lacks is ignored and logged once until the
checkout is pulled. When an agent spawned on this host and session from such a profile sends a `READY` tell naming `<owner/repo>#<pr>`
(the first one in its `ref`, then in its text; any repository's, so a PR in a submodule's repository counts) and a full commit sha (the text's last word of 40 hex digits), the fold's PR lifecycle keeps that READY as durable review evidence: a later ordinary tell does not overwrite it and it does not age out. Before spawning for one, and before telling the lead why it cannot, the host asks GitHub whether the PR is still open (one fresh positive answer lasts a minute, a negative one an hour; a failed check does nothing this tick): a READY of a PR merged or closed outside `agent-fleet merge` owes no review, so it neither resurrects a reviewer nor tells anyone (#610). While the lifecycle still owes the reviewer, the host
writes the attempt: `spawn.requested`, then (once the hub took it) `task.created` `task:<repo name>/<name>` titled `review <owner/repo>#<pr> at <sha8>`,
and `task.assigned` to the reviewer with the worker's lead as lead. The reviewer borrows the author's tree only when that tree can hold the PR (#569), the review profile is not pinned to another host, and the tree's HEAD is the PR head at spawn time — a live `git rev-parse HEAD` then, not a scan's or a spawn record's word for it, since the author may have moved the tree since either was written (#713): the PR is in the worker's repository, or its repository is an initialized submodule checkout at the PR commit inside that tree (#617). The tree is the spawn record's answered one, or — the record unanswered, failed or pruned, and never an `in_place` one — a scanned worktree of the same repository on a branch whose live HEAD is the PR head: the scan still knows the author's tree long after the spawn record prunes. A claude author reviews its own PR with review subagents in its own session,
and a reviewer spawn is only for an author that cannot run them. The first attempt's spawn is for
`<review prefix>rv<pr>-<sha8>` of the review profile (a re-asked one at the same sha appends `-r2`,
then `-r3` and so on, so a finished attempt's agent and task ids are never reused). In the borrowed form it is in the worker's repository, on the
worker's host, with `worktree` set to the tree the worker's spawn was answered `ok` with — or, for a submodule PR, the initialized checkout inside it — and
`branch` the worker's: the reviewer opens there, as a handoff does, and reuses its build. Only an initialized gitlink checkout whose own top level is that path and whose HEAD is the PR commit counts; a checkout at another commit falls back to the fresh form, and a path escaping the worker's tree, one never initialized in the tree's local config, one the parent's index does not register as its gitlink, or one whose URL names another repository, is no checkout. A review profile pinned to another host is honored rather than refused (#616): the reviewer starts there in its own fresh worktree. A PR of another repository than the worker's tree without such a submodule checkout likewise cannot borrow that tree, so the reviewer gets a fresh worktree on the pinned host, else the worker's. A fresh spawn leaves `worktree` unset and makes its own `branch` (the reviewer name): the spawn fetches the PR head into the checkout when the ordinary fetch did not bring it (`pull/<pr>/head` of the PR repository's `origin`, or its GitHub URL when the worktree is of another repository) and positions the tree at that commit with a detached HEAD before the agent starts — the light form (#713), in which the repository's ready hook does not run unless the review profile opts in with `review_ready = true` (for a review that must build or run the gates), and which the light tree shares with no one, retiring with the reviewer. The fresh worktree is in the PR's repository when the worker's host connects that repository (so its fleet.toml can be read), the host that will run the reviewer connects it too, and that fleet.toml knows the review profile (the spawn reads the profile, and `auto_retire` its `[idle]`, from there), else in the worker's repository, fetching the pull ref from the PR repository; a pinned host that connects the worker's repository but not the PR's therefore uses the worker's. It starts nothing, and the host logs why and tells the worker's lead `BLOCKED` once, when the review profile is pinned to a host that has not reported here or whose last `host.health` does not list the checkout repository (that host could only fail the spawn), or when the review profile is claude and the target host's
last `host.health` lists the checkout repository in `claude_untrusted` (the fleet never answers Claude's
trust dialog: the operator trusts the repository once there, by running `claude` in its checkout
and accepting its question about the folder); `merge` then reports the review
missing ("no reviewer host") at once. The worker's host also logs and tells the lead `BLOCKED`
once when the worker's repository is unknown or not connected there; `merge` keeps waiting for
that review, because that case does not refuse the placement: `merge` predicts a reviewer
(a fresh tree when the worker's tree cannot be borrowed, so a missing tree never blocks it) and
reports the review missing ("no reviewer host") only when the placement is refused — the pin
and trust cases above — or when the worker's host is not live (no report within one liveness
window, or none past it since the READY), so that no writer is left that can owe the spawn. It has no issue (the
worker keeps its task) and the worker's lead as lead. An existing task, agent or spawn of that name holds off a duplicate. A
new `READY` at the same sha does nothing while that review is still due, requested or running; once it is gone, a fresh `READY` asks the next attempt; a sha with a posted independent review owes no other while an accepted verdict stands there or the review's writer is still up (#1386), and the verdict stands; and a `READY` at a new sha always starts a new reviewer. A `READY`
missing the PR or the full sha, or a brief that does not render, is logged by the host once; a
spawn the hub refused is asked again next tick, and a spawn whose task write did not land has only that deterministic task and assignment retried. Since replica order is not causal, a reviewer spawn or result that folds before its READY is replayed from the canonical spawn table when the READY lands, and a result that folds before its request applies when that request lands; one written before a fresh same-sha READY remains the prior attempt's evidence. Replayed spawns are tried in request order, so one the independence rule refuses does not starve a later independent spawn. The reviewer is independent of the work: the current implementer and every replaced predecessor are refused as reviewers, and a handoff that would make the active reviewer the implementer does not move the work. The generic
brief's `@@TREE@@` paragraph names the form. The reviewer looks whether `git rev-parse HEAD` is the sha, at the start and
again before it posts. Where it is another commit, the author has moved the tree (#2830): the review goes on from the commit alone, the repository's rules (AGENTS.md and the like) included, with no
build, test, checkout or stash, and its comment names the sha read, says `the tree moved to <x>: tests not run` and how the checks stand at that sha, or that nobody ran the tests.
Only when the commit cannot be read does it post a `not reviewed`
PR comment with no `REVIEW:` line, tell the lead `BLOCKED` and stop with its task open; a brief from before #2830 does so for any other HEAD. That stop is a failed attempt, not a finished review: once the review is due again the host closes the stopped reviewer's task itself — an open one only mattered while the attempt was live, because closing it then would have ended the review `Gone` and let merge pass — and the mismatch end retires the reviewer on the recorded-review rule's terms. The BLOCKED's fixed shape — `HEAD is <what it printed>, not <sha8>: not reviewed`, keyed at the PR — folds the review back to due once per sha, and the host's re-ask is forced into the light form however well a tree fits, so a mismatching tree cannot fail the review twice (#713), and the light form never checks out, commits, stashes, resets or edits. In a light tree the commit is already checked out and nothing needs restoring; the reviewer changes nothing either way. Either way it reviews the commit (`git diff <base>...<sha>`, `git show <sha>:<path>`)
and builds or tests only while HEAD is the sha and `git status --porcelain` is empty, posts ONE PR comment whose last
line is `REVIEW: <sha> <n findings>`, never writes a `VERDICT`, pushes or merges, writes `review.posted` with `agent-fleet review-posted <owner/repo>#<pr> <sha> <n>`, then `task done` its task and tells the lead
`DONE`; the host appends that evidence command to a custom `review_brief` too. When the lifecycle records that reviewer's `review.posted` — `Reviewed` by that reviewer at that sha — and the reviewer is not working, with no unanswered lead message and no open task assigned in its current idle stretch, its host writes one `retire.requested` (`rule: review.recorded`) for it; the ordinary retire path then runs, so a borrowing reviewer only closes its pane and a fresh reviewer retires with its own tree under the usual uncommitted-work guards. Once that retire removed the reviewer, the worker's lead hears `INFO` what it did. An `[idle] exempt` name or worktree is kept before this rule. This is the review lifecycle's end of the reviewer, not an idle timer: a reviewer that has not recorded its review stays up under the ordinary idle and stall rules, and a post still pending on its spawn result retires nothing. Once recorded, that end survives a newer READY, the PR's merge or close, and a reopen: the scan is a scan of a durable fact, not a race with the current review state. What it was told and never read keeps it for an hour only (#2822), when it has no open task and its PR was merged or closed, or its review is at the head the PR has now (the newer of GitHub's and the READY's; not known keeps it). While the PR is open, a tell sent after that review keeps it still, unless its kind asks nothing (`TellKind::asks_nothing`: INFO, FYI, NOTE, ACK, DONE, MERGED, REPORT): it may be the next round. One it read and did not answer keeps it as before. A repository's `review_brief`
may place `@@TREE@@` where the worktree instructions belong. A brief without that token is unchanged in the borrowed form; in the light form the tree paragraph is prepended, because a brief written before the token existed assumes the borrowed form. A borrowed tree is the
author's, never the reviewer's (`review::borrowed`: the host-made reviewer spawn with
`worktree` set, or a handoff of one, followed back through `replaces`): retiring the reviewer
closes its pane and leaves the tree, as for an in-place agent, and is refused while its spawn is
unanswered (its pane may still come up); the author's retire treats a reviewer in it as holding
the tree from its request until an `agent.down` after its answer; a submodule checkout inside the
tree counts as in it, because removing the tree would remove that checkout too (#617). A fresh reviewer owns its tree, which retires with it. `doctor` does not report the
author and its borrowing reviewer in one tree as `duplicate`. Brief tokens:
`@@NAME@@ @@SLUG@@` (the PR's repository) `@@REMOTE@@` (`origin` when the reviewer borrows a tree or checks out the PR's repository, else the PR repository's HTTPS git URL) `@@PR@@ @@SHA@@ @@SHA8@@ @@WORKER@@ @@LEAD@@ @@TASK@@ @@TREE@@` and `[vars]`. The lead
still gives the deciding verdict (`agent-fleet verdict`, or the reviewer's own); `merge` reads
the verdict and the independent-review state from the PR lifecycle, never from comments or the
last-report projection, and waits for the reviewer's own `review.posted` before merging. No `review` key, nothing
changes.

A rule's `profile` is one name or a list (`profile = ["devin", "codex", "agy"]`). With a list, `spawn`
takes the least-loaded listed profile that is under its `cap` and whose agent program has quota on
the host; list order breaks ties, and the decision line (`spawn --dry-run` prints it) says which
was skipped and why. When none of them can take it, the first one's `fallback` chain applies as for
a single name. `--profile` still bypasses the list. A profile's `host` pin overrides the rule's
host choice for that profile and is strict: pressure on the pinned host refuses rather than
rerouting. An explicit `--host` still wins over the pin. A handoff stays in the old worktree on
the old host, so a profile pinned elsewhere cannot take the handoff.

Quota means more than "not already at zero" for agy, because the account is shared by every agy
on the host. An agy spawn is refused when the host has no fresh quota/login report (10 min), the
probe says the CLI is logged out, or a Gemini bucket of the report is under the floor of its
length: a 5-hour bucket with under 50% remaining and its reset more than 30 min away, a weekly one
with under 15% remaining. A bucket the report does not have is not asked for, so an account with
only a 5-hour bucket, or only a weekly one, is judged by that one. The spawn is also refused when
the report has no Gemini bucket at all, or has a Gemini bucket of a window the fleet does not know
(it may be a known one, renamed). The Claude/GPT buckets in the same report do not gate a Gemini
agy spawn. Every agy spawn is launched with
`--log-file <host data dir>/agy/<agent>.log`; a profile may not choose another path, because
the host can watch only the log it assigns. The host reads that file for the program's own
`Individual quota reached` line.

Every codex spawn is launched with `-c projects={"<worktree>"={trust_level="trusted"}}`: codex
asks "Trust this folder?" in each directory its config does not list, and a fresh worktree never
is, so the brief would land on the dialog. The override holds for that run only and replaces
codex's `projects` table for it, so the path is keyed both as given and with symlinks resolved
(codex looks up its real cwd); `~/.codex/config.toml` is not written. It also carries `-c
check_for_update_on_startup=false`: an outdated codex otherwise opens on its update prompt, and
the brief waits on it until the spawn times out. The fleet's guard goes the same way, in a worktree
and in place: `-c hooks.PreToolUse=[…]` with one hook for codex's shell tool (`<this binary> hook
bash`, any failure a refusal) and `-c hooks.state={…}` with the hash of exactly that hook as its
trust. So codex runs it with no review, while any other unreviewed hook still waits for the person,
whose own trusted hooks run beside it. No file is written. Codex skips a hook whose hash it does
not take, and runs on, so the host asks it last before the start: the very file that then starts,
in the same folder and environment, with each `-c`, `--enable` and `--disable` of the start in its
order (the trust of the folder too, so a repository's config counts), and no model: `codex
app-server`, method `hooks/list`. Only an answer that names the guard
as `trusted` and enabled starts codex. Every other one (no answer in 20 s, a codex that does not
know the question, hooks or this hook switched off in a config) fails the spawn with its reason, and
so does a profile that gives `hooks` by `-c` itself (the fleet's would replace them) or a switch the
question cannot carry or the fleet does not know (`--profile`, `--cd`). Before that the host reads
`codex --help`: codex can run its screen in a server of its own in the background, whose hooks are
not those of this start, and `--no-daemon` keeps it off that server. A codex that names the switch
gets it, once; one that does not (older than 0.156, by codex's source), or gives no help, is refused
with its version and `codex update`. No version is compared. The file that is asked is the one that
starts: the host looks it up on the profile's PATH, else its own, links it as found, `codex` in
`bin` of the agent's scratch folder, and puts that folder first on the pane's `PATH` (the same step
as grok's). Then, as the last thing typed before the start and by a line of its own, the pane's shell
tells what the start meets: what `command -v codex` says, and the exported `CODEX_HOME`, `HOME` and
`PATH`, which pick codex's config. What a shell runs at each prompt counts that way too. The word has
to be the link, and the question goes out with exactly those variables, unset where unset there. No
answer, a broken one or one of an earlier line is no start, and each new try of a start is told
anew. An alias, a function or another `PATH` of a start-up file fails the spawn, which says which of
them it is, or the other file's path, and never the text of an alias or a function. A restart asks
the same before `/exit`, with the variables of the running codex, and adds the switch; a no, or an
environment that cannot be read, refuses it with nothing closed. It asks the agent's link, and for
an agent from before the link the first codex on the `PATH` of the running one. Codex passes a
call whose hook runs over its limit of 60 s, so the guard refuses by itself after 20 s
(`AGENT_FLEET_HOOK_SECS`). An agent resumed with the arguments of an older start has no guard until
its next spawn. When an agent never goes
idle or done, or never takes the brief, the failed `spawn.result` ends with the last non-blank
lines of the pane's visible screen.

A startup screen the fleet must never answer fails the spawn instead: Claude Code's folder-trust
dialog (`Yes, I trust this folder` / `No, exit`; cause `claude asks whether to trust this folder:
the operator decides …`), codex's "Hooks need review"
dialog (`2. Trust all and continue`) and its "1 hook needs review before it can run" screen
(`t trust all · enter review`) are the operator's security decision. So is codex's
"Approaching rate limits" model-switch picker (`Keep current model`): the fleet never picks a
model for an agent.
A claude agent gets no key (no brief, no Enter, no re-send) until its pane shows Claude's own
input box: its top edge (a rule of `─`, which may carry the session's `--name` near its end), a line starting with the prompt glyph right below it, and a plain rule
further down. The host reads the pane before each key, for up to 30 s once herdr calls the
agent idle or done; any other screen, a dialog or not, fails the spawn with the screen. Its cause
is Claude's trust dialog when that shows (matched by its shape, best effort: an option line
starting `Yes, `, one starting `No, `, a line naming trust, and its `Accessing workspace:` title
or a line starting `enter to confirm`), else `claude never showed its input prompt: the operator
decides what holds it`. The label names the screen; the input box is the guard. Before it
starts a claude, for any spawn (a rule, a manual spawn, a reroute, a review), the executing host
reads the `.claude.json` the profile's pane reads. Claude keeps trust per repository (seen with
2.1.346 and 2.1.358, #2151): the checkout's own key counts, and the worktree or a folder above it,
but no folder above the root of its repository; above a plain folder without git any trusted folder
counts. A linked worktree goes by its main checkout (the bare repository itself, in a bare layout),
which the check takes only when a folder above the worktree is trusted too. When none of this
holds, the spawn fails at once with `Claude Code would ask to trust <repo> …` and the command to
run there once, before any tree or pane is made (#489). A fresh tree goes by its checkout's trust
(or the path a handoff plans, trusted itself). A config it cannot read decides nothing.
Where the brief is typed to a codex or claude agent, the host reads the pane once it is idle or done, before it, and again
after it; a screen it cannot read before the brief fails the spawn too, since the brief might
land on one. On such a screen it sends no brief and no key, and the failed `spawn.result` names the cause
(`codex wants a hook reviewed before it runs: the operator decides (trust it in codex once, or
remove the hook)`) and ends with the screen. The pane closes and the worktree retires as for
any failed spawn. codex's known screens are one list in `src/spawn/programs.rs`, Claude's dialog is matched by its shape (`claude_trust_dialog`); the picker is matched on its own layout (its
title alone on a line, then a numbered `Keep current model` option), so prose naming it is none.

The machine's rules are `fleet.toml` and its brief in the instance's config directory: the user
config directory (`~/.config/agent-fleet` on Linux) for the default instance and `instances/<name>`
under it for the others; `AGENT_FLEET_CONFIG_DIR` names the directory outright. `agent-fleet init`
writes both from `docs/fleet.example.toml` and `docs/brief.example.md`, reduced to the agent
programs on `PATH` (`claude`, `codex`, `devin`, `agy`, `omp`, and `cursor` as `cursor-agent`; the template verbatim when none is found):
a profile whose program is missing is dropped, and every mention of it — a `fallback`, a rule's
`profile` — resolves down the fallback chain to the first program that is there, a mention with
none dropping its rule. The standalone `omp` and `cursor` profiles are outside the fallback
chain. When that chain has no installed program, the default rule targets `omp`, else `cursor`;
otherwise select one with `--profile`. A `cursor` spawn gets `--trust`, as each new worktree is a
folder `cursor-agent` asks about. Its signed-out screen and its trust dialog are blocking screens,
read before the brief: any key on the first starts a login, and `a` on the second trusts the folder
with its MCP servers. The host passes kind `omp` to the mux's `agent.start` unchanged;
tmux's accepts only claude, codex, devin and agy, and Orca's detection of it is untested.
`init` never overwrites a file. It also lists the user-level skills
(`$CLAUDE_CONFIG_DIR` or `~/.claude`, `$CODEX_HOME` or `~/.codex`, each `/skills/*/SKILL.md`)
that name herdr, tmux or cmux, and warns that in a fleet agents message each other with `tell`
and start agents with `spawn`; it changes nothing about them. A checkout with its own
`.agent-fleet/fleet.toml` is read over the machine's file, key by key (#2823; [Per key](#fleettoml-per-key)).
One that holds only `ready`, `retire`, `[sweep]` and `[heavy]` adds to the machine's file: its
`ready`, `retire` and `[heavy]` stand over the machine's (a `retire` script keeps the machine's
`[retire] transcripts`), its `[sweep]` is read as below, and `[merge]` and review routing stay the
machine's. A machine with no file refuses it, as it has no profiles.
Config errors name the file that was read.

**Connected repositories.** The machine's `fleet.toml` has a `[repos]` table, `"owner/repo" =
"<checkout>"`, read only from that file. `agent-fleet repo add <owner/repo> [<dir>]` records the
git toplevel of `<dir>` (default: the current directory); it refuses a directory outside a git
checkout and a checkout whose `origin` is not a GitHub remote of `<owner/repo>` (compared
case-insensitively), because the host would create that other repository's worktrees and
branches. With `--no-forge`, or where `[forge]` already says the repository is not on GitHub, any
`origin` is taken. It edits that one line and keeps every comment; adding the same checkout again changes
nothing. `repo rm <owner/repo>` removes the line, and — the record now out of that machine's
sight — ends the repository's open tasks `canceled` (unless another live host still serves it;
and only what the caller's identity may end: run it as the coordinator for all of them).
`repo ls` lists the table. `repo add` lists the
checkout's project-level skills that name a terminal multiplexer the same way, from
`.claude/skills` and `.codex/skills`. `repo add` needs
`init` first.

`agent-fleet spawn <owner/repo>#<issue>` reads the issue with `gh issue view` (`AGENT_FLEET_GH`
names the binary), picks the rule — `--profile`, `--host` and `--level` override it. The decided
level also picks the agent's home: a `domain-lead` or `root-coordinator` writes no code, so its
request carries `in_place` and it runs in the host's own checkout of the repository — a worktree
only when `--branch` asks for one (`--branch` conflicts with `--in-place`, so a branch named
with a lead level is the opt-out), and `--dry-run` prints which applies and why. The target
host must also be under its machine-pressure limits before the request is written: the 5-minute
load per online core of its last `host.health` at or below fleet.toml `max_load_per_core` (default
2.0), statvfs free bytes on the worktree volume at or above `min_disk_free_gb` (default 5),
memory available at or above `min_memory_free_gb` (default 2), and — only when fleet.toml sets
`max_swap_used_gb` — swap in use at or below it (off by default: cold swap says nothing about
thrashing). A spawn asks for the floor and 5 GB for its own tree and build, and that 5 GB is
taken off the free space for each spawn on the host the last report may not show yet that gets
a tree of its own: one waiting for its answer, or answered ok since the report or in the last
5 minutes. A start with no answer keeps its room for 35 minutes from its `spawn.started` (#3033):
the limits of its fetches (10, together), of `worktree.create` (5, twice after a reclaim) and of
the ready script (15), after which its tree and build are in the disk figure. A slower one loses
the kept room only; its seat, tree and run stay. A fetch past its limit answers the spawn failed.
The refusal names each spawn it keeps room for and since when. `room` keeps memory and disk for the same spawns, one in a given tree included. The host's review
pass asks for at most one reviewer with a tree of its own per host; the others wait, unsaid, for
the next pass, which counts it (#2830). While a PR has a named reviewer that may review it and
is up on any host (idle, working or done; no retire open), or still starting, the host starts no reviewer of its
own and hands none the new head: it sends the named one one `REVIEW` tell for that PR and head,
with what to post, and the review stays `Due` until that post settles it (one per reviewer, PR and
head: a reviewer named after another is told too). One that is starting is told once it is up. It
counts as starting for 15 minutes from its request, 35 from its `spawn.started` and 5 from its ok
answer; past that, once its spawn failed, or when its host stopped reporting, it holds nothing back. Once is kept in the
host's memory, so a restart may say it again. A named reviewer that is gone, blocked, unreadable
or being retired holds nothing back: the host sees to the review itself and the worker's lead gets
one `INFO` with why. `spawn --reviews` names its reviewer once its request is
written where the PR has no named reviewer; over an earlier one only when the new one is up, as the
spawn may fail. A `--reviews` spawn that waits in the queue names nobody until its retry writes the
request, so the host starts its own meanwhile. The machine fleet.toml's `[doctor]` table (`heavy_rss_gb`, default 4, and `heavy_cpu_pct`,
default 200) sets where `agent-fleet doctor` calls an agent or process group `heavy`, `temp_min_mb` (default 500) the smallest temp folder it lists as a `temp` finding (#1179), and its
`swap_used_gb` (off unless set) the swap in use past which it reports a host (`swap`); `FleetConfig`
denies unknown fields, so an older build refuses a machine file that carries `[doctor]`: set it only
after the hub and every host run a build that knows it. A
host whose heartbeat omits machine numbers is not condemned for load; its disk numbers are part of
every heartbeat. A rule with one host (or an explicit `--host`) refuses with the exact pressure;
a rule's ordered host list skips an over-limit host for another listed host under the limits, and
the decision line says why. Where neither the command nor the rule names a host, the spawn stays on
the one it was asked on; over the limits, the refusal names another host that serves the
repository and has room, and how to choose it (#3033). A queued spawn's retry reads the rules
anew, so a host listed since then counts. A low-disk reason includes the largest entries of the host's cached
`dust` breakdown when it has one. Such a refusal is queued, not lost (#374): `spawn` writes
`spawn.queued` (the target, its `spawn` arguments, this host, the directory it ran in and the
reason), prints `queued <target> (<id>, place <n>): <reason>` and exits 0 (the arguments keep
`--instance` and `--project`); `--no-queue` exits 75
instead. The entry is one state machine: `Waiting` (with its try count) → `Trying` (one claimed
attempt) → `Left` (the outcome, and whether the requester was told); `Left` is kept a day, like
an answered spawn, then pruned. Every 2 min the host it ran on passes over its queue: first the
tells a `Left` still owes, then the entries that waited out the 2 h, then the retries, oldest
first, at most one start per pass so the next sees the load it adds. Before a retry the host
writes `spawn.retry` `re` = the entry with the next attempt number — the claim is in the log
ahead of the child it covers, so a host that stops mid-attempt leaves `Trying`, never an
unwritten retry; the fold accepts only a newer attempt, and a `Trying` claim older than ~90 s is
stale and retried as a newer one. The retry itself is the same `spawn` run as the requester
(`--as`) with `--no-queue --no-wait --queued <id>`: its `spawn.requested` carries `re` = the
entry, so the fold that takes the request is the one that moves the entry to `Left` `started` —
a lost write after it cannot start it twice (the host also writes `spawn.unqueued` `started`, for hubs and CLIs that drop an entry only on that) — only a request by the entry's requester counts, whichever host it names (the retry can reroute), and one naming a `Left` entry is refused, so whichever
of a drop and a start folds first wins and a dropped spawn cannot start. Exit 75 leaves the
attempt `Trying` (stale, retried); the host keeps what that retry said for the tell of an entry that
waits out the 2 h, and logs it when more than its numbers changed (#3033). The entry itself, and so
`ps`, shows the first refusal only. The retry of a `--reviews` spawn first asks who has the
review at the PR's newest `READY`, whatever room there is (#2830): where somebody asked there still
reads it within the time a merge waits for them, or one of them posted a review there or gave a verdict that counts (one
that stopped with `not reviewed` did not), it
exits 80, the entry leaves as `failed` and the tell says `not started:` and who. With no `READY`, or
where everybody asked is gone or silent past that time, it starts the reviewer. A `--reviews` spawn
that a lead types asks nothing: it starts a second reviewer. Any other failure, a wrong-shaped entry or a missing
directory writes `spawn.unqueued` `failed`; the next pass sends the requester's `SPAWN-FAILED`
tell, `re` = the entry, from the folded `Left`, so a close the fold refused tells nobody, and the
tell's own fold marks `told`, so a lost tell is re-sent.
`agent-fleet ps` lists the open entries (place, age, requester, reason) and `agent-fleet
unqueue <id>` lets the requester drop one; a drop while a retry runs does not stop that retry —
if the request folded first the drop is refused. A refusal is queued only when `agent-fleet host`
is up on this host
(a `host.health` in the last 3 min); an issue target already queued on
this host is named, not queued twice (a `--title` spawn has no issue: the same repo with the same arguments is named, another title is queued). The host stops a pass at the first refusal for the limits,
so nothing younger jumps the queue. The `[chores.queue]` passes `--no-queue`: it has its own
retry. The host runs an entry only in
the shape `spawn` writes — `--instance`/`--project` with values, then `spawn <target>` with the
entry's target, no `--as` or `--queued` — in a directory that exists; anything else is `failed`
and told,
never run. A profile at `cap`
(the seats held for this repo: one per agent among the profile's up agents and pending spawns; a spawn is pending while its host runs it, however long, or, not yet begun, for 15 min; a host answers each start it began, and one that never returns holds it until the record is pruned after a day, #1218) has no seat: the spawn is
refused, never moved to another profile. A profile whose kind's quota on the target host is
exhausted — while a 100% window's reset is still ahead or the `exhausted` read is under 30 min
old, or a devin profile on a host where a devin's recorded `rate_limit` reset is still ahead —
passes to its `fallback`, unless `--profile` named it: an explicit profile is started as named
or refused. Every step lands in `why`. The brief renders in one pass over the template: tokens
NAME, KIND (the profile name), PROGRAM (the kind), SLUG, ISSUE, TITLE, BRANCH, SCOPE, HOST,
LEVEL, LEAD (`coordinator` when the lead is the root coordinator, else the lead's agent id),
HANDOFF (empty unless a handoff), the `[vars]` and `--set KEY=VALUE`; a handoff's TITLE is its
task's: the issue's, else the `--title` spawn's own task, else the open task the replaced agent
owns (#722); a value is
never re-expanded and a placeholder with no value refuses the spawn. `--dry-run` prints the
decision and the brief and writes nothing; otherwise `spawn.requested` is written and the CLI
follows the hub until `spawn.result` arrives (10 min, `--no-wait` skips the wait). A spawn whose
agent name starts `rv` (`rv` itself, or a non-letter next) or whose title's first word is exactly
`review` (`review:` is not one), while the decided profile is not the legacy `reviewer` profile
and no profile's `review` names it, is a hand-made reviewer: the dry run prints a `review` note
and a real spawn warns on stderr that its verdict will not count, to set `review = "<profile>"`
on the worker's profile, to start it with `--reviews`, or that the lead gives the verdict. A
`--title` spawn whose title starts with the word `review` and names a PR (`#7`, `<owner/repo>#7`) is refused
instead, unless its profile is `reviewer`, with the `--reviews` command to run (#1268); over the
host's limits too, before it would be queued.
`spawn <owner/repo> --reviews <owner/repo>#<pr>` starts the PR's reviewer: the profile defaults to
`reviewer`, the title to `review <owner/repo>#<pr>`, the name to the prefix plus `rv<pr>`; the
brief ends with what a reviewer does (not with `--brief`). Once the agent is up (at once with
`--no-wait`) the CLI writes `review.named` for it as the spawner: in a herdr pane that is the
pane's own agent, and a `--as` that disagrees is refused, as for `agent-fleet reviewer`. The host's
retry of a queued one is written as its requester, and only when it is exactly the entry's
command. The review backlog does not hold it. It is refused before anything is written, a
`spawn.queued` included, when the spawner is no lead or root, the PR has ended, or the agent is the
PR's author; and with `--branch` or `--in-place`, so its tree never holds the PR's head. It is also
refused, a queued one's retry too, when the target is not the PR's repository and the chosen host serves that one and can start the reviewer there, which
`review::route` answers as for a reviewer the host starts itself (#2882): the refusal names the command that works, and where the PR's
repository has no such review profile, its fleet.toml does not load, or this machine has no checkout of it to read, the spawn goes on and one line says why. Before
anything is written, the agent name (`--name`, or the one derived from the profile prefix) must
pass herdr's rule — a lowercase letter first, then only lowercase letters, digits, `-` or `_`,
1-32 characters — or the spawn is refused with the rule and an example (`r-1154, not r-1.1.54`)
instead of failing at the host's `agent.start` (#338). A handoff (CLI, quota or stuck) checks
its new name the same way; without an issue that name is the new profile's prefix plus the old
name less the old profile's prefix (`dv-x` to `s-` is `s-x`). A domain lead spawned
without `--name` is named for its job (#1356): the title's words, and no profile prefix. One
started on an issue gets the profile's prefix and the issue's number, as any other agent: an
issue's title is a stranger's words.

A task of an issue, or with a link, may have such a title (#2573). A message of the fleet (a
tell, a ring, a card, a finding) names it by its id; the board, `task ls`, `task show`,
`priority` and `flow` keep the title, cleaned and cut, as pages do, and so does the brief of the
agent working on the issue.

`spawn --expect 30m` (also `s`, `h` or `d`) fixes how long the task is expected to stay open. The
request stores it as `expect: {seconds, source}`; without the flag the CLI reads the profile's p90
minutes-to-done from the last 14 days of the log (`source: profile-p90`), and with no finished
spawns to read uses `[slow] default_expect` minutes (`source: default`; 60 unless the project
sets it). The host copies the request's `expect` into the `task.assigned` it writes, and the reducer stores it on the task, so a later config or scorecard
change does not rewrite the expectation.

Work with no issue: `agent-fleet spawn <owner/repo> --title "<what>"`. The rules match on the
title, the default name is the profile's prefix plus the title's words (32 characters at most),
ISSUE renders empty, and the task is `task:<repo name>/<name>`. The CLI creates that task; the host
assigns it to the new agent when its `spawn.result` is ok, as for an issue, so `--no-wait` leaves it
assigned too. A handoff with no issue assigns no task of its own: it moves the tasks the replaced agent owns. A waiting `spawn` that then finds the task
unowned (a host older than this) assigns it itself, a 409 counting as done, and warns when another
agent holds it.
Every brief also has REF (`owner/repo#N`, or `owner/repo` with no issue) and TASK (the task id).

The host agent serves requests naming its host and session, against the checkout of the
request's repository: the machine's `[repos]`, re-read at each spawn and each scan so a repository
connected after the host started is served without a restart, merged with `--repo
<owner/repo>=<dir>` flags (a bare `--repo <dir>` watches a checkout and derives the slug from its
`origin` remote). A flag wins over `[repos]` for the same repository. With neither, the request
fails with `no checkout for <owner/repo> on this host: run agent-fleet repo add`. A request names
the `profile`; the host reads `kind`, `args`, `unset_env`, `env`, `base` and `ready` from that
checkout's `.agent-fleet/fleet.toml`, else the machine's — a request never carries executable
configuration, and a handoff's worktree is not a config source — and refuses
(`ok=false`) a `name` or `branch` that starts with `-`, or a `branch` `git check-ref-format
--branch` rejects. For a new worktree it fetches
`origin`, calls `worktree.create` (label `<name> #<issue>`, no focus, trust the repository); a
create that fails on an existing branch is retried once after reclaiming it, and only when it
holds no work — no commit the remotes lack, a clean tree. A new worktree also gets the spawn's
marker (`agent-fleet`, naming the agent) in its git admin dir — `…/.git/worktrees/<name>/`,
where `git status` never looks: the durable proof the fleet made the tree, which outlives the
spawn record's day and even an `rm -rf` of the tree itself. A tree with no mark can be claimed
(`agent-fleet worktree claim <path>`, in the agent's pane): the mark is written only when the
asking Claude session's transcript has a shell command that adds or creates a worktree, run just
before the tree was made — within 15 minutes when it names the tree's path, within 1 when its
path cannot be read from the text (a variable, herdr choosing it), and never when every path it
names is another (#1830). With `worktree` set on the request (a
handoff), it opens a `workspace.create` there instead and never removes the worktree. A
handoff checks its tree before `spawn.requested` (#779): on the agent's host the disk says
whether the recorded tree is live, elsewhere the host's scan in the fold does (once two scans ran
since the spawn landed). A gone tree is refused, naming `--worktree <path>` (and the pane's own
tree when it may go) and `--fresh`; both flags are refused while the recorded tree is live.
`agent-fleet handoff --dry-run` builds the same request with the same checks and prints it instead
of writing it (#2791); what the host checks when it takes a request is not known to it.
`--worktree` takes only a live tree, by absolute path, that a fleet spawn of the repo made (so
the replacement can retire it), that no other agent works in or a newer spawn holds, and that is
clean unless the agent works in it; the host checks it again and also that it is a linked
worktree of its own checkout of the repo. `--fresh` leaves `worktree` unset: the host prunes
git's entries for gone trees, makes a branch only origin has local, refuses a branch checked out
in a live tree, and never reclaims for a handoff, so the agent's branch is never rebuilt from the
base. It creates the tree at an explicit `path` beside the gone one, named for the replacement:
herdr answers a create at its default path for the branch (the gone tree's own) with the
workspace still open there, the replaced agent's. The path must be free, on disk and in the
host's scan, and `name` passes the same check as at the CLI, so it cannot place the tree
elsewhere. tmux takes `path` as given; Orca ignores it and names the tree itself, so there only
the pane guard below applies. The host refuses either flag while the replaced
agent's own tree is on disk. A create that answers with a pane another up agent holds, or the
replaced agent's recorded pane, fails the spawn and leaves that pane alone. With
`in_place` it does the same in the host's own checkout of `repo` (no fetch, worktree or branch),
and answers `spawn.result` with that checkout as `worktree`; `in_place` with `worktree` is
refused, except in a handoff carrying an in-place checkout forward: there `worktree` pins the
checkout the replaced agent used. A successful spawn answers with its worktree's canonical path.
A handoff or borrowed-tree reviewer request written on the tree's host canonicalizes the tree
before `spawn.requested` is written; a writer away from the host cannot resolve its filesystem,
and a log written before this rule may carry both spellings. The host opens a request's worktree,
or an in-place checkout, by the canonical spelling too, and the fold judges a retire's ownership
against the request and that answer: a request spelled through a symlink cannot slip a success
past the retire's claim. A retire of an in-place agent closes its pane and removes nothing
(neither `retire` hook nor `git worktree remove` runs). `agent-fleet spawn --brief <file>`
sends the file as `brief` as written: no token rendering, no coordinator prompt; an empty file
is refused. Then
`ready` runs (new worktrees only, 15 min). Before any real command is typed, the pane's shell
proves it is reading complete input lines: the host sends disposable arithmetic probes whose
output is a sum never present in the echoed command (up to 30 probes, each waited on for 2 s,
bounded by 60 s overall). This typed setup uses POSIX-sh arithmetic, `unset` and `export`;
a non-POSIX interactive shell fails closed at readiness. The host does not ctrl-c a shell that has not answered yet — that shell may
still be running its startup files. Once a probe answers, the host lets already queued startup
input settle for 250 ms and ctrl-cs the partial line it produced; the ctrl-c is itself checked.
Required `unset_env` entries are then typed as one idempotent `unset` command ending in an
attempt-specific arithmetic confirmation whose expansion is valid only while those variables are
unset. Bytes accepted by herdr are not enough: only the confirmation proves the scrubbed state,
even if a terminal reply's semicolon split the typed command. On timeout the whole command is ctrl-c'd and retried, up to 5 tries.
`env` entries follow as one `export` command, after the scrub and before the agent starts. The
spawn adds `AGENT_FLEET_PROJECT` naming the repository's project where the profile does not set
one, so a bare `task add <issue>` in the pane lands next to the spawn's own task instead of
splitting the issue into a second task under `default` (#456). Names
obey the same variable-name rule; a name in both lists fails fleet.toml. Values are typed into the
pane and stay visible there, so `env` is for paths and options, never secrets. Values are shell-quoted
(NUL is impossible in any environment value and fails fleet.toml),
with `~` exactly or a leading `~/` expanded to the host user's home (`~user` stays literal), and the same
confirmed-line mechanism proves every variable holds its exact value before the spawn proceeds.
`env_file` (#1694) names, per variable, a file on the host that holds the value: an API key. Before
making anything the host refuses the spawn when a file is missing, not a regular file, open to group
or others, empty, or not one line without control characters, and when the multiplexer has no shell
to read it. After the `env` export the pane's shell is told to stop tracing, reads each file itself
and exports the variable in one confirmed line. Its confirmation compares, with the builtin `test`,
what a child process sees with the file: unlike the `env` one it holds no form of the value, so the
value is not on the screen, in the history, in an event or in a process's arguments. A variable is
in `env_file` or in `env`/`unset_env`, never both, and a path starts with `/` or `~/`.
`TMPDIR`, `TMP` and `TEMP` are then exported as the agent's scratch dir, overriding profile `env`
entries of those names, outside any checkout:
`<cache dir>/agent-fleet/tmp/<session>/<name>` (`~/.cache/agent-fleet/tmp/...` on Linux,
`~/Library/Caches/agent-fleet/tmp/...` on macOS), created by the same confirmed line. The host removes it when the agent's pane or workspace closes (not when
the agent only leaves its pane, nor when a pane it left closes later), so `agent-fleet retire`,
which closes the pane, removes it too; and when its spawn fails.
A retire that still has a tree to remove holds it (#1444): before it closes the pane it writes
`.retire-hold` (the tree's path) into the dir, and while that tree exists neither the close nor the
disk floor's pass takes the dir, so a refused, failed or unanswered retire keeps it. The hold is
renamed into place; when it cannot be written the retire refuses before any pane closes (#1482). An
empty hold, or one that cannot be read, holds too: the floor's pass takes a dir with an empty hold
only once every tree the agent's spawns name is gone. The retire that removes the tree stops what runs
from the dir (#1440), then removes it; until then those processes are left with it; a new spawn under
the name removes the hold first, so an older retire no longer touches it. A renamed agent's dir keeps
the name of its spawn (#711), so the hold, this removal and the floor's pass each look at the agent's
name and at the free names it was renamed from, while the alias lasts (#1627). The host reads those
names again directly before the hold, and refuses the retire when it cannot. Once the tree is gone by
another way, the floor's pass takes the dir of an agent gone for good. Best effort — a pane that
refuses the line, or a machine with no home directory, is logged, the spawn goes on. On a macOS
host, in a worktree with a `Cargo.toml`, when no config cargo reads sets `split-debuginfo` (the
worktree's `Cargo.toml`, each `.cargo/config(.toml)` from the worktree up to `/`, and
`$CARGO_HOME`'s, default `~/.cargo`: the env var would override them), a second confirmed best-effort line exports
`CARGO_PROFILE_DEV_SPLIT_DEBUGINFO` and `CARGO_PROFILE_TEST_SPLIT_DEBUGINFO` as `packed`, keeping a
value already in the environment (#303). macOS defaults those profiles to `unpacked`, and each
incremental build then leaves its codegen units' `.o` files in `target/debug/deps` and never removes
the old ones (measured: 512 more per build; one worktree's `target/` reached 20.6 GB, ~90% stale
objects). With `packed` the count stays flat; a rebuild after a one-line edit took 12–16 s instead
of 3 s. A final
checked ctrl-c immediately precedes `agent.start`; before it, a profile with
`browser = false` drops the program's browser tools (Browser tools below). `agent.start` retries `agent_pane_busy` for 10 tries
2 s apart.

A claude or codex agent is given its brief with the start (#3290). Before `agent.start` the host
writes it to `brief/brief.md` in the agent's scratch (file 0600, folder 0700), and the program's
arguments end with `--` and one line: that the file is the brief the fleet gives this agent, to be
read and followed, and read again after a compaction. Nothing of the brief is typed. Claude Code
may read that folder without asking. The file lives and goes with the scratch. The line is in no
start record, and a restart or a hand-off that copies a running agent's arguments leaves it out.
The brief counts as taken when the program reports the prompt, its session file holds that line as
a user's message written since the start (`projects/<tree>/` under the Claude config dir,
`sessions/<day>/` under `CODEX_HOME`; the first 1 MiB of a file), or the agent is seen `working`,
when asked; `done` and `idle` prove nothing, and a screen that cannot be read is read again. A
report made before the multiplexer could name the program (`?`) counts here, and no report older
than the start. Once a prompt was reported the program is not started a second time. A start with
none of these after 20 s, whose program runs and shows no blocking screen, is left open: the
request stays unanswered, and the host looks again on each pass, its other starts going on. A host
process keeps at most 4 of its own starts open and begins none meanwhile; the starts a restarted
host takes over are not among them, so up to 8 may stand for a while. Both times, 20 s and 150 s,
mean the host's first pass after them. At 150 s from the start the requester (else the agent's
lead) is told `not known yet`, by the process that made the start only: after a restart nobody is
told it. The request is answered ok on a proof; failed when the pane is back at a shell or gone
(`the program ended and no turn of it was seen`), on a blocking screen (its cause), or after 15
min, the proof asked once more and the pane closed; where the pane cannot be asked about then,
failed with nothing closed. Nothing is typed in the line's place. A restarted host proves by the
report or the session file alone, under the folder the profile or the home names, and closes no
pane for want of it. A profile whose arguments hold `--` of its own, T3 Code and every other
program are given the brief as below.

To a program that takes none, the brief goes out the way that
works: `agent.wait` for `idle` or `done` (2 min; herdr reports codex's fresh home screen as
`done`, never `idle`), `agent.prompt` waiting for working|blocked|done (30 s), one Enter and a wait
for working|blocked (15 s; `done` is where the agent rested before the brief) on a stall — the
screen is read before that Enter as before the brief, and a blocking screen or one that cannot be
read fails the spawn with no key sent (#489) — then one
re-send — never twice to an agent that started working. Right before each send and before that
Enter, after every other wait, the host asks the pane's processes what is in front of its shell
(`pane.process_info`; where that names the shell alone, tmux and Orca, the system is asked for the
foreground group of its terminal). The shell itself in front, or gone, fails the spawn with `the
program ended before it took the brief`; processes that cannot be told fail it too, with no key.
Once the brief was typed, either error says so instead and sends the person to look at the lines
below, and at the worktree if it is still there, before the task is given out again. Either error quotes the pane's last lines without those that hold text of the brief. T3 Code,
which has no shell, is not asked (#3290). On success the host
writes `agent.role` (level, lead from the request) and `task.assigned` for the spawn's task —
`task:<repo name>/<issue>`, or `task:<repo name>/<name>` with no issue; none for a handoff with
no issue. An ordinary spawn's assignment conflict is not a failure: the agent already has its
brief. A handoff's failed takeover is retried once against the hub's authoritative attempt, and
when it still does not move the task the `HANDOFF` tell says so and the replaced agent stays up.
Before the close the host re-reads the hub's authoritative state, moves work that reached the
replaced agent after the first read, and leaves the replaced agent up when that read or the
handoff proof is missing; then it closes a fully replaced agent's pane and workspace — never its
worktree. A failed or expired `spawn.result` sends `SPAWN-FAILED <name>: <reason>` to the requester and
the agent's lead (the coordinator when neither is an agent). An agent that never reaches `working`
tracks its lifecycle in `state.never_started` (`waiting` -> `quota_told` | `requester_told` |
`lead_told` -> `reported`, or terminal `started` once it reaches `working`, keyed by full agent id
and guarded by its `agent.up` session): it sends the requester `SPAWN-FAILED` and the lead
`NEVER_STARTED` (or `QUOTA` on a quota stop, `ref` the agent's full id, `re` its session; one
message when requester and lead are the same agent), retrying only a missing notice if one publish
failed. `retire` runs (5 min) when an agent's
last pane is closed (`pane.closed`, `pane.exited`, `workspace.closed`; not an agent that left its
pane, not a herdr listing gap), and on a failed spawn's new worktree before it is removed; only for
a worktree a spawn made, and not while another agent holds it (a handoff, a reviewer). A refusal
names the one cause that applies. When the fleet cannot prove it made the tree, that is the
cause even when another agent holds the tree: retiring the holder cannot make it removable.
Otherwise a holder is named with its claim — a borrowing reviewer,
a newer handoff to it, or up in it — and the answer says to retire that agent first, then
this one. When two agents are up in one fleet-made tree and each retire would name the other,
the answer instead says both are up in the tree and one pane must close first; no answered
tree on this host and no tree the fleet can prove it made are separate
refusals. `retire --worktree` names an up claimant the same way and says to retire it first,
then the worktree. A closed pane's
retire first claims the tree with `worktree.retiring`; the log is then read again, and a spawn or
agent that claimed it or came alive since the close ends the claim `done: false` without the hook
running. The script must itself refuse an
occupied or dirty tree; the host does not look while it runs, except that it waits up to 5 s
for processes rooted in the tree to leave before the script runs: a closed pane's own hooks
(a statusline script) outlive it by a second or so. A refusal becomes a
`blocker.raised` naming the agent, and nothing is forced. Any failure undoes what the spawn
took and answers `ok=false`. The host reads each request again immediately before `spawn.started`:
one answered meanwhile, claimed by another run or whose agent came up is left alone; one older than
15 min is answered `expired`, never run; as for `host restarted`, an unfolded reject answer is retried as `spawn.result` says.

On tmux and Orca `agent.prompt` types only while an agent program runs under the pane's shell,
as the Panes tab asks it: a program that has just ended leaves a shell that would run the text
(#2851). Else nothing is typed (`agent_not_ready`), and a ring is tried again later. Orca names
the shell of a terminal it made, or has one in `diagnostics memory`; with neither nothing is
typed. herdr 0.9.5 refuses by itself: `agent_not_ready` just after the program ends, then
`agent_not_found`, as for a pane that never ran one.

`agent-fleet handoff <agent> [--to <profile>] [--note TEXT] [--set KEY=VALUE]...` gives the agent's issue, branch and
existing worktree to a new agent of `--to` (default: its profile's fallback) with a HANDOFF note.
Its brief has REF as `spawn` gives it and TASK the agent's current task: its spawn's own while it
still owns it open, else the first other open task it owns, in id order (a `--title` agent given
other work keeps working on that), else its spawn's; the note names the other open tasks, which
move with it. Unlike `spawn`, `--set` and `[vars]` win over REF and TASK; the tokens the handoff
sets itself (NAME, KIND, LEAD, HANDOFF and the rest) stay its own. A token nothing gives fails the
handoff, naming `--set`. Its lead is the one its `agent.role` names now. Before it writes the
request the CLI warns about the agent's sub-agents that are up (roles whose lead it is) and, on
the agent's own host inside its herdr session (no `HERDR_SESSION` is herdr's default one), lists the shells anywhere under its program in
the pane (tool calls and background jobs, not MCP servers), which closing the pane stops, or says
it found none; the list goes in the note too. Elsewhere (another host or session, orca, tmux) it
says the shells are unknown. Once the handoff lands with the work moved, before the old pane
closes, the host writes `agent.role` for each sub-agent with the new agent as lead; when it does
not (the old agent stays up, or a write fails), the host logs it and the lead's `HANDOFF` tell
names each one left that is not down, gone or retired, with the `agent-fleet role` command that
moves it and keeps its level and domain. The host's notices about an agent (at its
shell, a refused retire, sweep and retire reports) go to its role's lead before its spawn's. A
`HANDOFF?` tell names `agent-fleet handoff <name> --to <its profile>` only when its host built
that request itself and a manual handoff may start now; else it says why the command would fail.
The host does the same itself only for the quota case and only under `--stuck-act` — an agent
that never reached `working` whose kind went out of quota on this host before it stopped, with
the reset known and far out, goes to `on_quota` as under
Stuck causes; without `--stuck-act` the would-be handoff is a tell, deduped like every tell.
Any other never-started agent (`handoff_min` minutes since its successful spawn
without reaching `working`) is a tell to the lead, never a handoff. An agent
that worked, is `working` or `done`, or whose task closed is never handed off; a replacement
request that failed does not block a retry.

**A profile whose agents never start (#1881).** `state.breakers` holds one state per
`host:profile`, folded from those notices and from agents reaching `working`: `closed` (the
never-starts in a row), `open` (since when), `probing` (which agent). Only the first notice of a
never-start counts, and only one that says `never reached working`: a quota or credit stop does
not, nor an adopted agent, nor an agent asked for before the profile's last start of work. The
third in a row opens it. While it holds, `spawn` treats the profile there as out of quota: it
takes the next profile of the rule or the `fallback`, else refuses and says why; a reviewer
profile is skipped the same way. 30 min after it opened one `spawn.requested` passes as the probe.
A probe that never starts opens it for another 30 min; one with no verdict lets the next spawn try
after 30 min. Any agent of the profile there reaching `working` closes it. Nothing running is
stopped or retired. The host tells the coordinator `PROFILE-HELD` once per outage.

### Quiet tells to a lead

With `[tells] quiet_to_leads = true` (off unless set), an agent's tell for information to a lead
(domain or implementation lead, not the root coordinator, which has its digest) does not ring at
once (#2823):

| Kind an agent sends | To a lead |
|---|---|
| `INFO`, `FYI`, `NOTE`, `ACK` | waits; all that wait ring once, 15 minutes after the oldest, or with the next tell that rings |
| `DONE`, `MERGED`, `READY`, `REPORT`, `ANSWER`, `ASK`, `QUESTION`, `DECIDE`, `REVIEW`, `CHANGES`, `GO`, `STOP`, `HOLD`, `BLOCKED`, `HANDOFF`, `OPEN`, `FIX`, `RETIRE` | rings at once |

Work goes in a `GO`, `FIX` or `ASK`, never in an `INFO`: an agent whose tasks have ended is not kept
for an `INFO` it read (#3004).

The fleet's own kinds, a kind not known and a person's words ring as without the switch. The one
ring stands for all that wait: `agent-fleet read` brings them. For its 15 minutes such a tell is
not `lost` (`stats`), not `undelivered` (`doctor`) and not `unread` (the sender is not told), and
it gives no sample to the ring times. `quiet_to_leads` is a new key of `[tells]`, so set it on a
machine only once every agent-fleet there runs a build that knows it (an older one refuses the
whole file), and take it out before a rollback.

### The forced handover of a lead

With `[coordinator] force_lead_handover = true` (off unless set), a host hands a domain lead over
itself (#2506), to the lead's own profile, when the lead is past `rotate_at_tokens` or worn out by
compactions and all of this holds:

1. it read the `ROTATE` ask of its present session, an hour ago or more;
2. it has been idle or done since, for 15 minutes or more;
3. no person's words reached it within the hour, by a tell or typed in its pane;
4. it has no answer, and no person's tell, that it has not read;
5. its prompt line holds no unsent draft, its screen shows no background shell, no job it
   detached runs, and its last turn ended with nothing in flight (`background_tasks` of the
   program's `Stop` hook input, empty: it lists subagents and shells; a program that does not
   say is never handed over).

A lead somebody started by hand (`agent.adopted`) is never handed over this way (#1382).

What cannot be read refuses: a program that cannot tell a person's words from others (only one
with that read is ever handed over), a pane whose screen cannot be read, no turn of the lead read
for a person's words since it read the ask. The replacement is told that there is no handover
note.

All of it is asked three times: by the pass that writes the request, by the host right before it
starts the replacement (refused: the request is answered failed, and a later pass may ask again),
and right before anything of the old lead is ended (refused: its pane stays open for good, and the
lead above is told why). That a request is a forced one is a file of the host, `forced/<request
id>` in its data dir; a mark that cannot be read counts as there. A handover somebody asked for
is checked none of these times.

The person-typed read runs only in a herdr pane, so under tmux or another multiplexer nothing is
ever handed over by force. A scratch host runs this pass. `force_lead_handover` is a new key of `[coordinator]`: set it only once every agent-fleet on
the machine knows it (an older one refuses the whole file), and take it out before a rollback.

### The text a role starts with

An agent's brief is followed by three layers, put together at each start (`spawn`, a handover, a
standing lead the host starts): the program's text for its role (`agents/implementer.md`,
`project-lead.md` for the standing lead of the repository or the one the log names for its
project, `goal-lead.md` for every other domain lead and implementation lead, with
`interview.md` after it: how a new goal starts), the operator's
`rules.md` in the settings folder, and `.agent-fleet/rules.md` of the repository, read from its
default branch alone (`origin/HEAD`, else the local `main` or `master`; never a working tree). A
`rules.md` with only headings and comments says nothing; comments and the file's own first
heading are not given to agents, and a comment that is never closed hides nothing. The coordinator's prompt is
`coordinator.md` followed by the operator's `rules.md`. The layers are words to an agent; no guard
moves. A host renews at start a `brief.md` or `coordinator.md` that is byte for byte a text once
shipped; an edited copy stays in full force. `agent-fleet rules` says which copies were edited,
and `rules --show <role>` prints a role's finished text.

`rules --take` (a person or the coordinator) splits an edited copy into paragraphs, headings,
list items and whole fenced blocks (of `brief.md`, what stands below `--- brief ---`). One whose words are in `docs/shipped/<name>.passages`, the hash of each that was ever
shipped and the first version that had it, is the program's; every other one goes to `rules.md`,
word for word under its heading. A copy is as new as the newest passage in it: a part it lacks
that came no later was taken out by its person, and only such a part `--leave-out` leaves out.
The order of the writes: the old file as `<name>.before-<version>`, this take as the last in
`rules-taken.json` with phase `taking`, `rules.md`, `shipped-left-out.json` (only with `--leave-out`), the copies, phase
`taken`. A write that fails takes the rest back at once; a run that died is taken back by
`--undo`, and no other `--take` begins before. `--undo` undoes the newest take, `--undo --all` each of them. A passage marked with `cut` in
`shipped-left-out.json` (a mark of `doctor --left-out` has no `cut` and ends the reminder only) is left out of an unedited copy when it is
read, unless it stands under "Guards" or "Asking the human".

### fleet.toml per key

Each key is taken from the first that has it: the machine's section for the repository
(`[merge.repos."owner/repo"]`), the repository's `.agent-fleet/fleet.toml`, the machine's
`fleet.toml`, the built-in default (#2823). Before, the repository's file and that section were
each read whole. One key is: a scalar or `rules`; a key of `[orphan_pr]`, `[idle]`, `[slow]`,
`[checks]`, `[review]`, `[widen]`, `[retire]` or `[merge]`; one entry of `[profiles]` or `[vars]`, whole. A
`brief` or `review_brief` taken from the machine's file is read from the machine's config dir.
Tables only the machine's file is read for are read as before, and so are `[sweep]`, `[heavy]`
and `[coordinator]`.

`[widen] limit`, also `[profiles.<name>.widen]`, is `off`, `auto` or `guarded` (#2894): read, and
acted on by nothing yet. When it is, the narrowest of the machine's, the repository's and the
profile's counts, which the layering above (the repository's over the machine's) does not give.

A value that would loosen a gate or a protection is not taken, and `doctor` names it
(`fleet-rules`):

- `merge`: another `gate` over one that is set; `up_to_date = false` over `true`; a
  `label_checks` list that leaves a check out; an `ends_older_runs` list that names a workflow
  more.
- into a repository's whole file, from the machine's: a `max_load_per_core`, `min_disk_free_gb`
  or `min_memory_free_gb` looser than built in; `ready` where the checkout has its own
  `.agent-fleet/ready.sh`; `retire` scripts; `transcripts = "delete"`; `[review]
  release = "ready"`; `[orphan_pr] apply = true`, and where the repository's file has it, fewer
  `days` or a `guarded` entry gone; `[chores]`; a
  profile whose `prefix` another one of the repository's file has.

A value equal to what is built in differs in nothing and is not named.

A machine-wide `gate` over a repository's file or `[merge.repos]` section that sets none is taken:
it runs and adds to the required checks. It does not stand for them: where no check is required,
nothing is merged, as before, and the refusal says where to write `gate` so that it does. `repo
rules` and `doctor` also name such a gate whose script the repository does not have.

Where the two files cannot be read together, the repository's file is read alone and `doctor`
says why. `agent-fleet repo rules` prints, for every connected repository, each value the two
readings differ in: before, after, and from where. An older agent-fleet reads the files whole,
so it refuses a repository file that leaves out what it requires.

### Browser tools

A spawned agent inherits every MCP server of the operator's agent config, browser ones
included: workers read dashboards and consoles in the operator's own Chrome. A profile's
`browser` key, default `true`, decides; `false` is for a profile with a reason to keep its agents
out of the browser (their tabs are not attributed). With `browser = false` the host, before
`agent.start`:

- **claude**: reads the servers claude would load from its `.claude.json` (user scope, and the
  local scope of the agent's worktree; local wins a name), drops every browser server, writes
  the rest as `{"mcpServers": …}` to `mcp.json` in the agent's scratch dir (mode 0600: a
  server's `env` may hold tokens), and appends `--no-chrome --strict-mcp-config --mcp-config
  <file>`. A checkout's `.mcp.json` is not carried over (claude asks before running those, and
  `--mcp-config` would skip the ask), and plugin servers do not load under
  `--strict-mcp-config`. The servers named by `mcp` (below) are written too.
- **codex**: appends `-c mcp_servers.<name>.enabled=false` for each browser server in its
  `config.toml`. codex splits a `-c` key at every dot and reads no quotes in it, so a browser
  server whose name is not made of letters, digits, `_` and `-` fails the spawn with its name.
- other programs start unchanged.

The file is the one the pane's agent reads: `$CLAUDE_CONFIG_DIR/.claude.json` and
`$CODEX_HOME/config.toml` when the profile's `env` sets the variable, or when the host has it and
the profile does not `unset_env` it, else `~/.claude.json` and `~/.codex/config.toml`. A browser
server is one whose name,
`command`, `args` or `url` holds `chrome-devtools`, `claude-in-chrome`, `playwright`,
`puppeteer`, `browser`, `node_repl` or `cua_node` (Codex's computer-use REPL, which drives
the operator's Chrome), in any case; the host logs the dropped ones by name. A config file
that exists but does not parse, or a host with no home or scratch dir, fails the spawn rather
than starting the agent with no servers at all; a missing file is no servers. A profile
with `browser = false` may not pass the switches the host sets (claude's `--mcp-config`,
`--strict-mcp-config`, `--chrome`, `--no-chrome`; a codex `mcp_servers` override): fleet.toml
fails to load, naming the profile. For claude and codex the brief ends with the line
`browser tools: off (profile)`. `browser = true`, the default, keeps the browser tools, with
no such line.

### MCP servers by name

A claude agent starts with only its browser servers (#1162); its other MCP servers are dropped,
though `claude mcp list` in the worktree, which reads the config and not the session, still lists
them. `mcp = ["name"]` on a claude profile keeps servers by exact name (#1271), as does `mcp` of
the `spawn.requested`, which adds to the profile's. Each is taken from the first scope of the
agent's `.claude.json` that has it: the local scope of the worktree, the local scope of the
repository's main checkout (claude keys that scope by path, so a worktree never sees it), the user
scope. A name none of them has fails the spawn, naming the scopes searched; `mcp` on another
program's profile does not load, and on its spawn fails it.

The brief of a claude agent ends with a line naming the servers of those scopes it was started
without, browser ones aside: the agent asks its lead for one it needs, and does not work round it
in a browser. With none dropped there is no line.

A restart adds the servers the agent's profile and spawn name by then, and those in `mcp` of the
`restart.requested`: the same lookup, written before `/exit` to the `mcp.json` it was started with.
So a name put on a profile reaches a running agent with a plain `agent-fleet restart`; one taken off
stays until a new spawn. An unknown name is refused, as is a request for servers of an agent started
without the fleet's `mcp.json`, and the agent is left as it was. With a fleet.toml that does not
load, a restart that asks for no server goes on with the file as it is.

A restart resumes the session herdr names; for a claude herdr has none of, the one the agent's
statusline wrote in the last 3 minutes, in this life and not cleared; else the last one saved. A
lean start carries herdr's own `SessionStart` hook (`herdr-agent-state`) from the operator's
settings: without it herdr never learns the session, and a restart was refused with "no session id
is known".

A lean start's status line (#1502) is `agent-fleet hook statusline --line`, wrapping the
`statusLine` command of the operator's settings as `-- /bin/sh -c '<command>'` when they have one
of `type` `command`; a broken one is left out. Its `refreshInterval` is always 60 s, whatever
theirs says: a few seconds across a fleet costs cores, and the snapshot above must not go stale. The wrapped command gets the same stdin, and
its output shows when it exits 0 within 5 s, empty too. Otherwise, or with none, the fleet's own
line shows: `ctx 42% · 5h 12% (resets 14:00) · week 63% (resets Fri 09:00)`, local time, what
Claude did not send left out. A `hook statusline` the wrapped command runs in turn stores nothing
(it sees `AGENT_FLEET_STATUSLINE_WRAPPED`). Claude Code reads a `--settings` file only as it
starts (tested on 2.1.357), so no live agent's file is rewritten: a restart writes the line as it
is then, before `/exit`.

Rollout (#1271): `mcp` on a profile is refused by an older binary, so it goes into a fleet.toml
only once every host that reads the file runs this build. `spawn --mcp <name>` and `restart --mcp
<name>` (both repeatable) write the `mcp` of `spawn.requested` and `restart.requested`, in a later
PR than the one that reads it. A handoff to a claude profile carries the spawn's `mcp`; one a
restart added is not on that record, so it does not move.

## Merging

`agent-fleet merge <owner/repo>#<pr> <sha> [--allow-pin-rewind=<reason>] [--skip-review=<reason>]` is the one way an
approved PR merges, its author's own included. Any failure refuses with nothing merged.

1. The base branch's `.agent-fleet/fleet.toml` (read through `gh api`, so a PR cannot change its
   own gate) gives `[merge]`: `gate`, a script path in the repository, and `host`, the fleet host
   that runs the merge; `up_to_date = true` (default false) refuses a head that does not contain
   the base's tip, and is set only once every host runs a binary that knows it; `label_checks`, a
   list of `{label, check, if_run}` (below); `ends_older_runs`, the workflows whose older runs a
   batch cancels ([Batches](#batches); set it on a host only once that host runs a version that
   knows it, as an older one refuses the table). Only GitHub's 404 means no file; then the
   `[merge]` of the merging host's own machine fleet.toml applies (none: no gate, this host). The machine file may give `[merge.repos."owner/repo"]` (slug case-insensitive, #1062). Each key of `[merge]` is taken from the first that has it: that section, the repository's file (one that only adds to the machine's file counts as none here), the machine-wide `[merge]`, the built-in default ([Per key](#fleettoml-per-key)); neither file comes from the PR head. The key is read only from the machine file and an older binary refuses it, so set it on a host only once that host runs this build. Any other read error refuses.
   `scripts/merge-gate.sh` is a gate for the machine table (#1051): it fetches the PR head `refs/pull/<n>/head` (checks it
   is this head), merges it into the fetched base tip (`AGENT_FLEET_MERGE_BASE`, else its own HEAD) itself (a conflict refuses; GitHub's `refs/pull/<n>/merge` goes stale after a base push, #1084), and in one warm worktree with its own `target/` runs
   `cargo clippy --all-targets -- -D warnings` and a short check (#2696): the unit tests of each
   changed source file (`src/a/b.rs`: the names under `a::b::`), and of a source that includes a
   changed file; each changed file of `tests/`; `ci_workflow` for `.github/`; and always the guards,
   listed in the script (`guard_targets`, `guard_tests`). A file with no test of its own is said.
   A change of `Cargo.*`, `build.rs`, `.cargo/`, `scripts/`, `programs/`, a shared folder of
   `tests/`, a file that maps to nothing, or a source whose tests the names do not show, runs the
   whole suite instead and says why; `AGENT_FLEET_GATE_FULL=1` in the merging host's environment
   always does. A short check in which no test ran refuses. With one PR whose head holds the base
   tip (so the merge result is the head's tree) and every required check of the base passed at
   that head, nothing is built or tested, only `lint-agents.sh` (by the base's script, always) and
   the replay run; a PR that touches `.github/`, `scripts/`, `.agent-fleet/`, `.cargo/`,
   `build.rs` or a `Cargo` file is checked all the same, as GitHub ran its own version of those;
   anything unclear is the check. **Not proved before a merge:** that the tests of unchanged modules still pass with the
   change, and, where GitHub's run stands in, `two_hosts`, which GitHub does not run on a PR.
   main's full run on GitHub finds that after the merge; while main is red nothing merges. In the
   whole suite `cargo test` builds the binary too and `tests/two_hosts.rs` runs beside the other
   test binaries (#1790). The gate prints the machine's load before the tests, how long each
   took and each test binary of 10 s or more, skipping the tests named in
   `scripts/merge-gate.known-failures` (the #740 host failures). A failing step refuses the merge and is named; a failed cargo step also prints the failed tests and the start
   of their messages, and the path of its whole output, `merge-gate.logs/<pr>.log` beside the checkout (#1760). The
   required CI checks still apply after it (it adds to them; a repository with none merges on the gate alone). The gate's builds
   carry line tables as their only debug info. A `target/` of its own worktrees over 20 GB (`AGENT_FLEET_GATE_TARGET_MAX_KB`) is
   removed at the start and built again (#1805).

   **A label's checks** (#1563): while a PR has `label`, it merges only when the newest run of
   `check` at the head that merges (`commits/<sha>/check-runs`; not an older head a READY was
   carried from) concluded `success`; with
   `if_run = true`, only when that head has a run of the check. Anything else refuses: a
   missing, skipped or cancelled run says to add the label again, a queued or running one to wait
   for it (adding the label again would cancel it), a failed one that it failed. A head the merge
   rebuilt and pushed has its runs still to come, so it refuses the same way; in a batch that
   stops the batch. Labels or runs that cannot be read refuse too. Read when the merge is admitted and again right before `gh pr merge`, so a batch
   applies it to each PR's own head. For a label that starts a job the required checks do not
   hold: `label_checks = [{ label = "mac", check = "build-macos" }, { label = "mac", check =
   "bundle-macos", if_run = true }]`. Set it, like any new key, only once every machine that
   merges runs a binary that knows it: an older one refuses the whole `[merge]`, and in a machine
   file that is every repository's merges, so before a rollback the key comes out.
2. `host` set and not this host: the CLI writes `merge.requested` and follows the hub for the
   `merge.result` (75 min; then it says what still runs there, and the merge goes on); that host runs every step below itself, each request in its own
   task, and writes `merge.done`. A request it has not answered is run also after a restart or a sync gap (#1388); one more than 75 min old, when its asker has stopped waiting, is answered
   `expired` (or ok, when the PR is already merged, or in GitHub's merge queue, at that head; a run that fails a check while the PR is queued there answers ok too, #1225). The rest of this list runs on the host that merges.
3. The PR is open and its head starts with `sha` (7 to 40 hex digits). Already `MERGED` at that
   head (a repeated request) reports the merge and does nothing.
4. The hub's kept `review.verdict` for the PR is `ready` at the head's full sha; `merge` prints
   who gave it. `agent-fleet verdict <owner/repo>#<pr> READY|CHANGES <full sha>` writes the
   event and posts the `VERDICT:` comment, which is the human-readable trail only: every agent
   posts under one GitHub account, so a comment's author cannot say whose verdict it is. The
   fold counts a verdict from the reviewer successfully spawned for the PR at that sha (by the host, or by
   a lead or root with the `reviewer` profile), the reviewer a lead or root named (`agent-fleet reviewer`), or, when the PR's author is known, a lead or root (the implementer's chain included), never from the PR's own implementer (the binding moves with a handoff, and replaced predecessors
   remain implementers of the same work), nor, while no implementer is bound, from a lead or root that sent a READY tell on it or from the replacement of one (#1265) — a
   refused verdict is kept with why — naming the lifecycle's reviewer at that sha, the sha move, or
   that no reviewer exists there, saying who may give the verdict, and naming the `agent-fleet reviewer` command — and
   `merge` refuses naming its writer, as it does a kept
   `changes` (with, for each open one, what lifts it: its writer, or, that one gone, a new reviewer or a new head), no verdict at all, or a hub it cannot read. A READY at another sha still counts —
   it is "carried" — when every commit on the head's first-parent chain down to that sha is a
   two-parent merge with nothing hand-edited in: the other parent an ancestor of `origin/<base>`
   and the merge's tree equal to `git merge-tree --write-tree`'s own answer, or to the rebuilt
   merge of step 7 (built again to prove it), so the verdict covered exactly this content. Where
   git merges clean, the built files of step 7 may also be exactly what the build gives from the
   merged sources (#2006), and nothing else may differ. Up to
   50 merges, proved in this machine's checkout (step 8's); anything else
   refuses.
5. When the worker's profile names `review`, the independent review at the READY's sha must be
   accounted for in the PR lifecycle before the merge. The lifecycle enters that evidence on the
   READY itself, so a later ordinary tell, an `agent.down` or the passage of time cannot erase it.
   A `review.posted` at that sha from the reviewer the lifecycle names satisfies it, and merge
   prints `review at <sha8>: <n> findings`. A reviewer gone without one does not block: its spawn
   failed, its agent was retired, its agent is down and not back for `GONE_AFTER` (10 min; any
   `agent.down` the fold counts, such as a closed pane nobody retired or a herdr outage), its
   host's `host.health` is silent past the same window, its worker's host has no live
   `host.health` with which it could still write the spawn, or its task is terminal;
   when no reviewer spawn exists yet and no host may take its claude reviewer, merge computes the
   same refusal ("no reviewer host", see Reviewer at READY). When the worker's host, or the one the
   reviewer's profile is pinned to, has not reported its repositories since it started, merge refuses
   with "try again shortly"; a profile in no fleet.toml it reads, or a repository the host does not
   connect, is a configuration to fix (#1332). Only the worker's host can inspect
   the worker's tree for the initialized submodule checkout that makes a different-repository PR
   borrowed rather than fresh (#617), and only while the worker spawn's answered worktree is
   still in the log; an unpinned cross-repository merge running on another host, or without that
   answer, judges the fresh placement instead, so a placement no host can take is still bounded
   and missing there. Merge prints `review missing at
   <sha8>` with why. Otherwise the merge refuses, naming the reviewer agent and how long it has
   run; while no reviewer spawn is written yet it says so instead, with the time since the READY
   and the worker host that owes the spawn (whose log and the lead's `BLOCKED` say why it cannot). A handoff's task assignee takes the review over only when its spawn names the reviewer it
   replaces and that replacement is up. `--skip-review=<reason>`
   overrides; the reason is printed, carried on `merge.requested`/`merge.done`, and posted on the
   PR once the merge is issued. When the hub itself is unreadable the merge refuses (`cannot read
   the hub to check the due review; retry or --skip-review <reason>`); the skip overrides that too.
   Once the lifecycle carries a requested, running, posted or gone review, that evidence gates
   the merge even when the base branch's fleet.toml can no longer reconstruct the routing;
   only predicting a spawn not yet written depends on that config. A carried READY (step 4's)
   uses the sha the READY named unless a newer worker READY has
   since reset the review due; then that newest READY's review gates the merge.
   **Everybody else who was asked (#2830).** One posted review says nothing of the other reviewers
   at that sha. `OpenPr.asked` keeps who was asked at the newest READY's sha (the host's reviewer, a
   handoff, each named one, also where a newer naming replaced it; at most 8, emptied by a READY at
   another sha) and the shas each one's reviews and verdicts were at. While one of them is up or
   starting and has answered neither at the READY's sha nor at the head about to be merged, the
   merge waits, before the gate and outside its line, and reads the hub each minute: 30 minutes
   from when it was asked and up, also when it is blocked or cannot be read; a starting one as long
   as a start takes, then 30 minutes once up. It says `waits for the review of <agent> at <sha8>,
   until <HH:MM> UTC at the latest` (`merge.waiting` of kind `other`, or on the asker's own screen).
   Past the time it goes on and names whom it did not wait for. Not waited for: an author of the
   PR, one retired, being retired or gone, one down for 10 minutes, who asks for this merge, and
   whose READY verdict it rests on (a `CHANGES` of theirs stops it as anyone's does). Somebody asked
   during the gate refuses the merge; ask again. `--skip-review` waives this wait too. The review
   that is due stays as above: with none posted the merge refuses at once and names everybody asked.
   An older hub's state has no `asked`: then nobody is waited for.
6. Every submodule pin the PR moves (a `Subproject commit` change in its file list) moves forward
   from the base branch's: GitHub's compare says the PR's pin is `ahead` of (or `identical` to) the
   base's. A pin off GitHub, missing on the base branch, or one compare cannot prove is refused
   like a rewind; `--allow-pin-rewind=<reason>` lets it through with the reason printed.
   With a `gate` in the effective `[merge]` (step 1: CI a merge did not wait for then runs on
   the base after it) and a base branch that requires a status check (protection or a ruleset;
   without one the gate alone decides and no run is judged): before the gate, and again right before the merge, the base branch is not red (#1433): in the
   push runs of each workflow that also runs on pull requests, no failure newer than the last
   green run still stands (`gh run list`; only the last 50 runs are read). A failed run says nothing when every job of it that did not pass was cancelled before
   any step of its own ran (#320), or failed with no runner and no step (Actions billing refused
   it); jobs that cannot be read leave it failed. The tick names each run with such a cancelled
   job to the root in one `CHECKS`, to re-run.
   A job does not count either when GitHub lost its machine or never gave it one (#2713): its one failure annotation
   (`check-runs/<job>/annotations`) is, whole, "The hosted runner lost communication with the server. ..." or "The
   job was not acquired by Runner of type hosted even after multiple attempts". Another or a second failure
   annotation, or no answer, leaves it failed; one not given, or with no failure in it yet, is asked again. When such a job is in a
   workflow's newest run and no job of that run failed for another reason, the tick (never on a dry run or a
   replica, never the merge) re-runs it if the run is on its first attempt and it is the only lost one, and tells
   the root and the leads once. On a later attempt it is said as never tested; with several lost, or a refused
   re-run, with the command. GitHub's attempt number keeps a restart or a second host from re-running it again.
   A machine is seen to be gone before GitHub says so (#3173): last in a tick, after every other tell, the unfinished
   runs (`actions/runs?status=in_progress` and `queued`) of the heads of watched open PRs and of the default branch are
   read. A step in progress for its `timeout-minutes` and 2 minutes more, by the `Date` of GitHub's answer, and still so
   60 seconds later, has no runner. The limit is that of the workflow file at the run's commit (kept in `ci-files.json`
   beside the machine's `fleet.toml`), and for a PR that of the default branch when it is longer; an expression, a called
   workflow or two steps of one name with other limits have none known, and are not judged. One `CHECKS` for each
   run, job and attempt goes to the agent on the PR's branch and its lead, else to the root and the leads. With fewer than
   500 REST requests left this hour, as the headers of a real answer say it (`rate_limit` gives another count), there is
   no look.
   Such a job is started again once for each job name and head, where the base has a `gate` and the run is the default
   branch's or of a PR on the branch of an agent of the fleet, on its first attempt, the newest of its workflow there,
   with one lost job, whose step is no action of the repository (`uses: ./...`). `ci-lost.json`, beside `ci-files.json`,
   has each one's stage, written before GitHub is asked: `waits` (another job works or waits), `ending` (the run was
   cancelled: only once that job alone is left, read again right before), `started`, `left`. No tick waits for a run's
   end: a later one, before it reads the red ones, starts the job of a run that is over by then, unless that step has a
   result, the attempt is a newer one, somebody else cancelled the run, or the PR has another head. On the default branch
   another failed job keeps it from that. A newer run of the workflow by then is told once, without the command to do
   it by hand. Of two fleets on one repository the later one sees a newer attempt, or a run somebody else cancelled,
   and leaves it. A run not over after 20 minutes, a refusal of GitHub (but of a second cancel, as it ends the run
   already) or a file that cannot be read leaves it to a person, and says so. Of a job this told of, the tell of #2713
   above says only a start.
   From the same answers come two more words, which end and start nothing. What is usual is the middle of the last 20
   green push runs of the default branch, each at its first attempt; with fewer than 10 nothing is said, and the tick's
   output has the reason. They are in `ci-usual.json`, one REST request for each finished run and at most 20 for a
   repository in one tick. **Slow:** a running job at twice its usual time and 5 minutes more at least, in a step whose
   limit is not known (with a known one the word is the one above), counted from its start, not from its waiting. One
   `CHECKS` for each run, job and attempt, to the same receivers, and none for a job told as lost. It is a guess, so the
   two above are sent after it all the same.
   `ci-slow.json` has what was told: a job told at three heads that each ended green is quiet for 7 days, which is said
   once. **Waiting:** the longest waiting job of one owner and one set of labels waits 20 minutes more than usual.
   A job held by its `concurrency` group (`pending`) waits for no machine, and its `created_at` stays that of the run: so
   its wait counts from the first look that saw it `queued`, as does that of a job first seen more than 10 minutes after
   its creation. Of a finished run the shortest wait for such a machine counts as its wait. One
   `CHECKS` with the reference `<owner>@machines` for all of them, to who hears of slow checks (#2012), after the job
   was asked for once more; and one to the same agent when the longest wait is under half of that. For labels that are
   not GitHub's, with no job at work on such a machine, it says that the machine may be off. `ci-waits.json` has the
   ones that go on. While either file cannot be read, nothing is said of its kind.
   The job `build-macos` only sums `mac-unit`, `mac-unit-2` and `mac-rest`, on Linux (#2916): it counts as a Mac job here and in
   a mend, and where a part is lost and none failed for itself it is lost with them and not counted.
   A failed job, by name, stands until the job of that
   name passes in a newer push run, which may still be going; cancelled, skipped or still running
   proves nothing, so every failed job must pass, and a later job that fails is red from that run on.
   A failed run whose failed jobs are not known stands, as does any failure, until a whole newer
   run is green. A run of the workflow started by hand on the base lifts a red (#2555), each such run by itself, once
   every job still failed in the push runs whose latest attempt started before it, and whose commit it has or contains,
   has passed in it, and never once a job of it failed or was cancelled; one that cannot be judged (its jobs, the failed
   ones or the comparison of the commits unread) is named with the red. These runs are listed only while the base is red,
   and the merge and the leads' tell name the one that lifted it. The jobs are read of every run since a workflow's last
   green one that failed, was cancelled or is still going: GitHub can end a run `cancelled` with a
   failed job in it. A finished run's jobs never change, so the tick keeps them in `ci-jobs.json`
   beside its snapshot, by run and attempt, and only what it last asked for. Jobs not read, and a
   list of 50 with no green run, are said: by the tick on stderr, by the merge in its output.
   A red whose failed jobs are all known and ran on a Mac (their `labels` say `macos-*`) has states (#2775), worked
   out on each read, never kept: red; mended, not proved; red again. Mended: a PR merged into the base has a line
   `Fixes-main:` naming a commit of this red older than its merge, each failed job has such a mend for one of its own
   failures and none since the newest one, and every job not on a Mac passed at that merge commit or a newer one.
   Merges then go on; the merge says by which PR. A job that fails again at a mend's commit or newer gives no second
   pass, whatever follows: only the mend merges until the jobs pass. A red older than the 50 runs read, a Linux job
   among the failed, an unread job or list of PRs: red. The tick tells each move once (mended, not proved after 90
   minutes, red again, no longer red). While a red is on a Mac, `--batch` leaves a run whose Mac job has started
   (`ends_older_runs`): it may be the proof. The workflow keeps it too, as a Mac job replaces only a waiting one.
   The refusal names the jobs waited for. While it is red only a PR whose body has a line `Fixes-main: <failed sha>` merges, or one that no
   red workflow concerns (#2254), or a red that can never turn green (#2628): its workflow file is not in
   `.github/workflows` on the base, the last commit that touched it is newer than the newest failed one, and no
   workflow of the red's name is there (a name a file does not say plainly counts as that name); no answer, an error or a workflow only disabled keeps the hold, and the merge
   says by which commit it passes. For #2254: the workflow file of that name on the base has `paths` on both `push` and
   `pull_request`, and neither matches a file of `base...head` (both names of a rename). Anything not known holds:
   no filter, `paths-ignore`, a pattern other than a literal or `dir/**`, an unreadable or doubled file, no file or 300
   and more listed. Whatever the filters say, the PR is held when it changes the red workflow's file, a local
   workflow that one calls (and those they call), or anything under `.github/actions/` when one of these uses a local
   action, and when a `uses` in them is not plain text (#2713). Other `.github/` files go by the filters like any
   file. The merge says each red it goes past, and for each that holds, why. A refusal names a newer
   unfinished run that may clear the red. A
   list that cannot be read refuses. Without a `gate` none of this applies. The coordinator tick
   (with `prs` on) reads the same of the default branch of each connected repository, the host's
   `--repo` ones included, whose
   effective `[merge]`, as its own machine resolves it, has a `gate`, and sends the root and its up leads one `CHECKS` naming
   the last green, the first and newest failed commit and the jobs waited for, again only for a new episode or once the tell has left
   the mail. When exactly one up lead that may work for the
   repository declared the domain `ci` (`agent-fleet role`, in any case), that lead owns the red (#2713): their
   `CHECKS` says so, the others' names who has it, and nothing is asked of them. The owner is read at each tick; a new
   one is told, and with none or several again, who heard of an owner hears once that no one lead has it. It reads the scheduled runs of that branch too (`--event schedule`, #2254): a workflow with a failed job since its
   last green run, scheduled or by hand (`workflow_dispatch`), rings the same agents once, with the day of the run; so do three finished runs in a
   row with neither a green nor a failed job, one of which started (cancelled half way). A run no job of which got a step
   (refused for billing, no runner) is never red (#3275): three in a row are said once, to the root alone, as a workflow that does
   not start, with the `dismiss-red` command that ends it, also beside an older failure, which the leads still hear of. Such a row is one
   thing until a run starts, also when its beginning has left the list of 50. A run whose jobs could not be read whole is
   unknown, unless a job shown there failed: nothing is said of it or of an older run of that workflow, and the tick's log names it. No
   run older than one already told or dismissed rings; what was told is known only while the tell is in the mail, so 24 h after
   it was read a notice that still stands is told again. A job whose machine GitHub lost or never gave
   is no red night, by the annotation proof of a push run, and is not run again (#2713); a night where that left
   nothing passed is said as not tested. A failed job that a newer scheduled run passed under the same name is not red. A scheduled run never holds a merge. For each red
   branch or red night still open the tick also asks GitHub about the workflow of its newest failed run (#2586). One
   that GitHub says is `deleted` or `disabled_manually`, or does not know while the repository answers, or whose file
   is not in `.github/workflows` at the branch head, drops the notice: whoever was told of it is told that once, with
   the last commit that touched the file. `disabled_inactivity` keeps the notice and says once that the check has
   stopped, with the command that enables it. No answer, an error, a rate limit or a refusal keeps the notice. What
   holds a merge does not change: the merge judges the runs, so a renamed or deleted workflow holds as before.
7. `mergeable` is not `CONFLICTING` (`UNKNOWN` is read again 5 times, 6 s apart, then let through:
   GitHub refuses a conflicting merge itself), or the conflict is only in built files and is
   rebuilt (#1459). A repository opts in with `.agent-fleet/rebuild.sh` on its base branch:
   `--list` prints the committed files a build writes, one per line; without arguments it builds
   them. The base branch's copy runs with `sh`, like a gate: in a scratch worktree of the merge
   (`merge-gate.base.*`, removed after the run or by the next one), under the gate's lock, in its
   own process group, 60 min. It runs the PR's code. The merge is pushed only when every conflict
   is in a listed file, the build wrote every listed file it had and changed no other, and the
   PR's changed lines outside the listed files are the same against the base before and after.
   The push is a plain one of a two-parent merge (PR head, base tip) to the PR's own branch,
   refused when the branch moved or lives in another repository. The merge then goes on at the
   new head: the verdict carries over it (step 4), the gate runs on it and its required checks are
   waited for (30 min; none yet is waited on for 3 min). A refusal after the push names the new
   head to ask with again. Any other conflict refuses with `CONFLICTS with <base>`.
8. With a `gate`: this machine's checkout (the connected one, `agent-fleet repo add`, else the
   current one, or a host's `--repo`, when its `origin` is the repository) is only the source of
   the repository's objects and locks. When that checkout is itself on `<base>`, it must be at a
   commit on a freshly fetched `origin/<base>` with the script unmodified. The gate never runs in
   it: it runs in a fresh detached worktree of `origin/<base>`, removed after the run, so what
   moves the checkout meanwhile (a host's update) changes nothing the gate reads (#2374); a file
   git ignores in the checkout is not in it. One that cannot be removed changes no verdict: the gate says
   it, its path is noted in the git common dir (`agent-fleet-merge.left`), and each later gate
   tries again without being stopped by it. A `merge-gate.base.*` worktree still registered there once the lock is held is
   a crashed gate's and is removed first. So is a gate script's own temporary checkout (#2348):
   a worktree of this repository beside the checkout named `merge-gate.` and six letters or
   digits (`mktemp`'s `XXXXXX`; never `merge-gate.result` or `.replay`), with nothing to lose (as
   for a give-up above), nothing written in it for an hour, its last commit at least an hour old
   and no process in it. The host's log names it and its last commit; a kept one is logged with
   the reason. `git worktree lock` keeps one, and `AGENT_FLEET_KEEP_GATE_TREES` set in the
   merging host's environment keeps all. Either way a PR's own branch never judges itself. One
   gate runs at a time per repository on a machine (a lock in its git common dir, taken before the
   checkout is read), and those that wait take it in the order they were asked for ([the line for
   the gate](#the-line-for-the-gate)); a gate must leave the checkout where it found it. `<base tree>/<gate> <head sha>` runs there with
   `AGENT_FLEET_MERGE_PR=<owner/repo>#<pr>`, `AGENT_FLEET_MERGE_BASE=<sha of the fetched origin/<base>>` (#1084) and, when given, `AGENT_FLEET_ALLOW_PIN_REWIND`, in its
   own process group; exit 0 passes, 60 min kills the group. Its exit status is the verdict: output a process it left still holds is read for 5 s more, then that process is named, and the group is killed only when one of them is still in it (#1487; the rebuild script the same). Without a gate: `gh pr checks
   --required`, waited on while they run (9 min); each must `pass` or be `skipping` and at least
   one must pass; anything else refuses. With a gate or without, every name the base's protection
   and rulesets require must be listed: GitHub lists a check once its job exists, so one that needs
   other jobs comes late, and is waited for (never listed, it refuses and is named). One exception (#320): a required check in the `cancel`
   bucket whose job record shows no step ever ran (cancelled in the runner queue or while the
   runner set up) is re-run once through GitHub Actions (`POST repos/<repo>/actions/jobs/<job>/rerun`,
   so `merge` can write to GitHub Actions here) and then awaited like any running check. A job
   that ran a step, one whose record cannot be read, and a check cancelled again after its
   re-run refuse.
9. The head, the verdict and the independent-review evidence are read again — the latter two
   from a fresh hub read, so a push, a verdict or a fresh READY written during the gate refuses —
   then `gh pr merge --squash --match-head-commit
   <head>`, never `--admin`. Once the PR is seen `MERGED`, or a repeated request finds it already
   merged at that head, the runner writes `merge.done`. Not seen `MERGED` within 15 s (a merge
   queue): reported as issued, `commit` absent, and no `merge.done` is written — the merge is not
   terminal yet, so the verdict is not spent early. For a merge run by its `[merge] host`, that
   host keeps watching the answered request and writes `merge.done` when GitHub makes the PR
   merged or closed; it logs a `gh` error once until it changes, and a `merge.done` it could not
   write is written again on its next read. For a merge run by hand no host watches it: the command says so, and a later
   `agent-fleet merge <owner/repo>#<pr> <sha>` that finds it merged records the end.

### Batches

A batch merge (#2006) stacks several approved PRs of one repository in merge order and checks
them together. `merge.batch` records it. `State.batches` holds each by
the id of its `started`: the members with their state (`queued`, `merged`, `broke`, `left_out`),
the phase, `round` (the newest check), `proven` (how many queued PRs from the front a green check
covers), `red` (the shortest queued stack that was red twice) and `flakes`. A repository keeps
its last 10 ended batches and every open one. One table moves a batch (`batch::Batch::apply`);
a step it does not list changes nothing. `agent-fleet ps` has a line for each open batch (its
PRs, the step it is at and how long ago it got there), and for a repository with none, how its
last one ended.

| Phase | Step | Next |
|---|---|---|
| `open` | `checking` of a longer stack than is proven, shorter than any known red, with a newer `round` | `checking` |
| `open` | `left_out` of a queued PR: the proof of the stacks that held it is gone | `open` |
| `open` | `merged` of the first queued PR, while one is proven | `open` |
| `open` | `broke` of the PR on top of the proven ones, when the stack up to it was red twice | `open` |
| `open` | `done`, with no PR queued | `done` |
| `checking` | `checked` green, of this round; on the second run it is noted in `flakes` | `open` |
| `checking` | `checked` red, of this round, first run | `red` |
| `checking` | `checked` red, of this round, second run | `open` |
| `red` | `checking` of the same stack and tree, with a newer `round` | `checking`, second run |
| any but `done`, `stopped` | `stopped`, from anyone | `stopped` |

Every step but `stopped` is taken only from the writer of the `started`.

A `broke` keeps its PR out of every later batch at that head. One with `body` was for the PR's
body alone (#3225) and holds only while the body reads the same: `body` is the SHA-256, in
lowercase hex, of the body the gate judged, with every CR removed and the newlines at its end
cut. One without it (the code, or a cause nobody knows) holds until a new head. No host writes
`body` yet: a binary older than this refuses a `broke` that carries it, as event types refuse
unknown fields, so a writer comes only once the hub and every host read it, and none of them can
then roll back below that.

`agent-fleet merge --batch <owner/repo> [--only <pr>,<pr>] [--max 4] [--dry-run]` runs one, on the merge host, from
a checkout the host serves (`[repos]`, or its `--repo` flag, which the host notes in its data
dir).
`--only`, `--max` and `--dry-run` go with `--batch` only: a merge of one pull request that carries
one is refused and starts nothing.

- **A READY verdict means the PR may merge now:** a batch takes every one it finds. Whoever
  holds a PR back (the wire rule, a workflow) gives the verdict when it may go.
- **Gathered:** open PRs of the repository with a kept `ready` that pass every rule of a single
  merge that needs no gate, with green required checks, no draft, and not already blamed by a
  batch at this head. Each PR left out is printed with why. It needs a `[merge] gate` and no
  `up_to_date`. With `--only`, the PRs it names and no other, under the same rules.
- **Order:** `Fixes-main` first, then as `--only` names them, else the oldest READY. While the base
  is red, one fix of it and the PRs no red workflow concerns (#2254). A batch's merge reads the
  base's CI right before `gh pr merge`.
  A PR that changes `.github/`, `scripts/merge-gate*`, `scripts/lint-agents.sh` or
  `.agent-fleet/rebuild.sh` goes alone: the PRs on top of it would be checked by the old copy.
- **One owner:** at most one PR of a batch changes a file the base's `rebuild.sh --list` names
  (two built files that merge without a conflict may match no source). The others are said and
  wait. The one taken is a `Fixes-main` one, else one whose head is already past its READY by
  merges of the base, else the first in order; under `--only`, the first in order. Under
  `merge-gate.sh` any number change the reducer's paths, and are named: the gate replays once over
  the stack, and a difference no body names halves the stack until its owner is found, as any red
  does. One whose body has a `replay: expected` line is the only such PR of its batch, since the
  gate joins those lines and one could hide another PR's difference.
- **Built files (#2006):** a PR that changes one is taken only when its head holds the base's last
  commit that changed one. A batch never rebuilds one and waits for it: the first that is behind,
  in order, is built on the base, also where git merges them clean, pushed as step 7 does, told
  in a comment, and left to a later batch, once its checks pass; the READY carries over the push
  (step 4). One that cannot be built (a conflict in a source, a broken build) is told why in a
  comment, once a head, and the next one behind is tried, until one is pushed or none is left. That is done at once, or, when the batch takes another PR with built files, once that
  one has merged. While a PR with built files whose head is past its
  READY has required checks running or not yet listed, no other is taken or rebuilt, but a
  `Fixes-main` one; one whose checks failed holds nothing back. A push of its implementer's in
  between refuses the runner's (a plain push), and then needs a new READY as any push does.
  Nothing that goes wrong in a rebuild fails the batch: it is said.
- **One PR** is the plain merge, with no batch.
- **The stack:** one commit per PR, the tree its squash merge would give (`git merge-tree`; nothing is
  built here). A PR that conflicts is left out. The gate gets the tip and
  `AGENT_FLEET_MERGE_STACK="<pr>:<head> ..."`, and must print `passed tree <tree>` of that tip,
  so a gate that does not know stacks merges nothing.
- **Merging** goes through the single merge's rules again for each PR. Before `gh pr merge` the
  base must have the tree of the stack under the PR and the merge must give the tree with it;
  after it the base must have that tree. Else the batch stops: a merge that is not the batch's
  voids the proof. Each merge asks for the base's runs anew, the jobs of a run that ended only
  once a batch (a re-run is read anew), and waits for no `UNKNOWN` of GitHub's `mergeable`:
  conflicts are worked out from the trees.
- **A member refused right before its merge (#2830)** is left out, and the others go on, when the
  refusal is about that PR alone: its verdict, a reviewer still reading it, or an unread STOP or
  HOLD of it whose text names no other PR. The stacks that held it prove nothing any more, so what
  was above it merges only after a check without it. Any other refusal stops the batch. A PR still
  read when the batch is gathered is left out too: a batch waits for no reviewer.
- **The base's runs of a lot:** off unless `[merge] ends_older_runs` names workflows, as GitHub
  shows their names (`ends_older_runs = ["Rust"]`): elsewhere a push run may be a deploy under
  way. After each merge, and once more when it is over, also when it stopped half way, the batch
  cancels the unfinished push runs of those workflows that a newer merge of its own has overtaken
  (#2696): the gate passed the tip. Of each workflow the newest of its commits that started it
  keeps its run (a `paths` filter may leave newer ones out), and no run of a commit that is not
  the batch's is touched. A run stays when a job of it failed (its red stays readable). A look is
  one call to GitHub, and two for each run it ends; the last look first waits for the newest
  merge's run, as GitHub lists it some seconds after the push: up to 20 calls, a second apart,
  after the batch's end is written. Without that run it ends nothing. What GitHub does not list or
  refuses is said, and the batch
  goes on. A cancelled commit gets no tag from CI. It needs a token that may write Actions.
- **Red:** every red is run a second time. The stack is halved until one PR is left of it, green
  parts merging at once. If the last red stack held more than that PR, the gate first runs on it
  alone on the base as it is: the gate also compares with the base and asks things of single PRs
  (the replay's line). Green alone, it is left out (`red only together with #n`) and nobody is
  told; such a pair costs the red rounds. Red, that PR's implementer is told `CHANGES` with the end of the gate's
  output (4 KiB). No verdict is written. A batch leaves a blamed PR out until its head moves;
  a plain `merge` of it still runs, which is the way on when the gate failed for the host's
  reasons (a host that fails every check gets each PR blamed in turn). A gate that did not fail a step (a timeout, a fetch, a
  script that does not know stacks) stops the batch and blames nobody.
- **The hub restarts** after each merge moved main. The runner waits up to 10 minutes for its
  state, never taking the replica's; what it writes meanwhile is spooled.
- **Its gate runs on** in its own process group. The merge notes that group beside its lock, and
  the next merge of the repository, single or batch, refuses while it still runs.
- **No replay:** a gate that skips the replay of a reducer change because
  `AGENT_FLEET_REPLAY_DB` is unset says `REPLAY SKIPPED`, and passes.
- **A dead runner:** it holds a lock on `agent-fleet-batch.lock` in the checkout's git common dir
  while it lives. Its host ends an open batch of its own runners whose lock is free
  (`stopped`), and so does the next batch of the repository on that host; an open batch of
  another host is left to its own. A batch leaves nothing else on disk:
  the stack's commits are loose objects for `git gc`.

## Self-update

A host runs the binary `cargo install --path <clone>` built from its own clone. The build embeds
the clone's commit (`build.rs`, `git rev-parse HEAD`) and the clone's path (`CARGO_MANIFEST_DIR`);
`host.health` reports the commit, `agent-fleet ps` shows it, `agent-fleet --version` prints it
after the version (#2003: `AGENT_FLEET_RELEASE`, which the update sets when it builds a release,
else the highest release tag on the built commit. A build that is neither is no release and says
so, `0.1.5+main`: the highest release tag among its commit's ancestors, or `Cargo.toml`'s number
where none is to be seen, then `+main`. No such number is read as a release. The version is only
shown, and a commit tagged after it was built keeps its number until it is built again, so the
commit beside it is what counts), and `doctor` reports `build` when live hosts disagree, or agree on a
commit that binary-affecting `origin/main` commits have been ahead of for 15 min.

A host starts no update, neither its timer's nor a person's, while a `merge.requested` for it is
unanswered and at most 75 min old, or a merge of this host's runs on it (#1285): the request
waits for the next tick. A gate of another process (a batch or a merge run in a pane) holds no
start and no download (#2374): the host's exit ends no process of that one, and its reads of the
hub wait while the hub restarts. Only a build waits for it, where it would take its seat, for at
most 3 h; past that nothing was built, which is no failed try. The restart after a build waits for
it too.

A due update goes before the next merge gate (#1468), decided on the host, since several leads
send merges to it. One value in the host's run state says who goes first: `open`, `update next`
(since) or `gave up` (since). It becomes `update next` when the timer finds the host behind
with a merge under way, and when an update is requested of the host, held or started. In
`update next` the host holds `agent-fleet-merge-update.lock` in the git dir of each connected
checkout. A gate that has just got the gate lock and finds that one held gives the gate lock
back and waits, whether the host or `agent-fleet merge` in a process of its own runs it; then
its merge starts over. Running gates are not cut, and a merge with no gate does not wait. A
`merge.requested` not yet at its gate no longer holds the update; only a running merge or gate
does (a gate of another process only a build, above), and the timer asks as soon as it ends. The restart lets the lock go, as does the host's
death. An update that ends with no restart (`current`, `skipped`, `failed`), a host no longer
behind, or one not asking because of its load, makes it `open`. One that has not got through
30 min after it went first is `gave up`: gates start again, the host logs it, and it can go
first again 30 min later.
`agent-fleet self-update` skips such a host and says why; `--host` asks one.

`agent-fleet self-update` writes `update.requested`. Each host that sees it within 15 min and
has not answered it yet — or however old, when its `target` is the commit the binary already
runs — in the clone its binary was built from: refuses a clone not on `main`
or with uncommitted changes to tracked files, fetches `origin/main` and merges it with
`git merge --ff-only`. A macOS host moves no further than a **published** commit (#1751): when
the commits after its own change what the binary is built from, it merges and builds the newest
first-parent commit of `origin/main` that has a `build-<commit>` tag on the remote, the tag of the
release CI publishes once every check is green, the macOS one too. With no such commit after its
own it answers `failed` and says so.

**Other hosts take only what CI proved** (#2696). A Linux host following `main` takes the newest
commit ahead of its own that has the tag `linux-<commit>`, which CI sets only once every Linux
check is green; a red, unfinished or replaced run leaves none, and the host never goes back. With
none ahead it stays: a request is answered `failed` with "held: no commit after ...", which is no
failed try, and `doctor` says so after an hour. To build all the same, a person copies the running
program aside (this way keeps no `.prev`), runs `cargo install --locked --path .` in the clone and
restarts the service: no request does it, since `agent-fleet self-update` is written as a host's.
An `origin` with no such tag at all (a fork, a mirror) is taken at its head, and `doctor` says so.

**The clone** (#2374). A host updates from the clone its program was built in. A file
`agent-fleet.clone` beside the program may name another by an absolute path; it is believed only
when that path's `origin` is the repository the program names, else the built-in path counts.
With no clone at the path, the host takes nothing: where a record names one, it says why, as below
for a wrong `[update]`; with no record (a program built elsewhere, as the desktop app installs),
it asks and tells nothing, and answers a request `failed` with the reason.
The host writes it before a downloaded program takes its place.

**A downloaded program** (#2374). From a clone of the repository that publishes, two kinds of host
take a program made on GitHub instead of building, and need no seat in the heavy queue for it:

| Host | File | Attested by `gh attestation verify` as signed by |
|---|---|---|
| Linux x86_64 following `main` | on `linux-<commit>`, the newest among the last 5 commits that have one | `rust.yml` on `refs/heads/main` |
| Linux x86_64 or Apple Silicon Mac following releases | the newest release's own | `release-build.yml` on `refs/heads/release-candidate/<version>` |

Both name the commit as signer and source and refuse a self-hosted runner, and the program's
`--version` must name the commit, and its guard is asked as below. A release is taken only when its commit is on `main`, checked
before anything is fetched: the release's ref is a branch, so this is what makes its workflow
`main`'s. A Mac following `main` builds.

With no file the host builds. With no `gh` that can check (none, or one too old), it builds, and `doctor` says
so. When the check cannot be made (GitHub or its trust root does not answer, `gh` cannot write its
copy), nothing is installed or built, the next look tries again, and after an hour `doctor` says so
in `gh`'s words. **A refusal by `gh`** (the signature, or what the certificate claims) removes the
file, answers `failed` with "the downloaded program failed its check" and tells the root
coordinator. The commit is listed in `agent-fleet.refused` beside the program: its file is not
fetched again and it is not built; `agent-fleet self-update` builds it all the same. A download
waits for the load limit as a build does.
`[update] download = false` makes
the host build; write it only once every host runs a release that knows the key.

**Releases** (#2003). With `[update] follow = "releases"` in the machine's own fleet.toml (read
again each few seconds; `main`, the default, is what the paragraph above says), a host takes the
release with the highest version whose commit is on `origin/main` and comes after the one it runs,
and never an older one; `origin/main` moving alone changes nothing, `behind_since` is measured
against that release, and with none after its commit an update answers `current`. A release is a
tag of the remote named by a version, `0.1.2` or `v0.1.2`. A macOS host takes only a release that
also has its `build-<commit>` tag: a tag pushed by hand exists before CI has tested the commit.
Only the `[update]` table is read, so a mistake in another does not stop updates. With a wrong
one, or a file that is no TOML, the host takes nothing: once per reason it writes an
`update.requested` for itself and answers it, as every request, `failed` with the reason, which
`doctor` shows as `update` from any machine; `agent-fleet self-update` after the fix clears it.
Until a release workflow tags only what passed (#2003), a Linux host on releases takes a tag pushed
by hand before CI has finished, also one whose release then fails. An older binary
refuses a fleet.toml with `[update]`, so take the table out before rolling a machine back past
this.

The running commit decides, not the clone's (#1993). A clone on `main`, clean, already pulled
along `origin/main` past the published commit or release a host is to take stays where it is: the host clones it
(`git clone --shared`, so its branch, files and worktrees are untouched) into the update's
`.agent-fleet-update-<pid>` directory beside the binary, checks that commit out there and builds it
with its own `--target-dir` in the same directory, a cold build. The directory goes after the
build; one a killed update left goes once it is 45 min old. The build is told the clone in
`AGENT_FLEET_CLONE`, so the new binary keeps updating from it; a commit that does not read that
variable is not built this way. A clone that is dirty, off `main` or holds commits `origin/main`
does not have refuses as above: a person may be holding the host back. When the pulled head is the commit it already runs — or the request's
`target` is — it answers `current` with that commit and does nothing else. Otherwise it compares the
commit its binary reports with that head. What the binary is built from is `src/`, a root
`Cargo.*` file, `rust-toolchain.toml`, `build.rs`, and what is compiled in from elsewhere:
`agents/coordinator.md`, `docs/brief.example.md`, `docs/fleet.example.toml`, `docs/shipped/` and
`programs/`. When no changed path is one of those, the update ends there: the clone has fast-forwarded, but the
host does not build, replace its binary or restart, and its `skipped` answer names the commit it still
runs and the `target` it pulled. Anything not proved to be outside those paths rebuilds. The comparison starts at the
binary's own commit, not merely at the clone's `HEAD`, because a failed or skipped update can
already have moved `HEAD`; a source change pulled once is never forgotten. Otherwise it runs
`cargo install --locked --path <clone> --root <tmp>` (the `cargo` beside its own binary, else the
one on `PATH`) with `<tmp>` in its binary's directory, runs the build's `--version` and refuses
one that does not name the pulled head (the old binary stays, the answer is not ok), asks its
`hook bash` about a harmless `ls` and refuses a build that does not pass it in 10 seconds, in an
empty home and with no word of hub, token or pane, and renames
the build over its binary — never overwriting it in place, which kills a running binary on
macOS. Otherwise the host answers
`update.result` (`replaced` with the commit it will run, or `failed` with the commit it still
runs and the error). When it replaced its binary it then exits with status 75 so its supervisor (systemd
`Restart=on-failure` or launchd
`KeepAlive`) starts the new binary. A host still waiting out a merge or its gate counts as not there. The CLI waits (20 min) until each host that sent
`host.health` in the last 3 min has refused, or reports in `host.health` the commit it named,
and prints each one's commit. Then it walks its own `PATH` (as the shell that ran it sees it)
for every `agent-fleet` file: when the first one is not the build this host now runs but a later
one is, it prints a WARNING naming both paths and what each one's `--version` says, since every
call through `PATH` runs the earlier copy (#332). `agent-fleet doctor` reports the same as a `path`
finding. Neither ever moves or deletes a file. With no file on `PATH` that is the host's build
(the host has not restarted onto it yet), nothing is claimed. A shadow too old to read the
hub's state cannot report itself: run `doctor` by the installed binary's full path then. Its writers list names `host` only, and
the CLI writes it as `host:<this machine>`, but that is a schema rule, **not access control**:
the hub has one shared token and an actor names itself, so anyone holding the token can still
write it, as any other event. Treat the token as the right to restart the fleet.

### Scratch hosts

A **scratch host** is an `agent-fleet host` whose data dir is disposable (#1559): canonical,
it lies inside `/tmp`, `/var/tmp`, `/var/folders` or the fleet's per-agent scratch base (of the
process's `HOME` or of the user's own). `$TMPDIR` is not read, and a path that does not resolve
is not disposable. No flag declares it. A data dir inside a worktree is not detected. This is
not the rule `kill` uses for a test daemon, which asks whose a process is (#1589): there a
bare temp root does not count and a worktree does.

It says so in one line at start, and then:

- **Multiplexer.** It does not start on one it was not given: herdr only with `--herdr-socket`
  (not `HERDR_SOCKET_PATH`), tmux only with a `TMUX_TMPDIR` that is a disposable directory of
  its own and short enough for the socket
  `<TMUX_TMPDIR>/tmux-<uid>/agent-fleet-<instance>` (107 bytes on Linux, 103 on a Mac, the path
  resolved). The refusal advises `$(mktemp -d "${TMPDIR:-/tmp}/af.XXXXXX")`, or, where that
  would not fit, `$(mktemp -d /tmp/af.XXXXXX)`; that one is outside an agent's scratch, so only
  its maker ends its server, in one line that names the folder written out, not as a variable
  (`TMUX_TMPDIR=<that folder> tmux -L agent-fleet-<instance> kill-server`), and removes it.
  T3Code only with a disposable config dir, Orca never.
- **Repositories.** It connects only checkouts that are disposable too, so spawn, retire,
  merge, review, chores and tree locks reach no other.
- **Does not run:** the disk sweep (timed, on low disk, or asked: `sweep` is answered
  `scratch host: nothing swept`), with its low-disk pass, `[sweep] clean` and stopping of
  leaked processes; self-update (`update` is answered as failed); the stopping of orphans and
  of what a retired agent left; the release of a dead `[[locks]]` holder; quota probes;
  coordinator rotation; the close of orphan PRs.
- **Agents' scratch folders** are inside its data dir, so a spawn or retire reaches no live
  agent's folder.

Its other loops write to its own hub and data dir or act on its own panes. A spawn in one of
its repositories also writes what the agent program keeps in `HOME` (folder trust).

**Automatic trigger.** Every 5 minutes a host fetches `origin/main` of its clone. When the commit
its binary was built from is an ancestor of `origin/main`, not equal to it, and the difference
touches what the binary is built from (above), it writes `update.requested` with `host`
set to itself and `target` to that `origin/main` head, so no other host runs it; it runs like
any other request. A target without such a
change is not behind and does not start `behind_since`. It asks once per `origin/main` commit,
except that a failed update is asked again at the next check, until that commit has 3 failed
requests in the fold (each may be a whole build); then it waits until `origin/main` moves. A
request for that `target` that stays unanswered past 15 min is asked again too (the answer may
have been lost to a restart). A fetch of the update or of the merge path that fails only because
another fetch moved or locked the ref first (`cannot lock ref`,
`incorrect old value provided`, `reference already exists`)
is run up to 4 times with a short pause. It asks nothing while a
request for this host waits, while an update holds
the clone's lock, or when its commit is not an ancestor of `origin/main` (a build from
elsewhere) or unknown. From the first fetch that finds it behind until one finds it is not, its
`host.health` carries `behind_since`; a failed fetch or a held lock leaves it as it was. On a host
that follows `main` it starts later while one of the holds below applies.

**A host that follows `main` bundles its updates** (#3019), since each one restarts it and it is
silent until it has read its log. This is about the updates it asks itself for;
`agent-fleet self-update`, a host that follows releases and a held release go at once.

| Holds it | For how long | What says so |
|---|---|---|
| its last update, however that was asked | 5 min from that restart where the running process's own start was silent for under 5 s, else 1 hour; then the newest commit it may take | the host's log, which says which; it is not behind meanwhile |
| a merge asked of it and unanswered, a merge or gate it runs (a detached one too), a gate or batch of another process in its checkouts | until none is left, at most 3 hours | `doctor`, after 10 min: `update waits for a merge since ..` |
| tells due to ring and not rung yet, to its agents. One that rests holds nothing: a status line, an expired one, one to an agent stopped on its account, a [quiet one](#quiet-tells-to-a-lead) that waits for others, one that waits for the coordinator's next digest | until they are rung, at most 3 min: an idle agent in reach is rung within seconds | the host's log; `behind_since` starts after them |

Both limits count from the end of that time, so together they are never more than 3 hours. A held
update takes no lock, so no merge waits for it. Once it is asked for, new gates wait for it as
above, and it waits for a running gate, a detached one too, before the restart. After the 3 hours
the order of the paragraph on [work in flight](#self-update) applies: no new gate starts, for at
most 30 min, and the update goes when the running one ends. The 30 min a due update waits for the
load to fall count from the end of that time too.

How long a start was silent is what the running process measured itself: from the process start
until it had folded the log, so opening the log is in it (#3081). It asks its own memory, not
`start-last.json`, and a fold not reached gives the hour. The last start does not promise the next:
where a new build cannot use the saved state, that one restart is long, and the hour applies after
it. The 5 min are a floor: the host looks every 5 minutes.

The host writes the time to `self-update-last.json` in its data dir just before the restart, beside
it and renamed. No file, one that cannot be read, or a time more than 5 min ahead of the clock
holds nothing, so it can never keep a host from updating; a write that fails stops no restart. An
update that failed or changed nothing writes none. An older program does not read the file.

The update is hardened:

- **Detached gates (#1412).** A host runs a merge's gate as a process of its own, `agent-fleet job-run`, in its own process group and, on
  Linux, its own `systemd-run --user --scope`; checks and the merge stay in the host. The job takes the gate lock and writes its result under
  `<data dir>/jobs/`. A restarted host that takes the request up again follows the job, however old the request is by then; a job whose process
  is gone without a result is answered as lost and not run again for that request. Whoever looks at a job's directory to start, join or remove it holds `<data dir>/jobs.lock` over that look and what it then does, so two callers, also of two processes, start one gate; a lock that is not free after 10 s refuses the merge by its name. A result is read with its `spec.json` under that lock too, and there a lock that is not free is asked for again, as the gate has ended. A job that was started and has not said which process it is (`owner.json`) is waited for, 30 s after `begun` in its `spec.json` at most, and then started anew; its process signs on under the same lock, so one that comes up late runs no gate where another has. A host of an older program does not know the lock. A request for the same gate that comes while it runs joins the job (`joined` in its `spec.json`), and the result answers each of them, also after a restart (#3019); one that comes after its end starts a new gate, which after a green one also answers the requests of that one, as some may not have looked yet, and one with another gate or another `--allow-pin-rewind` is refused while it runs. A green result names the base commit it ran against (#2852); one the host finds already there (it stopped before the merge) counts only once the base and the head are fetched, and where the base is still that commit or its tree is still the one the gate ran on, by the question a batch asks; else, or where it names no base or another gate ran, the gate runs again. Why such a result does not count is in the host's log, in words and short shas, and with git's own words in `merge.result`. A red one stays the answer. Such a gate holds no update and no restart back. A due update still goes before the next gate: no job is started while the update lock is held, and a job that finds it held after waiting for the gate lock says so in its result, which is no answer: the host drops that job and asks again once the lock is free. Where no
  user scope can be started (no user bus), the gate stops with the host, and the waits below apply.
- **Work in flight.** A spawn execution or handoff running when the build finishes would be cut
  off by the exit, not run again: a spawn is answered `host restarted`; a re-request starts fresh. The host answers `update.result`. While a
  merge of its own runs, or after a build a merge gate of another process (#1285), it then stays `serving`, taking spawns, merges and doorbells, and logs that the restart waits; after
  3 h it tells the root coordinator and goes on. Then it moves
  its run mode from `serving` to `draining` — one explicit state behind the one lock the work
  list lives in, so a guard's registration and the mode change cannot slip apart. No new guard
  is handed out: not to a spawn or handoff, not to a removal task (a worktree retire, the disk
  sweep, the repos' cleans). A doorbell is still typed while the drain waits for other work and
  more than a minute of it is left, and the drain then waits for that ring too (#1930); after that,
  none is. The restarted process's sweep and delivery loop take these up again; a retire refused here waits for its dead-tree sweep. The host waits until the running ones end, then moves to
  `exiting` and exits. It waits at most 10 minutes (under the
  15 at which a spawn request is answered `expired`, so one that arrived as the drain began is
  still fresh for the new process), then tells the root coordinator what was cut off and exits
  anyway, so a hung one cannot keep the old binary running. If the answer could not be
  written, the host still restarts: the new process finds the request unanswered and answers it.
- **Time limits.** `git fetch` 2 min, other git 1 min, `cargo install` 30 min; the process group
  is killed on a timeout and the update answers with the error. No command reads stdin, and git
  never prompts (`GIT_TERMINAL_PROMPT=0` for every command it runs; ssh `BatchMode` for git, unless
  `GIT_SSH_COMMAND`, `GIT_SSH` or the clone's `core.sshCommand` is set).
- **One at a time.** An `flock` in the clone's git dir, taken before the checks and held through
  the pull and build: a second update in the same clone (two hosts on one machine) waits for the
  first (up to 35 minutes), then runs; it is never raced, and a wait that times out answers with
  an error. The timer's fetch does not wait: it skips its turn.
- **Rollback.** The previous binary is kept as `<binary>.prev` (a hard link, else a copy, made
  under a temporary name and renamed into place, so a failed copy leaves the previous rollback
  copy whole); one generation, replaced by each update. If it cannot be kept the update fails
  before the rename.
  To roll back, rename it over the binary and restart the host. The hub on that machine does
  not follow a rollback to an older commit (an old binary refuses a log that holds event types it
  does not know): it keeps running the newer code; restart it by hand to roll it back too, only
  while the log holds no newer event types.
- **Leftovers.** At start a host removes `.agent-fleet-update-<pid>` directories from its
  binary's directory that are older than 45 minutes and whose process is gone (a killed update
  leaves one; a live pid is another host's build in progress).

**A held release** (#2003). `[update] hold = { release = "0.1.5", commit = "<40 hex>", since =
"<RFC 3339>" }` in the machine's own fleet.toml, written by hand until a command writes it. The
host takes that release of that commit and nothing else, whatever `follow` says, an older one too,
from its own 5-minute check, with no request through the hub. It takes it only while the remote
still has a tag of that version on that commit and the commit is on `origin/main` (a macOS host:
with its `build-<commit>` tag too); else it takes nothing and says why. A release whose commit
holds `98f21e70` (#2625, the program that reads `agent-fleet.clone`: 0.1.6 and later) comes as its
ready program, checked as any download, unless `download = false`; with no program there, or no
answer about it, the host builds it, as it does an older release, whose downloaded program would
find no clone and never update again. A release whose program `gh` refuses, now or before, is not
built either: the host stays on what it runs and says so. A build is like any
update's, in a tree of the update's own where the clone's head is another commit, so the clone is
not moved back, and keeps `<exe>.prev`. It compares commits, never version numbers: a build of
`main` that says `0.1.5+main` is not release 0.1.5. A request that names another commit while the
host runs the held one is answered `failed`, `this machine holds release ..`, which is not a
failed try. A target answered before the hold is asked again once the hold is gone. A table whose
`hold` is not those three fields is a wrong `[update]`: nothing is taken. A release from before
this key refuses the table, so a host gone back to it takes nothing either, until the key is taken
out of the file. A Homebrew install and a scratch host take no notice of it. `doctor` on the
machine names a hold and its age (`update`).

**The hub follows the binary.** Every 5 seconds the hub looks whether the file it runs from was
replaced (a new device or inode at its path). The same new file must be seen on two polls in a row
(a copy still being written changes it more than once). Then three checks, all of which must pass:

- `<binary> --version` exits 0 and prints `agent-fleet <version> <commit>` (the commit it was
  built from; outside a git checkout it prints no commit, and so cannot be followed);
- the commit is the hub's own or one built on it (`git merge-base --is-ancestor` in the clone the
  hub was built from). An older or unrelated build (a rollback), a commit git does not know, no
  clone to ask, or a hub that does not know its own commit: **not followed**, unknown means no.
  The one exception is the very commit, all 40 characters, that the machine's `[update] hold`
  pins: that older build is followed;
- `<binary> hub --check` (the hub's own arguments, plus `--check`) exits 0: it opens the log
  read-only and folds it, and parses the token table, the two things a new hub does before it
  listens that can stop it from starting and leave none (an event this binary cannot read, a
  table line it rejects). Neither is written, and a missing log is not created. The folded state
  is saved beside the log (`hub.state.json`), so the start that follows folds only newer events.
  A long fold is also saved on the way, so a check stopped by its time limit leaves its work to
  the next one.

A hub start uses the saved state only when the same binary wrote it (its content and commit) and
its last event stands in this log at the same place under the same id; otherwise, or when the file
cannot be read, it folds the whole log. It logs which, and why. Deleting the file is always safe.

A host does the same with its replica (`replica.state.json`, 0600: it holds texts of tells). Once an
update put the new program in place, and before the old host stops, the old host runs
`<binary> host --check` with its own arguments, in its low priority class and for at most 15
minutes. That only reads the replica and the recorded refusals, asks the hub nothing, takes no
lock of the host and saves the state. New merge gates may start meanwhile; after it they are held
until the restart, and one that runs is waited for, as before. It is left out while memory or the
disk is under the fleet's floor. When it is left out, fails or is ended, the host's log says so and
the update goes on; the next start then folds what is missing. The saved state also names the
refusals it was folded with: one recorded since is taken out as in a running host. A start that
folded 10,000 events or more saves its state itself. An older program ignores the file.

A replacement that fails any of them is not followed: the hub keeps running and logs why. When
the failure is definite (an older or unrelated build, a log or table the binary cannot read, a
line with no commit) it looks again only when the file is replaced again (restart the hub by
hand to run it anyway). When nothing was proved (the binary or git did not answer in time, git is
missing, a commit it has not fetched) it asks again every minute and logs when the reason
changes. The file is looked at once more after the checks, and if it was replaced meanwhile the
new one is checked instead.
Otherwise it waits for the request it is serving to finish and replaces its process with the new
binary, with the same arguments and environment (`exec`: the same pid, so a supervisor sees no
exit, and a hub started by hand needs none). If the exec fails it exits with status 75, for a
supervisor to start. So a host's self-update brings the hub on the same machine along (the host
replaces the binary and exits; the hub notices within seconds), and so does any other
replacement of the binary, `cargo install` or `cargo build` included. A change to the protocol
that adds a field still needs the hub on the new binary before the hosts that write it: until it
is, it refuses what they write.

**Logs.** The host logs one line when its timer asks itself to update (both commits), and one
when an update ends: built and installed (the new and old commit), already current, skipped
because the pulled commits do not change the binary, or failed with the cause.

**Tools.** The watch tick finds `lsof` at `/usr/sbin/lsof` (where macOS keeps it) or
`/usr/bin/lsof` before falling back to `PATH`: a supervisor's `PATH` (launchd's default) lacks
`/usr/sbin`. At start the host appends each of `/usr/local/bin`, `/usr/bin`, `/bin`, `/usr/sbin`,
`/sbin` that its `PATH` lacks, so every hook it spawns (`ready`, `retire`, the merge gate) finds
`lsof` (#353). Existing entries keep their order.

## Reading a screen

`agent-fleet peek <agent>` prints the visible screen of an agent of the machine it runs on (#1884).
It asks the hub (or, unreachable, the replica) for the agent's host and pane, then the machine's
multiplexer for `agent.read`: under herdr, the socket of the agent's session, so it works from
another session and from no pane at all. Escape sequences and every control character but the line
break and the tab are removed before printing. It types, focuses and resizes nothing. The screen
goes to the caller's standard output only: no event, hub database or log gets it, because a screen
can hold secrets. An agent of another machine is refused, naming that machine, and so is a pane
that is gone. Under T3 Code a pane is a thread, and `peek` prints its transcript.

## The operator's screen

`agent-fleet tui` shows the state live (every 2 s): agents with their CPU, memory, task and branch;
worktrees with unpushed and dirty work and what they run; tasks; findings, with what `proc` says
of each pid a finding names; resources with their holder, queue and rules; and the board's Inbox.
Every action asks first and shows its outcome line.

**Rules** (`src/tui/rules.rs`, #2823) shows `GET /board/goals/rules?project=` and writes nothing. It
asks for each project the board lists (`State::projects_shown`), each by itself, only while the tab
is open, every 10 s. A project the hub refuses says why in the hub's words. The last answer stays
while the hub is away. A merge mode this build does not know stands as the hub wrote it.

**Everything the CLI does.** `:` opens a command line that runs the CLI itself: this binary, with
the screen's `--instance`, `--hub`, `--token-file`, `--as`, `--project` and `--host-name`, in the
background. So each action writes the same events, with the same checks and refusals, as the
command typed in a shell. Tab completes commands, agents, tasks, blockers, levels and the
profiles of fleet.toml. A command that only reads (`stats`, `doctor`, `proc`, `ps`, `ui`, `task
ls|show`, `role <agent>`, `api schema`, `help`, `dev ls`
and any `--help`) runs at once; any other asks first. `spawn` runs its `--dry-run` first
and spawns on `y`, following until `spawn.result` as the CLI does. A failure, or an output longer
than one line, opens over the screen; `O` opens the last one again. The services (`hub`, `host`)
and the hooks are refused there. Keys fill the command line from the selected row: role and
handoff for an agent; task add, assign, block, unblock, dep add and rm for a task; kill for a hung
or orphaned process finding (on this host); a capacity rule; spawn; a tell to the coordinator.

**Every instance.** `tui --all` shows every instance `agent-fleet instances` lists on one screen,
each through a context with that instance's data dir, so its own hub URL, token and replica, and
the other flags of the command line. It refuses `--hub`, `--token-file`, `AGENT_FLEET_HOME` and
`AGENT_FLEET_CONFIG_DIR`, which would pin every instance to one hub, data or config dir. Every 2 s
it reads each instance, from its hub or else its replica, as the single screen does. The reads
run side by side and the screen takes each one as it ends, so a hub that is slow or down holds up
neither the keys nor the other instances. Lines under the title name each instance with its
agents, working agents and findings, `replica: …` when it is read off its replica, or `no state`
when it has neither; they wrap so that none is cut off. It starts on the `--instance` it runs
under when that one is listed; `[` and `]` switch, and the tabs then show only that instance,
empty until its own state is read. Every action, answer and `:` command goes to the instance on
screen (its `--instance`); its prompt and outcome start with the instance's name, its output
title names it, and the footer lists `[ ] instance`. A spawn's dry run keeps its spawn behind `y`
only while its instance is on screen. A worktree is not removed while an agent of any instance
works in it. With one instance listed, `--all` is the single screen. Without `--all`, the screen
is the single instance's, as above.

`p` focuses an agent's pane only from inside its herdr session: a pane id names a pane of one
session.

**Goals.** Numbers, marks and order are those of `state::goals::marks`, the board's too; the number
of the Inbox is `State::waits_for_operator` less the questions whose pressed answer still has its
Undo. What a goal itself asks is read here and answered on the board. `o` hands a browser the plain
address of the row (`#inbox/<ask>`, `#goals/<goal>`, `#panes/<agent>`, `#tasks/q=<task>`, else its
tab), never a token or a sign-in code.

**Inbox.** The first tab is the board's Inbox. An open question is answered through
`POST /board/answer`, so it needs the shared token, as the board does, and with `hold` and a
`press`: the hub sends it after its Undo time, `u` takes it back with `POST /board/undo`, and a
hub that holds none answers without `held`, so no `u` is offered. The answer is a step at a time
(`tui::question::Step`): read, written, asked back, sent on `y`, and only the hub's word ends it.
While a write is on its way no key does anything, and a question answered or withdrawn meanwhile is
not answered again. A reply that never came reads "Not confirmed as sent", and the same answer sent
again is the same `press`, so it counts once. `b`, "Send it back", is there only where the
`send_back` of the item on `GET /board` names somebody, so not behind a hub older than the button.
`A` is there only on a merge card to the person with no `merge_yes`, which nothing else approves:
it opens a field and sends what is typed there with `approve: true`; no option and no other words
do. It goes once `ask` refuses such a card. On a card with `merge_yes` (#2898) the marked option is
the approval, as the hub has it: its number asks back which merges it approves, each at its head,
and words typed there are said to approve no merge. Words not sent are kept with the question and
with what they were typed for (`For`), so no field opens with those of another. `y` sends only
while all that is asked back is on the screen. The last group, "Proposed by agents", is the board
Inbox's: the newest three `made` proposals, not counted, for reading.

Two actions are local to the machine: removing a worktree no agent works in, and killing the
processes left in one (only those still running there, so a reused pid is never hit).

**Repository hook.** A repository knows what fleet cannot: which database, caches and simulators a
worktree holds, and how its stack stops. The TUI's `x`, `dev clean` and the idle sweep remove a
worktree by the script `agent-fleet retire` would run (the `retire` key, else
`.agent-fleet/retire.sh`); with neither, by an executable `.agent-fleet/hook` of the main checkout,
as `hook retire <path>`; with none, by `git worktree remove` (#2034). A script runs as in a retire:
from the checkout, in the caller's process group (it holds the lock's file descriptor), for at most
5 minutes; a time-out ends the script and what it started, found by the process tree (#2433). Only
the script removes the tree. One that exits non-zero, runs too long, may not run or leaves the tree
keeps it and its branch; after one that ran too long the repository's other trees wait for the next
pass. No `--decide` is ever passed. Before any of them the removal takes the retire locks and
refuses a tree with real uncommitted changes; the pre-spawn stale
sweep does the same and runs no script.

**Cleaning worktrees.** `agent-fleet dev ls|clean [--repo owner/repo]` reads the
worktrees and local branches of the machine's `[repos]`, of the main checkouts the host reports
in `worktree.state`, and of the checkout it runs in. A branch is finished when its tip is the head
of one of your merged or closed PRs, or is on no remote and behind the head of a merged one of
that branch (`pr`; #1896), is in the default branch (`in main`), or is in
`origin/<branch>` (`pushed`); an open PR keeps it. Only `pr` retires a worktree, through the
repository hook as above, and the outcome line reports an open PR on its branch as `x` does. A
worktree is kept when it is the main checkout, is locked (the reason first), is the caller's,
holds uncommitted files, or a live agent works in it: its cwd (`agent.usage`) is in it, it was
spawned into it (`spawn.request` or `spawn.result`), or a `retire` names it. `doctor` uses the same agents for `forgotten`. A lock whose
reason names a pid that is gone (Claude Code's `claude agent <id> (pid N start S)`) is called
stale, with its `git worktree unlock` command; clean never unlocks or forces. Processes whose cwd
is in a worktree clean retires, read live (cwds from `/proc` on Linux, from one `lsof -a -d cwd
-Fpn` elsewhere; when neither answers, every worktree is kept as "processes unknown"), are stopped before it goes: TERM, then KILL after 5 s, each re-read just before its signal so a
pid reused by another process (another start time or cwd) is never hit. `ls` lists
them, pid and command. A herdr pane, anything under an agent program (`claude`, `codex`, `devin`, `agy`, `omp`, `cursor-agent`)
and the caller and its ancestors are never stopped; one of them in the worktree keeps it. When the
fleet state cannot be read (no hub and no replica, or a hub that answers an error), `clean` refuses
and `ls` says that agents are unknown. It reads as "no agents" only on a machine that never had a
fleet: no `--hub`, `--token-file` or `--as` (or their variables), and no token, hub file, hub
database, replica or spool in any instance's data dir. A worktree whose spawn marker names an agent
the state does not know is kept until that agent is proven gone, since the state forgets a gone
agent and its spawn after about a day: the marker is over 25 h old, and no instance on this machine
knows the agent, up, down, spawned or renamed (each read as `snapshot` reads it, from its replica
when its hub is unreachable). An instance that cannot be read keeps the tree, and is named.
Ownership, processes and the branch tip are read again right before each removal, and a branch is
deleted only at the tip that was checked (`git update-ref -d`), never while a worktree has it out. `ls` shows each worktree's `dev` slot (`docs/DEV.md`), its
ports and running services; `clean` runs a worktree's `dev down --release` (its
services' process groups stopped, its state and slot freed) before the leftover processes are
stopped and it is retired. `:dev ls` runs at once from the screen; `:dev clean` asks first.

## The board

`agent-fleet ui` opens the hub's page in the default browser, already signed in. It asks the hub
for a one-time code (`POST /ui/code`) and opens `<hub>/#code=<code>`: the part after `#` is never
sent to a server, and the opener's arguments, which every local user can read, hold no token. The
page drops the code from the address bar before anything else, swaps it for the token
(`POST /ui/sign-in`) and keeps the token in local storage. A code is 128 random bits, made,
hashed and compared as a phone's pairing code; the hub holds only its hash, in memory, so a
restart drops it, and it is in no event, log or file. It works once, within 10 minutes, and is
gone at its first use, also when the answer never arrives. At most 3 are open; a fourth ends the
oldest. Wrong codes are not limited: they cannot be guessed, and a limit would shut out a good
link. A code wins over an earlier sign-in of that browser; when it fails, that sign-in stays.
Whoever opens the address first, and reaches the hub, is signed in as the operator. That holds
also for `ui` at the machine's own screen: another user of the same computer (not people on the
network) can read the code in the opener's arguments and use it before the browser does. They are then signed in for good, and
you are not. So `ui` and `setup` ask for a code for this computer (`{here: true}`; `ui --link`
does not): the hub takes it only from a connection of the same user as the one that asked, and a
refused try does not use it up (#2209). It binds one only when the request comes straight over
loopback (no `Forwarded` / `X-Forwarded-For`) and the system names the connection's user: on
Linux, from `/proc/net/tcp`. A bound code is refused to a connection whose user cannot be read,
whatever its headers say. A Mac names none, so there, as with a hub on another computer, the race
is not closed. Under WSL `ui` asks for no bound code.

`ui --link` prints such an address, for a chat. It refuses a fleet agent other than a root
coordinator, known by the identity in its environment (a role or a spawn record) or, in T3 Code,
by its thread in the fleet's `t3code-ledger.json`: a guard against accidents, not a boundary, since
whoever holds the shared token can ask the hub itself. The phones' port has neither address. A
hub older than the codes answers `404`: `ui` then opens `#token=<token>` as before, and `--link`
says to update the hub. Only a `404` does that. Any other failure to get a code ends the command
with a nonzero exit, opens no browser and prints no token: a hub that does not answer (run
`agent-fleet setup`, with `--instance` for a named fleet), a refused token (the token file is not
this hub's) and a scoped one (only the operator's token opens the board signed in). `--url` prints the address without the token; anyone else opening it
pastes the token once.

Without a sign-in the page shows the command to run on the fleet's computer (`agent-fleet ui`, or
asking an agent for the board), with the token field below it. The command names the fleet
(`--instance`) only when the browser's address is loopback and `GET /ui/fleet` answers, which
needs a loopback connection too: a proxy on the hub's machine connects from loopback, and there
the page is open to others. A proxy that rewrites `Host` to loopback and adds no forwarding header
passes the hub's check; the page's own check of its address still keeps the name off the screen,
but not from a request made by hand. While a code is swapped the page says `Connecting…`. A code
that did not sign in is named on that page: a `410` as used or too old (with a link to the way to
a new token), a `403` as a proxy that changes the address, and anything else, no answer within 30 s
included, as a hub that did not answer. The page refreshes every 3 s with a conditional
request: the hub answers `304` without rebuilding the JSON when neither the log nor an open
ask's picture listing changed, and compresses a changed answer for a client that accepts gzip.
`/board` is a projection for the page, not another `/state`: it carries the views' current
agents, worktrees, resources, open doorbells and asks, open plus recently ended tasks, and the
other fields the page renders, while proof and lifecycle history stays in `/state`. What no page
reads is left out of it (#2405): `web/test/boardFields.txt` lists the keys that go out of the state,
a task and its phase, an agent, a host, a blocker and a question, and a new key of these goes there
with its reader, or is left out in `src/hub/board_fields.rs`. `/state` keeps them all. Its default
task window is open tasks plus tasks ended in the last 7 days; `task_window` counts the window
and the full set, and the Tasks view's Show-all button reads `/board?all=1` for the full list.
Its first tab is a
tree: each repository, its worktrees with unpushed and dirty work, what they run and their
findings, the agents in them with state, CPU and memory, and the tasks those agents hold with
their blockers; then agents outside a known worktree, and open tasks with no agent up, by project.

**Whom a task waits for** (#3241). `/board` carries `waits`: per open task that waits, `{kind,
who?, what, since?, timed, again?, idle, holds}`. Nothing stores it: the hub works it out from the open
asks on the task, its holding blockers and its unfinished `task.dep`s. `kind` is `operator` (a
question to the operator, or a blocker `owner` of `human:…` or `operator`), `outside` (an `owner`
in free text that is none of the fleet's), `not-said` (a blocker with no owner) or `inside` (an
agent, by id or short name, a task, a `pid`, a question to an agent, a task before it); of several,
the first in that order, then the oldest. `timed`: a blocker holds it, which a time can end
(`again`: its `wake_at`). `idle`: its owner agent does not work, or it has none. A page of an older
hub finds no `waits` and shows the stored state; an older page ignores it. `holds`: a task in work
reads `waits` in place of `working`, because a blocker or a task before it holds it or its owner
does not work. With an open question alone and its owner at work it stays `working`, with the line
under it.

**Only what changed** (#3117). `GET /board?since=<ETag>` names the board the asker holds and is
answered, where the hub can tell and it is at most half as large, with a delta instead of the board:

```json
{"now": "…", "since": "W/\"…\"", "delta": [
  {"at": [], "set": {"findings": []}},
  {"at": ["state", "tasks"], "set": {"task:p/1": {}}, "gone": ["task:p/2"]}
]}
```

- The answer's `ETag` is the new board's, `since` the held one's. An answer without `delta` is the
  whole board, as without `since`; a hub from before this answers so always.
- `now` is this answer's own and no part of the board here: `delta`, `whole` and the `order` of
  `at: []` leave it out. An asker takes it from the answer and leaves it out when it compares its
  board with `whole`.
- Each change is of the one object that the keys of `at` lead to (`[]`: the board itself); an outer
  object comes before those in it. `set` has new values, whole, `gone` the keys to remove. A `null` in
  `set` is a value, never a removal. Entries are told apart down to three keys (`state`, `tasks`,
  `task:p/1`); a list is one value.
- `order`, when there, is all keys of the object in the board's order. Without it a key that is new
  goes to its place by ascending keys, and the others stay where they are. Ascending is by the
  keys' UTF-8 bytes, which is by code points. JavaScript's `<` and plain `sort()` go by UTF-16 units
  and differ where an object has a key with a character above U+FFFF and one with U+E000 to U+FFFF.
- `since` says nothing about `304`: that needs `If-None-Match` as before, also with `wait`.
- `since=` with no value is answered with the whole board and lets the hub know it, so the next
  request can be answered with a delta. The hub knows only boards it answered a `since` with.
- `whole=1` with `since` puts the whole board of the same build behind the delta, as `whole`, for an
  asker that compares it with what it merged. When there is no delta the answer is the whole board
  as always.
- The hub keeps the newest board it answered so, when each of its entries last changed, the
  `ETag`s of the last 1024 and the last 4096 removals, once for the task window and once for
  `all=1`; nothing else the asker sends changes a board. What fell out of these, and everything
  after the hub started again, gets the whole board.
- The board's page asks so with every request, and keeps the board as the hub has it apart from what
  it draws. Once 10 minutes have passed since it last had the whole board or compared, and changes
  were merged since, it asks with `whole=1` and without `If-None-Match` and `wait`, and compares.
  An answer without `delta` compares nothing. A check that fails or is given up for a press is not
  repeated at once: the next is 10 minutes later, and the page asks for changes until then. When the two differ, or a change does not fit, it goes on
  with the whole board, sends no `since` until it is loaded again, and posts the names once to
  `/board/differs`; whether that arrives changes nothing for the page.

## Attached files

The operator attaches pictures (PNG, JPEG, GIF, WebP) and text files (any UTF-8 without a NUL,
kept as `.txt`) to what they write to an agent (#1713), at most 10 MiB each and 8 a message. The
kind is read off the bytes. The hub keeps each as `files/<ulid>.<ext>` beside its log (directory
0700, file 0600). The given name is only shown: control and direction characters are dropped,
quotes and brackets replaced, 80 characters at most.

No event carries a file. A text names one as `[file "<name>" af:<ulid>.<ext>]`, in the ordinary
`msg.sent` or answer. Only that exact form is a file; anything else is plain text and never part
of a path. A host or `agent-fleet` on the reader's machine swaps it for
`[file "<name>" af:<ulid>.<ext> at <path>]`, the path in its own `received/` directory. The
reference stays, so a tell that quotes it, from any agent, is swapped again for its own reader.

- A host brings a tell's files before it types the tell, and a spawn's brief likewise. While one
  is on its way the agent's other tells ring. After 5 tries 30 s apart, or at once when the hub
  no longer has it, the text says `[file "<name>" did not arrive: <why>]`, and the host lists the
  failure in its `host.health`. It keeps its own disk floor, and writes a `.part` file first.
- `agent-fleet read` swaps the same way, bringing what is not there. `hook unread` brings
  nothing: it prints the tells whose files are here and holds the others. A tell whose file has
  not come stays unread, so its ring brings the path.
- A host says every minute that it brings files (`GET /files?host=`). `/board/task` and
  `/board/answer` refuse (`409`) a text with files for an agent whose host has not said so for 3
  minutes: an older host would type the reference and no path. An older hub answers `404`, which a
  host ignores. So hub and hosts update in either order.
- A claude agent the fleet starts lean (spawned, or the coordinator) gets a `Read` allow rule
  for `received/`, so a file there raises no permission dialog in any permission mode. An agent
  started by hand reads it under its own settings; in `default` mode claude asks first.
- A terminal's file (`/board/pane`, `{"type":"file","file":"<ulid>.<ext>"}`) is the hub's own copy:
  the view reaches only its machine. Its path is pasted as a coding program takes a dropped file,
  with a space after it and no Enter.
- The board writes nothing into the text for a file: it sends the references after it, each on its
  own line, and a message may be references alone.
- Files go 7 days after upload, by the time in their names: the hub and every host remove, at
  start and hourly, the regular files in `files/` and `received/` named `<ulid>.<ext>` (or a
  `.<pid>.<n>.part` of one), and nothing else.

## Phones

A paired phone is as good as a shell on the hub's machine (#1853). The hub opens a port for
phones only when the machine's `fleet.toml` says so; without the section it opens none.

```toml
[phones]
listen = "192.168.1.20:7443"   # one address of this machine, never 0.0.0.0 or ::
# address = "hub.example:7443" # what a pairing code names instead: a host or address, and a port
```

This is a port of its own, beside the board's. The hub reads the section when it starts, and only
the hub of the instance's own database listens. A section it cannot use, or a key or device file
it cannot read, leaves the port closed and the hub up; an address that will not bind is tried
again every 5 s. An `agent-fleet` from before this section refuses a whole `fleet.toml` that has
it (and the machine's file is also the fleet config of a checkout with none), so take the section
out before going back to such a build.

Nothing here is in the event log, and there is no new event.

**Wire.** `Noise_XK_25519_ChaChaPoly_BLAKE2s` (the `snow` crate), one session for one TCP
connection, with the prologue `agent-fleet-phone/1`. Each Noise message follows its length in two
bytes, big-endian. The phone is the initiator and knows the hub's public key beforehand.

1. Phone to hub: `e, es`, no payload.
2. Hub to phone: `e, ee`, no payload.
3. Phone to hub: `s, se`. The payload is empty from a paired phone. To pair, it is the 16 bytes of
   the code and then the name the phone gives itself, in UTF-8.
4. Hub to phone: one transport message with an empty payload: the phone is admitted.

A handshake message is at most 512 bytes. After message 4 each direction carries a byte stream in
transport messages, counted from 0 (the hub's 0 is message 4). The stream is HTTP/1.1, WebSockets
included.

**A pane on another machine** (#2500) is read, and typed into where its owner says so. The host dials the hub with a pane token
(`mint-token panes:<host>`, a line `panes:<host> <token>` in `pane-tokens` beside the token table,
read at each connection; it is no scope: every other path answers `401`, and the two paths above
answer `401` to the shared and `host:` tokens). The host offers only while its `panes.toml` says
`remote = "read"`, and proves seat, life and pane from its own fold and multiplexer before the
first frame and each second after: no frame leaves it while a check is under way or has failed, and
after a failed one the screen begins anew (#2879). On `/board/pane` the hub upgrades and sends first
`{"type":"machine","host","typing":false,"why"}` and `answers`, then the host's
`terminal.frame`, `refused`, `gone`, `scrolled` and `stale` messages; nothing else of a host passes. The hub answers
`probe` itself and refuses every other input, which no host receives. Except when the host says
`{"type":"typing","on":true}` as the first message of the view: then the hub sends a second
`machine` with `"typing":true`, `composes` and, where the program has one, `newline`; passes the
browser's `text`, `paste`, `key` and `send` (without files) to that host, each with its `n`; and
passes the host's `typed`. The host answers for them as a pane of the hub's own does; `file`, a
`send` with files, `history`, `fit` and `release` the hub refuses itself, without a number. Before
each one it passes on, the agent is still that one, the phone still paired and the host's pane
token still there, or the view ends. The hub logs once a view that the board or a paired phone
typed, never what. An older host never says it types and so gets no input; an older hub drops the
word.

The host says it only while `panes.toml` holds `typing = "on"` beside `remote = "read"`, a key of
its own which an older release passes over and keeps reading; `panes typing on` writes it, and
`panes on` or `off` drops it. `remote = "type"` never types. Before each write the host asks its
own files, fold and multiplexer: the key and token still there, the agent up in the same life and
still in its pane, and, without `anyway`, not at a prompt; whatever the hub or the page says of it
counts for nothing.

So that nothing is typed late, a host sends `{"type":"beat","at":<ms of its wall clock>}` each
second on a view that types, the hub passes its number on and nothing else, and the page puts
`"beat":<the newest `at` it had when the key was pressed>` on each `text`, `paste`, `key` and
`send`. At each write, the paste and the Enter of a message each, the host refuses (`it came too
late`) an input whose beat is missing, later than its clock, or more than 5 s behind it: a stalled
line or a sleeping machine on either side hands over old keys. The hub refuses at once, `the line
to that computer is stalled`, while its newest beat is more than 5 s old. A change of the word ends
the view without `final`, and what still waited to be typed is dropped. The host logs once a view
that it is typed into. `scrolled` is said to a view that only reads too; only a write scrolls the
pane. `gone` with `"final": true` is not tried again; without it the page retries. At most 4 views
a host; a host has 10 s to answer; the hub holds one message of at most 4 MiB a view, and ends one
whose browser takes nothing for 30 s. Nothing shown is logged or kept. Once reading of a machine is
on, whoever holds the hub's shared token or a paired phone sees the screens of its coordinator and
leads, with whatever stands on them, secrets included. Every agent on the hub's machine could too.

**What a paired phone reaches** is a router of its own: `/`, `/board/app/<build>/<name>`, `/board/font/<file>`, `GET /board`,
`POST /board/differs`, `/board/answer`, `/board/undo`, `/board/task`, `/board/dismiss` and `/board/retake`, `GET` and `POST /board/say`, `POST /board/goals`, `GET /board/goals/goal`, `GET /board/goals/history`, `GET /board/goals/none`, `GET /board/goals/reached`, `GET /board/goals/rules`, `GET /board/goals/notes`, `GET /board/goals/decisions`, `GET /board/panes`, the WebSocket
`/board/pane`, `POST` and `GET` of `/asks/<ask>/images`, `POST /files` and `GET /files/<file>`,
and the board's read-only numbers `GET /stats`, `/flow`, `/disk`, `/did`, `/did/field`, `/kept` and `/tokens`, each as under
HTTP API. Every other path is `404`: no events, state, `/assess`, or anything about pairing. The
numbers are the board's own answers, so the tabs that draw them work on a phone too; a test
holds the router against a list of the hub's paths, each allowed to a phone or left out with a
reason, so a new path fails it until the list says which. The hub gives each request the operator's right itself: no token is asked, one sent is not
read, and the shared token never leaves the machine. The board's page keeps a token and sends it,
so an app opens it with any placeholder (`/#token=phone`). The `Origin` checks of `/board/pane`
and `POST /files` stand: it must name the request's own `Host`.

**Refusals** are a closed connection, with no reason sent and nothing logged. The hub writes not
one byte to a peer whose first message does not verify: without its public key, or with another
prologue. A replayed first message of a real phone is answered with message 2 and can go no
further. It closes after message 3, or later, when:

- the key is not paired and the payload holds no code that is open: none was made, it was used,
  or it is 10 minutes old;
- pairing is paused: 5 wrong codes, shown while a code is open and counted until one succeeds,
  pause it for 10 minutes and end the open code. Paired phones go on. Who knows the hub's public
  key, a removed phone included, can do this while a code is open; a hub restart ends the pause,
  and only a new `phone-key` shuts them out;
- the device is removed: its open connections end at once, and it is unknown from then on;
- a frame does not decrypt (altered, replayed or out of order);
- the handshake takes over 10 s, or it is the oldest of 32 unfinished ones when one more
  arrives, or 256 connections are open;
- nothing moved on the connection for 10 minutes.

**Pairing.** `agent-fleet pair` asks the hub for a code and prints it as a QR code and a link.
"Connect a phone" in the board's side menu shows the same (#3175): the press makes the code, the
page keeps it in memory alone and takes it off the screen when its time is over or a phone has
paired. The entry is not on a paired phone's page. The link:

```
agentfleet://pair?v=1&a=<address>:<port>&k=<the hub's public key>&c=<the code>&name=<the hub's name>
```

`k` is 64 hex digits, `c` 32. `name` is what the app calls the hub, 1 to 32 of
`A-Za-z0-9._-`, taken as it is: `[phones] name`, else the machine's host name up to its first dot,
less any other character, and no `name` at all when nothing is left. The host name tells whoever
sees the link what the machine is called, which the board it opens shows too. A reader of the link
must accept `name` and do without it. The command refuses without a terminal and in an agent's pane, so a
code lands in no transcript: a guard against accidents, not a boundary, as whoever holds the shared
token can ask the hub itself. `agent-fleet devices` lists the paired phones, and `devices remove
<name>` removes one. A code is 128 random bits, good for 10 minutes and one use; a new one replaces the
last. The hub keeps only its BLAKE2s hash, in memory, so a restart ends it. It is compared in
constant time and taken under the same lock that stores the device. The name is cut to 64
characters, without control, direction or invisible characters, each space a plain one and none at
its ends, no `-` at its start, and numbered when another device has it, so it can be typed as
`devices` lists it. A pairing whose file cannot be written is refused; one written but not yet safe
against a power loss stands. `devices remove` takes effect at once; when it cannot be written safely
it says so, and running it again writes it.

**Files**, mode 0600 in the hub's data directory: `phone-key` (the hub's private and public key,
made on first use) and `phones.json` (each device's name, public key, `paired_at` and
`last_seen`, the latter written at most once a minute). Removing `phone-key` unpairs every phone,
for each one knows the hub by it.

## Instances

One machine can run several fleets, one per project or product. `--instance <name>` (or
`AGENT_FLEET_INSTANCE`) picks one; each has its own directory, so its own hub log, token, spool and
replica, and its own config directory, so its own `fleet.toml`, brief and connected repos.
`agent-fleet hub` writes its URL into the instance's directory, and every other command of that
instance finds its hub there, unless `AGENT_FLEET_HUB` says otherwise. An instance whose hub runs
on another machine gets that file from its host (#3016): one started with `--hub` or
`AGENT_FLEET_HUB` writes that address, a list as it was given, once the hub takes the token in the
instance's directory. The host never changes a file that is there, and writes none for the default
instance. Without a host the file is made by hand: its one line is the hub's URL. `doctor` says
`hub-file` when the file and the running host name different addresses, the host's hub takes that
token and the file's does not: with neither answering the hub is down, and the file may be right.

`AGENT_FLEET_HUB`, `--hub` and that file take one URL or a comma-separated list of one hub's URLs
(#1427). With a list, a client asks each for `GET /schema` with its token, 250 ms apart in the
list's order, and uses the first that accepts it. It keeps that one until a request to it fails,
gets a `401` (a hub is there, but another one) or gets an answer that is neither JSON nor an event
stream (no hub is there), also when an earlier one comes back. Then it looks again, and a request
that never connected or got the `401` is sent to the new one at once. When every URL refuses the
token, the first is used and the error says `every hub refused our token`. When none can be
connected to, the call fails without a request of its own (#1480). It logs the URL when that
changes. A single URL is never probed.

Two hubs on one machine need two `--listen` ports. A host agent serves one instance and one herdr
session.
`agent-fleet instances` lists them.

With neither `--instance` nor `AGENT_FLEET_INSTANCE`, a command run in a herdr pane (`HERDR_SESSION`
set) uses the instance named after the session when that instance is known on this computer: its
config directory holds a `fleet.toml`, or its data directory a `hub` file. Otherwise it uses
`default`. The data directory alone is no sign, for a command with a mistyped name makes one. So the
agents of session `web` talk to instance `web`, with nothing set in their environment. One
exception: while `web` has no `hub` file and the `fleet.toml` of `default` names the session `web`,
its agents are those of `default` and stay there.

Only the default instance has a default hub address. A command of another one that finds no address
(no `hub` file, no `--hub`, no `AGENT_FLEET_HUB`) stops, sends nothing and spools nothing, also with
`AGENT_FLEET_HOME` set (#3016): it says that no hub of the fleet has started yet, or, for a name that
is not known, which names are. A host stops so too; under a service that restarts it, it tries again
until its hub has written the file. `hub`, `setup`, `init`, `doctor`, `instances`
and `api schema` go on without one. Hooks then send, spool and say nothing, and still judge a
command (`hook bash`). `instances`, `tui --all` and the search for the fleet of a repository
(`hand-in`) leave an instance with no address out. What asks every other instance whose a worktree is
reads the replica of such a one; with no replica it cannot be read, and every tree stays.

## Files

Everything of an instance lives in one data directory: `AGENT_FLEET_HOME`, or the platform data
directory (`directories` crate) for the default instance and `instances/<name>` under it for
the others: `hub.db`, `hub.state.json` (the hub's saved state), `replica.db`, `replica.state.json` (the host's), `start-last.json` (how long the host's last start took), `spool.jsonl`, `spool.rejected.jsonl`, `spool.verdicts.jsonl`, `token`,
`files/` (the hub's attached files), `phone-key` and `phones.json` (see Phones) and `received/` (a host's copies), `hub-tokens` (the hub's scoped tokens), `hub` (the
hub's URL, written by `agent-fleet hub` unless `--db` names another db), and the lock files `spool.lock` and `spool.flush`. `AGENT_FLEET_TOKEN_FILE` and `agent-fleet hub --db` move
the token and the hub database elsewhere.

## Not in v1

Decisions (`decision.*`) and any human channel beyond the Inbox answer, data-defined extension types,
the web board, code-host ingest, a NATS transport, `agent-fleet run`/`kill` process ownership, Windows.
These are v2.
