g=/sys/fs/cgroup/system.slice/afmux.service
echo "  user@=$(systemctl is-active user@1000) afmux=$(systemctl is-active afmux) tmux=$(pgrep -f 'tmux -S /tmp/afmux.sock' | wc -l) quiet_agent=$(pgrep -f '^python3 -S /opt/q1/agent.py hup$' | wc -l) panes=$(cat $g/quiet/cgroup.procs $g/runaway/cgroup.procs 2>/dev/null | wc -l)"
