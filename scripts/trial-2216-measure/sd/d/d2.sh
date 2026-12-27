. $(dirname "$0")/lib.sh
up
x 'su - t -c "bash /opt/d/dbg.sh"'
x 'su - t -c "systemctl --version | head -1; XDG_RUNTIME_DIR=/run/user/1000 systemctl --user show -p DefaultTasksMax -p DefaultOOMPolicy | tr \\\\n \\\" \\\""; echo'
docker rm -f af2216-d >/dev/null
