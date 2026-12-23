#!/bin/bash
# TEMPORARY (#1367): times lsof variants on the runner while the tests run.
now() { perl -MTime::HiRes=time -e 'printf "%.2f", time'; }
one() { # label, flags...
  label=$1; shift
  t=$(now)
  /usr/sbin/lsof "$@" > /tmp/lsof.out 2>/tmp/lsof.err &
  pid=$!
  ( sleep 12; kill -0 $pid 2>/dev/null && { echo "--- sample of slow $label"; sudo sample $pid 2 2>/dev/null | sed -n '/Call graph/,/Total number/p' | head -60; sudo lsof -nP -p $pid | tail -8; } ) &
  w=$!
  wait $pid; rc=$?
  d=$(echo "$(now) - $t" | bc)
  pkill -P $w sleep 2>/dev/null; wait $w 2>/dev/null
  echo "LSOF $label secs=$d rc=$rc lines=$(wc -l </tmp/lsof.out | tr -d ' ') sockets=$(grep -cE '^n.*(->|:[a-z0-9]+$)' /tmp/lsof.out) procs=$(grep -c '^p' /tmp/lsof.out) load=$(sysctl -n vm.loadavg | tr -d '{}' | awk '{print $1}')"
}
while :; do
  one current -w -Fpn
  one nP -n -P -w -Fpn
  one nPb -n -P -b -w -Fpn
  one current-nosock -w -Fpn -d '^0-999999'
  sleep 5
done
