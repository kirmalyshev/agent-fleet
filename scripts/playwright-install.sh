#!/bin/bash
# The test browser, run from web/: with no argument Chromium's headless shell, else what the
# arguments of `playwright install` name. It is downloaded from a host that is sometimes slow, which
# made main red with every test green (#1488): two tries, each with its own limit. A browser the
# cache restored is left as it is. Two failures stay a failure.
limit=${PLAYWRIGHT_TRY_SECONDS:-90}
[ $# -gt 0 ] || set -- --only-shell chromium
for try in 1 2; do
  timeout -k 10 "$limit" npx playwright install "$@" && exit 0
  echo "::warning::browser install, try $try of 2: failed, or not done in ${limit} s"
done
exit 1
