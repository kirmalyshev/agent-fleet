#!/usr/bin/env python3
"""Live proof for #1416: a merge gate outlives a restart of the host service.

Run on a Linux machine with a user systemd:  scripts/proof-1416.py <agent-fleet binary>
Build the binary in a detached worktree (`git worktree add --detach`), so the throwaway
host cannot update itself. Nothing real is touched: a throwaway hub on a spare port, a
data, config, HOME and temp directory under $TMPDIR (else /tmp), a throwaway repository,
stubs for gh, herdr, docker and cargo, and a transient user service for the host. All of it is
removed at the end.

The throwaway host must not clean up this machine: it gets an empty environment but for what is
set here (so HOME, caches, herdr and Claude paths are all the fake ones), its own scratch root
in place of /tmp/claude-<uid> (which also keeps it off the rest of /tmp), and a herdr socket that does not exist. Every host scan asks
herdr first and stops there, so no disk sweep, floor pass or process reaper can run. The sweep
is marked as just run besides.

A  restart the host's service while the gate runs: the new host adopts the job and the
   merge is answered ok, the gate having run once.
B  kill the job: the merge is answered as lost, and the gate is not run again.
"""

import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime, timezone

SLEEP = 60
# A host's disk floor pass starts under 10 GB free.
MIN_FREE_GB = int(os.environ.get("PROOF_MIN_FREE_GB", "11"))
PROJECT, FAKE_HOST, HOST = "proof", "proofagents", "proofhost"
LEAD, IMPL = f"agent:{FAKE_HOST}/s/lead", f"agent:{FAKE_HOST}/s/impl"
UNIT = f"proof-1416-host-{os.getpid()}"

GH_STUB = r"""#!/usr/bin/env python3
import json, os, sys
root = os.environ["PROOF_ROOT"]
prs = json.load(open(os.path.join(root, "prs.json")))
a = sys.argv[1:]
joined = " ".join(a)
def merged(n):
    return os.path.exists(os.path.join(root, "merged-" + n))
if a[:2] == ["pr", "view"]:
    n = a[2]
    out = {"number": int(n), "state": "MERGED" if merged(n) else "OPEN",
        "headRefOid": prs[n], "baseRefName": "main", "mergeable": "MERGEABLE",
        "mergeCommit": {"oid": prs[n]} if merged(n) else None, "isDraft": False}
    flt = next((a[i + 1] for i, x in enumerate(a[:-1]) if x in ("-q", "--jq")), None)
    if flt is None:
        print(json.dumps(out))
    elif flt[:1] == "." and flt[1:] in out:
        # As gh: a string raw, anything else as JSON.
        v = out[flt[1:]]
        print(v if isinstance(v, str) else json.dumps(v))
    else:
        sys.exit("fake gh: unhandled filter " + flt)
elif a[:2] == ["pr", "merge"]:
    open(os.path.join(root, "merged-" + a[2]), "w").close()
elif a[:2] in (["pr", "checks"], ["pr", "list"]):
    print("[]")
elif "contents/.agent-fleet/fleet.toml" in joined:
    print('[merge]\ngate = "gate.sh"\nhost = "proofhost"\nup_to_date = false')
elif "/pulls/" in joined:
    pass
else:
    print("{}")
"""


SSH_STUB = r"""#!/bin/sh
# The remote command is the last argument: git-upload-pack 'o/r.git' or git-receive-pack.
for last; do :; done
verb=${last%% *}
exec git "${verb#git-}" "$PROOF_ROOT/origin.git"
"""


def script(path, text):
    with open(path, "w") as f:
        f.write(text)
    os.chmod(path, 0o755)
    return path


