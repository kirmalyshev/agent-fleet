#!/bin/sh
# In the container, as user t: a throwaway fleet by `agent-fleet dev up`, two agents, one runaway.
export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
export PATH=/opt/e2e:/usr/bin:/bin LANG=C.UTF-8 SHELL=/bin/bash
export TOKIO_WORKER_THREADS=2
# The binary is already built; the services' build step has nothing to do.
printf '#!/bin/sh\nexit 0\n' >/tmp/cargo && chmod +x /tmp/cargo && PATH=/tmp:$PATH
git config --global user.email t@t; git config --global user.name t; git config --global init.defaultBranch main
r=/tmp/co; mkdir -p $r/.agent-fleet $r/target/debug
cp /opt/e2e/dev.toml $r/.agent-fleet/dev.toml
cp /opt/e2e/agent-fleet $r/target/debug/agent-fleet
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
printf '[limits]\nagent_memory_gb = 1\nagent_swap_gb = 0\nagent_tasks = 60\n' >>"$t/fleet.toml"
me=agent:$(hostname)/dev/trial
for n in other runaway; do
    $AF spawn kirmalyshev/agent-fleet --title $n --name t-$n --profile pretend --as $me --no-queue 2>&1 | tail -3
done
sleep 25
echo "--- groups"
systemctl --user list-units --type=slice --no-legend --plain 'afscratch*'
for n in other runaway; do
    g=/sys/fs/cgroup$(systemctl --user show afscratch-dev_t_$n.slice -p ControlGroup --value)
    echo "$n: memory.max $(cat $g/memory.max) pids.max $(cat $g/pids.max) peak $(cat $g/memory.peak) pids $(cat $g/pids.current) $(grep oom_kill $g/memory.events | tr '\n' ' ')"
done
echo "all agents: memory.max $(cat /sys/fs/cgroup$(systemctl --user show afscratch.slice -p ControlGroup --value)/memory.max)"
echo "--- who is alive"
pgrep -af 'agent-fleet (hub|host) ' | sed 's/ --repo.*//' | cut -c1-80
pgrep -c -f 'tmux -L agent-fleet-'
pgrep -af '/opt/e2e/opencode' | wc -l
for p in $(pgrep -f '/opt/e2e/opencode'); do echo "opencode $p: $(cut -d: -f3 /proc/$p/cgroup | sed 's#.*/app.slice##; s#.*user@1000.service##') adj $(cat /proc/$p/oom_score_adj)"; done
echo "--- ps"; $AF ps 2>&1 | grep -E 't-(other|runaway)' | cut -c1-90
$AF retire t-other --as $me 2>&1 | tail -1
$AF retire t-runaway --as $me 2>&1 | tail -1
sleep 20
echo "--- after retire"
systemctl --user list-units --type=slice --no-legend --plain 'afscratch*'
pgrep -c -f level.py
$AF dev down --release 2>&1 | tail -3
