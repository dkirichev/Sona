#!/usr/bin/env bash
# .claude/skills/sona-build/build.sh without building: what it refuses changes nothing, and
# what it accepts bumps the version once, in a commit of that one file.
#
#   ./scripts/test-build-sh.sh
#
# It runs on a throwaway repository, with a throwaway HOME, and sees only the commands in $T/bin: links to
# the plain ones and stand-ins for the toolchain, so that "not installed" can be tried.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; [ ! -f "$T/log" ] || cat "$T/log" >&2; exit 1; }

R="$T/repo" APP="$T/repo/clients/desktop/src-tauri" BUILD="$T/repo/.claude/skills/sona-build/build.sh"
mkdir -p "$T/home" "$T/bin" "$(dirname "$BUILD")" "$APP" "$R/packaging/arch" "$R/packaging/licenses" "$R/packaging/deb"
cp "$REPO/.claude/skills/sona-build/build.sh" "$BUILD"
echo 'channel = "1.96.0"' > "$R/rust-toolchain.toml"; echo FROM old > "$R/packaging/deb/Dockerfile"
echo '{ "version": "1.2.3" }' > "$APP/tauri.conf.json"
printf 'target/\ntauri.linux.conf.json\n__pycache__/\n' > "$R/.gitignore"
printf '#!/bin/sh\nexit 1\n' > "$R/packaging/arch/build-package.sh"; chmod +x "$R/packaging/arch/build-package.sh"

# Says ok to a check unless told not to; gives a text otherwise.
cat > "$R/packaging/licenses/collect.py" <<PY
import os, sys
sys.exit("nobody knows newdep" if os.path.exists("$T/new-dependency") else print("licenses of", *sys.argv[1:]))
PY

for c in bash sh env git sed grep head tail tr cat cp ls mkdir mktemp rm sort uname touch date dirname basename \
  xargs find chmod ln awk wc python3 readelf zstd unzip id nproc sha256sum; do
  p="$(command -v "$c")" || fail "this test needs $c"
  ln -s "$p" "$T/bin/$c"
done
stub() { printf '#!/bin/sh\n%s\n' "${2:-exit 0}" > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
for c in cargo-tauri cc cmake nasm bwrap ninja rustup pkg-config apt-get gcc; do stub "$c"; done
# `cargo tauri build --bundles deb` leaves a .deb of the version it finds, unless told to fail.
stub cargo '[ "$*" != "tauri --version" ] || { echo tauri-cli 2.0.0; exit; }
echo "$*" >> "'"$T"'/cargo-ran"
[ ! -e "'"$T"'/cargo-fails" ] || exit 1
v=$(sed "s/.*: \"\(.*\)\".*/\1/" "'"$APP"'/tauri.conf.json")
d="${CARGO_TARGET_DIR:-'"$APP"'/target}/release/bundle/deb"; mkdir -p "$d"; sleep 0.01
{ [ -e "'"$T"'/no-assembly" ] || echo WelsSampleSad16x16_sse2; echo deb; } > "$d/Sona_${v}_amd64.deb"'
stub dpkg-deb '[ "$1" != -x ] || { mkdir -p "$3/usr/bin"; cp "$2" "$3/usr/bin/sona-desktop"; }'
# A container is this machine again; it says which image ran, and with which target directory.
container() {
  stub docker 'case "$1" in
  image) [ -e "'"$T"'/image-$3" ] ;;
  build) while [ "$1" != -t ]; do shift; done; touch "'"$T"'/image-$2" ;;
  run)
    for a in "$@"; do case "$a" in CARGO_TARGET_DIR=*) export "$a" ;; sona-deb-base:*) echo "$a $CARGO_TARGET_DIR" >> "'"$T"'/ran-in" ;; esac; done
    cargo tauri build --bundles deb ;;
  esac'
}
container
touch "$T/cargo-ran"
mkdir -p "$T/home/Android/Sdk/ndk/30" "$T/home/jdk/jdk-21/bin" "$T/dist"
stub javac; cp "$T/bin/javac" "$T/home/jdk/jdk-21/bin/"

