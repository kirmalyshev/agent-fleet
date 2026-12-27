#!/bin/sh
# In the container, as user t: a throwaway fleet by `agent-fleet dev up`, two agents, one runaway.
export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
export PATH=/opt/e2e:/usr/bin:/bin LANG=C.UTF-8 SHELL=/bin/bash
export TOKIO_WORKER_THREADS=2
# The binary is already built; the services' build step has nothing to do.
printf '#!/bin/sh\nexit 0\n' >/tmp/cargo && chmod +x /tmp/cargo && PATH=/tmp:$PATH
git config --global user.email t@t; git config --global user.name t; git config --global init.defaultBranch main
r=/tmp/co; mkdir -p $r/.agent-fleet $r/target/debug
cp /opt/a/dev.toml $r/.agent-fleet/dev.toml
cp /opt/a/agent-fleet $r/target/debug/agent-fleet
AF=$r/target/debug/agent-fleet
cat >$r/.agent-fleet/fleet.toml <<T
session = "dev"
brief = "brief.md"
max_load_per_core = 100.0
[profiles.pretend]
kind = "opencode"
prefix = "t-"
env = { PATH = "/opt/e2e:/usr/bin:/bin" }
[[rules]]
profile = "pretend"
T
echo 'go' >$r/.agent-fleet/brief.md
printf 'target/\n' >$r/.gitignore
cd $r && git init -q && git add -A && git commit -qm x && git clone -q --bare $r /tmp/origin.git && git remote add origin /tmp/origin.git && git fetch -q origin
$AF dev up hub host 2>&1 | tail -4
set -a; eval "$($AF dev env)"; set +a
t=$(ls -d /tmp/af.* | head -1)
me=agent:$(hostname)/dev/trial
printf '[limits]\non = ["t-runaway", "t-other", "gate"]\ncommand_memory_gb = 1\nagent_memory_gb = 2\nagent_swap_gb = 0\ncommand_tasks = 100\n' >>"$t/fleet.toml"
for n in other runaway; do
    $AF spawn kirmalyshev/agent-fleet --title $n --name t-$n --profile pretend --as $me --no-queue 2>&1 | tail -3
done
sleep 15
f=$(find $t -name command-env.sh | head -1)
echo "agents in the file: $(grep -c ') af_a=' $f)"
echo "--- the file: $f"; head -8 $f
id=agent:$(hostname)/dev/t-runaway
# What a program does before each command: a fresh shell that sources the file, then the command.
cmd() { sh_=$1; shift; AGENT_FLEET_AGENT=$id timeout 60 $sh_ -c ". $f; $*"; }
echo "--- one command in bash and sh"
for s in bash sh; do cmd $s 'cut -d: -f3- /proc/$$/cgroup | sed "s#.*user@1000.service##"; cat /proc/$$/oom_score_adj; echo MARK'; done
echo "--- a shell of no agent stays where it is"
env -u AGENT_FLEET_AGENT bash -c ". $f; cut -d: -f3- /proc/\$\$/cgroup"
echo "--- slices"
systemctl --user list-units --type=slice --no-legend --plain 'afscratch*'
for u in afscratch.slice afscratch-dev:t_2drunaway.slice; do echo "$u $(systemctl --user show $u -p MemoryMax -p MemorySwapMax -p TasksMax | tr '\n' ' ')"; done
echo "--- 50 at once (tasks the user may have: $(systemctl show user-1000.slice -p TasksMax --value))"
cat >/tmp/one.sh <<'O'
AGENT_FLEET_AGENT=$1 bash -c ". $2; case \$(cat /proc/\$\$/cgroup) in *afc-*) echo in ;; *) echo out ;; esac"
O
for round in 1 2 3; do
    pids=
    for i in $(seq 50); do sh /tmp/one.sh $id $f >/tmp/r$round.$i 2>&1 & pids="$pids $!"; done
    wait $pids
    echo "round $round: $(cat /tmp/r$round.* | sort | uniq -c | tr '\n' ' ') note: $(head -c 200 $t/nolimit-* 2>/dev/null)"
