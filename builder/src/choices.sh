# What a build file can be built with or without: choices=('x11: run on X11 too'
# '+vaapi: decode video on the GPU'), where + is on unless asked otherwise.
# $CHOICES is what was asked: names, -name for without; the last word counts.
export -n CHOICES
# with NAME: whether it's on.
with() {
    local _native_c _native_on=
    for _native_c in "${choices[@]}"; do
        _native_c=${_native_c%%:*}
        [[ ${_native_c#+} == "$1" ]] || continue
        _native_on=0
        [[ $_native_c == +* ]] && _native_on=1
    done
    if [[ -z $_native_on ]]; then
        echo "with $1: the build file's choices don't have it" >&2
        exit 1
    fi
    for _native_c in $CHOICES; do
        [[ $_native_c == "$1" ]] && _native_on=1
        [[ $_native_c == "-$1" ]] && _native_on=0
    done
    (( _native_on ))
}
# pick NAME ON [OFF]: the words for with it, or for without it.
pick() {
    if with "$1"; then printf '%s\n' "$2"; else printf '%s\n' "$3"; fi
}
# The names that are on, into the array `chosen`.
_native_chosen() {
    local _native_n
    chosen=()
    for _native_n in "${choices[@]}"; do
        _native_n=${_native_n%%:*}
        _native_n=${_native_n#+}
        with "$_native_n" && chosen+=("$_native_n")
    done
    return 0
}
