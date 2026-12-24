#!/bin/sh
# Clippy for the Mac target, on Linux: a PR takes no Mac, and an import only Linux uses turned
# main red (#1751). Catches what compiles, not what runs.
set -eu
target=x86_64-apple-darwin
stub=$(mktemp -d)
trap 'rm -rf "$stub"' EXIT INT TERM
# Check only: nothing of the C in ring and sqlite is linked or shipped, so empty files do for it.
cat >"$stub/cc" <<'CC'
#!/bin/sh
out=
for a; do [ "${p:-}" != -o ] || out=$a; p=$a; done
[ -z "$out" ] || : >"$out"
CC
cat >"$stub/ar" <<'AR'
#!/bin/sh
for a; do case $a in *.a) : >"$a" ;; esac; done
AR
chmod +x "$stub/cc" "$stub/ar"
rustup target add "$target"
CC_x86_64_apple_darwin="$stub/cc" AR_x86_64_apple_darwin="$stub/ar" \
  cargo clippy --all-targets --target "$target" -- -D warnings
