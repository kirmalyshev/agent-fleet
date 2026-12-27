#!/bin/sh
# Runs `host-install` and `host-launch` for real, with the CI runner's passwordless sudo (#547).
# Linux: the token is installed root-owned, the launcher drops to this user and the key is
# readable there and refused to a same-uid process outside. macOS: `host-install` refuses
# cleanly and writes nothing. Usage: scripts/host-install-e2e.sh <path to agent-fleet>
set -eu
bin=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
tmp=$(mktemp -d)
trap 'sudo rm -rf "$tmp"; sudo rm -rf /etc/agent-fleet /usr/local/libexec/agent-fleet /etc/systemd/system/agent-fleet-host.service' EXIT INT TERM
me=$(id -un)
printf 'ci-host-token\n' >"$tmp/host.token"
hub=http://127.0.0.1:9

if [ "$(uname -s)" != Linux ]; then
  for pre in "" "sudo"; do
    if out=$($pre "$bin" --hub "$hub" --token-file "$tmp/host.token" host-install --user "$me" 2>&1); then
      echo "host-install should refuse off Linux: $out"; exit 1
    fi
    case $out in *"Linux only"*) ;; *) echo "unexpected refusal: $out"; exit 1;; esac
  done
  [ ! -e /etc/agent-fleet ] || { echo "host-install wrote /etc/agent-fleet"; exit 1; }
  echo "ok: host-install refuses on $(uname -s)"; exit 0
fi

# Refusals first: root, a symlinked token, a missing hub.
if sudo "$bin" --hub "$hub" --token-file "$tmp/host.token" host-install --user root 2>/dev/null; then
  echo "host-install accepted --user root"; exit 1
fi
ln -s "$tmp/host.token" "$tmp/link.token"
if sudo "$bin" --hub "$hub" --token-file "$tmp/link.token" host-install --user "$me" 2>/dev/null; then
  echo "host-install followed a symlink"; exit 1
fi
if sudo "$bin" --token-file "$tmp/host.token" host-install --user "$me" 2>/dev/null; then
  echo "host-install ran without --hub"; exit 1
fi
[ ! -e /etc/agent-fleet/host.token ] || { echo "a refused install left a token"; exit 1; }

sudo "$bin" --hub "$hub" --token-file "$tmp/host.token" host-install --user "$me" -- --session ci
launcher=/usr/local/libexec/agent-fleet/agent-fleet
[ "$(sudo stat -c '%U:%a' /etc/agent-fleet/host.token)" = root:600 ] || { echo "token not root 0600"; exit 1; }
[ "$(sudo stat -c '%U' "$launcher")" = root ] || { echo "launcher not root-owned"; exit 1; }
grep -q -- "--hub \"$hub\" host" /etc/systemd/system/agent-fleet-host.service || { echo "hub not pinned"; exit 1; }
if cat /etc/agent-fleet/host.token 2>/dev/null; then echo "the user can read the sealed token"; exit 1; fi

cat >"$tmp/probe.py" <<'PY'
import ctypes, os, sys, time
libc = ctypes.CDLL(None, use_errno=True)
KEYCTL, = {"x86_64": (250,), "aarch64": (219,)}[os.uname().machine]
def keyctl(*a):
    return libc.syscall(KEYCTL, *a)
if sys.argv[1] == "inside":
    serial = keyctl(10, -3, b"user", b"agent-fleet-host-token", 0)  # SEARCH the session ring
    assert serial > 0, "no key in the launcher's session keyring"
    buf = ctypes.create_string_buffer(256)
    n = keyctl(11, serial, buf, 256)  # READ
    assert buf.raw[:n] == b"ci-host-token", buf.raw[:n]
    print("uid", os.getuid(), "serial", serial, flush=True)
    # The key lasts as long as this process: stay until the outside read is done, 30 s at most.
    for _ in range(300):
        if os.path.exists(sys.argv[2]):
            break
        time.sleep(0.1)
else:
    serial = int(sys.argv[2])
    buf = ctypes.create_string_buffer(256)
    n = keyctl(11, serial, buf, 256)
    print("outside read", n, ctypes.get_errno(), flush=True)
    sys.exit(0 if n < 0 else 1)
PY
chmod 755 "$tmp" "$tmp/probe.py"
sudo "$launcher" host-launch --user "$me" --sealed /etc/agent-fleet/host.token \
  --exe /usr/bin/python3 -- -I "$tmp/probe.py" inside "$tmp/outside.done" >"$tmp/inside.out" 2>"$tmp/inside.err" &
launched=$!
for _ in $(seq 1 50); do grep -q serial "$tmp/inside.out" 2>/dev/null && break; sleep 0.2; done
cat "$tmp/inside.out" "$tmp/inside.err"
grep -q "uid $(id -u) " "$tmp/inside.out" || { echo "the host's user did not receive the key"; exit 1; }
serial=$(sed -n 's/.*serial \([0-9]*\).*/\1/p' "$tmp/inside.out")
python3 -I "$tmp/probe.py" outside "$serial" || { echo "a same-uid process outside read the key"; exit 1; }
# Still there at the read, or a refusal would prove nothing about a key that was gone.
kill -0 "$launched" 2>/dev/null || { echo "the launched process ended before the outside read"; exit 1; }
touch "$tmp/outside.done"
wait "$launched"
echo "ok: sealed token installed, dropped to $me, key readable inside and refused outside"
