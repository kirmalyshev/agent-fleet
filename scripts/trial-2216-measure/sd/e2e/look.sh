# As root: who is alive, and in which group.
echo "  user@1000: $(systemctl is-active user@1000)  linger: $(loginctl show-user t -p Linger --value 2>/dev/null)"
loginctl list-sessions --no-legend 2>/dev/null | while read -r s rest; do echo "  session $s $(loginctl show-session $s -p State --value) scope $(loginctl show-session $s -p Scope --value)"; done
for what in 'tmux' 'agent-fleet hub' 'agent-fleet host' '/opt/e2e/opencode'; do
    set -- $(pgrep -f -- "$what")
    echo "  $what: $# alive $(for p in "$@"; do cut -d: -f3 /proc/$p/cgroup 2>/dev/null | sed 's#/user.slice/user-1000.slice/##; s#/[^/]*\.scope$##'; done | sort | uniq -c | tr '\n' ';')"
done
