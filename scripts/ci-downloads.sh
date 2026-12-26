#!/bin/sh
# What a release build fetches before it builds, tried three times (#2003): the standard library
# of the target and the crates of Cargo.lock. A dropped download then costs no release.
set -u
target=${1:?usage: ci-downloads.sh <target>}
for try in 1 2 3; do
  rustup target add "$target" && cargo fetch --locked && exit 0
  [ "$try" = 3 ] || sleep "${WAIT:-30}"
done
echo "::error::the downloads for $target failed three times"
exit 1