g() { git -C "$R" -c user.name=t -c user.email=t@example.org "$@"; }
g init -q -b main; g config user.name t; g config user.email t@example.org
g add -A; g commit -q -m start

run() { # run [NAME=value...] -- <build.sh arguments>
  local e=(); while [ "$1" != -- ]; do e+=("$1"); shift; done; shift
  env -i HOME="$T/home" PATH="$T/bin" SONA_DIST_DIR="$T/dist" "${e[@]}" "$BUILD" "$@" >"$T/log" 2>&1
}
state() { # everything a refused run must leave alone
  g rev-parse HEAD; g status --porcelain --ignored; cat "$APP/tauri.conf.json"
  find "$T/home" "$T/dist" "$T/cargo-ran" 2>/dev/null | sort
}
refused() { # refused <what the message says> [NAME=value...] -- <arguments>
  local says="$1" before rc=0; shift
  before="$(state)"
  run "$@" || rc=$?
  [ $rc -ne 0 ] || fail "accepted: $*"
  grep -qF -- "$says" "$T/log" || fail "$*: does not say '$says'"
  [ "$(state)" = "$before" ] || { diff <(echo "$before") <(state) >&2 || true; fail "$*: something changed"; }
}
hidden() { # hidden <command> <refused arguments...>: the same without that command
  mv "$T/bin/$1" "$T/hidden"; local c="$1"; shift
  refused "$@"; mv "$T/hidden" "$T/bin/$c"
}

refused "unknown argument 'dbe'" -- dbe
refused "unknown argument '--relase'" -- --relase
refused "unknown argument ''" -- ""
refused "one build at a time" -- deb apk
refused "--host-base is for trying out" -- --host-base exe
refused "--host-base is for trying out" -- --host-base release
before="$(state)"; run -- --help || fail "--help"; grep -q 'build.sh release' "$T/log" || fail "--help says nothing"
run -- -h || fail "-h"
for m in deb pkg apk exe all; do run -- --check $m || fail "--check $m"; done
[ "$(state)" = "$before" ] || fail "--help or --check changed something"
echo "ok: a typo, too many arguments, --help and --check change nothing"

echo x >> "$R/.gitignore";  refused "uncommitted changes" -- deb
g add -A;                   refused "uncommitted changes" -- deb
g reset -q --hard
echo x > "$R/new-file";     refused "?? new-file" -- deb; refused "uncommitted changes" SONA_NO_BUMP=1 -- deb
rm "$R/new-file"
echo "ok: a dirty tree is refused"

hidden cargo-tauri "cargo-tauri not found" -- deb
hidden cmake "no usable cmake" -- --host-base deb; hidden cmake "no usable cmake" -- apk
stub cmake 'exit 1'; refused "no usable cmake" -- --host-base deb # pip's, without the package behind it
mkdir -p "$T/more"; printf '#!/bin/sh\nexit 0\n' > "$T/more/cmake"; chmod +x "$T/more/cmake"
run PATH="$T/bin:$T/more" -- --check --host-base deb || fail "a dead cmake hides one that works"; stub cmake
hidden nasm "nasm not found" -- --host-base deb; hidden nasm "nasm not found" -- exe
hidden zstd "zstd not found" -- pkg
hidden unzip "unzip not found" -- apk
hidden bwrap "bwrap not found" -- exe
stub pkg-config 'exit 1'; refused "webkit2gtk-4.1: no development files" -- --host-base deb; stub pkg-config
touch "$T/new-dependency"; refused "nobody knows newdep" -- deb; rm "$T/new-dependency"
hidden docker "docker not found" -- deb
stub docker 'exit 1'; refused "docker does not answer" -- deb; refused "docker does not answer" -- release
run -- --check --host-base deb || fail "--host-base asks for docker"; container
refused "SONA_APT_KEYRING names a file" SONA_APT_KEYRING=/nonexistent/k.gpg -- deb
refused "no Android signing configuration" -- release
refused "cannot write to" SONA_DIST_DIR=/nonexistent/a/b -- deb
mv "$T/home/Android" "$T/a"; refused "no Android NDK" -- apk; refused "no Android NDK" -- exe; mv "$T/a" "$T/home/Android"
echo "ok: a missing tool is refused"

