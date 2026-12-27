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
mkdir -p /home/t/setup /home/t/broken /home/t/bad /home/t/herdr-setup
printf 'mux = "herdr"\n' >/home/t/herdr-setup/fleet.toml
printf 'mux = "tmux"\n' >/home/t/broken/fleet.toml
printf '#!/bin/sh\necho "stand-in busctl: no scope here" >&2\nexit 1\n' >/home/t/bad/busctl; chmod +x /home/t/bad/busctl
cat >/home/t/clean.sh <<'O'
unset AGENT_FLEET_HUB AGENT_FLEET_TOKEN_FILE AGENT_FLEET_INSTANCE AGENT_FLEET_DEV_SERVICE
AF=/tmp/co/target/debug/agent-fleet
O
cat >/home/t/setup.sh <<'O'
. /home/t/clean.sh
unset TMUX TMUX_TMPDIR HERDR_SOCKET_PATH HERDR_SESSION HERDR_ENV HERDR_PANE_ID
export AGENT_FLEET_HOME=/home/t/herdr-setup AGENT_FLEET_CONFIG_DIR=/home/t/herdr-setup
cd /tmp/co
mkdir -p /home/t/fakebin; cp /opt/e2e/opencode /home/t/fakebin/codex; PATH=/home/t/fakebin:/opt/e2e:$PATH
timeout 90 $AF setup --repo kirmalyshev/agent-fleet --checkout /tmp/co --program codex --session s3 --port 17991 </dev/null 2>&1 | tail -14
for p in $(pgrep -f '^herdr .*server'); do g=$(cut -d: -f3- /proc/$p/cgroup); echo "herdr server of setup (pid $p, $(tr '\0' ' ' </proc/$p/cmdline)): ${g##*user@1000.service} adj $(cat /proc/$p/oom_score_adj) memory.max $(cat /sys/fs/cgroup$g/memory.max) tasks.max $(cat /sys/fs/cgroup$g/pids.max)"; done
python3 -c 'x=bytearray(1500<<20); x[::4096]=b"1"*len(x[::4096])'
O
echo "=== setup on a herdr fleet, from a limited command"
herdr --version
AGENT_FLEET_AGENT=$id timeout 200 bash -c ". $f; . /home/t/setup.sh"; echo "rc of the command: $?"
sleep 3
for p in $(pgrep -f '^herdr .*server'); do g=$(cut -d: -f3- /proc/$p/cgroup); echo "after: herdr server $p alive in ${g##*user@1000.service}"; done
env -u HERDR_SOCKET_PATH herdr --session s3 status server --json 2>&1 | head -5
$AF dev down --release 2>&1 | tail -1
