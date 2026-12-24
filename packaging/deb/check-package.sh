#!/usr/bin/env bash
# Install a .deb on clean systems and start it there.
#
#   ./packaging/deb/check-package.sh <Sona_x.y.z_amd64.deb> [docker image...]
#
# Default images: the oldest and the newest systems the package is meant for. Needs docker and
# the network. Sona runs inside the container only, on a display of the container's own.
set -euo pipefail

[ $# -ge 1 ] && [ -f "$1" ] || { echo "usage: check-package.sh <deb> [docker image...]" >&2; exit 2; }
command -v docker >/dev/null || { echo "error: docker not found" >&2; exit 1; }
DEB="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"; shift
[ $# -gt 0 ] || set -- ubuntu:22.04 debian:12 ubuntu:24.04 debian:13

failed=0
for image in "$@"; do
  echo "== $image"
  docker run --rm -i --init --name "sona-deb-check-$$" -v "$DEB:/check/sona.deb:ro" \
    ${SONA_SHOTS:+-v "$SONA_SHOTS:/shots"} -e SHOT="${image//[:\/]/-}.xwd" "$image" bash -s <<'INSIDE' || failed=1
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
die() { echo "FAIL: $*"; exit 1; }
quietly() { "$@" > /tmp/out 2>&1 || { tail -20 /tmp/out; die "$*"; }; }
. /etc/os-release; echo "$PRETTY_NAME, $(ldd --version | head -1)"

quietly apt-get update
quietly apt-get install -y --no-install-recommends /check/sona.deb
echo "ok: installed: $(dpkg-query -W -f '${Package} ${Version}' "$(dpkg-deb -f /check/sona.deb Package)")"
# (Containers are told not to unpack documentation: ask the package.)
dpkg-deb -c /check/sona.deb > /tmp/files
for f in copyright THIRD-PARTY-LICENSES.txt; do
  grep -qE "[ /]usr/share/doc/sona/$f$" /tmp/files || die "no $f in the package"
done
# What the binary asks of the system; the loader says so for a library and for a symbol version.
missing="$(ldd /usr/bin/sona-desktop 2>&1 | grep 'not found' || true)"
[ -z "$missing" ] || die "$missing"
echo "ok: every library and symbol version is there"

quietly apt-get install -y --no-install-recommends xvfb x11-utils x11-apps dbus dbus-x11
useradd -m tester
[ ! -d /shots ] || chmod a+rwx /shots 2>/dev/null || true
runuser -u tester -- bash -c '
  cd; export DISPLAY=:99
  Xvfb :99 -screen 0 1280x800x24 >/dev/null 2>&1 &
  sleep 2
  dbus-run-session -- sona-desktop > ~/log 2>&1 &
  app=$!
  for _ in $(seq 60); do
    xwininfo -root -tree 2>/dev/null | grep -q "\"Sona\"" && break
    kill -0 $app 2>/dev/null || break
    sleep 1
  done
  xwininfo -root -tree | grep "\"Sona\"" || exit 1
  # A window is not a page: one that was never painted is a single colour.
  colours=0
  for _ in $(seq 60); do
    kill -0 $app || exit 1
    xwd -root -silent -out /tmp/shot.xwd
    colours=$(od -An -v -tx4 -w4 /tmp/shot.xwd | sort -u | wc -l)
    [ "$colours" -gt 1000 ] && break
    sleep 2
  done
  echo "$colours colours on the screen"
  [ "$colours" -gt 1000 ]
' && painted=1 || painted=""
[ ! -d /shots ] || cp /tmp/shot.xwd "/shots/$SHOT" || true
[ -n "$painted" ] || { tail -20 /home/tester/log; die "Sona did not start, or shows nothing"; }
echo "ok: Sona starts and shows its page"
INSIDE
done
exit $failed
