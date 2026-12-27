import os,sys,time
end=time.time()+10
while time.time()<end: pass
t=os.times()
g=open('/proc/self/cgroup').read().strip().split('::')[1].split('/user-1001.slice/')[-1]
print(f"{sys.argv[1]}: nice {os.nice(0)}, {t.user+t.system:.2f} s of CPU in 10 s, in {g}", flush=True)
