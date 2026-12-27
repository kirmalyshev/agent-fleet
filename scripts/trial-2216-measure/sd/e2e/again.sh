export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
export PATH=/tmp:/opt/e2e:/usr/bin:/bin LANG=C.UTF-8 SHELL=/bin/bash TOKIO_WORKER_THREADS=2
echo "after dev down: runaway processes $(pgrep -c -f level.py), stand-ins $(pgrep -c -f /opt/e2e/opencode), tmux servers $(pgrep -c tmux)"
AF=/tmp/co/target/debug/agent-fleet; cd /tmp/co
$AF dev up hub host 2>&1 | tail -2; sleep 15
echo "--- groups left"; systemctl --user list-units --all --type=slice --no-legend --plain 'afscratch*'
$AF dev logs host 2>&1 | grep -i "dropped\|limit" | tail -5
$AF dev down --release 2>&1 | tail -2
