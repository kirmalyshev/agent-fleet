. $(dirname "$0")/lib.sh
up
echo "== 6 cost, 8 leftovers"; sc cost herdr 120
echo "== 3 the manager does not answer (SIGSTOP)"; x 'systemctl kill --kill-whom=main -s STOP user@1000'; sc nomanager herdr 40; x 'systemctl kill --kill-whom=main -s CONT user@1000; cat /tmp/nolimit-herdr; rm /tmp/nolimit-herdr; rm /tmp/nomanager-herdr.log'
echo "== 3 the manager is gone"; x 'systemctl stop user@1000; systemctl is-active user@1000'; sc nomanager herdr 40
echo "== 4 again, each command capped at 250M"; up; sc runaway_capped herdr
echo "== 9 what the agent sees"; up; sc told herdr
echo "== 10 a detached job"; up; sc detached herdr
x 'systemctl kill --kill-whom=main -s KILL user@1000; sleep 6; p=$(cat /tmp/detached.pid); echo "    after user@ got SIGKILL, the detached job alive: $([ -d /proc/$p ] && echo yes || echo no)"'
for ev in 'systemctl kill --kill-whom=main -s KILL user@1000' 'systemctl kill --kill-whom=main -s TERM user@1000' 'systemctl stop user@1000' 'systemctl restart user@1000'; do
    echo "== 2 with a command running: $ev"; up; x 'sh /opt/d/go.sh long herdr tmux'; sleep 6; x "$ev"; sleep 30
    for a in herdr tmux; do echo "  [$a pane]"; x "grep -v ' done' /tmp/long-$a.log"; done
done
echo "== 7 the second agent's work"
for i in 1 2; do
    up; echo " alone"; sc neighbour nb 100
    up; echo " beside a runaway command, capped"; x 'sh /opt/d/go.sh neighbour_runaway herdr'; sc neighbour nb 100; x 'grep -v " done" /tmp/neighbour_runaway-herdr.log'
    up; echo " beside a runaway command, no cap of its own"; x 'sh /opt/d/go.sh hog herdr'; sleep 10; sc neighbour nb 100
done
docker rm -f af2216-d >/dev/null
