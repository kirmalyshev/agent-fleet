#!/bin/sh
# As root in the container: a fleet that runs as a person started it by hand, and the units as
# files beside it, not yet on.
set -eu
kind=$1 kill=$2
R=/opt/rig
chmod -R a+rX $R
install -m 755 $R/agent-fleet $R/herdr $R/wait-then-serve $R/claude /usr/local/bin/
install -D -m 755 $R/claude.py /usr/local/lib/standin/claude
ln -s /usr/bin/python3 /usr/local/lib/standin/node
loginctl enable-linger t
i=0; until [ -S /run/user/1000/bus ]; do i=$((i + 1)); [ $i -lt 100 ] || exit 1; sleep 0.1; done
mkdir -p /etc/rig
printf 'KIND=%s\nKILL=%s\nSESSION=%s\n' "$kind" "$kill" "${RIG_SESSION:-fleet}" >/etc/rig/env
su - t -c "AGENTS=${AGENTS:-10} sh $R/fleet.sh"
sh $R/units.sh "$kind" "$kill"
