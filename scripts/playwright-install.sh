#!/bin/bash
# The test browser, run from web/: with no argument Chromium's headless shell, else what the
# arguments of `playwright install` name. It is downloaded from a host that is sometimes slow, which
# made main red with every test green (#1488): two tries, each with its own limit. A browser the
# cache restored is left as it is. Two failures stay a failure.
#
# `--with-deps` first installs system packages with `apt-get`, which runs as root: the limit is run
# as root too, or it ends nothing and no second try ever starts (a slow mirror, 135 kB/s). The
# second try asks the other mirror. `cat` ends only when every process that holds a try's output
# is gone, so a child that outlived its limit is waited for, not met head on (#1859). The step's
# own time limit bounds the wait. Only installs here, never a test: a try is run again.
limit=${PLAYWRIGHT_TRY_SECONDS:-90}
[ $# -gt 0 ] || set -- --only-shell chromium
if [ "$1" = --with-deps ]; then
    shift
    for try in 1 2; do
        echo "browser packages: try $try of 2"
        if [ $try = 2 ]; then
            sudo sed -i 's/azure\.archive\.ubuntu\.com/archive.ubuntu.com/g' /etc/apt/apt-mirrors.txt
            sudo dpkg --configure -a
        fi
        sudo env "PATH=$PATH" timeout -k 10 "$limit" bun run --bun playwright install-deps "$@" 2>&1 | cat
        [ "${PIPESTATUS[0]}" = 0 ] && break
        echo "::warning::browser packages, try $try of 2: failed, or not done in ${limit} s"
        [ $try = 1 ] || exit 1
    done
fi
for try in 1 2; do
    echo "browser download: try $try of 2"
    timeout -k 10 "$limit" bun run --bun playwright install "$@" 2>&1 | cat
    [ "${PIPESTATUS[0]}" = 0 ] && exit 0
    echo "::warning::browser download, try $try of 2: failed, or not done in ${limit} s"
done
exit 1
