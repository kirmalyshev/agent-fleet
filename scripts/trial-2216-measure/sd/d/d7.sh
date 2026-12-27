. $(dirname "$0")/lib.sh
asT='setpriv --reuid=1000 --regid=1000 --init-groups env HOME=/home/t XDG_RUNTIME_DIR=/run/user/1000'
look() { x "echo \"  $1: user@=\$(systemctl is-active user@1000) bus-file=\$(ls /run/user/1000/bus 2>/dev/null | wc -l) \$($asT busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.DBus.Peer Ping 2>&1 && echo bus answers)\""; }
for with in "no command running" "a command running"; do
    echo "== restart of user@, $with"
    up
    [ "$with" = "a command running" ] && { x 'sh /opt/d/go.sh long herdr'; sleep 6; }
    look before; x 'systemctl restart user@1000'; sleep 5; look '5 s after'; sleep 70; look '75 s after'
    x "$asT systemctl --user list-units --plain --no-legend dbus.socket dbus.service 2>&1 | awk '{print \"   \",\$1,\$3}'; journalctl --no-pager -o cat | grep -E 'dbus.socket|D-Bus User' | tail -4"
    x "su - t -c true"; sleep 3; look 'after a new login'
done
docker rm -f af2216-d >/dev/null