def setup_repo(exe, env, root, runs):
    """The throwaway repository `o/r`, connected to the throwaway config (`repo add`): the
    merge job takes its checkout from there. Returns the checkout and the two PRs' heads."""
    origin, repo = os.path.join(root, "origin.git"), os.path.join(root, "repo")
    env["GIT_SSH_COMMAND"] = script(os.path.join(root, "bin", "ssh"), SSH_STUB)
    env["GIT_SSH_VARIANT"] = "simple"

    def git(*args):
        return sh("git", "-C", repo, *args, env=env, quiet=True)

    sh("git", "init", "-q", "--bare", "-b", "main", origin, env=env, quiet=True)
    sh("git", "clone", "-q", origin, repo, env=env, quiet=True)
    # A GitHub URL: `repo add` and the merge job take no other origin for `o/r`.
    git("remote", "set-url", "origin", "git@github.com:o/r.git")
    script(os.path.join(repo, "gate.sh"),
           f'#!/bin/sh\necho "$AGENT_FLEET_MERGE_PR" >> {runs}\nsleep {SLEEP}\necho "MERGE GATE: done"\n')
    git("add", "gate.sh")
    git("commit", "-qm", "gate")
    git("push", "-q", "origin", "HEAD:main")
    heads = {}
    for n in ("1", "2"):
        git("checkout", "-qb", f"pr{n}", "main")
        git("commit", "-qm", f"pr {n}", "--allow-empty")
        git("push", "-q", "origin", f"pr{n}", f"pr{n}:refs/pull/{n}/head")
        heads[n] = git("rev-parse", "HEAD")
    git("checkout", "-q", "main")
    sh(exe, "init", env=env)
    sh(exe, "repo", "add", "o/r", repo, env=env)
    with open(os.path.join(root, "prs.json"), "w") as f:
        json.dump(heads, f)
    return repo, heads


def say(text):
    print(f"--- {datetime.now(timezone.utc):%H:%M:%S} {text}", flush=True)


def sh(*cmd, env=None, cwd=None, check=True, quiet=False):
    r = subprocess.run(cmd, env=env, cwd=cwd, capture_output=True, text=True, timeout=120)
    if not quiet:
        print(f"$ {' '.join(cmd)}\n{r.stdout}{r.stderr}".rstrip(), flush=True)
    if check and r.returncode != 0:
        raise SystemExit(f"FAIL: exit {r.returncode}: {' '.join(cmd)}\n{r.stdout}{r.stderr}")
    return r.stdout.strip()


def ulid():
    alphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"
    n = (int(time.time() * 1000) << 80) | int.from_bytes(os.urandom(10), "big")
    return "".join(alphabet[(n >> (5 * i)) & 31] for i in range(25, -1, -1))


def wait_for(what, probe, seconds=90):
    end = time.time() + seconds
    while time.time() < end:
        got = probe()
        if got:
            return got
        time.sleep(0.5)
    raise SystemExit(f"FAIL: no {what} after {seconds} s")


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except FileNotFoundError:
        return False


