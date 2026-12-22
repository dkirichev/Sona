#!/usr/bin/env bash
# Does the Arch package ask for everything the binary needs?
#
#   ./packaging/arch/check-package.sh <file>              # a binary, a .deb or the package:
#                                                         # what it links against, by package
#   ./packaging/arch/check-package.sh --container <pkg>   # install the package in a clean Arch
#                                                         # container and start Sona there
#
# The first is what build-package.sh does on every build; it needs neither docker nor a
# network and fails on a library with no line in `sonames`. The second is the proof, worth
# running whenever `sonames` or `package.conf` changes or the binary gains a library. It
# needs docker, takes a few minutes, and leaves only the archlinux image behind.
# SONA_ARCH_IMAGE picks another image, e.g. cachyos/cachyos.
set -euo pipefail

ARCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
die() { echo "error: $*" >&2; exit 1; }
# shellcheck source=package.conf
. "$ARCH_DIR/package.conf"
# shellcheck source=depends.sh
. "$ARCH_DIR/depends.sh"

if [ "${1:-}" != --container ]; then
  [ $# = 1 ] && [ -f "$1" ] || die "usage: check-package.sh [--container] <file>"
  WORK="$(mktemp -d)"
  trap 'rm -rf "$WORK"' EXIT
  BIN="$1"
  case "$1" in
    *.deb) dpkg-deb -x "$1" "$WORK"; BIN="$WORK/usr/bin/sona-desktop" ;;
    *.pkg.tar.zst) tar --zstd -xf "$1" -C "$WORK"; BIN="$WORK/usr/bin/sona-desktop" ;;
  esac
  DEPENDS="$(depends_of "$BIN")" || exit 1
  if [ -f "$WORK/.PKGINFO" ]; then
    diff <(sed -n 's/^depend = //p' "$WORK/.PKGINFO") <(echo "$DEPENDS") \
      || die "the package's depends are not what its binary needs"
  fi
  echo "$DEPENDS"
  exit 0
fi

[ $# = 2 ] && [ -f "$2" ] || die "usage: check-package.sh --container <package>"
command -v docker >/dev/null || die "docker not found"
PKG="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
docker run --rm -i --name "sona-arch-check-$$" \
  -v "$PKG:/check/$(basename "$PKG"):ro" -v "$ARCH_DIR/sonames:/check/sonames:ro" \
  -e PKG="/check/$(basename "$PKG")" -e NAME="$pkgname" \
  "${SONA_ARCH_IMAGE:-archlinux:latest}" bash -s <<'INSIDE'
set -euo pipefail
die() { echo "FAIL: $*"; exit 1; }
BIN=/usr/bin/sona-desktop
quietly() { "$@" > /tmp/out 2>&1 || { tail -20 /tmp/out; die "$*"; }; }

quietly pacman -Syu --noconfirm
quietly pacman -U --noconfirm "$PKG"
echo "ok: installed on a clean system: $(pacman -Q "$NAME")"
quietly pacman -Qkk "$NAME"
echo "ok: files as the package lists them ($(tail -1 /tmp/out))"

missing="$(ldd "$BIN" | grep 'not found' || true)"
[ -z "$missing" ] || die "libraries missing: $missing"
while read -r lib path; do
  want="$(awk -v so="$lib" '$1 == so { print $2 }' /check/sonames)"
  # Only what the binary itself is linked against; the rest is other packages' business.
  [ -n "$want" ] || continue
  owner="$(pacman -Qoq "$(realpath "$path")")"
  [ "$owner" = "$want" ] || die "$lib belongs to $owner, sonames says $want"
done < <(ldd "$BIN" | awk '$2 == "=>" { print $1, $3 }')
echo "ok: every library is there, from the package sonames names"

quietly pacman -S --noconfirm --needed xorg-server-xvfb xorg-xwininfo dbus
useradd -m tester
runuser -u tester -- bash -c '
  cd; Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
  sleep 2
  DISPLAY=:99 dbus-run-session -- sona-desktop > ~/log 2>&1 &
  app=$!
  for _ in $(seq 60); do
    DISPLAY=:99 xwininfo -root -tree 2>/dev/null | grep -q "\"Sona\"" && break
    kill -0 $app 2>/dev/null || break
    sleep 1
  done
  sleep 5
  DISPLAY=:99 xwininfo -root -tree | grep "\"Sona\"" && kill -0 $app
' || { cat /home/tester/log; die "Sona did not open a window"; }
echo "ok: Sona opens its window"
INSIDE
