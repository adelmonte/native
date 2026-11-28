#!/bin/bash
# Switch a pacman system to native, with a backup and a way back.
#
#   switchover.sh check     read-only: is the system ready? changes nothing
#   switchover.sh run       check, back up, then switch
#   switchover.sh status    what state the switch is in
#   switchover.sh rollback  pacman in charge again (native stays installed, unused)
#   switchover.sh finalize  after it's proven itself: delete the backup
#
# Settings (environment):
#   ROOT=/                  the system to act on (a rehearsal copy works)
#   NATIVE_PKG=<file>       native's package file, installed with pacman -U
#   FORGE_KEY=<key id>      the key forge signs with (in pacman's keyring)
#   LOCAL_OK="a b"          installed packages the repo doesn't have, kept as they are
#   RETIRE_HOOKS="x.hook"   pacman-only hooks to set aside (kept in the backup)
#   BACKUP=<dir>            where the backup goes
set -euo pipefail

ROOT=${ROOT:-/}
ROOT=${ROOT%/}
R=${ROOT:-}
STATE=$R/var/lib/native/switchover
BACKUP=${BACKUP:-$R/var/backups/native-switchover}
LOCAL_OK=${LOCAL_OK:-}
RETIRE_HOOKS=${RETIRE_HOOKS:-}

say() { printf '\e[1m::\e[0m %s\n' "$*"; }
ok() { printf '   \e[32mok\e[0m %s\n' "$*"; }
bad() { printf '   \e[31mFAIL\e[0m %s\n' "$*"; FAILED=1; }
die() { printf '\e[31merror:\e[0m %s\n' "$*" >&2; exit 1; }

pac() { if [[ -z $R ]]; then pacman "$@"; else pacman --sysroot "$ROOT" "$@"; fi; }
nat() { "$NATIVE" --root "${ROOT:-/}" "$@"; }

find_native() {
	if [[ -x $R/usr/bin/native ]]; then NATIVE=$R/usr/bin/native
	elif [[ -n ${NATIVE_PKG:-} ]]; then
		NATIVE=$(mktemp -d)/native
		bsdtar -xOf "$NATIVE_PKG" usr/bin/native > "$NATIVE" && chmod 755 "$NATIVE"
	else die "native isn't installed in $ROOT; set NATIVE_PKG"; fi
}

