# A second agent's work: 4 busy processes, how many steps they make in 30 s.
import multiprocessing as m, time
def work(q):
    n, end = 0, time.monotonic() + 30
    while time.monotonic() < end:
        sum(range(1000)); n += 1
    q.put(n)
q = m.Queue(); ps = [m.Process(target=work, args=(q,)) for _ in range(4)]
[p.start() for p in ps]; print(sum(q.get() for _ in ps))
