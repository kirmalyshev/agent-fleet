# A Debian with a real systemd; `t` is the person who runs the fleet.
FROM rust:1
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus dbus-user-session python3 tmux lsof && useradd -m -u 1000 t
CMD ["/sbin/init"]
