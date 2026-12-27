# The incident's shape: each level holds memory and starts the next, and never stops asking.
import subprocess, sys, time
x = bytearray(60 << 20); x[::4096] = b"1" * len(x[::4096])
while True:
    try: subprocess.run(["sh", "-c", 'exec python3 -S "$0"', sys.argv[0]])
    except OSError: pass
    time.sleep(0.2)
