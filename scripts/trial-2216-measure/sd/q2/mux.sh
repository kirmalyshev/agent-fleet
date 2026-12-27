tmux new-session -d -s f -n quiet sh
tmux new-window -d -t f -n runaway sh
sleep 1
for a in quiet runaway; do tmux send-keys -t f:$a "python3 -S /opt/q2/agent.py $a" Enter; done
