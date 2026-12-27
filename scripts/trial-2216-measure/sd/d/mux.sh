# In a login session, which stays open. Neither multiplexer may see the user bus for herdr's case.
env -u XDG_RUNTIME_DIR -u DBUS_SESSION_BUS_ADDRESS setsid herdr server >/tmp/herdr.log 2>&1 </dev/null &
sleep 2; herdr workspace create --cwd /home/t >/dev/null
tmux -L sys new-session -d -s g
sleep 1000
