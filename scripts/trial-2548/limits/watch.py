#!/usr/bin/env python3
"""Watches the limits trial (#2216) and switches it off at the first stop. Reads only, but for off.py.

watch.py --agent s-NNNN --session <multiplexer session> --pane <herdr pane id> --dir <work folder> [--hours 4]
"""
import argparse, datetime, glob, json, os, subprocess, sys, time

a = argparse.ArgumentParser()
for name in ('--agent', '--session', '--pane', '--dir'):
    a.add_argument(name, required=True)
a.add_argument('--hours', type=float, default=4)
o = a.parse_args()
HERE = os.path.dirname(os.path.abspath(__file__))
T = o.dir
os.makedirs(T, exist_ok=True)
uid = os.getuid()
M = f'/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service'


def slice_of(session, name):
    part = lambda s: ''.join(c if c.isascii() and c.isalnum() else ''.join(f'_{b:02x}' for b in c.encode()) for c in s)
    return f'af-{part(session)}:{part(name)}.slice'


OWN = slice_of(o.session, o.agent)
OD = f'{M}/af.slice/{OWN}'
data = os.path.expanduser('~/.local/share/agent-fleet')


def rd(p):
    try:
        return open(p, errors='replace').read()
    except OSError:
        return ''


def now():
    return datetime.datetime.now(datetime.timezone.utc)


def log(m):
    line = f'{now():%H:%M:%S}Z {m}'
    print(line, flush=True)
    open(f'{T}/events.log', 'a').write(line + '\n')


def stop(why):
    log('STOP: ' + why)
    r = subprocess.run([sys.executable, '-I', f'{HERE}/off.py'], capture_output=True, text=True)
    log((r.stdout + r.stderr).strip())
    sys.exit(0)


def claude():
    for d in glob.glob('/proc/[0-9]*'):
        if rd(d + '/comm').strip() == 'claude' and f'HERDR_PANE_ID={o.pane}' in rd(d + '/environ').split('\0'):
            return d


def kind(args):
    a = ' '.join(args)
    if 'playwright' in a or 'web-test' in a or 'test-web' in a:
        return 'web tests'
    if 'cargo test' in a or 'cargo-nextest' in a or '/target/debug/deps/' in a:
        return 'cargo test'
    if 'cargo build' in a or 'cargo clippy' in a or 'clippy-driver' in a or 'rustc' in a:
        return 'cargo build/clippy'
    return 'other'


RANK = ['other', 'cargo build/clippy', 'cargo test', 'web tests']
END = now() + datetime.timedelta(hours=o.hours)
scopes, last, tick = {}, {}, 0
program = claude()
log(f'watch starts; slice {OWN}; ends {END:%H:%M}Z; program {"found" if program else "NOT found"}')
while True:
    if now() >= END:
        stop('the time is over (planned end)')
    m = dict(l.split(':') for l in rd('/proc/meminfo').splitlines())
    avail = int(m['MemAvailable'].split()[0]) / 1048576
    if avail < 8:
        stop(f'memory available {avail:.1f} GB, under 8')
    for d in glob.glob(f'{M}/af*.slice') + glob.glob(f'{M}/af.slice/af*.slice'):
        n = os.path.basename(d)
        if n not in ('af.slice', OWN):
            stop(f'another slice appeared: {n}')
    for f in glob.glob(f'{data}/nolimit-*'):
        c = rd(f).split()
        if c and c[0].isdigit() and int(c[0]) >= 2:
            stop(f'failed move noted twice: {os.path.basename(f)}: {rd(f).splitlines()[1:]}')
    for d in glob.glob(f'{OD}/afc-*.scope'):
        n = os.path.basename(d)
        s = scopes.setdefault(n, {'mem': 0, 'pids': 0, 'kind': 'other', 'first': f'{now():%H:%M:%S}'})
        s['mem'] = max(s['mem'], int(rd(d + '/memory.peak') or 0))
        s['pids'] = max(s['pids'], int(rd(d + '/pids.peak') or 0))
        for p in rd(d + '/cgroup.procs').split():
            k = kind(rd(f'/proc/{p}/cmdline').split('\0'))
            if RANK.index(k) > RANK.index(s['kind']):
                s['kind'] = k
    if os.path.isdir(OD):
        ev = {f: rd(f'{OD}/{f}') for f in ('memory.events', 'memory.events.local', 'pids.events')}
        get = lambda t, k: next((int(l.split()[1]) for l in t.splitlines() if l.split()[0] == k), 0)
        cur = {'oom_group_kill': get(ev['memory.events'], 'oom_group_kill'),
               'oom_own': get(ev['memory.events.local'], 'oom'),
               'forks_refused': get(ev['pids.events'], 'max')}
        for k, v in cur.items():
            if v > last.get(k, 0):
                log(f'{k} now {v}')
                if k == 'forks_refused':
                    stop('a fork failed at a tasks limit')
                if not os.path.exists(f'{T}/expect-oom'):
                    stop(f'a command was ended for memory, none was expected ({k}={v})')
        last = cur
        json.dump({'slice_mem_peak': int(rd(f'{OD}/memory.peak') or 0), 'slice_pids_peak': int(rd(f'{OD}/pids.peak') or 0),
                   'events': cur, 'scopes': scopes}, open(f'{T}/peaks.json.tmp', 'w'))
        os.replace(f'{T}/peaks.json.tmp', f'{T}/peaks.json')
    if tick % 5 == 0:
        for d in glob.glob('/proc/[0-9]*'):
            c = rd(d + '/cgroup')
            if '/afc-' not in c:
                continue
            if f'/{OWN}/' not in c:
                stop("a process is in an afc- scope outside the trial agent's slice: " + c.strip()[-80:])
            args = rd(d + '/cmdline').split('\0')
            exe = os.path.basename(args[0]) if args else ''
            if (exe in ('agent-fleet', 'herdr', 'tmux') and any(x in ('hub', 'host', 'server', 'new-session') for x in args[1:6])
                    and '/.herdr/worktrees/' not in args[0]):
                stop(f'a {exe} server is in a command scope')
        if program and not os.path.exists(program + '/comm'):
            stop("the agent's program has ended")
        if not program:
            program = claude()
        try:
            subprocess.run(['systemctl', '--user', 'show', '-p', 'Version'], capture_output=True, timeout=10, check=True)
        except Exception as e:
            stop(f'the user service manager is slow or failing: {type(e).__name__}')
    if tick % 150 == 0:
        log(f'alive; available {avail:.0f} GB; scopes seen {len(scopes)}')
    tick += 1
    time.sleep(2)
