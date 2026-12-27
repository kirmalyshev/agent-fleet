#!/bin/sh
# Writes the units of one kind, not started.
set -eu
kind=$1 kill=$2
R=/opt/rig
. /etc/rig/env
PATHS=/usr/local/bin:/usr/bin:/bin
sock=/home/t/.config/herdr/sessions/$SESSION/herdr.sock
[ "$SESSION" != default ] || sock=/home/t/.config/herdr/herdr.sock
fill() { sed -e "s#@PATH@#$PATHS#g" -e "s#@SESSION@#$SESSION#g" -e "s#@SOCKET@#$sock#g" -e "s#@KILL@#$kill#g" "$1"; }
case $kind in
system | middle | user) ;;
*) echo "kind: system, user or middle" >&2; exit 2 ;;
esac
for u in hub herdr host; do
    if [ "$kind" = system ]; then
        fill $R/units/agent-fleet-$u.service >/etc/systemd/system/agent-fleet-$u.service
    else
        d=/home/t/.config/systemd/user
        install -d -o t -g t /home/t/.config /home/t/.config/systemd $d
        fill $R/units/agent-fleet-$u.service |
            sed -e '/^User=/d' -e '/^After=user@/d' -e '/^Wants=user@/d' -e '/^OOMScoreAdjust=/d' \
                -e 's/^WantedBy=.*/WantedBy=default.target/' >$d/agent-fleet-$u.service
        chown t:t $d/agent-fleet-$u.service
    fi
done
# The drop-in that starts the user's manager again: the middle kind, and the system kind too.
if [ "$kind" != user ]; then
    install -D -m 644 $R/units/again.conf /etc/systemd/system/user@1000.service.d/again.conf
fi
cp $R/units/database.service /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now database.service >/dev/null 2>&1
