# Runs one function of a build file: $1 the build file, $2 the function.
msg() { local f=$1; shift; printf "==> $f\n" "$@"; }
msg2() { local f=$1; shift; printf "  -> $f\n" "$@"; }
plain() { local f=$1; shift; printf "    $f\n" "$@"; }
warning() { local f=$1; shift; printf "==> WARNING: $f\n" "$@" >&2; }
error() { local f=$1; shift; printf "==> ERROR: $f\n" "$@" >&2; }

umask 0022
source "$1" || exit 1
pkgbase=${pkgbase:-${pkgname[0]}}
# In its package function a package goes by its own name.
[[ -n $NATIVE_PACKAGE ]] && pkgname=$NATIVE_PACKAGE
cd "$srcdir" || exit 1
set -eE
"$2"
