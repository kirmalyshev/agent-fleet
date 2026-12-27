# Stand-in for an agent program that runs its commands as Claude does: a shell of its own
# process group that sources CLAUDE_ENV_FILE and then evals the command.
import os, signal, statistics, subprocess, sys, time
scene, name = sys.argv[1], sys.argv[2]
try: open("/proc/self/oom_score_adj", "w").write("500")
except OSError: pass
ENV, PLAIN = f"/tmp/env-{name}.sh", "/opt/d/plain.sh"
log = open(f"/tmp/{scene}-{name}.log", "w", buffering=1)
def say(*a): print("   ", *a, file=log)
def start(cmd, env=ENV, quiet=False):
    out = subprocess.DEVNULL if quiet else subprocess.PIPE
    return subprocess.Popen(["bash", "-c", '. "$0"; eval "$1"', env, cmd], start_new_session=True,
                            stdin=subprocess.PIPE, stdout=out, stderr=out)
def run(cmd, env=ENV, input=None, timeout=60):
    t = time.monotonic(); p = start(cmd, env)
    try: o, e = p.communicate(input, timeout); rc = p.returncode
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL); o, e = p.communicate(); rc = "timeout-killed"
    return rc, (o or b"").decode().strip(), (e or b"").decode().strip(), (time.monotonic() - t) * 1000
def units(): return subprocess.run("XDG_RUNTIME_DIR=/run/user/1000 systemctl --user list-units --all --plain --no-legend 'afc-*' | awk '{print $1, $3}'", shell=True, capture_output=True, text=True).stdout.split("\n")[:-1]
HOLD = "python3 -S -c 'import time; x=bytearray({}<<20); x[::4096]=b\"1\"*len(x[::4096]); time.sleep(600)'"
RUNAWAY = "for i in 1 2 3 4 5 6 7 8; do while :; do python3 -S /opt/d/level.py 2>/dev/null; sleep 0.2; done & done; wait"
def alive(p): return "alive" if p.poll() is None else f"ENDED rc={p.returncode}"

if scene == "move":
    rc, o, e, ms = run("cat /proc/self/cgroup /proc/self/oom_score_adj; true")
    say("agent in", open("/proc/self/cgroup").read().strip()[3:]); say("command rc", rc, "|", o.replace("\n", " | "), e)
elif scene == "shape":
    say("exit 7 ->", run("exit 7")[0]); say("stdin ->", run("cat", input=b"a b 'c'\n$d")[1].replace("\n", "\\n"))
    say("quoting ->", run("echo \"$HOME\" 'x  y' | tr a-z A-Z")[1])
    rc = run("sleep 30", timeout=1)[0]; say("timeout ->", rc, "left of it:", subprocess.run("pgrep -fxc 'sleep 30'", shell=True, capture_output=True, text=True).stdout.strip())
    p = start("sleep 30"); time.sleep(1); os.killpg(p.pid, signal.SIGINT); p.wait(5); say("ctrl-c (SIGINT to the group) -> rc", p.returncode)
    for env, label in ((PLAIN, "without"), (ENV, "with")):
        ms = sorted(run("true", env=env)[3] for _ in range(100)); say(f"100 commands {label} a scope: median {statistics.median(ms):.1f} ms, max {ms[-1]:.1f} ms")
    time.sleep(1); say("scopes left after all of them:", units())
    p = start("sleep 40 >/dev/null 2>&1 & echo started", quiet=True); p.wait(); time.sleep(1); say("after a command that left a background process:", units())
elif scene in ("runaway", "runaway_capped"):
    server = start(HOLD.format(200), quiet=True); other = start(HOLD.format(100), quiet=True); time.sleep(3)
    if scene == "runaway_capped": ENV2 = ENV.replace(".sh", "-capped.sh")
    else: ENV2 = ENV
    r = start(RUNAWAY, env=ENV2, quiet=True); time.sleep(20)
    say("runaway command:", alive(r), "| background server (200M):", alive(server), "| other command (100M):", alive(other))
    say("next command ->", run("echo ok")[:2]); say("scopes:", units())
    for p in (r, server, other):
        if p.poll() is None: os.killpg(p.pid, signal.SIGKILL)
elif scene == "many":
    ps = [start(HOLD.format(130), quiet=True) or None for _ in range(0)]
    for i in range(6): ps.append(start(HOLD.format(130), quiet=True)); time.sleep(2)
    time.sleep(3); say("six commands of 130M under 600M, in order of start:", [alive(p) for p in ps])
    for p in ps:
        if p.poll() is None: os.killpg(p.pid, signal.SIGKILL)
elif scene in ("forks", "forks_capped"):
    env2 = ENV if scene == "forks" else ENV.replace(".sh", "-capped.sh")
    chain = "f() { sleep 300 & while :; do sh -c 'sleep 300' & sleep 0.05; done; }; f"
    r = start(chain, env=env2, quiet=True); time.sleep(12)
    cg = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/af.slice/af-%s.slice" % name
    say("tasks in the slice:", open(cg + "/pids.current").read().strip(), "of", open(cg + "/pids.max").read().strip(), "| the chain:", alive(r))
    rc, o, e, ms = run("ls / | head -1", timeout=20); say("next command of the same agent -> rc", rc, "out", repr(o), "err", e[-90:])
    time.sleep(10); say("10 s later tasks:", open(cg + "/pids.current").read().strip(), "| the chain:", alive(r))
    os.killpg(r.pid, signal.SIGKILL); time.sleep(1); say("after its process group got SIGKILL:", open(cg + "/pids.current").read().strip())
