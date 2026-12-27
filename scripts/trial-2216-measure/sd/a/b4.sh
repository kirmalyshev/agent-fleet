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
cat >/home/t/hook.sh <<'O'
ev=$1
printf '{"hook_event_name":"%s","transcript_path":"/dev/null"}' "$ev" | CLAUDECODE=1 AGENT_FLEET_AGENT=$2 /tmp/co/target/debug/agent-fleet hook unread
echo
O
hook() { AGENT_FLEET_HOME=$t AGENT_FLEET_CONFIG_DIR=$t sh /home/t/hook.sh "$1" $id; }
cmd() { AGENT_FLEET_AGENT=$id bash -c ". $f; $1"; }
echo "=== before anything"; echo "[$(hook PostToolUse)]"
cmd 'python3 -c "x=bytearray(1500<<20); x[::4096]=b\"1\"*len(x[::4096])"'; echo "rc=$?"
echo "=== after a command over its cap, after a failed call"; hook PostToolUseFailure
echo "=== again"; echo "[$(hook PostToolUse)]"
sed -i 's/^agent_memory_gb.*/agent_memory_gb = 1/; s/^command_memory_gb.*/command_memory_gb = 2/' $t/fleet.toml; sleep 6
cmd 'python3 -c "x=bytearray(1500<<20); x[::4096]=b\"1\"*len(x[::4096])"'; echo "rc=$?"
echo "=== after the agent's own cap"; hook PostToolUse
echo "--- folders (t=$t HOME_VAR=${AGENT_FLEET_HOME:-unset} INSTANCE=${AGENT_FLEET_INSTANCE:-unset})"; find /tmp /home/t -name "ended-*" -o -name command-limits.sh 2>/dev/null; cat $f | grep -c "MemoryMax t"; echo "pane env:"; for p in $(pgrep -u t -f opencode | head -1); do tr "\0" "\n" </proc/$p/environ | grep "^AGENT_FLEET"; done
$AF dev down --release 2>&1 | tail -1
