#!/bin/sh
# Builds the pinned tmux into `$1/tmux`, for CI's second run of the live tmux tests (#1867): the
# runner's distribution has an older one, and from 3.7 tmux changes the bytes a paste brings.
# Does nothing when `$1/tmux` is there already (CI's cache). Needs a compiler, pkg-config, the
# headers of libevent and ncurses, and yacc.
set -eu
version=3.8a
sha256=fabf29af2d69e2760f3d07aed912f281907290a25ec4459e31e4b8cff154d0c9
out=$1
[ -x "$out/tmux" ] && exit 0
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
tar=tmux-$version.tar.gz
curl -sSfL --retry 3 -o "$build/$tar" "https://github.com/tmux/tmux/releases/download/$version/$tar"
echo "$sha256  $build/$tar" | sha256sum -c - >/dev/null
tar xzf "$build/$tar" -C "$build"
cd "$build/tmux-$version"
./configure >configure.log || { cat configure.log; exit 1; }
make -j4 >make.log || { cat make.log; exit 1; }
mkdir -p "$out"
cp tmux "$out/tmux"
