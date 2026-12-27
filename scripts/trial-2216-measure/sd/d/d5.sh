. $(dirname "$0")/lib.sh
asT='setpriv --reuid=1000 --regid=1000 --init-groups env HOME=/home/t'
one() { # run a command through the env file, from a login session, and show what it got
    x "su - t -c 'bash -c \". /tmp/env-herdr.sh; cat /proc/self/cgroup\"' 2>&1 | tail -2; rm -f /tmp/nolimit-herdr"; }
call="XDG_RUNTIME_DIR=/run/user/1000 busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' probe.scope fail 2 PIDs au 1 \$\$ Slice s af-herdr.slice 0"
up
echo "== restart of user@, then a command"
x 'systemctl restart user@1000'; sleep 5; x 'systemctl is-active user@1000; loginctl show-user t -p State'
one
x "cat > /tmp/probe.sh <<'P'
$call 2>&1; sleep 1; cat /proc/\$\$/cgroup
XDG_RUNTIME_DIR=/run/user/1000 systemctl --user show af-herdr.slice -p MemoryMax -p TasksMax
ls /run/user/1000/systemd/ 2>&1
P
chmod a+r /tmp/probe.sh; su - t -c 'bash /tmp/probe.sh'"
echo "== the manager stopped, no new login made"
up
x "$asT sh -c 'echo ok' >/dev/null; systemctl stop user@1000; systemctl is-active user@1000"
for i in 1 2; do x "$asT bash -c 's=\$(date +%s%N); . /tmp/env-herdr.sh; echo \"    command ran; the line took \$(( (\$(date +%s%N)-s)/1000000 )) ms\"' 2>&1"; done
x 'systemctl is-active user@1000'
echo "== what ends a capped command"
up
x "cat > /tmp/cap.sh <<'P'
bash -c '. /tmp/env-herdr-capped.sh; g=\$(cut -d: -f3 /proc/\$\$/cgroup); echo \"    \${g##*/} memory.max=\$(cat /sys/fs/cgroup\$g/memory.max) oom.group=\$(cat /sys/fs/cgroup\$g/memory.oom.group)\"; echo started; python3 -S -c \"x=bytearray(400<<20); x[::4096]=bytes(len(x[::4096]))\"; echo \"    after, rc \$?\"'
echo \"    the caller sees rc \$?\"
P
chmod a+r /tmp/cap.sh; su - t -c 'bash /tmp/cap.sh' 2>&1; sleep 1; journalctl --no-pager -o cat | grep -E 'afc-' | tail -5 | cut -c1-200"
docker rm -f af2216-d >/dev/null
