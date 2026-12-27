# Stand-in agent at #2228's score 500; its command, and all below it, at 800.
import subprocess, sys, time
def score(n): open("/proc/self/oom_score_adj", "w").write(str(n))
score(500)
x = bytearray(150 << 20); x[::4096] = b"1" * len(x[::4096])
if sys.argv[1] == "runaway":
    time.sleep(3)
    subprocess.Popen([sys.executable, "-S", "/opt/q2/level.py"], preexec_fn=lambda: score(800),
                     stderr=subprocess.DEVNULL)
time.sleep(100000)
