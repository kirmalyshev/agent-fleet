. $(dirname "$0")/lib.sh
asT='setpriv --reuid=1000 --regid=1000 --init-groups env HOME=/home/t XDG_RUNTIME_DIR=/run/user/1000'
up
x 'sh /opt/d/go.sh long herdr'; sleep 6; x 'systemctl restart user@1000'; sleep 30
x "grep -v ' done' /tmp/long-herdr.log | tail -3"
x "echo \"  at once, from root's side: user@=\$(systemctl is-active user@1000) \$($asT busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.DBus.Peer Ping 2>&1 && echo bus answers)\"
$asT systemctl --user list-units --plain --no-legend dbus.socket dbus.service 2>&1 | head -3
ls -la /run/user/1000 | head -12; grep -c /run/user/1000 /proc/mounts
p=\$(pgrep -x herdr | head -1); echo \"  in the multiplexer's mount view:\"; ls -li /proc/\$p/root/run/user/1000/bus; ls -li /run/user/1000/bus; readlink /proc/\$p/ns/mnt /proc/1/ns/mnt; tr '\\0' '\\n' </proc/\$p/environ | grep -E 'XDG|DBUS'
grep -E 'run/user' /proc/\$p/mountinfo /proc/1/mountinfo | cut -c1-200
journalctl --no-pager -o cat | grep -iE 'dbus.socket|Message Bus|run-user|user-runtime' | tail -6"
sleep 40; x "$asT busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.DBus.Peer Ping 2>&1; echo '  70 s after: rc' \$?; rm -f /tmp/nolimit-herdr; su - t -c 'bash -c \". /tmp/env-herdr.sh; cat /proc/self/cgroup\"' 2>&1"
docker rm -f af2216-d >/dev/null
