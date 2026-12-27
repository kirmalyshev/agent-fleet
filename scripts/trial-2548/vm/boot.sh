#!/bin/sh
# Inside the qemu container: a Debian cloud image with cloud-init, then the rig's own setup in it.
set -eu
kind=$1 kill=$2
img=/cache/debian-13.qcow2
[ -s $img ] || { curl -fsSL -o $img.part https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2 && mv $img.part $img; }
mkdir -p /root/.ssh /vm
[ -s /root/.ssh/id_ed25519 ] || ssh-keygen -q -t ed25519 -N '' -f /root/.ssh/id_ed25519
printf 'Host vm\n HostName 127.0.0.1\n Port 2222\n User admin\n StrictHostKeyChecking no\n UserKnownHostsFile /dev/null\n LogLevel ERROR\n' >/root/.ssh/config
cat >/vm/user-data <<S
#cloud-config
hostname: rig
users:
  - { name: t, uid: 1000, shell: /bin/bash }
  - { name: admin, uid: 1001, shell: /bin/bash, sudo: "ALL=(ALL) NOPASSWD:ALL", ssh_authorized_keys: ["$(cat /root/.ssh/id_ed25519.pub)"] }
packages: [git, python3, lsof, dbus-user-session]
package_update: true
S
printf 'instance-id: rig\n' >/vm/meta-data
genisoimage -quiet -output /vm/seed.iso -volid cidata -joliet -rock /vm/user-data /vm/meta-data
qemu-img create -q -f qcow2 -b $img -F qcow2 /vm/disk.qcow2 40G
qemu-system-x86_64 -enable-kvm -cpu host -m 4096 -smp 2 -display none -serial file:/vm/console.log -daemonize \
    -drive file=/vm/disk.qcow2,if=virtio -drive file=/vm/seed.iso,media=cdrom \
    -netdev user,id=n,hostfwd=tcp:127.0.0.1:2222-:22 -device virtio-net-pci,netdev=n
i=0; until ssh -o ConnectTimeout=2 vm true 2>/dev/null; do i=$((i + 1)); [ $i -lt 90 ] || { tail -20 /vm/console.log; exit 1; }; sleep 2; done
ssh vm sudo cloud-init status --wait >/dev/null
tar -C /opt -cf - rig | ssh vm sudo tar -C /opt -xf -
ssh vm sudo env AGENTS="${AGENTS:-10}" RIG_SESSION="${RIG_SESSION:-fleet}" sh /opt/rig/setup.sh "$kind" "$kill"
