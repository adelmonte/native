#!/bin/bash
# Copy the parts of the running system a package manager touches into a
# scratch root, set native up there the way the switch-over would, and leave
# it ready for `native --root <dir>/root ...`. Nothing outside <dir> changes.
#
#   rehearse.sh setup <dir> <forge key id>   copy, mount, configure
#                                            (BARE=1: copy and mount only, as
#                                            switchover.sh expects to find it)
#   rehearse.sh enter <dir>                  remount after a reboot
#   rehearse.sh teardown <dir>               unmount and delete
set -euo pipefail

cmd=${1:-}; dir=${2:-}
[[ -n $cmd && -n $dir ]] || { sed -n '2,11p' "$0"; exit 1; }
[[ $EUID -eq 0 ]] || { echo "run as root" >&2; exit 1; }
root=$dir/root

mount_api() {
	for d in proc sys dev run tmp; do mkdir -p "$root/$d"; done
	mountpoint -q "$root/proc" || mount -t proc proc "$root/proc"
	# A fresh, read-only sysfs: no efivars or other writable submounts, so
	# nothing in the copy can touch firmware settings or devices.
	mountpoint -q "$root/sys" || mount -t sysfs -o ro,nosuid,nodev,noexec sysfs "$root/sys"
	mountpoint -q "$root/dev" || mount --bind /dev "$root/dev"
	# Empty /run: nothing in the copy can reach the real system's sockets.
	mountpoint -q "$root/run" || mount -t tmpfs tmpfs "$root/run"
	mountpoint -q "$root/tmp" || mount -t tmpfs tmpfs "$root/tmp"
}

unmount_api() {
	local m
	# Deepest first, anything under the copy.
	for m in $(findmnt -rn -o TARGET | grep "^$root/" | sort -r); do
		umount "$m" 2>/dev/null || umount -l "$m"
	done
	if findmnt -rn -o TARGET | grep -q "^$root/"; then
		echo "still mounted under $root; not deleting anything" >&2
		return 1
	fi
}

case $cmd in
setup)
	key=${3:?forge key id}
	mkdir -p "$root"
	echo "copying the system into $root"
	for d in usr etc opt boot; do
		[[ -d /$d ]] && rsync -aHAX --delete --one-file-system "/$d/" "$root/$d/"
	done
	for l in bin lib lib64 sbin; do
		[[ -L /$l ]] && cp -P "/$l" "$root/$l"
	done
	mkdir -p "$root/var/lib" "$root/var/cache" "$root/var/log" "$root/root" "$root/home"
	rsync -aHAX --delete /var/lib/pacman/ "$root/var/lib/pacman/"
	[[ -L /var/run ]] && cp -P /var/run "$root/var/run"
	[[ -L /var/lock ]] && cp -P /var/lock "$root/var/lock"
	mount_api
	# Hooks that reach out (to a build server, over ssh, into the host's
	# network namespace) would act on the real world: disabled in the copy.
	mkdir -p "$root/etc/pacman.d/hooks"
	for h in "$root"/usr/share/libalpm/hooks/*.hook "$root"/etc/pacman.d/hooks/*.hook; do
		[[ -f $h && ! -L $h ]] || continue
		if grep -qE '^Exec *=.*(nsenter|ssh|curl|wget|forge)' "$h"; then
			ln -sf /dev/null "$root/etc/pacman.d/hooks/$(basename "$h")"
			echo "disabled in the copy: $(basename "$h")"
		fi
	done
	if [[ -n ${BARE:-} ]]; then
		echo "ready (bare: native not set up): $root"
		exit 0
	fi
	mkdir -p "$root/etc/native/keys"
	gpg --homedir /etc/pacman.d/gnupg --export "$key" > "$root/etc/native/keys/forge.gpg"
	native=$(command -v native || true)
	native=${NATIVE:-$native}
	[[ -x $native ]] || { echo "set NATIVE=/path/to/native" >&2; exit 1; }
	install -m755 "$native" "$root/usr/bin/native"
	"$native" --root "$root" import-pacman-conf > "$root/etc/native.toml"
	"$native" --root "$root" sync
	echo "ready: native --root $root <command>"
	;;
enter) mount_api ;;
teardown)
	unmount_api
	rm -rf --one-file-system "$dir"
	;;
*) sed -n '2,11p' "$0"; exit 1 ;;
esac