def main():
    if len(sys.argv) != 2 or not sys.platform.startswith("linux"):
        raise SystemExit(__doc__)
    exe = os.path.realpath(sys.argv[1])
    with open(exe, "rb") as f:
        if b"AGENT_FLEET_SCRATCH_ROOT" not in f.read():
            raise SystemExit(f"{exe} cannot move its scratch root; not run")
    tree = os.path.dirname(os.path.dirname(os.path.dirname(exe)))
    branch = subprocess.run(["git", "-C", tree, "symbolic-ref", "-q", "--short", "HEAD"],
                            capture_output=True, text=True).stdout.strip()
    if branch == "main":
        raise SystemExit(f"{tree} is on main: the host could update itself; build in a detached worktree")
    # Named, not left to tempfile: it falls back to /tmp without a word when TMPDIR is missing.
    base = os.path.realpath(os.environ.get("TMPDIR") or "/tmp")
    os.makedirs(base, exist_ok=True)
    for where in (base, os.path.dirname(os.path.dirname(exe))):
        free = shutil.disk_usage(where).free >> 30
        print(f"{where}: {free} GB free", flush=True)
        if free < MIN_FREE_GB:
            raise SystemExit(f"under {MIN_FREE_GB} GB free on {where}; not run")

    root = tempfile.mkdtemp(prefix="proof-1416-", dir=base)
    bin_dir, home, data, config, tmp, scratch = (
        os.path.join(root, d) for d in ("bin", "home", "data", "config", "tmp", "scratch"))
    for d in (bin_dir, home, data, config, tmp, scratch):
        os.mkdir(d)
    # Every sweep timer as if it had just fired, so none is due while this runs.
    swept = int(time.time())
    last_sweep = os.path.join(data, "sweep-last.json")
    with open(last_sweep, "w") as f:
        json.dump({"pressure": swept, "daily": swept, "clean": swept}, f)

    gh = script(os.path.join(bin_dir, "gh"), GH_STUB)
    for name in ("herdr", "docker", "cargo"):
        script(os.path.join(bin_dir, name), "#!/bin/sh\nexit 1\n")

    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    hub_url = f"http://127.0.0.1:{port}"
    env = {
        "PATH": f"{bin_dir}:/usr/local/bin:/usr/bin:/bin",
        "HOME": home,
        "TMPDIR": tmp,
        "AGENT_FLEET_SCRATCH_ROOT": scratch,
        "SHELL": "/bin/false",
        "PROOF_ROOT": root,
        "AGENT_FLEET_HOME": data,
        "AGENT_FLEET_CONFIG_DIR": config,
        "AGENT_FLEET_HUB": hub_url,
        "AGENT_FLEET_GH": gh,
        "AGENT_FLEET_PROJECT": PROJECT,
        "AGENT_FLEET_HOST": HOST,
        "GIT_AUTHOR_NAME": "proof", "GIT_AUTHOR_EMAIL": "proof@example.invalid",
        "GIT_COMMITTER_NAME": "proof", "GIT_COMMITTER_EMAIL": "proof@example.invalid",
    }
    for k in ("XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"):
        if k in os.environ:
            env[k] = os.environ[k]

    runs = os.path.join(root, "gate.runs")
    repo, heads = setup_repo(exe, env, root, runs)

    hub_log = open(os.path.join(root, "hub.log"), "w")
    hub = subprocess.Popen([exe, "hub", "--listen", f"127.0.0.1:{port}"], env=env,
                           stdout=hub_log, stderr=hub_log)
    started = False

    def runs_of(n):
        if not os.path.exists(runs):
            return 0
        return open(runs).read().split().count(f"o/r#{n}")

    def owner():
        jobs = os.path.join(data, "jobs")
        for d in os.listdir(jobs) if os.path.isdir(jobs) else []:
            path, done = os.path.join(jobs, d, "owner.json"), os.path.join(jobs, d, "result.json")
            if os.path.exists(path) and not os.path.exists(done):
                return json.load(open(path))["pid"]
        return None

    def main_pid():
        return sh("systemctl", "--user", "show", "-p", "MainPID", "--value", UNIT, quiet=True)

    def log():
        return sh("journalctl", "--user", "-u", UNIT, "--no-pager", "-o", "cat", quiet=True)

    def journal():
        sh("journalctl", "--user", "-u", UNIT, "--no-pager", "-o", "cat", "-n", "40", check=False)

    def merge(n):
        # Asked from another host name, so the merge goes to the host under test.
        cmd = [exe, "--host-name", FAKE_HOST, "--as", LEAD, "merge", f"o/r#{n}", heads[n], "--skip-review", "proof"]
        print(f"$ {' '.join(cmd)}   (in the background)", flush=True)
        return subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def answered(p):
        out = p.communicate(timeout=SLEEP + 120)[0]
        print(f"{out.rstrip()}\n[merge exit {p.returncode}]", flush=True)
        return out, p.returncode

    try:
        token = wait_for("hub token", lambda: os.path.exists(os.path.join(data, "token"))
                         and open(os.path.join(data, "token")).read().strip())

        def post(agent):
            event = {"id": ulid(), "v": 1, "ts": datetime.now(timezone.utc).isoformat(),
                     "actor": {"kind": "host", "id": f"host:{FAKE_HOST}"}, "project": PROJECT,
                     "type": "agent.up",
                     "data": {"agent": agent, "host": FAKE_HOST, "state": "working"}}
            req = urllib.request.Request(f"{hub_url}/events", data=json.dumps(event).encode(),
                                         headers={"Authorization": f"Bearer {token}",
                                                  "Content-Type": "application/json"})
            urllib.request.urlopen(req, timeout=10).read()

        def up():
            try:
                post(LEAD)
                return True
            except urllib.error.URLError as e:
                if isinstance(e, urllib.error.HTTPError):
                    raise SystemExit(f"FAIL: the hub refused agent.up: {e.read().decode()}")
                return False

        wait_for("hub", up)
        post(IMPL)
        sh(exe, "--as", LEAD, "role", LEAD, "root-coordinator", env=env)

        # `env -i`: nothing of the user manager's environment reaches the host.
        only = [f"{k}={v}" for k, v in env.items()]
        sh("systemd-run", "--user", f"--unit={UNIT}", "--", "/usr/bin/env", "-i", *only,
           exe, "host", "--session", "proof", f"--repo=o/r={repo}",
           f"--herdr-socket={os.path.join(root, 'no-herdr.sock')}")
        started = True
        wait_for("host's own scratch root in its log",
                 lambda: f"agent-fleet host: scratch root {scratch}\n" in log() + "\n", 30)
        wait_for("scan stopped at the missing herdr", lambda: "agent-fleet host: scan:" in log(), 60)
        sh("systemctl", "--user", "is-active", UNIT)

        for n in ("1", "2"):
            sh(exe, "--as", IMPL, "tell", LEAD, "READY", f"o/r#{n}", f"head {heads[n]}", env=env)
            sh(exe, "--as", LEAD, "verdict", f"o/r#{n}", "READY", heads[n], env=env)

        say("A: restart the host's service while the gate runs")
        p = merge("1")
        pid = wait_for("running job", owner)
        wait_for("gate", lambda: runs_of("1"))
        say(f"job pid {pid}, host pid {main_pid()}, its cgroup:")
        sh("cat", f"/proc/{pid}/cgroup")
        before = main_pid()
        sh("systemctl", "--user", "restart", UNIT)
        after = wait_for("new host pid", lambda: main_pid() not in ("0", before) and main_pid())
        say(f"host pid {before} -> {after}; job {pid} alive: {alive(pid)}")
        if not alive(pid):
            raise SystemExit("FAIL: the restart killed the job")
        out, code = answered(p)
        say(f"gate runs of o/r#1: {runs_of('1')}")
        if code != 0 or runs_of("1") != 1:
            raise SystemExit("FAIL: A: the new host did not report the adopted gate's result")

        say("B: kill the job")
        p = merge("2")
        pid = wait_for("running job", owner)
        wait_for("gate", lambda: runs_of("2"))
        say(f"kill -9 {pid} (the job's process group)")
        os.killpg(pid, signal.SIGKILL)
        out, code = answered(p)
        sh("systemctl", "--user", "restart", UNIT)
        time.sleep(20)
        say(f"gate runs of o/r#2 after another restart: {runs_of('2')}")
        if code == 0 or "without a result" not in out or runs_of("2") != 1:
            raise SystemExit("FAIL: B: the lost job was not reported once and left alone")
        if json.load(open(last_sweep)).get("daily") != swept:
            raise SystemExit("FAIL: the throwaway host ran a disk sweep; see its journal above")
        say("PASS: A adopted and reported; B reported lost, not re-run")
    except BaseException:
        if started:
            journal()
        raise
    finally:
        if started:
            journal()
            sh("systemctl", "--user", "stop", UNIT, check=False)
            sh("systemctl", "--user", "reset-failed", UNIT, check=False, quiet=True)
        hub.terminate()
        hub.wait(timeout=20)
        # The gates' own process groups may still sleep; they are this run's.
        for d in os.listdir("/proc"):
            if d.isdigit():
                try:
                    if os.readlink(f"/proc/{d}/cwd").startswith(root):
                        os.kill(int(d), signal.SIGKILL)
                except OSError:
                    pass
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    main()
