. $(dirname "$0")/lib.sh
up
echo "== 1 the move"; sc move
x 'echo "  herdr server in $(cut -d: -f3 /proc/$(pgrep -x herdr | head -1)/cgroup)"'
echo "== 6, 8 shape, cost, leftovers"; sc shape herdr 90; sc shape tmux 90
echo "== 4 a runaway in one scope"; up; sc runaway herdr; up; sc runaway_capped herdr
echo "== 4 several small ones"; up; sc many herdr
echo "== 5 a fork chain"; up; sc forks herdr 80; up; sc forks_capped herdr 80
docker rm -f af2216-d >/dev/null
