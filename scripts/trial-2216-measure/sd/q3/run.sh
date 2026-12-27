here=$(dirname "$0")
x() { docker exec af2216-q3 sh -c "$1"; }
up() {
    docker rm -f af2216-q3 >/dev/null 2>&1
    docker run -d --name af2216-q3 --memory=2g --memory-swap=2g --pids-limit=300 --cpus=2 --cgroupns=private \
        --security-opt writable-cgroups=true --tmpfs /run --tmpfs /run/lock -e container=docker af2216-systemd >/dev/null
    sleep 4
    docker cp "$here" af2216-q3:/opt/q3 >/dev/null; docker cp "$here/../q1" af2216-q3:/opt/q1 >/dev/null; docker cp "$here/../q2" af2216-q3:/opt/q2 >/dev/null
    x 'chmod -R a+rX /opt'
}
echo "== system manager, polkit rule by unit name"
up
x 'apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends polkitd </dev/null >/dev/null 2>&1; systemctl restart polkit; pkaction --version'
x 'setsid sleep 4242 >/dev/null 2>&1 &'
echo "-- with no rule"; x 'su - t -c "sh /opt/q3/q3.sh own" </dev/null' | head -1
cat > /dev/null <<'X'
X
x 'mkdir -p /etc/polkit-1/rules.d && cat > /etc/polkit-1/rules.d/50-af.rules <<R
polkit.addRule(function(action, subject) {
    if (action.id == "org.freedesktop.systemd1.manage-units" && subject.user == "t" &&
        /^af-[a-z0-9_-]+\.(scope|slice)\$/.test(action.lookup("unit"))) return polkit.Result.YES;
});
R
chmod 644 /etc/polkit-1/rules.d/50-af.rules; systemctl restart polkit; sleep 1'
echo "-- with the rule"
for s in own foreign aux; do x "su - t -c 'sh /opt/q3/q3.sh $s' </dev/null"; done
x 'echo "  extra.service: $(systemctl show extra.service -p LoadState -p ActiveState -p ExecMainStartTimestamp | tr "\n" " ")"; journalctl --no-pager -u extra.service | tail -4'
echo "== multiplexer in a delegated system unit"
up
x 'systemd-run --uid=t -p Delegate=yes --service-type=forking --unit=afmux tmux -S /tmp/afmux.sock new-session -d -s f 2>&1; sleep 1; echo "  OOMPolicy $(systemctl show afmux -p OOMPolicy --value)"'
docker exec -d af2216-q3 su - t -c 'sh /opt/q3/q4.sh > /tmp/q4.log 2>&1; sleep 1000'
sleep 35; x 'cat /tmp/q4.log; sh /opt/q3/q4state.sh'
for ev in 'systemctl kill --kill-whom=main -s KILL user@1000' 'systemctl start user@1000; sleep 3; systemctl kill --kill-whom=main -s TERM user@1000' 'systemctl start user@1000; sleep 3; timeout 100 systemctl restart user@1000' 'loginctl terminate-user t'; do
    x "$ev" >/dev/null 2>&1; sleep 8; echo " after: $ev"; x 'sh /opt/q3/q4state.sh'
done
docker rm -f af2216-q3 >/dev/null
