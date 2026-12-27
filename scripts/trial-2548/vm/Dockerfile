# qemu in a container: nothing is installed on the computer itself.
FROM rust:1
RUN apt-get update && apt-get install -y --no-install-recommends qemu-system-x86 qemu-utils genisoimage openssh-client
