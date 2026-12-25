# Runs one function of a build file: $1 the build file, $2 the function.
msg() { local f=$1; shift; printf "==> $f\n" "$@"; }
msg2() { local f=$1; shift; printf "  -> $f\n" "$@"; }
plain() { local f=$1; shift; printf "    $f\n" "$@"; }
warning() { local f=$1; shift; printf "==> WARNING: $f\n" "$@" >&2; }
error() { local f=$1; shift; printf "==> ERROR: $f\n" "$@" >&2; }

umask 0022
# Variables of this shell, not of the programs the function runs (an
# autogen.sh has a srcdir of its own).
export -n srcdir pkgdir startdir BOOTSTRAP NATIVE_PACKAGE NATIVE_META
source "$1" || exit 1
pkgbase=${pkgbase:-${pkgname[0]}}
# In its package function a package goes by its own name.
[[ -n $NATIVE_PACKAGE ]] && pkgname=$NATIVE_PACKAGE
cd "$srcdir" || exit 1
# A package function sees the variables the ones before it set (not what
# they say about their own package), as when one shell runs them all.
_native_vars=${NATIVE_META:+${NATIVE_META%/*}/.vars}
_native_before=" $(compgen -v | tr '\n' ' ') "
[[ -n $_native_vars && -r $_native_vars ]] && source "$_native_vars"
set -eE
"$2"

if [[ -n $_native_vars ]]; then
    set +eE
    for _native_v in $(compgen -v); do
        case $_native_v in
            _|_native_*|pkgdesc|arch|url|license|groups|depends|optdepends|provides|conflicts|replaces|backup|options|install|changelog|*_"$CARCH") continue ;;
        esac
        if [[ $_native_v == _* || $_native_before != *" $_native_v "* ]]; then
            declare -p "$_native_v"
        fi
    done > "$_native_vars" 2>/dev/null
fi

# After a package function: what the package says about itself, as the
# function left it.
[[ -n $NATIVE_META ]] || exit 0
set +eE
_native_chosen
for k in depends optdepends provides conflicts replaces; do
    declare -n _all=$k _here=${k}_$CARCH
    _all+=("${_here[@]}")
done
{
    for k in pkgdesc url install changelog epoch pkgver pkgrel; do
        [[ -n ${!k} ]] && printf '%s\t%s\n' "$k" "${!k//[$'\t\n']/ }"
    done
    for k in arch license groups depends optdepends provides conflicts replaces backup options makedepends checkdepends chosen; do
        declare -n _values=$k
        for v in "${_values[@]}"; do
            printf '%s\t%s\n' "$k" "${v//[$'\t\n']/ }"
        done
    done
} > "$NATIVE_META"
