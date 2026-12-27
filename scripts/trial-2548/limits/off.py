#!/usr/bin/env python3
"""Takes the whole [limits] section out of the machine's fleet.toml, and nothing else."""
import os

p = os.path.expanduser('~/.config/agent-fleet/fleet.toml')
lines = open(p).read().splitlines(keepends=True)
kept, inside = [], False
for l in lines:
    if l.startswith('['):
        inside = l.strip() == '[limits]'
    if not inside:
        kept.append(l)
if kept == lines:
    print('no limits section')
else:
    tmp = p + '.limits-trial'
    open(tmp, 'w').write(''.join(kept).rstrip('\n') + '\n')
    os.chmod(tmp, os.stat(p).st_mode & 0o777)
    os.replace(tmp, p)
    print('limits section removed')
