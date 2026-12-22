# Sourced by build-package.sh and check-package.sh, after package.conf.

# The packages a binary needs, one per line. Fails, saying what to do, when it is linked
# against a library nobody has named a package for.
depends_of() { # depends_of <binary>
  local soname package missing=0 needed out=("${unlinked_depends[@]}")
  needed="$(LC_ALL=C readelf -d "$1" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p')"
  [ -n "$needed" ] || { echo "error: $1 names no shared libraries — not the Sona binary?" >&2; return 1; }
  while IFS= read -r soname; do
    package="$(awk -v so="$soname" '$1 == so { print $2 }' "$ARCH_DIR/sonames")"
    if [ -n "$package" ]; then
      out+=("$package")
    else
      echo "error: the binary is linked against $soname, and packaging/arch/sonames does not say which Arch package has it" >&2
      missing=1
    fi
  done <<< "$needed"
  [ "$missing" = 0 ] || { echo "       (find it with: pacman -F <library>, or on archlinux.org/packages)" >&2; return 1; }
  printf '%s\n' "${out[@]}" | LC_ALL=C sort -u
}
