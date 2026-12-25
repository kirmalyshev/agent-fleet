#!/bin/bash
# The test browser, run from web/: with no argument Chromium's headless shell, else what the
# arguments of `playwright install` name. It is downloaded from a host that is sometimes slow, which
# made main red with every test green (#1488): two tries, each with its own limit. A browser the
# cache restored is left as it is. Two failures stay a failure.
#
# `--with-deps` installs system packages with an `apt-get` run as root, which `timeout` cannot stop:
# it goes on, holds dpkg's lock and fails a second try started at once (#1859). `cat` ends only when
# every process that holds the try's output is gone, so the next try finds that work done. The
# step's own time limit bounds the wait.
limit=${PLAYWRIGHT_TRY_SECONDS:-90}
[ $# -gt 0 ] || set -- --only-shell chromium
for try in 1 2; do
  timeout -k 10 "$limit" bun run --bun playwright install "$@" 2>&1 | cat
  [ "${PIPESTATUS[0]}" = 0 ] && exit 0
  echo "::warning::browser install, try $try of 2: failed, or not done in ${limit} s"
done
exit 1
