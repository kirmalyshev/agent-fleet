# As root: $1 the scenario, in the panes named after it (herdr's own, or a tmux window each).
s=$1; shift
for a in "$@"; do
    case $a in
    herdr) su - t -c "herdr pane run w1:p1 'python3 /opt/d/agent.py $s herdr'" >/dev/null ;;
    *) su - t -c "tmux -L sys new-window -d 'python3 /opt/d/agent.py $s $a; sleep 600'" ;;
    esac
done