check() {
	FAILED=0
	say "checking $ROOT"
	[[ $EUID -eq 0 ]] && ok "running as root" || bad "needs root"
	[[ -f $STATE/done ]] && bad "already switched (switchover.sh status)"
	[[ -n ${NATIVE_PKG:-} && -f ${NATIVE_PKG:-} ]] || [[ -x $R/usr/bin/native ]] && ok "native package" || bad "set NATIVE_PKG to native's package file"
	[[ -n ${FORGE_KEY:-} ]] && gpg --homedir "$R/etc/pacman.d/gnupg" --list-keys "$FORGE_KEY" >/dev/null 2>&1 \
		&& ok "forge key $FORGE_KEY in pacman's keyring" || bad "set FORGE_KEY to the key forge signs with"
	[[ -e $R/var/lib/pacman/db.lck ]] && bad "pacman's database is locked (pacman running?)" || ok "pacman not running"
	pac -Dk >/dev/null 2>&1 && ok "pacman's database is consistent" || bad "pacman -Dk reports problems: fix those first"
	local free need
	free=$(df --output=avail -B1 "$R/var" | tail -1)
	need=$(du -sb "$R/etc" "$R/var/lib/pacman" 2>/dev/null | awk '{s+=$1} END {print s*2 + 1073741824}')
	(( free > need )) && ok "space for the backup and package downloads" || bad "need $((need >> 20)) MiB free under /var, have $((free >> 20))"
	find_native
	local conf; conf=$(mktemp)
	nat import-pacman-conf > "$conf" && ok "pacman.conf converts" || bad "pacman.conf doesn't convert"
	if grep -q '^\[\[repos\]\]' "$conf"; then ok "a repo to install from"; else bad "no repo with a direct Server line in pacman.conf"; fi
	# Everything installed has to be in the repo, or be named in LOCAL_OK.
	local tmp; tmp=$(mktemp -d)
	mkdir -p "$tmp/root/etc" "$tmp/root/var/lib/pacman"
	# Only a listing, so no signature check in this scratch root.
	{ echo "verify = false"; cat "$conf"; } > "$tmp/root/etc/native.toml"
	if "$NATIVE" --root "$tmp/root" search -q > "$tmp/repo.raw" 2>"$tmp/err"; then
		sort -u "$tmp/repo.raw" > "$tmp/repo"
		pac -Qq | sort > "$tmp/installed"
		local missing=() p
		while read -r p; do
			[[ " $LOCAL_OK native " == *" $p "* ]] || missing+=("$p")
		done < <(comm -23 "$tmp/installed" "$tmp/repo")
		((${#missing[@]} == 0)) && ok "every installed package is in the repo (or in LOCAL_OK)" \
			|| bad "not in the repo: ${missing[*]} (build them in forge, or add to LOCAL_OK)"
	else
		bad "couldn't read the repo: $(cat "$tmp/err")"
	fi
	rm -rf "$tmp" "$conf"
	local h
	for h in $RETIRE_HOOKS; do
		[[ -e $R/etc/pacman.d/hooks/$h ]] && ok "hook to set aside: $h" || bad "RETIRE_HOOKS names $h, which isn't in /etc/pacman.d/hooks"
	done
	((FAILED == 0)) || die "not ready; nothing was changed"
	say "ready"
}

backup() {
	say "backing up to $BACKUP"
	[[ -e $BACKUP ]] && die "$BACKUP already exists; move it away first"
	mkdir -p "$BACKUP"
	chmod 700 "$BACKUP"
	tar -C "$R/" --xattrs --acls -cpf "$BACKUP/etc.tar" etc
	tar -C "$R/" --xattrs --acls -cpf "$BACKUP/pacman-db.tar" var/lib/pacman
	[[ -d $R/var/lib/native ]] && tar -C "$R/" -cpf "$BACKUP/native-db.tar" var/lib/native
	[[ -d $R/usr/local ]] && tar -C "$R/" --xattrs --acls -cpf "$BACKUP/usr-local.tar" usr/local
	pac -Q > "$BACKUP/packages.txt"
	pac -Qqe > "$BACKUP/explicit.txt"
	ls -l "$R/boot" > "$BACKUP/boot-listing.txt" 2>/dev/null || true
	local t
	for t in "$BACKUP"/*.tar; do
		tar -tf "$t" >/dev/null || die "backup $t doesn't read back"
	done
	( cd "$BACKUP" && sha256sum ./*.tar ./*.txt > SHA256SUMS )
	date -Is > "$BACKUP/created"
	ok "$(du -sh "$BACKUP" | cut -f1), checked"
}

run() {
	check
	backup
	mkdir -p "$STATE"
	echo "$BACKUP" > "$STATE/backup"

	say "installing native"
	if [[ ! -x $R/usr/bin/native ]]; then
		pac -U --noconfirm "$NATIVE_PKG"
	fi
	NATIVE=$R/usr/bin/native

	say "configuring"
	mkdir -p "$R/etc/native/keys"
	gpg --homedir "$R/etc/pacman.d/gnupg" --export "$FORGE_KEY" > "$R/etc/native/keys/forge.gpg"
	[[ -s $R/etc/native/keys/forge.gpg ]] || die "exporting the forge key gave nothing"
	if [[ -e $R/etc/native.toml ]]; then
		ok "keeping the existing /etc/native.toml"
	else
		nat import-pacman-conf > "$R/etc/native.toml"
		ok "/etc/native.toml from pacman.conf"
	fi

	say "taking over pacman's database"
	nat sync

	say "checking the repo and signatures"
	nat update --dry-run

	say "default config files"
	nat defaults

	local h
	for h in $RETIRE_HOOKS; do
		mkdir -p "$BACKUP/retired-hooks"
		mv "$R/etc/pacman.d/hooks/$h" "$BACKUP/retired-hooks/"
		echo "$h" >> "$STATE/retired-hooks"
		ok "set aside $h"
	done

	date -Is > "$STATE/done"
	say "switched. native installs from now on; pacman's database stays valid as the fallback."
	echo "   rollback:  switchover.sh rollback"
	echo "   in a week, after a reboot:  switchover.sh finalize"
}

status() {
	if [[ ! -f $STATE/done ]]; then echo "not switched"; return; fi
	echo "switched $(cat "$STATE/done")"
	echo "backup:  $(cat "$STATE/backup")"
	[[ -f $STATE/retired-hooks ]] && echo "hooks set aside: $(tr '\n' ' ' < "$STATE/retired-hooks")"
	[[ -f $STATE/rolled-back ]] && echo "rolled back $(cat "$STATE/rolled-back")"
	return 0
}

rollback() {
	[[ $EUID -eq 0 ]] || die "needs root"
	[[ -f $STATE/done ]] || die "not switched"
	local b; b=$(cat "$STATE/backup")
	say "rolling back (backup $b)"
	local h
	if [[ -f $STATE/retired-hooks ]]; then
		while read -r h; do
			mv "$b/retired-hooks/$h" "$R/etc/pacman.d/hooks/$h" && ok "hook back: $h"
		done < "$STATE/retired-hooks"
		rm "$STATE/retired-hooks"
	fi
	# native kept pacman's database current, so pacman takes over as it is.
	if pac -Dk >/dev/null 2>&1; then
		ok "pacman's database is consistent; pacman works as before"
	else
		echo "   pacman -Dk reports problems. pacman's database from before the switch is in"
		echo "   $b/pacman-db.tar; restoring it is only right if no packages changed since:"
		echo "     tar -C ${ROOT:-/} -xpf $b/pacman-db.tar"
	fi
	date -Is > "$STATE/rolled-back"
	mv "$STATE/done" "$STATE/done.rolled-back"
	say "pacman is in charge again; native is installed but nothing runs it"
}

finalize() {
	[[ $EUID -eq 0 ]] || die "needs root"
	[[ -f $STATE/done ]] || die "not switched"
	local b since boot
	b=$(cat "$STATE/backup")
	since=$(date -d "$(cat "$STATE/done")" +%s)
	boot=$(date -d "$(uptime -s)" +%s)
	FAILED=0
	(( $(date +%s) - since >= 7 * 86400 )) && ok "a week since the switch" || bad "switched less than a week ago"
	(( boot > since )) && ok "rebooted since the switch" || bad "not rebooted since the switch"
	pac -Dk >/dev/null 2>&1 && ok "pacman's database consistent" || bad "pacman -Dk reports problems"
	[[ $ROOT == "" ]] && { native history -n 1 >/dev/null 2>&1 && ok "native's database reads"; } || true
	((FAILED == 0)) || die "not finalizing yet"
	rm -rf --one-file-system "$b"
	date -Is > "$STATE/finalized"
	say "backup deleted; the switch is final"
}

case ${1:-} in
check) check ;;
run) run ;;
status) status ;;
rollback) rollback ;;
finalize) finalize ;;
*) sed -n '2,17p' "$0"; exit 1 ;;
esac
