#!/usr/bin/env bash
# Runs deploy/publish-updates.sh for real, against nothing real.
#
#   ./scripts/test-publish-updates.sh
#
# The script under test is COPIED into a temporary repository, so it cannot find this one's
# deploy/.env.publish; HOME is temporary, so it cannot find the release keys; and `ssh` and
# `gh` are stand-ins — the "server" is a directory, the "GitHub release" a list of files.
# There is deliberately no test mode in the publish script itself: nothing to leave on.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"
export HOME="$T/home"
# Not $HOME/.gnupg, wherever HOME points: gpg takes that for the default place and talks to
# the user's own running agent, which would store the throwaway key among the real ones, and
# which the cleanup below would stop.
export GNUPGHOME="$T/gnupg"
mkdir -m 700 "$GNUPGHOME"
trap 'gpgconf --kill all 2>/dev/null || true; rm -rf "$T"' EXIT
unset "${!SONA_@}" SSH_AUTH_SOCK 2>/dev/null || true
mkdir -p "$HOME/.config/sona-release" "$T/bin" "$T/repo/deploy"
fail() { echo "FAIL: $*" >&2; exit 1; }
case "$(gpgconf --list-dirs agent-socket)" in
  */gnupg/d.*/S.gpg-agent | "$T"/*) ;;
  *) trap - EXIT; rm -rf "$T"; fail "gpg would use the user's own agent" ;;
esac

cp "$REPO/deploy/publish-updates.sh" "$T/repo/deploy/"
WWW="$T/server" KEYS="$HOME/.config/sona-release" OUT="$HOME/.cache/sona-publish"
APP="$T/repo/clients/desktop/src-tauri"
BUNDLE="$APP/target/release/bundle"

# ssh <host> <command>: run it here. rsync goes through the same stand-in.
cat > "$T/bin/ssh" <<'SH'
#!/usr/bin/env bash
while [[ "$1" == -* ]]; do case "$1" in -l) shift 2 ;; *) shift ;; esac; done
[ "$1" = test-host ] || { echo "ssh to an unexpected host: $1" >&2; exit 99; }
shift
exec bash -c "$*"
SH
cat > "$T/bin/gh" <<SH
#!/usr/bin/env bash
[ "\$1 \$2" = "-R test/repo" ] || exit 99
shift 2
case "\$1 \$2" in
  "release view") exit 1 ;;
  "release create") ;;
  "release upload") shift 3; for f in "\$@"; do [ "\$f" = --clobber ] || basename "\$f"; done | LC_ALL=C sort > "$T/uploaded" ;;
  *) exit 99 ;;
esac
SH
chmod +x "$T/bin/"*
export PATH="$T/bin:$PATH"

# A key set like the real one: the minisign key has a password and the publish must not ask.
echo 'throwaway' > "$KEYS/minisign.password"
printf 'throwaway\nthrowaway\n' | script -qec \
  "rsign generate -s '$KEYS/minisign.key' -p '$KEYS/minisign.pub'" /dev/null >/dev/null 2>&1
gpg --batch --quiet --pinentry-mode loopback --passphrase '' \
  --quick-generate-key "Sona apt archive" ed25519 sign never 2>/dev/null

build() { # build <version> [without-package]: what build.sh release leaves behind
  rm -rf "$APP"
  mkdir -p "$BUNDLE/deb" "$BUNDLE/pacman" "$T/deb/DEBIAN" \
    "$APP/target/x86_64-pc-windows-msvc/release/bundle/nsis" \
    "$APP/gen/android/app/build/outputs/apk/universal/release"
  echo "{ \"version\": \"$1\" }" > "$APP/tauri.conf.json"
  printf 'Package: sona\nVersion: %s\nArchitecture: amd64\nMaintainer: t\nDescription: t\n' "$1" \
    > "$T/deb/DEBIAN/control"
  dpkg-deb -b "$T/deb" "$BUNDLE/deb/Sona_$1_amd64.deb" >/dev/null
  echo "exe $1" > "$APP/target/x86_64-pc-windows-msvc/release/bundle/nsis/Sona_$1_x64-setup.exe"
  echo "apk $1" > "$APP/gen/android/app/build/outputs/apk/universal/release/app-universal-release.apk"
  [ "${2:-}" = without-package ] \
    || echo "pkg $1" > "$BUNDLE/pacman/sona-messenger-$1-1-x86_64.pkg.tar.zst"
}
publish() {
  rm -f "$T/uploaded"
  # </dev/null: a publish that asks anything fails here instead of waiting.
  SONA_UPDATE_BASE=https://channel.test SONA_SSH_HOST=test-host SONA_WWW_DIR="$WWW" \
    SONA_GH_MIRROR=1 SONA_GH_REPO=test/repo \
    "$T/repo/deploy/publish-updates.sh" "$@" </dev/null >"$T/log" 2>&1 \
    || { cat "$T/log" >&2; fail "publish $*"; }
}
# Everything a client checks, on the files in $1: signatures, hashes, and the entries named.
check_channel() { # check_channel <dir> <version> <platform...>
  python3 - "$@" "$KEYS/minisign.pub" <<'PY' || fail "channel in $1"
import hashlib, json, pathlib, subprocess, sys, tempfile
d, version, *platforms, pub = sys.argv[1:]
d = pathlib.Path(d)
def verify(path, sig):
    subprocess.run(["rsign", "verify", "-q", "-p", pub, "-x", sig, path], check=True, stdout=subprocess.DEVNULL)
verify(d / "manifest.json", d / "manifest.json.minisig")
m = json.loads((d / "manifest.json").read_text())
assert m["version"] == version, m["version"]
assert m["page"] == f"https://github.com/test/repo/releases/tag/v{version}", m.get("page")
assert sorted(m["platforms"]) == sorted(platforms), sorted(m["platforms"])
for name, e in m["platforms"].items():
    if name == "linux-deb":
        assert e == {"url": "https://channel.test/apt"}, e
        continue
    base, file = e["url"].rsplit("/", 1)
    assert base == "https://channel.test/updates" and version in file, e["url"]
    assert hashlib.sha256((d / file).read_bytes()).hexdigest() == e["sha256"], name
    with tempfile.NamedTemporaryFile("w") as sig:
        sig.write(e["minisig"]); sig.flush()
        verify(d / file, sig.name)
PY
}

build 0.0.1
publish
check_channel "$WWW/updates" 0.0.1 linux-deb linux-pacman windows-x86_64 android-arm64
[ -f "$WWW/apt/pool/main/s/sona/Sona_0.0.1_amd64.deb" ] || fail "no deb on the server"
gpg --batch --quiet --verify "$WWW/apt/dists/stable/InRelease" 2>/dev/null || fail "apt signature"
diff "$T/uploaded" - <<'LIST' || fail "GitHub release"
Sona-0.0.1-arm64.apk
Sona-0.0.1-arm64.apk.minisig
Sona_0.0.1_amd64.deb
Sona_0.0.1_x64-setup.exe
Sona_0.0.1_x64-setup.exe.minisig
manifest.json
manifest.json.minisig
sona-messenger-0.0.1-1-x86_64.pkg.tar.zst
sona-messenger-0.0.1-1-x86_64.pkg.tar.zst.minisig
LIST
echo "ok: a full release"

build 0.0.2 without-package
publish
check_channel "$WWW/updates" 0.0.2 linux-deb windows-x86_64 android-arm64
grep -q sona-messenger "$T/uploaded" && fail "a package nobody built was uploaded"
echo "ok: a release without the Arch package"

# The server keeps three versions of every kind of artifact, by version whatever the dates say
# (0.0.10 is newer than 0.0.9), and nothing that is not one of them goes.
echo keep > "$WWW/updates/notes.txt"
echo keep > "$WWW/apt/pool/main/s/sona/other_0.0.1_amd64.deb"
for v in 0.0.3 0.0.8 0.0.9 0.0.10; do build "$v"; publish; done
check_channel "$WWW/updates" 0.0.10 linux-deb linux-pacman windows-x86_64 android-arm64
touch -d '1 hour ago' "$WWW"/apt/pool/main/s/sona/Sona_0.0.10_* "$WWW"/updates/*0.0.10*
build 0.0.11; publish
check_channel "$WWW/updates" 0.0.11 linux-deb linux-pacman windows-x86_64 android-arm64
want=("apt/pool/main/s/sona/other_0.0.1_amd64.deb" "updates/manifest.json" "updates/manifest.json.minisig" "updates/notes.txt")
for v in 0.0.9 0.0.10 0.0.11; do
  want+=("apt/pool/main/s/sona/Sona_${v}_amd64.deb")
  for f in "Sona_${v}_x64-setup.exe" "Sona-$v-arm64.apk" "sona-messenger-$v-1-x86_64.pkg.tar.zst"; do
    want+=("updates/$f" "updates/$f.minisig")
  done
done
diff <(cd "$WWW" && find apt/pool updates -type f | LC_ALL=C sort) <(printf '%s\n' "${want[@]}" | LC_ALL=C sort) \
  || fail "on the server (<) and what should be (>)"
echo "ok: the server keeps three of each"

build 0.0.12
publish --mirror-only
check_channel "$WWW/updates" 0.0.11 linux-deb linux-pacman windows-x86_64 android-arm64
check_channel "$OUT/updates" 0.0.12 linux-pacman windows-x86_64 android-arm64
grep -q sona-messenger-0.0.12 "$T/uploaded" || fail "not mirrored"
echo "ok: the mirror alone"
