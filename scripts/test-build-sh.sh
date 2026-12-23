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
mkdir -p "$T/home" "$T/bin" "$(dirname "$BUILD")" "$APP" "$R/packaging/arch"
cp "$REPO/.claude/skills/sona-build/build.sh" "$BUILD"
echo '{ "version": "1.2.3" }' > "$APP/tauri.conf.json"
printf 'target/\ntauri.linux.conf.json\n' > "$R/.gitignore"
printf '#!/bin/sh\nexit 1\n' > "$R/packaging/arch/build-package.sh"; chmod +x "$R/packaging/arch/build-package.sh"

for c in bash sh env git sed grep head tail tr cat cp ls mkdir mktemp rm sort uname touch date dirname basename \
  xargs find chmod ln awk wc python3 readelf zstd dpkg-deb unzip; do
  p="$(command -v "$c")" || fail "this test needs $c"
  ln -s "$p" "$T/bin/$c"
done
stub() { printf '#!/bin/sh\n%s\n' "${2:-exit 0}" > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
for c in cargo-tauri cc cmake bwrap ninja rustup pkg-config apt-get gcc; do stub "$c"; done
# `cargo tauri build --bundles deb` leaves a .deb of the version it finds, unless told to fail.
stub cargo 'echo "$*" >> "'"$T"'/cargo-ran"
[ ! -e "'"$T"'/cargo-fails" ] || exit 1
v=$(sed "s/.*: \"\(.*\)\".*/\1/" "'"$APP"'/tauri.conf.json")
d="'"$APP"'/target/release/bundle/deb"; mkdir -p "$d"; sleep 0.01; echo deb > "$d/Sona_${v}_amd64.deb"'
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
refused "--old-base is about the .deb" -- --old-base exe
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
hidden cmake "no usable cmake" -- deb
hidden zstd "zstd not found" -- pkg
hidden unzip "unzip not found" -- apk
hidden bwrap "bwrap not found" -- exe
stub pkg-config 'exit 1'; refused "webkit2gtk-4.1: no development files" -- deb; stub pkg-config
refused "docker not found" -- --old-base deb
stub docker 'exit 1'; refused "docker does not answer" -- --old-base deb; stub docker
run -- --check --old-base deb || fail "--check --old-base"
refused "SONA_APT_KEYRING names a file" SONA_APT_KEYRING=/nonexistent/k.gpg -- deb
refused "no Android signing configuration" -- release
refused "cannot write to" SONA_DIST_DIR=/nonexistent/a/b -- deb
mv "$T/home/Android" "$T/a"; refused "no Android NDK" -- apk; refused "no Android NDK" -- exe; mv "$T/a" "$T/home/Android"
echo "ok: a missing tool is refused"

printf '#!/bin/sh\nexit 1\n' > "$R/.git/hooks/pre-commit"; chmod +x "$R/.git/hooks/pre-commit"
refused "the version is 1.2.3 again" -- deb; rm "$R/.git/hooks/pre-commit"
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
echo "ok: after a failed build, SONA_NO_BUMP builds the same version"