elif scene == "long":
    p = start("echo before; sleep 25; echo after")
    o, e = p.communicate(); say("the command: rc", p.returncode, "stdout", repr(o.decode()), "stderr", e.decode().strip()[-100:])
    rc, o, e, ms = run("cat /proc/self/cgroup"); say(f"next command: rc {rc} in {ms:.0f} ms, group {o[3:]} {e}")
    cg = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/af.slice/af-%s.slice/memory.max" % name
    say("its slice's memory.max:", open(cg).read().strip() if os.path.exists(cg) else "no such group")
    probe = "XDG_RUNTIME_DIR=/run/user/1000 busctl --user --timeout=1 call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager StartTransientUnit 'ssa(sv)a(sa(sv))' probe-$$.scope fail 2 PIDs au 1 $$ Slice s af-%s.slice 0" % name
    rc, o, e, ms = run(probe, env=PLAIN); say("the same call by hand: rc", rc, o[:80], e[-160:])
    say("the agent is alive")
elif scene == "nomanager":
    for i in (1, 2, 3):
        rc, o, e, ms = run("echo ran"); say(f"command {i}: rc {rc} '{o}' in {ms:.0f} ms; stderr: {e!r}")
elif scene == "cost":
    for env, label in ((PLAIN, "without"), (ENV, "with"), (PLAIN, "without"), (ENV, "with")):
        ms = sorted(run("true", env=env)[3] for _ in range(100)); say(f"100 commands {label} a scope: median {statistics.median(ms):.1f} ms, worst {ms[-1]:.1f} ms")
    time.sleep(1); say("scopes left after them:", units())
elif scene == "told":
    cg = "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/af.slice/af-%s.slice" % name
    count = lambda: dict(l.split() for l in open(cg + "/memory.events"))["oom_group_kill"]
    run("true"); before = count()
    rc, o, e, ms = run("echo started; python3 -S -c 'x=bytearray(400<<20); x[::4096]=b\"1\"*len(x[::4096])'; echo after", env=ENV.replace(".sh", "-capped.sh"))
    say("the agent sees: rc", rc, "stdout", repr(o), "stderr", repr(e[-200:]))
    say("after it, from outside the scope: slice's oom_group_kill", before, "->", count())
elif scene == "detached":
    rc = run("setsid nohup sleep 300 >/dev/null 2>&1 & echo ok")[0]; time.sleep(2)
    pid = subprocess.run("pgrep -fx 'sleep 300' | head -1", shell=True, capture_output=True, text=True).stdout.strip()
    where = lambda: open(f"/proc/{pid}/cgroup").read().strip().rsplit("/", 2)[-2:] if os.path.exists(f"/proc/{pid}/cgroup") else "DEAD"
    say("a setsid job after its command ended: alive in", where())
    run("echo $$; sleep 600", timeout=1); time.sleep(1); say("after another command's timeout:", where() != "DEAD")
    say("with a runaway beside it in its own scope, capped ...")
    run("python3 -S -c 'x=bytearray(400<<20); x[::4096]=b\"1\"*len(x[::4096])'", env=ENV.replace(".sh", "-capped.sh")); say("  still alive:", where() != "DEAD")
    open(f"/tmp/detached.pid", "w").write(pid)
elif scene == "neighbour_runaway":
    r = start(RUNAWAY, env=ENV.replace(".sh", "-capped.sh"), quiet=True); time.sleep(20); say("20 s after its start, the runaway:", alive(r))
elif scene == "proof":
    C = ENV.replace(".sh", "-capped.sh")
    BIG = "python3 -S -c 'x=bytearray(400<<20); x[::4096]=b\"1\"*len(x[::4096]); import time; time.sleep(600)'"
    CHAIN = "while :; do python3 -S /opt/d/level.py 2>/dev/null; sleep 0.2; done"
    for label, cmd in (("(a) one process of 400M", BIG), ("(b) a chain of 60M processes", CHAIN)):
        for i in range(1, 6):
            server = start(HOLD.format(200), env=C, quiet=True); time.sleep(3)
            r = start(cmd, env=C, quiet=True); t = time.monotonic()
            while r.poll() is None and time.monotonic() - t < 40: time.sleep(0.5)
            time.sleep(2)
            say(f"{label}, run {i}: runaway {alive(r)} after {time.monotonic()-t:.0f}s | server {alive(server)}")
            for p in (r, server):
                if p.poll() is None: os.killpg(p.pid, signal.SIGKILL); p.wait()
            time.sleep(2)
    for i in range(1, 6):
        server = start(HOLD.format(200), env=C, quiet=True); time.sleep(3)
        a = start(HOLD.format(220), env=C, quiet=True); time.sleep(3)
        b = start(HOLD.format(220), env=C, quiet=True); time.sleep(6)
        say(f"two honest commands of 220M, run {i}: first {alive(a)} | second {alive(b)} | server {alive(server)}")
        for p in (a, b, server):
            if p.poll() is None: os.killpg(p.pid, signal.SIGKILL); p.wait()
        time.sleep(2)
elif scene == "neighbour":
    say("second agent's steps", run("python3 -S /opt/d/spin.py", timeout=90)[1])
elif scene == "hog":
    start(RUNAWAY, quiet=True).wait(); say("runaway ended")
    time.sleep(600)
say("done")
