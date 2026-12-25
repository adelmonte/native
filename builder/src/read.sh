# Prints a build file's fields, one per line: section, key, value, with tabs
# between. The section is empty for what holds for the whole build, and a
# package's name for what its package function changes.
shopt -s extglob
export -n BOOTSTRAP
source "$1" || exit 1
_native_chosen

scalars=(pkgdesc pkgver pkgrel epoch url install changelog)
lists=(arch groups license checkdepends makedepends depends optdepends provides conflicts replaces bootstrap_without noextract options choices chosen backup source validpgpkeys md5sums sha1sums sha224sums sha256sums sha384sums sha512sums b2sums cksums)
per_arch=(source provides conflicts depends replaces optdepends makedepends checkdepends md5sums sha1sums sha224sums sha256sums sha384sums sha512sums b2sums cksums)
pkg_scalars=(pkgdesc url install changelog)
pkg_lists=(arch groups license checkdepends depends optdepends provides conflicts replaces options backup)

put() {
    printf '%s\t%s\t%s\n' "$1" "$2" "${3//[$'\t\n']/ }"
}

put_list() {
    local -n values=$2
    local v
    for v in "${values[@]}"; do
        put "$1" "$3" "$v"
    done
}

put "" pkgbase "${pkgbase:-${pkgname[0]}}"
for k in "${scalars[@]}"; do
    [[ -n ${!k} ]] && put "" "$k" "${!k}"
done
for k in "${lists[@]}"; do
    put_list "" "$k" "$k"
done
for a in "${arch[@]}"; do
    [[ $a = any ]] && continue
    for k in "${per_arch[@]}"; do
        put_list "" "${k}_$a" "${k}_$a"
    done
done

while read -r _ _ fn; do
    [[ $fn = @(pkgver|prepare|build|check|package|package_*) ]] && put "" function "$fn"
done < <(declare -F)

for name in "${pkgname[@]}"; do
    put "$name" pkgname "$name"
    fn=package_$name
    declare -F "$fn" >/dev/null || fn=package
    declare -F "$fn" >/dev/null || continue
    body=$(declare -f "$fn")
    keys=("${pkg_scalars[@]}" "${pkg_lists[@]}")
    for a in "${arch[@]}"; do
        [[ $a = any ]] && continue
        for k in "${per_arch[@]}"; do
            keys+=("${k}_$a")
        done
    done
    for k in "${keys[@]}"; do
        # The function's own assignments to the field, applied in order to
        # the build's value.
        found=$(grep -E "^[[:space:]]*${k}\+?=" <<<"$body") || continue
        (
            # In its function a package goes by its own name.
            pkgname=$name
            while IFS= read -r line; do
                eval "${line##+([[:space:]])}"
            done <<<"$found"
            if [[ " ${pkg_scalars[*]} " = *" $k "* ]]; then
                put "$name" "$k" "${!k}"
            else
                declare -n values=$k
                (( ${#values[@]} )) || put "$name" "$k" ""
                put_list "$name" "$k" "$k"
            fi
        )
    done
done
