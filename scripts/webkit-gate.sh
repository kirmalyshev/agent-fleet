#!/bin/sh
# webkit-gate.sh <runs> <log prefix>, in the merged tree: the board's WebKit tests, which CI runs
# on a push only (#2113), in Playwright's container, the runs side by side. merge-gate.sh calls it
# for a change of the page. It never skips: no Bun, docker or image is a refusal.
set -eu

runs=$1 logs=$2
# A batch blames a PR only for "failed on the merge result": a missing tool is no PR's fault.
not_run() { echo "MERGE GATE: WebKit not run: $*" >&2; exit 1; }

want=$(sed -n 's/.*"packageManager": "bun@\([^"]*\)".*/\1/p' web/package.json)
bun=
for b in "$(command -v bun || true)" "${BUN_INSTALL:-$HOME/.bun}/bin/bun"; do
    if [ -n "$b" ] && [ "$("$b" --version 2>/dev/null)" = "$want" ]; then bun=$b && break; fi
done
[ -n "$bun" ] || not_run "no Bun $want on this host"
(cd web && "$bun" install --frozen-lockfile) >"$logs.install.log" 2>&1 ||
    not_run "bun install failed: $(tail -n 5 "$logs.install.log")"

version=$(sed -n 's/.*"playwright": "\([0-9.]*\)".*/\1/p' web/package.json)
[ -n "$version" ] || not_run "web/package.json pins no playwright version"
image=mcr.microsoft.com/playwright:v$version-noble
command -v docker >/dev/null 2>&1 || not_run "docker is missing on this host"
docker image inspect "$image" >/dev/null 2>&1 ||
    not_run "docker does not answer, or the image is missing: docker pull $image"

# Some of the machine stays free.
cpus=4
[ "$runs" = 1 ] || cpus=2
have=$(getconf _NPROCESSORS_ONLN)
[ "$cpus" -le "$have" ] || cpus=$have

from=$(date +%s)
names=
remove() {
    # shellcheck disable=SC2086
    [ -z "$names" ] || docker rm -f $names >/dev/null 2>&1 || true
}
trap remove EXIT
trap 'exit 130' INT TERM HUP
pids=
i=0
while [ $i -lt "$runs" ]; do
    i=$((i + 1))
    name=webkit-gate-$$-$i
    names="$names $name"
    # The timeout is inside: a gate killed outright leaves a container that still ends.
    docker run --rm --init --pull never --network none --ipc host --cpus "$cpus" --name "$name" \
        --user "$(id -u):$(id -g)" -e HOME=/tmp -e AGENT_FLEET_REQUIRE_WEBKIT=1 \
        -v "$(pwd -P):/work" -w /work/web "$image" timeout 600 node test/shards.ts webkit \
        </dev/null >"$logs.$i.log" 2>&1 &
    pids="$pids $!"
done
failed=
tests=
i=0
for pid in $pids; do
    i=$((i + 1))
    rc=0
    wait "$pid" || rc=$?
    # An exit of 0 with no test run is not a pass.
    if [ "$rc" = 0 ] && grep -q '^ℹ pass [1-9]' "$logs.$i.log"; then
        rm -f "$logs.$i.log"
    else
        failed="$failed $i"
        # file:line and name of each failed test, for the refusal line.
        tests="$tests$(awk '/^test at / { at = $3; sub(/:[0-9]+$/, "", at); next }
            at != "" && /^✖ / { sub(/^✖ /, ""); sub(/ \([0-9.]+ms\)$/, ""); print at " " $0; at = "" }' "$logs.$i.log")
"
        echo "WebKit run $i: exit $rc$([ "$rc" != 124 ] || echo ', timed out after 600 s')" >&2
        grep -E '^ℹ (pass|fail)|^✖|Error' "$logs.$i.log" | head -n 20 >&2 || tail -n 20 "$logs.$i.log" >&2
        echo "the whole output: $logs.$i.log" >&2
    fi
done
took=$(($(date +%s) - from))
[ -z "$failed" ] || {
    named=$(printf %s "$tests" | sort -u | sed '/^$/d' | paste -sd ';' -)
    echo "MERGE GATE: the WebKit tests failed on the merge result: run(s)$failed of $runs, ${took}s: ${named:-no failed test named}" >&2
    exit 1
}
rm -f "$logs.install.log"
echo "$(date -u +%T) merge gate: WebKit passed $runs of $runs run(s) in ${took}s"