done
echo "--- time per command, 100 one after another"
s=$(date +%s%N); for i in $(seq 100); do AGENT_FLEET_AGENT=$id bash -c ". $f"; done; e=$(date +%s%N); echo "with limit: $(( (e-s)/100000000 )) ms"
s=$(date +%s%N); for i in $(seq 100); do bash -c ". $f"; done; e=$(date +%s%N); echo "without: $(( (e-s)/100000000 )) ms"
echo "--- over the cap"
cmd bash 'python3 -c "x=bytearray(1500<<20); x[::4096]=b\"1\"*len(x[::4096])"; echo after'; echo "rc=$?"
sl=/sys/fs/cgroup$(systemctl --user show afscratch-dev:t_2drunaway.slice -p ControlGroup --value); echo "slice: $(grep oom $sl/memory.events | tr '\n' ' ') peak $(cat $sl/memory.peak)"
echo "--- a secret and KEY=value are in no unit"
cmd bash 'KEY=s3cr3t-token sleep 3; true s3cr3t-token' & p=$!; sleep 1
systemctl --user list-units --type=scope --no-legend --plain 'afc-*' | head -3
echo "units naming the secret: $(systemctl --user show 'afc-*' | grep -c s3cr3t)"; wait $p
echo "--- a property the manager does not know: what it says"
sleep 30 & sp=$!
busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' x-unknown.scope fail 2 NoSuchPolicy s kill PIDs au 1 $sp 0 2>&1 | head -2
echo "--- a scope without OOMPolicy: the shell sets memory.oom.group itself"
cat >/tmp/own.sh <<'O'
busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' own-$$.scope fail 3 PIDs au 1 $$ MemoryMax t 209715200 MemorySwapMax t 0 0 >/dev/null
sleep 1
read -r c </proc/$$/cgroup
echo "group before: $(cat /sys/fs/cgroup${c#0::}/memory.oom.group)"
echo 1 >|/sys/fs/cgroup${c#0::}/memory.oom.group; echo "write rc=$?"
sleep 2; echo "group after 2 s: $(cat /sys/fs/cgroup${c#0::}/memory.oom.group)"
python3 -c 'x=bytearray(400<<20); x[::4096]=b"1"*len(x[::4096])'
echo "the shell went on"
O
bash /tmp/own.sh; echo "rc=$?"
echo "--- the gate's slice: what a gate ended for memory leaves"
systemctl --user set-property --runtime af-gate.slice MemoryMax=200M MemorySwapMax=0
ev() { d=$(systemctl --user show af-gate.slice -p ControlGroup --value); if [ -n "$d" ]; then grep '^oom_kill ' /sys/fs/cgroup$d/memory.events; else echo "no cgroup"; fi; }
echo "before: $(ev)"
systemd-run --user --scope --quiet --collect --slice=af-gate.slice -- sh -c 'python3 -c "x=bytearray(400<<20); x[::4096]=b\"1\"*len(x[::4096])"'; echo "rc=$?"; sleep 2
echo "after: $(ev)"
systemctl --user revert af-gate.slice; systemctl --user stop af-gate.slice
echo "--- off for one agent, at its next command"
has() { grep -c "$1" $t/command-limits.sh 2>/dev/null || :; }
until_() { s=$(date +%s); for i in $(seq 90); do if eval "$1"; then break; fi; sleep 1; done; echo "took $(($(date +%s)-s)) s"; }
sed -i 's/^on = .*/on = ["t-other"]/' $t/fleet.toml; until_ '[ "$(has t_2drunaway)" = 0 ]'
cmd bash 'cut -d: -f3- /proc/$$/cgroup | sed "s#.*user@1000.service##"'
echo "--- off for all"
sed -i 's/^on = .*/on = false/' $t/fleet.toml; until_ '[ ! -e $t/command-limits.sh ]'
echo "limits file: $(ls $t | grep -c command-limits)"; cat $f
echo "--- doctor"; AGENT_FLEET_CONFIG_DIR=$t $AF doctor 2>&1 | grep -i "limit" | head -3
echo "--- slices left with agents up and switched off"; systemctl --user list-units --all --type=slice --no-legend --plain 'afscratch*'
echo "--- the agents end: their windows are closed"
tm="tmux -L agent-fleet-$AGENT_FLEET_INSTANCE"
export TMUX_TMPDIR=$t
for w in $($tm list-windows -a -F '#{window_id}'); do $tm kill-window -t $w; done
sleep 90
$AF ps 2>&1 | grep -c 't-' 
echo "--- after retire"; systemctl --user list-units --all --type=slice --no-legend --plain 'afscratch*'; find $t -name '*limit*'
grep -i "limit" /home/t/.local/share/agent-fleet/dev/0-co/host.log | cut -c1-200 | tail -8
$AF dev down --release 2>&1 | tail -2
