# In a login session. -L herd: a multiplexer that keeps its panes in its own group, as herdr
# does (tmux that sees no user bus). -L sys: tmux as the distribution builds it.
H="env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS tmux -L herd"
$H new-session -d -s f -n plain
for a in hup keep deaf; do $H new-window -d -t f -n $a; done
tmux -L sys new-session -d -s g -n own
sleep 2
for a in hup keep deaf; do
    pid=$($H display -p -t f:$a '#{pane_pid}')
    busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager \
        StartTransientUnit 'ssa(sv)a(sa(sv))' af-t_$a-$pid.scope fail 3 PIDs au 1 $pid Slice s af-t_$a.slice OOMPolicy s continue 0 >/dev/null
    sleep 1
    systemctl --user set-property --runtime af-t_$a.slice MemoryMax=300M TasksMax=40
done
for a in plain hup keep deaf; do $H send-keys -t f:$a "python3 -S /opt/q1/agent.py $a" Enter; done
tmux -L sys send-keys -t g:own "python3 -S /opt/q1/agent.py own" Enter
sleep 2
