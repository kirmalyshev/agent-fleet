# As root: user t's env files and limits, a herdr and two tmux servers, each from a login.
install -m 755 /opt/d/herdr /usr/local/bin/herdr
for a in herdr tmux nb; do
    sed "s/AGENT/$a/g" /opt/d/cmdenv.sh >/tmp/env-$a.sh
    # A second variant whose scope has a limit of its own below the slice's.
    sed "s/fail 5 PIDs/fail 6 PIDs/; s/TasksMax t 40 0/TasksMax t 40 MemoryMax t 262144000 0/" /tmp/env-$a.sh >/tmp/env-$a-capped.sh
done
chmod a+r /tmp/env-*.sh
loginctl enable-linger t; sleep 2
su - t -c 'export XDG_RUNTIME_DIR=/run/user/1000
for a in herdr tmux nb; do systemctl --user set-property --runtime af-$a.slice MemoryMax=600M MemorySwapMax=0 TasksMax=100; done
systemctl --user set-property --runtime af.slice MemoryMax=1400M'
loginctl disable-linger t
