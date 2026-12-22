#!/bin/bash
# ns.sh SCRIPT: run SCRIPT as root of its own user, mount and pid namespace,
# over a copy-on-write view of /usr and /etc with the inits installed.
W=~/claude-work/services
export W
rm -rf $W/ov 2>/dev/null || unshare -U --map-root-user --map-auto rm -rf $W/ov
mkdir -p $W/ov/{usr,etc,var}.{up,work}
exec nice -n19 ionice -c3 unshare -U --map-root-user --map-auto -m -p --fork --kill-child bash -c '
set -e
mount --make-rprivate /
chown -R 0:0 $W/ov 
mount -t tmpfs var /var; mkdir -p /var/{log,lib,cache,tmp}; ln -s /run /var/run
for d in usr etc; do mount -t overlay -o userxattr,lowerdir=$W/root/$d:/$d,upperdir=$W/ov/$d.up,workdir=$W/ov/$d.work overlay /$d; done
mount -t proc proc /proc
mount -t tmpfs run /run
export PATH=/usr/bin
exec bash "$0"' "$1"
