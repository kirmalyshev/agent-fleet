s=$(loginctl list-sessions --no-legend | while read -r id rest; do c=$(loginctl show-session $id -p Class --value); [ "$c" != manager ] && printf '%s:%s:%s ' "$id" "$c" "$(loginctl show-session $id -p State --value)"; done)
line="  user@=$(systemctl is-active user@1000) sessions=[$s] mux(herd)=$(pgrep -f 'tmux -L herd new-session' | wc -l)"
for a in plain own hup keep deaf; do
    p=$(pgrep -f "^python3 -S /opt/q1/agent.py $a\$")
    if [ -n "$p" ]; then
        case $(cut -d: -f3 /proc/$p/cgroup) in *af-t_*) g=slice ;; *tmux-spawn*) g=tmux-scope ;; */session-*) g=session ;; *) g=other ;; esac
        line="$line $a=alive($g)"
    else line="$line $a=DEAD"; fi
done
echo "$line"
