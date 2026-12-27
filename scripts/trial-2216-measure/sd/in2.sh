export XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus
M="org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager"
prop() { systemctl --user show "$1" -p LoadState -p ActiveState -p MemoryMax -p MemorySwapMax -p TasksMax -p ControlGroup | tr '\n' ' '; echo; }
echo "--- 1: top slice gets a limit before anything is in it"
systemctl --user set-property --runtime af.slice MemoryMax=600M; echo rc=$?; prop af.slice
echo "--- 2: agent slice and scope in one call each, on a running process outside user@"
sleep 60 & P=$!
busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' af-a1.slice replace 3 MemoryMax t 209715200 MemorySwapMax t 0 TasksMax t 50 0; echo slice rc=$?
busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' af-a1-$P.scope fail 3 PIDs au 1 $P Slice s af-a1.slice OOMPolicy s continue 0; echo scope rc=$?; sleep 1
cat /proc/$P/cgroup; prop af-a1.slice
echo "--- 3: the same slice again, with other limits (a second spawn of the name)"
busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' af-a1.slice replace 1 MemoryMax t 104857600 0; echo rc=$?; prop af-a1.slice
systemctl --user set-property --runtime af-a1.slice MemoryMax=300M; echo set rc=$?; prop af-a1.slice
echo "--- 4: populated?"
SL=/sys/fs/cgroup$(systemctl --user show af-a1.slice -p ControlGroup --value); echo $SL; cat $SL/cgroup.events | tr '\n' ' '; echo
echo "--- 5: stop of a slice with a live process"
systemctl --user stop af-a1.slice; echo rc=$?; sleep 1; kill -0 $P 2>/dev/null && echo "process lives" || echo "process ENDED"; prop af-a1.slice
echo "--- 6: empty slice stays, then stops"
busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' af-a2.slice replace 1 TasksMax t 50 0 >/dev/null; sleep 2; prop af-a2.slice
systemctl --user list-units --type=slice --no-legend --plain 'af-*.slice'
systemctl --user stop af-a2.slice; prop af-a2.slice
echo "--- 7: run a command in a slice made this way (the gate)"
systemd-run --user --scope --quiet --collect --slice=af-gate.slice -p OOMPolicy=continue -- sh -c 'cat /proc/self/cgroup'
echo "--- 8: names"
for n in af-s_1.slice 'af-a\x2db.slice'; do systemd-escape "$n" >/dev/null; busctl --user call $M StartTransientUnit 'ssa(sv)a(sa(sv))' "$n" replace 1 TasksMax t 9 0 >/dev/null && prop "$n"; done
