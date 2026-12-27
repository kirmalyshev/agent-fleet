#!/usr/bin/env python3
"""Switches the limits on for one agent: on.py <agent> <work folder>. Keeps a private copy first."""
import os, sys

agent, work = sys.argv[1], sys.argv[2]
p = os.path.expanduser('~/.config/agent-fleet/fleet.toml')
s = open(p).read()
if any(l.strip() == '[limits]' for l in s.splitlines()):
    sys.exit('there is a [limits] section already: nothing changed')
os.makedirs(work, mode=0o700, exist_ok=True)
fd = os.open(os.path.join(work, 'fleet.toml.orig'), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
os.write(fd, s.encode())
os.close(fd)
tmp = p + '.limits-trial'
open(tmp, 'w').write(s.rstrip('\n') + f'\n\n[limits]\non = ["{agent}"]\n')
os.chmod(tmp, os.stat(p).st_mode & 0o777)
os.replace(tmp, p)
print(f'limits on for {agent}')
