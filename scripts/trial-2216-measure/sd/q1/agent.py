# Stand-in agent: hup dies on SIGHUP and SIGTERM (the defaults), keep ignores SIGHUP,
# deaf ignores both.
import signal, sys, time
kind = sys.argv[1]
if kind in ("keep", "deaf"): signal.signal(signal.SIGHUP, signal.SIG_IGN)
if kind == "deaf": signal.signal(signal.SIGTERM, signal.SIG_IGN)
time.sleep(100000)