printf '#!/bin/sh\nexit 1\n' > "$R/.git/hooks/pre-commit"; chmod +x "$R/.git/hooks/pre-commit"
refused "the version is 1.2.3 again" -- --host-base deb; rm "$R/.git/hooks/pre-commit"
echo "ok: a bump that cannot be committed is taken back"

one_bump() { # one_bump <version>
  [ "$(g log -1 --format=%s)" = "chore(release): v$1" ] || fail "no bump to $1"
  [ "$(g show --format= --name-only)" = clients/desktop/src-tauri/tauri.conf.json ] || fail "more than the version in the bump"
  grep -q "\"$1\"" "$APP/tauri.conf.json" || fail "not $1"
}
n() { g rev-list --count HEAD; }
was=$(n); run -- deb || fail "a build"
one_bump 1.2.4; [ "$(n)" = $((was + 1)) ] || fail "more than one commit"
[ -f "$T/dist/Sona_1.2.4_amd64.deb" ] || fail "no .deb delivered"
[ -z "$(g status --porcelain)" ] || fail "a build leaves the tree dirty"
python3 - "$APP/tauri.linux.conf.json" <<'PY' || fail "what the package holds besides the app"
import json, sys
files = json.load(open(sys.argv[1]))["bundle"]["linux"]["deb"]["files"]
assert sorted(files) == ["/usr/share/doc/sona/THIRD-PARTY-LICENSES.txt", "/usr/share/doc/sona/copyright"], files
assert open(files["/usr/share/doc/sona/THIRD-PARTY-LICENSES.txt"]).read() == "licenses of --text linux\n"
PY
grep -q '^sona-deb-base:rust1.96.0-tauri2.0.0-[0-9a-f]* .*/target/old-base/' "$T/ran-in" || fail "not in the container"
echo "ok: a build bumps once and delivers"

echo x > "$R/staged"; g add staged
run SONA_DIRTY_OK=1 -- deb || fail "a build of a dirty tree"
one_bump 1.2.5; [ "$(g status --porcelain)" = "A  staged" ] || fail "what was staged is not as it was"
g rm -q --cached staged; rm "$R/staged"
echo "ok: SONA_DIRTY_OK builds, and commits nothing of it"

touch "$T/cargo-fails"; was=$(n)
run -- deb && fail "a failed build succeeded"
one_bump 1.2.6; grep -q "SONA_NO_BUMP=1 .*build.sh deb" "$T/log" || fail "does not say how to go on"
rm "$T/cargo-fails"
run SONA_NO_BUMP=1 -- deb || fail "going on"
[ "$(n)" = $((was + 1)) ] && [ -f "$T/dist/Sona_1.2.6_amd64.deb" ] || fail "going on bumped again"
touch "$T/no-assembly"; run SONA_NO_BUMP=1 -- deb && fail "video code in plain C was delivered"
grep -q "without its assembly" "$T/log" || fail "does not say what is missing"; rm "$T/no-assembly"
echo "ok: after a failed build, SONA_NO_BUMP builds the same version"

# Another Dockerfile: another image, and nothing linked in that the last one compiled.
echo FROM older > "$R/packaging/deb/Dockerfile"; g commit -qam image; mv "$T/ran-in" "$T/ran-in.0"
run SONA_NO_BUMP=1 -- deb || fail "a build with another image"
[ "$(sort -u "$T/ran-in" "$T/ran-in.0" | awk '{print $1}' | sort -u | wc -l)" = 2 ] \
  && [ "$(sort -u "$T/ran-in" "$T/ran-in.0" | awk '{print $2}' | sort -u | wc -l)" = 2 ] || fail "the same image or target directory"
rm "$T/ran-in"; run SONA_NO_BUMP=1 -- --host-base deb || fail "--host-base"
[ ! -e "$T/ran-in" ] || fail "--host-base ran in the container"
echo "ok: the .deb is compiled in the container its Dockerfile describes, or here if told so"
