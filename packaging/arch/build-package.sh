#!/usr/bin/env bash
# Turn a built .deb into a pacman package of the same files.
#
#   ./packaging/arch/build-package.sh <Sona_x.y.z_amd64.deb> <output-dir>
#
# The binary, desktop entry and icons are taken out of the .deb, so both packages carry the
# same build; what is left behind is the apt source and its keyring. Prints the package's
# path.
#
# Assembled here rather than by makepkg in a container: a pacman package is a zstd tar with
# a .PKGINFO in it, and this way a release needs no docker, no Arch mirror and no network,
# and the same .deb always gives the same package, byte for byte. That real pacman agrees is
# for check-package.sh --container to say.
set -euo pipefail

ARCH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
die() { echo "error: $*" >&2; exit 1; }

[ $# = 2 ] || die "usage: build-package.sh <deb> <output-dir>"
DEB="$1" OUT_DIR="$2"
[ -f "$DEB" ] || die "no such file: $DEB"
for tool in dpkg-deb readelf python3 zstd; do
  command -v "$tool" >/dev/null || die "$tool not found"
done
# shellcheck source=package.conf
. "$ARCH_DIR/package.conf"
# shellcheck source=depends.sh
. "$ARCH_DIR/depends.sh"

VERSION="$(dpkg-deb -f "$DEB" Version)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "unexpected version in $DEB: '$VERSION'"
[ "$(dpkg-deb -f "$DEB" Architecture)" = amd64 ] || die "$DEB is not an amd64 package"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/root"
dpkg-deb -x "$DEB" "$ROOT"

rm -f "$ROOT/etc/apt/sources.list.d/sona.list" "$ROOT/usr/share/keyrings/sona-archive.gpg"
find "$ROOT" -mindepth 1 -type d -empty -delete
# Something new outside /usr is something apt- or Debian-specific until somebody has looked.
STRAY="$(cd "$ROOT" && find . -not -type d -not -path './usr/bin/*' \
  -not -path './usr/share/*' -not -path './usr/lib/*')"
[ -z "$STRAY" ] || die "the .deb has files build-package.sh does not know what to do with: $STRAY"
[ -x "$ROOT/usr/bin/sona-desktop" ] || die "no /usr/bin/sona-desktop in $DEB"
install -Dm644 "$ARCH_DIR/../../LICENSE" "$ROOT/usr/share/licenses/$pkgname/LICENSE"
# The other licenses go where Arch looks for them; Debian's `copyright` stays behind.
[ -f "$ROOT/usr/share/doc/sona/THIRD-PARTY-LICENSES.txt" ] || die "no license texts in $DEB"
mv "$ROOT/usr/share/doc/sona/THIRD-PARTY-LICENSES.txt" "$ROOT/usr/share/licenses/$pkgname/"
rm "$ROOT/usr/share/doc/sona/copyright"; rmdir -p --ignore-fail-on-non-empty "$ROOT/usr/share/doc/sona"

DEPENDS="$(depends_of "$ROOT/usr/bin/sona-desktop")" || exit 1

PACKAGE="$pkgname-$VERSION-$pkgrel-x86_64.pkg.tar.zst"
{
  printf 'pkgname = %s\npkgbase = %s\nxdata = pkgtype=pkg\npkgver = %s-%s\n' \
    "$pkgname" "$pkgname" "$VERSION" "$pkgrel"
  printf 'pkgdesc = %s\nurl = %s\nbuilddate = @DATE@\npackager = Sona\nsize = @SIZE@\n' \
    "$pkgdesc" "$url"
  printf 'arch = x86_64\nlicense = %s\n' "$license"
  while IFS= read -r d; do printf 'depend = %s\n' "$d"; done <<< "$DEPENDS"
  for d in "${optdepends[@]}"; do printf 'optdepend = %s\n' "$d"; done
} > "$WORK/PKGINFO"

python3 -I - "$ROOT" "$WORK/PKGINFO" "$WORK/package.tar" <<'PY'
import gzip, hashlib, io, os, sys, tarfile

root, pkginfo, out = sys.argv[1:]
paths = sorted(
    os.path.relpath(os.path.join(d, name), root)
    for d, dirs, files in os.walk(root)
    for name in dirs + files
)
full = lambda p: os.path.join(root, p)
# One date for everything, the binary's own: the package depends on the .deb and nothing else.
date = int(os.stat(full("usr/bin/sona-desktop")).st_mtime)
size = sum(os.path.getsize(full(p)) for p in paths if os.path.isfile(full(p)))
info = open(pkginfo).read().replace("@DATE@", str(date)).replace("@SIZE@", str(size)).encode()


def mode(p):
    return 0o755 if os.path.isdir(full(p)) or os.access(full(p), os.X_OK) else 0o644


def listed(name, kind, perm, data=None):
    line = f"./{name} time={date}.0 mode={perm:o} type={kind}"
    if data is not None:
        line += f" size={len(data)} sha256digest={hashlib.sha256(data).hexdigest()}"
    return line


entries = []
for p in paths:
    assert not os.path.islink(full(p)), f"symlinks are not handled: {p}"
    data = None if os.path.isdir(full(p)) else open(full(p), "rb").read()
    entries.append((p, mode(p), data))

mtree = "\n".join(
    ["#mtree", "/set uid=0 gid=0", listed(".PKGINFO", "file", 0o644, info)]
    + [listed(p, "dir" if data is None else "file", perm, data) for p, perm, data in entries]
) + "\n"
packed = io.BytesIO()
with gzip.GzipFile(fileobj=packed, mode="wb", mtime=0) as gz:
    gz.write(mtree.encode())

with tarfile.open(out, "w", format=tarfile.GNU_FORMAT) as tar:
    for name, perm, data in [(".PKGINFO", 0o644, info), (".MTREE", 0o644, packed.getvalue())] + entries:
        member = tarfile.TarInfo(name)
        member.mode, member.mtime = perm, date
        member.uname = member.gname = "root"
        if data is None:
            member.type = tarfile.DIRTYPE
            tar.addfile(member)
        else:
            member.size = len(data)
            tar.addfile(member, io.BytesIO(data))
PY

mkdir -p "$OUT_DIR"
zstd -q -f -19 -T0 "$WORK/package.tar" -o "$OUT_DIR/$PACKAGE"
echo "$OUT_DIR/$PACKAGE"
