. $(dirname "$0")/lib.sh
echo "== proof: slice 600M, each command 250M, a background server of 200M"
up; sc proof herdr 400
echo "== restart of user@ with a command running, again"
up; x 'sh /opt/d/go.sh long herdr'; sleep 6; x 'systemctl restart user@1000'; sleep 30; x "grep -v ' done' /tmp/long-herdr.log; systemctl is-active user@1000"
docker rm -f af2216-d >/dev/null
