export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
M="org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager"
prop() { systemctl --user show "$1" -p LoadState -p ActiveState -p MemoryMax -p TasksMax | tr '\n' ' '; echo; }
sleep 30 & P=$!
busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' af-b1-$P.scope fail 3 PIDs au 1 $P Slice s af-b1.slice OOMPolicy s continue 0 >/dev/null; echo rc=$?; cat /proc/$P/cgroup
systemctl --user set-property --runtime af-b1.slice MemoryMax=300M MemorySwapMax=0 TasksMax=50; echo set rc=$?; prop af-b1.slice
cat /sys/fs/cgroup$(systemctl --user show af-b1.slice -p ControlGroup --value)/memory.max
ls $XDG_RUNTIME_DIR/systemd/user.control/
kill $P; sleep 1
echo "--- empty now"; cat /sys/fs/cgroup$(systemctl --user show af-b1.slice -p ControlGroup --value)/cgroup.events | head -1
systemctl --user stop af-b1.slice; systemctl --user revert af-b1.slice; echo revert rc=$?; ls $XDG_RUNTIME_DIR/systemd/user.control/; prop af-b1.slice
echo "--- list"; systemctl --user list-units --all --type=slice --no-legend --plain 'af-*'
echo "--- no manager"; XDG_RUNTIME_DIR=/nonexistent DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/bus systemctl --user show -p Version; echo rc=$?
