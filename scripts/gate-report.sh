#!/bin/sh
# What a failed step of merge-gate.sh says, from that step's whole output in the file $1 (#1760):
# the failed tests' names, then the first 40 lines of each one's message. A step that names no
# test (a compile error, a crash) gives its first error, else its last lines.
# The whole report stays under 3000 bytes: `agent-fleet merge` shows the last 4 KiB of the gate's
# output. Names come first, so a long message is what gets cut.
set -eu

awk '
    { last[NR % 40] = $0 }
    /^---- .* (stdout|stderr) ----$/ { n++; name[n] = $2; keep = 1; lines = 0; next }
    /^failures:$/ || /^test result:/ { keep = 0 }
    keep && lines < 40 && NF { msg[n] = msg[n] $0 "\n"; lines++ }
    /^error/ && !err { err = 1 }
    err && err <= 40 { first = first $0 "\n"; err++ }
    END {
        for (i = 1; i <= n; i++) print "failed test: " name[i]
        for (i = 1; i <= n; i++) printf "---- %s\n%s", name[i], msg[i]
        if (n) exit
        if (err) printf "%s", first
        else for (i = NR - 39; i <= NR; i++) if (i > 0) print last[i % 40]
    }
' "${1:?usage: gate-report.sh <log>}" | head -c 3000
echo
