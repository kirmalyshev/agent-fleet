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

printf '[limits]\non = ["t-runaway"]\ncommand_memory_gb = 1\nagent_memory_gb = 2\nagent_swap_gb = 0\n' >>"$t/fleet.toml"
$AF spawn kirmalyshev/agent-fleet --title runaway --name t-runaway --profile pretend --as $me --no-queue 2>&1 | tail -1
sleep 15
f=$(find $t -name command-env.sh | head -1)
id=agent:$(hostname)/dev/t-runaway
mkdir -p /home/t/real && printf 'mux = "tmux"\n' >/home/t/real/fleet.toml
cat >/home/t/start.sh <<'O'
unset AGENT_FLEET_HUB AGENT_FLEET_TOKEN_FILE AGENT_FLEET_INSTANCE AGENT_FLEET_DEV_SERVICE
export AGENT_FLEET_HOME=/home/t/real AGENT_FLEET_CONFIG_DIR=/home/t/real AGENT_FLEET_INSTANCE=real TMUX_TMPDIR=/home/t/real
AF=/tmp/co/target/debug/agent-fleet
setsid $AF hub --listen 127.0.0.1:17999 >/home/t/real/hub.log 2>&1 &
sleep 3
setsid $AF --hub http://127.0.0.1:17999 host --session real >/home/t/real/host.log 2>&1 &
# What the fleet puts before a server it starts, here before a tmux server.
setsid systemd-run --user --scope --quiet --collect -p OOMPolicy=continue -p TasksMax=infinity -- sh -c 'echo 0 >|/proc/$$/oom_score_adj; exec "$@"' sh tmux -L outside new-session -d sleep 300
setsid sleep 301 >/dev/null 2>&1 &
AGENT_FLEET_HOME=/tmp/scratchhub setsid $AF hub --listen 127.0.0.1:17998 >/tmp/scratchhub.log 2>&1 &
sleep 5
echo "--- while the command runs (its scope: $(cut -d: -f3 /proc/$$/cgroup | sed 's#.*/##'))"
bash /home/t/look.sh
python3 -c 'x=bytearray(1500<<20); x[::4096]=b"1"*len(x[::4096])'
echo "not reached"
O
cat >/home/t/look.sh <<'O'
for what in 'agent-fleet hub --listen 127.0.0.1:17999' 'host --session real' 'tmux -L outside' 'sleep 301' 'hub --listen 127.0.0.1:17998'; do
    p=$(pgrep -f -- "$what" | head -1)
    if [ -z "$p" ]; then echo "$what: gone"; continue; fi
    g=$(cut -d: -f3 /proc/$p/cgroup)
    echo "$what: ${g##*user@1000.service} adj $(cat /proc/$p/oom_score_adj) memory.max $(cat /sys/fs/cgroup$g/memory.max 2>/dev/null) pids.max $(cat /sys/fs/cgroup$g/pids.max 2>/dev/null)"
done
O
AGENT_FLEET_AGENT=$id timeout 60 bash -c ". $f; . /home/t/start.sh"; echo "rc of the command: $?"
sleep 5
echo "--- after the command went over its cap"
bash /home/t/look.sh
echo "host log:"; grep -i "scope\|limit" /home/t/real/host.log /home/t/real/hub.log | cut -c1-200 | head -5
echo "scratch host of dev up:"; p=$(pgrep -f 'host --session dev' | head -1); cut -d: -f3 /proc/$p/cgroup
for w in 'host --session real' 'agent-fleet hub --listen 127.0.0.1:17999'; do p=$(pgrep -f -- "$w" | head -1); [ -n "$p" ] && $AF kill $p 2>&1 | head -1; done
$AF dev down --release 2>&1 | tail -1
