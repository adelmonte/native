# Runs one function of a build file: $1 the build file, $2 the function.
msg() { local f=$1; shift; printf "==> $f\n" "$@"; }
msg2() { local f=$1; shift; printf "  -> $f\n" "$@"; }
plain() { local f=$1; shift; printf "    $f\n" "$@"; }
warning() { local f=$1; shift; printf "==> WARNING: $f\n" "$@" >&2; }
error() { local f=$1; shift; printf "==> ERROR: $f\n" "$@" >&2; }

umask 0022
# Variables of this shell, not of the programs the function runs (an
# autogen.sh has a srcdir of its own).
export -n srcdir pkgdir startdir NATIVE_PACKAGE NATIVE_META
source "$1" || exit 1
pkgbase=${pkgbase:-${pkgname[0]}}
# In its package function a package goes by its own name.
[[ -n $NATIVE_PACKAGE ]] && pkgname=$NATIVE_PACKAGE
cd "$srcdir" || exit 1
set -eE
"$2"

# After a package function: what the package says about itself, as the
# function left it.
[[ -n $NATIVE_META ]] || exit 0
set +eE
for k in depends optdepends provides conflicts replaces; do
    declare -n _all=$k _here=${k}_$CARCH
    _all+=("${_here[@]}")
done
{
    for k in pkgdesc url install changelog epoch pkgver pkgrel; do
        [[ -n ${!k} ]] && printf '%s\t%s\n' "$k" "${!k//[$'\t\n']/ }"
    done
    for k in arch license groups depends optdepends provides conflicts replaces backup options makedepends checkdepends; do
        declare -n _values=$k
        for v in "${_values[@]}"; do
            printf '%s\t%s\n' "$k" "${v//[$'\t\n']/ }"
        done
    done
} > "$NATIVE_META"
