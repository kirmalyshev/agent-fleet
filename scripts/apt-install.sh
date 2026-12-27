#!/bin/bash
# apt-install.sh <package>...: the system packages of a job, on a Linux runner. A slow mirror once
# made main red with everything installed 15 s after a download of 4.5 min: the download is apart
# from the install, in three tries, each with a limit of its own. What one try fetched is kept, so
# the next goes on from there. The second and third ask the other mirror. The limit runs as root,
# as `apt-get` does, and `cat` waits for what outlived it, as in playwright-install.sh (#1859).
limit=${APT_TRY_SECONDS:-150}
for try in 1 2 3; do
    echo "packages: download, try $try of 3"
    [ $try != 2 ] || sudo sed -i 's/azure\.archive\.ubuntu\.com/archive.ubuntu.com/g' /etc/apt/apt-mirrors.txt
    sudo timeout -k 10 "$limit" sh -c \
        'apt-get update && apt-get install -y --no-install-recommends --download-only "$@"' sh "$@" 2>&1 | cat
    [ "${PIPESTATUS[0]}" = 0 ] && break
    echo "::warning::packages, download try $try of 3: failed, or not done in ${limit} s"
    [ $try != 3 ] || exit 1
done
sudo apt-get install -y --no-install-recommends "$@"
