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
mkdir -p /home/t/setup /home/t/broken /home/t/bad
printf 'mux = "tmux"\n' >/home/t/setup/fleet.toml
printf 'mux = "tmux"\n' >/home/t/broken/fleet.toml
printf '#!/bin/sh\necho "stand-in busctl: no scope here" >&2\nexit 1\n' >/home/t/bad/busctl; chmod +x /home/t/bad/busctl
cat >/home/t/clean.sh <<'O'
unset AGENT_FLEET_HUB AGENT_FLEET_TOKEN_FILE AGENT_FLEET_INSTANCE AGENT_FLEET_DEV_SERVICE
AF=/tmp/co/target/debug/agent-fleet
O
cat >/home/t/setup.sh <<'O'
. /home/t/clean.sh
export AGENT_FLEET_HOME=/home/t/setup AGENT_FLEET_CONFIG_DIR=/home/t/setup TMUX_TMPDIR=/home/t/setup
cd /tmp/co
mkdir -p /home/t/fakebin; cp /opt/e2e/opencode /home/t/fakebin/codex; PATH=/home/t/fakebin:$PATH
timeout 60 $AF setup --repo kirmalyshev/agent-fleet --checkout /tmp/co --program codex --session s2 --port 17990 </dev/null 2>&1 | tail -14
pgrep -a -x tmux\ \*server 2>/dev/null
for p in $(pgrep -f 'tmux.*new-session.*s2|tmux.*-s s2'); do g=$(cut -d: -f3 /proc/$p/cgroup); echo "tmux server of setup (pid $p): ${g##*user@1000.service} adj $(cat /proc/$p/oom_score_adj) memory.max $(cat /sys/fs/cgroup$g/memory.max)"; done
python3 -c 'x=bytearray(1500<<20); x[::4096]=b"1"*len(x[::4096])'
O
cat >/home/t/broken.sh <<'O'
. /home/t/clean.sh
export AGENT_FLEET_HOME=/home/t/broken AGENT_FLEET_CONFIG_DIR=/home/t/broken TMUX_TMPDIR=/home/t/broken AGENT_FLEET_INSTANCE=broken
PATH=/home/t/bad:$PATH setsid $AF hub --listen 127.0.0.1:17997 >/home/t/broken/hub.log 2>&1 &
sleep 3
PATH=/home/t/bad:$PATH setsid $AF --hub http://127.0.0.1:17997 host --session broken >/home/t/broken/host.log 2>&1 &
sleep 8
for what in 'hub --listen 127.0.0.1:17997' 'host --session broken'; do p=$(pgrep -f -- "$what" | head -1); if [ -n "$p" ]; then g=$(cut -d: -f3 /proc/$p/cgroup); echo "$what: up, ${g##*user@1000.service}"; else echo "$what: gone"; fi; done
grep -c "stays in the scope" /home/t/broken/hub.log /home/t/broken/host.log
grep -h "stays in the scope" /home/t/broken/hub.log /home/t/broken/host.log | cut -c1-200
O
echo "=== setup on a tmux fleet, from a limited command"
AGENT_FLEET_AGENT=$id timeout 150 bash -c ". $f; . /home/t/setup.sh"; echo "rc of the command: $?"
sleep 3
for p in $(pgrep -f 'tmux.*-s s2'); do g=$(cut -d: -f3 /proc/$p/cgroup); echo "after: tmux server $p alive in ${g##*user@1000.service}"; done
TMUX_TMPDIR=/home/t/setup tmux -L "$(ls /home/t/setup/tmux-1000 2>/dev/null | head -1)" list-windows -a -F '#{session_name}:#{window_name}' 2>&1 | head -5
$AF dev down --release 2>&1 | tail -1
