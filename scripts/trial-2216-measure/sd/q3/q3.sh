# As user t: may a polkit rule limited to our unit names move panes through the system manager?
call() { busctl --system call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' "$@" 2>&1; }
step=$1
sleep 100 >/dev/null 2>&1 & own=$!
case $step in
own) echo "move own process: $(call af-x-$own.scope fail 2 PIDs au 1 $own Slice s af-x.slice 0)"; sleep 1; echo "  it is in $(cut -d: -f3 /proc/$own/cgroup)"
     echo "set a limit: $(systemctl set-property --runtime af-x.slice MemoryMax=300M 2>&1 && echo ok)"
     echo "another name (other-1.scope): $(call other-$own.scope fail 1 PIDs au 1 $own 0)" ;;
foreign) r=$(pgrep -u root -f 'sleep 4242'); echo "move root's process: $(call af-y.scope fail 1 PIDs au 1 $r 0)"; sleep 1; echo "  it is in $(cut -d: -f3 /proc/$r/cgroup)"
     echo "stop it: $(systemctl stop af-y.scope 2>&1 && echo ok)"; sleep 1; echo "  root's process alive: $(pgrep -u root -f 'sleep 4242' | wc -l)" ;;
aux) echo "auxiliary unit of another name: $(call af-z.scope fail 2 PIDs au 1 $own Wants as 1 extra.service 1 extra.service 2 Type s oneshot ExecStart 'a(sasb)' 1 /usr/bin/touch 2 /usr/bin/touch /root/pwned false)"
     sleep 2 ;;
esac
