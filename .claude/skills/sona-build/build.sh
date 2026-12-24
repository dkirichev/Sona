#!/usr/bin/env bash
# Sona release-build helper. Builds the desktop .deb (and the Arch package made from it),
# the Android .apk and the Windows .exe, with all the
# host-environment workarounds baked in, so the build doesn't have to be re-derived.
#
#   ./build.sh deb      # desktop .deb only
#   ./build.sh apk      # Android .apk only (arm64, hardened)
#   ./build.sh exe      # Windows NSIS .exe installer (cross-compiled, no Windows box)
#   ./build.sh all      # deb + apk  (default; exe only when asked)
#   ./build.sh pkg      # desktop .deb, and the Arch package (.pkg.tar.zst) made from it
#   ./build.sh release  # deb, Arch package, apk, exe under ONE version bump — the only correct way
#                       # to build a publishable release: publish-updates.sh matches
#                       # artifacts against tauri.conf's version, and separate runs
#                       # would bump past each other.
#   ./build.sh --check release   # only say whether that build could start; writes nothing
#   ./build.sh --host-base deb   # (also pkg, all) compile the .deb on this machine, for a
#                       # try-out: quicker, no docker, and it starts only where glibc is as new
#                       # as here. Without it the .deb is compiled in an Ubuntu 22.04 container
#                       # and starts from there on (Mint 21, Debian 12 and everything newer).
#                       # packaging/deb/check-package.sh proves a .deb on each of them.
#
# Everything that can be known beforehand is checked before the version bump: the arguments,
# a clean git tree (what is built is what the bump commit says), the tools. A run that is
# refused has changed nothing.
#   SONA_NO_BUMP=1    build the version already committed (after a build that failed)
#   SONA_DIRTY_OK=1   build with uncommitted changes in the tree, for a try-out
#
# Artifacts are copied to ~/Desktop/ at the end, and their in-tree paths printed.
#
# WHY the workarounds (each was a real build failure on this box, 2026-07-09):
#   * cmake: `~/.local/bin/cmake`, which comes first on the PATH here, is a pip script whose
#     Python package is gone or broken; only a cmake that answers is used (pick_cmake). For
#     the NDK that can be the system's 3.28, once $ANDROID_NDK_ROOT is set (next line).
#   * NDK: cmake reads $ANDROID_NDK_ROOT / $ANDROID_NDK, NOT $NDK_HOME. Export them.
#   * JDK: JDK 25 breaks Gradle 8.14 / AGP 8.11 (":buildSrc > 25.0.2"). Use JDK 17 or 21.
#   * ABI: Opus's x86 asm emits non-PIC R_386_32 relocs -> i686/x86_64 shared-lib link
#     fails. Physical phones are arm64, so build --target aarch64 only. (x86 = emulator.)
#   * Hardening: run scripts/harden-android.sh before the apk build. The generated manifest
#     ships usesCleartextTraffic="${usesCleartextTraffic}" (a placeholder) which the harden
#     --check reads as "MISSING"; pin it to literal "false" so cleartext stays off + check passes.
set -euo pipefail

usage() { echo "usage: build.sh [--check] [--host-base] [deb|pkg|apk|exe|all|release]   (default: all; --help says more)"; }
CHECK_ONLY="" HOST_BASE="" MODE=""
for arg in "$@"; do
  case "$arg" in
    -h | --help) sed -n '2,/^# WHY/{/^# WHY/d; s/^# \{0,1\}//; p}' "${BASH_SOURCE[0]}"; exit 0 ;;
    --check) CHECK_ONLY=1 ;;
    --host-base) HOST_BASE=1 ;;
    --old-base) ;; # what happens anyway
    deb | pkg | apk | exe | all | release)
      [ -z "$MODE" ] || { echo "error: one build at a time: '$MODE' or '$arg'" >&2; usage >&2; exit 64; }
      MODE="$arg" ;;
    *) echo "error: unknown argument '$arg'" >&2; usage >&2; exit 64 ;;
  esac
done
MODE="${MODE:-all}"
builds() { # builds <deb|pkg|apk|exe>: does this mode make one?
  case "$MODE:$1" in
    release:* | all:deb | all:apk | pkg:deb) return 0 ;;
    *) [ "$MODE" = "$1" ] ;;
  esac
}
if [ -n "$HOST_BASE" ] && { ! builds deb || [ "$MODE" = release ]; }; then
  # What is published has to start on every system the README names.
  echo "error: --host-base is for trying out a .deb, not for '$MODE'" >&2; usage >&2; exit 64
fi
OLD_BASE=""; [ -n "$HOST_BASE" ] || ! builds deb || OLD_BASE=1

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
DESKTOP="$REPO/clients/desktop"
DEST="${SONA_DIST_DIR:-$HOME/Desktop}"
TAURI_CONF="$DESKTOP/src-tauri/tauri.conf.json"

# stderr: build_deb/build_apk run in $(…) capture — stdout is their return value.
log() { printf '\033[1;36m==>\033[0m %s\n' "$*" >&2; }
die() { echo "error: $*" >&2; exit 1; }

# ---- resolve a JDK 17 or 21 (NOT 25) -------------------------------------------------
# Also looks where IDEs and SDKMAN put them (~/.jdks, ~/.sdkman): a machine set up for
# Android Studio / IntelliJ has a 21 there and nothing under /usr/lib/jvm, and SDKMAN's
# `current` may well be 25 — which is why $JAVA_HOME is never trusted here.
pick_jdk() {
  for c in \
    "$HOME"/jdk/java-21-* "$HOME"/jdk/jdk-21* /usr/lib/jvm/java-21-* \
    "$HOME"/.jdks/*-21* "$HOME"/.sdkman/candidates/java/21* \
    "$HOME"/jdk/jdk-17* /usr/lib/jvm/java-17-* \
    "$HOME"/.jdks/*-17* "$HOME"/.sdkman/candidates/java/17* ; do
    [ -x "$c/bin/javac" ] && { echo "$c"; return; }
  done
  return 1
}

# ---- resolve a cmake (a pip package's bundled one preferred) -----------------------------
# One that answers: pip leaves its ~/.local/bin/cmake script behind when the Python it belongs
# to goes, and that script then comes first on the PATH and only fails, halfway into a build.
pick_cmake() {
  local c
  while IFS= read -r c; do
    [ -x "$c" ] && "$c" --version >/dev/null 2>&1 && { echo "$c"; return; }
  done < <(ls -d "$HOME"/.local/lib/python3*/site-packages/cmake/data/bin/cmake 2>/dev/null || true; type -aP cmake)
  return 1
}

# ---- resolve the NDK -----------------------------------------------------------------
pick_ndk() {
  [ -n "${ANDROID_NDK_ROOT:-}" ] && { echo "$ANDROID_NDK_ROOT"; return; }
  [ -n "${NDK_HOME:-}" ] && { echo "$NDK_HOME"; return; }
  ls -d "${ANDROID_HOME:-$HOME/Android/Sdk}"/ndk/* 2>/dev/null | sort -V | tail -1
}

# ---- Linux system headers the desktop build links against (no root) -------------------
# cpal's ALSA host needs libasound's headers and pkg-config file, which live in
# libasound2-dev — not in the runtime library every desktop already has. On a machine
# without it the build dies in alsa-sys' build script ("The system library `alsa`
# required by crate `alsa-sys` was not found"), which is exactly what a fresh Mint
# install did, 2026-11. There is no sudo here, so do what the NSIS step does: download
# the package, unpack it under the user's home, and point pkg-config at it. Two fix-ups
# make that usable from somewhere other than /usr: the .pc file's prefix, and the
# unversioned libasound.so link (relative to /usr/lib in the package, so it is re-aimed
# at the system's runtime library, which is what the binary loads anyway).
SYSDEV="$HOME/.local/opt/sysdev"
ensure_linux_prereqs() {
  pkg-config --exists alsa 2>/dev/null && return 0
  local multiarch; multiarch="$(gcc -dumpmachine 2>/dev/null || echo x86_64-linux-gnu)"
  if [ ! -f "$SYSDEV/pkgconfig/alsa.pc" ]; then
    log "libasound2-dev is not installed — unpacking it into $SYSDEV (no root)"
    [ -e "/usr/lib/$multiarch/libasound.so.2" ] \
      || die "libasound.so.2 not found — install the ALSA runtime library first"
    local tmp; tmp="$(mktemp -d)"
    ( cd "$tmp" && apt-get download libasound2-dev >/dev/null \
      && mkdir -p "$SYSDEV/root" "$SYSDEV/pkgconfig" \
      && for d in ./*.deb; do dpkg-deb -x "$d" "$SYSDEV/root"; done ) \
      || die "could not fetch libasound2-dev (apt-get download)"
    rm -rf "$tmp"
    ln -sfn "/usr/lib/$multiarch/libasound.so.2" "$SYSDEV/root/usr/lib/$multiarch/libasound.so"
    sed "s|^prefix=/usr|prefix=$SYSDEV/root/usr|; s|^exec_prefix=/usr|exec_prefix=$SYSDEV/root/usr|" \
      "$SYSDEV/root/usr/lib/$multiarch/pkgconfig/alsa.pc" > "$SYSDEV/pkgconfig/alsa.pc"
  fi
  export PKG_CONFIG_PATH="$SYSDEV/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
  pkg-config --exists alsa || die "ALSA headers still not visible to pkg-config ($SYSDEV)"
  log "using ALSA headers unpacked in $SYSDEV"
}

# ---- what can be known before anything is written --------------------------------------
# Read-only. Says everything that is missing, not only the first thing.
preflight() {
  local bad=() dirty ndk t
  need() { for t in "$@"; do command -v "$t" >/dev/null || bad+=("$t not found"); done; }
  need git cargo cargo-tauri python3
  dirty="$(git -C "$REPO" status --porcelain 2>&1)" || bad+=("not a git checkout: $REPO")
  if [ -n "$dirty" ] && [ -z "${SONA_DIRTY_OK:-}" ]; then
    bad+=("uncommitted changes: commit them, or SONA_DIRTY_OK=1 to build with them
$(head -10 <<< "$dirty" | sed 's/^/        /')")
  fi
  grep -qE '"version": *"[0-9]+\.[0-9]+\.[0-9]+"' "$TAURI_CONF" || bad+=("no version in $TAURI_CONF")
  if [ -e "$DEST" ]; then [ -d "$DEST" ] && [ -w "$DEST" ]; else [ -w "$(dirname "$DEST")" ]; fi \
    || bad+=("cannot write to $DEST")
  # A new dependency whose license nobody has looked at, or a list older than Cargo.lock.
  if command -v python3 >/dev/null; then
    t="$(python3 "$REPO/packaging/licenses/collect.py" --check 2>&1)" || bad+=("the licenses of what goes into the packages:
$(sed 's/^/        /' <<< "$t")")
  fi
  # (The container has its own.)
  if builds apk || builds exe || [ -n "$HOST_BASE" ]; then
    pick_cmake >/dev/null || bad+=("no usable cmake found")
  fi
  if builds deb && [ -n "$OLD_BASE" ]; then
    need docker
    docker info >/dev/null 2>&1 || bad+=("docker does not answer (the .deb is compiled in a container; --host-base does without, for a try-out)")
  elif builds deb; then
    need pkg-config cc nasm
    for t in gtk+-3.0 webkit2gtk-4.1; do
      pkg-config --exists "$t" 2>/dev/null || bad+=("$t: no development files (pkg-config)")
    done
    pkg-config --exists alsa 2>/dev/null || [ -f "$SYSDEV/pkgconfig/alsa.pc" ] || need apt-get dpkg-deb
  fi
  if builds deb; then
    need dpkg-deb
    [ -z "${SONA_APT_KEYRING:-}" ] || [ -f "$SONA_APT_KEYRING" ] \
      || bad+=("SONA_APT_KEYRING names a file that is not there: $SONA_APT_KEYRING (the .deb would not enroll the apt repository)")
  fi
  if builds pkg; then need dpkg-deb readelf zstd; fi
  if builds apk || builds exe; then
    ndk="$(pick_ndk)" || true
    [ -d "${ndk:-/nonexistent}" ] || bad+=("no Android NDK found (for the exe too: its LLVM is the compiler)")
  fi
  if builds apk; then
    need unzip
    pick_jdk >/dev/null || bad+=("no JDK 17/21 found (JDK 25 breaks Gradle/AGP)")
    # Without it the APK builds, unsigned: no phone installs that over the last release.
    [ "$MODE" != release ] || [ -f "${SONA_KEYSTORE_PROPS:-$HOME/.config/sona-release/android-keystore.properties}" ] \
      || bad+=("no Android signing configuration (SONA_KEYSTORE_PROPS): the APK would be unsigned")
  fi
  if builds exe; then
    need rustup bwrap nasm
    [ -x "$HOME/.local/bin/ninja" ] || command -v ninja >/dev/null || command -v pip >/dev/null \
      || command -v uv >/dev/null || bad+=("ninja missing and neither pip nor uv is available to install it")
    [ -x "$NSIS_PREFIX/usr/bin/makensis" ] || need apt-get dpkg-deb
  fi
  [ ${#bad[@]} -eq 0 ] || { printf 'error: cannot build "%s"; nothing was changed\n' "$MODE"; printf '  - %s\n' "${bad[@]}"; exit 1; } >&2
}

# ---- version bump: every build run gets a fresh, strictly increasing patch number ----
# Single source of truth is tauri.conf.json (Android's versionCode derives from it:
# major*1e6 + minor*1e3 + patch, so patch bumps keep upgrade installs working). The
# bump is committed immediately — two builds must never share a version number.
bump_version() {
  local cur next
  cur="$(grep -oE '"version": *"[0-9]+\.[0-9]+\.[0-9]+"' "$TAURI_CONF" | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
  [ -n "$cur" ] || die "cannot read version from tauri.conf.json"
  # Escape hatch: rebuild the version already committed (e.g. a prior run bumped, then a
  # build step failed) instead of bumping past it. Only the build steps re-run.
  if [ -n "${SONA_NO_BUMP:-}" ]; then
    VERSION="$cur"
    log "version: keeping $cur (SONA_NO_BUMP set — no bump, no commit)"
    return
  fi
  next="${cur%.*}.$(( ${cur##*.} + 1 ))"
  sed -i "s|\"version\": \"$cur\"|\"version\": \"$next\"|" "$TAURI_CONF"
  # Only this file, whatever else is staged.
  git -C "$REPO" commit -q -m "chore(release): v$next" -- "$TAURI_CONF" || {
    sed -i "s|\"version\": \"$next\"|\"version\": \"$cur\"|" "$TAURI_CONF"
    die "the version bump could not be committed; the version is $cur again"
  }
  log "version: $cur -> $next (committed)"
  VERSION="$next"
}

# ---- update channel (in-app updates, src-tauri/src/update.rs) -------------------------
# clients/desktop/.env.update (gitignored) bakes the channel into the binaries:
#   SONA_UPDATE_BASE    e.g. https://relay.example.org   (serves /updates + /apt)
#   SONA_UPDATE_PUBKEY  minisign public key (the base64 line of the .pub file)
#   SONA_APT_KEYRING    path to the exported binary GPG archive key (for deb enrollment)
# Missing file = builds ship with in-app updates disabled. deploy/publish-updates.sh
# generates the keys and prints this file's contents on first run.
load_update_env() {
  if [ -f "$DESKTOP/.env.update" ]; then
    log "sourcing update-channel config from clients/desktop/.env.update"
    set -a; . "$DESKTOP/.env.update"; set +a
  else
    log "no clients/desktop/.env.update — building with in-app updates disabled"
  fi
}

# ---- Windows cross-build (x86_64-pc-windows-msvc via cargo-xwin, NSIS installer) ------
# No Windows box and no sudo needed. One-time prerequisites are auto-installed to the
# user's home. WHY each piece (all real failures on this box, 2026-07-19):
#   * clang-cl/lld-link: taken from the Android NDK's LLVM (no system clang here); a
#     tiny wrapper script gives NDK clang the `--driver-mode=cl` personality.
#   * makensis: Ubuntu package extracted with dpkg-deb into ~/.local/opt/nsis (no root).
#     The binary has /usr/share/nsis BAKED IN (no NSISDIR env support), so a wrapper
#     bind-mounts the extracted data dir over that path with bubblewrap (bwrap ships
#     with Ubuntu). tauri-bundler additionally reads $NSIS_PATH for Plugins/Stubs.
#   * TARGET_CFLAGS=-FIintrin.h: mozjpeg-sys uses MSVC intrinsics (_BitScanForward64)
#     without including <intrin.h>; real MSVC auto-declares them, clang-cl does not.
#   * cmake wrapper (cmake-sona): clang-cl defines _MSC_VER, so opus's "#ifdef _MSC_VER"
#     __builtin_ctz fallback redefines clang's builtin in silk/x86/NSQ_del_dec_avx2.c.
#     The wrapper appends -DOPUS_X86_MAY_HAVE_AVX2=OFF to opusic-sys configures only
#     (SSE4.1 paths remain). It also pins the cmake that works.
#   * ninja: cargo-xwin forces the Ninja generator; pip-installed, ~/.local/bin.
XWIN_TOOLS="$HOME/.local/opt/xwin-tools"
NSIS_PREFIX="$HOME/.local/opt/nsis"

ensure_exe_prereqs() {
  rustup target list --installed | grep -q x86_64-pc-windows-msvc || {
    log "installing rust target x86_64-pc-windows-msvc"
    rustup target add x86_64-pc-windows-msvc
  }
  command -v cargo-xwin >/dev/null || { log "installing cargo-xwin"; cargo install cargo-xwin; }
  # pip where there is one; `uv` otherwise (a box with no python3-pip still tends to
  # have it, and both drop the same self-contained binary in ~/.local/bin).
  [ -x "$HOME/.local/bin/ninja" ] || command -v ninja >/dev/null || {
    if command -v pip >/dev/null; then
      log "installing ninja (pip --user)"
      pip install --user --break-system-packages ninja
    elif command -v uv >/dev/null; then
      log "installing ninja (uv tool)"
      uv tool install ninja
    else
      die "ninja missing and neither pip nor uv is available to install it"
    fi
  }

  # NDK LLVM → clang-cl / lld-link / llvm-lib / llvm-rc
  local ndkbin
  ndkbin="$(ls -d "${ANDROID_HOME:-$HOME/Android/Sdk}"/ndk/*/toolchains/llvm/prebuilt/linux-x86_64/bin 2>/dev/null | sort -V | tail -1)"
  [ -n "$ndkbin" ] || die "no Android NDK LLVM found (source of clang-cl for the cross-build)"
  mkdir -p "$XWIN_TOOLS"
  # libwebp (stickers) keeps the code for each instruction set in files of its own and picks
  # one when it runs. Microsoft's compiler takes them as they are; clang wants to be told what
  # each may use, and the crate that builds them can only tell all files or none.
  {
    printf '#!/bin/sh\ncase "$* " in\n'
    printf '  *_sse41.c\\ *) set -- -msse4.1 "$@" ;;\n  *_avx2.c\\ *) set -- -mavx2 "$@" ;;\nesac\n'
    printf 'exec "%s/clang" --driver-mode=cl "$@"\n' "$ndkbin"
  } > "$XWIN_TOOLS/clang-cl"
  chmod +x "$XWIN_TOOLS/clang-cl"
  ln -sf "$ndkbin/lld-link" "$XWIN_TOOLS/lld-link"
  ln -sf "$ndkbin/llvm-lib" "$XWIN_TOOLS/llvm-lib"
  ln -sf "$ndkbin/llvm-rc"  "$XWIN_TOOLS/llvm-rc"
  # cc-rs archives some C crates for this target with llvm-ar rather than llvm-lib
  # (ring: 'failed to find tool "llvm-ar"'). A box with a system LLVM has it on PATH
  # already; one with only a versioned llvm-NN package does not. The NDK ships it.
  for tool in llvm-ar llvm-ranlib llvm-nm llvm-dlltool llvm-objcopy; do
    [ -x "$ndkbin/$tool" ] && ln -sf "$ndkbin/$tool" "$XWIN_TOOLS/$tool"
  done

  # NSIS without root: extract the Ubuntu debs into ~/.local/opt/nsis
  if [ ! -x "$NSIS_PREFIX/usr/bin/makensis" ]; then
    log "extracting NSIS debs into $NSIS_PREFIX (no root install)"
    local tmp; tmp="$(mktemp -d)"
    ( cd "$tmp" && apt-get download nsis nsis-common >/dev/null \
      && mkdir -p "$NSIS_PREFIX" \
      && for d in ./*.deb; do dpkg-deb -x "$d" "$NSIS_PREFIX"; done )
    rm -rf "$tmp"
    [ -x "$NSIS_PREFIX/usr/bin/makensis" ] || die "NSIS extraction failed"
  fi
  command -v bwrap >/dev/null || die "bubblewrap (bwrap) missing — needed to remap makensis's baked /usr/share/nsis"
  cat > "$XWIN_TOOLS/makensis" <<'WRAP'
#!/bin/sh
# Ubuntu's makensis has /usr/share/nsis baked in (no NSISDIR env support) and nsis
# isn't root-installed here: bind the extracted data dir over that path in a
# bubblewrap mount namespace.
exec bwrap --dev-bind / / --tmpfs /usr/share \
  --ro-bind "$HOME/.local/opt/nsis/usr/share/nsis" /usr/share/nsis \
  "$HOME/.local/opt/nsis/usr/bin/makensis" "$@"
WRAP
  chmod +x "$XWIN_TOOLS/makensis"

  # cmake wrapper (see header). Regenerated every run so the pinned path stays fresh.
  local realcmake; realcmake="$(pick_cmake)" || die "no usable cmake found"
  {
    printf '#!/bin/sh\nREAL="%s"\n' "$realcmake"
    printf 'case "$1" in --build) exec "$REAL" "$@" ;; esac\n'
    printf 'case "$*" in *opusic-sys*) exec "$REAL" "$@" -DOPUS_X86_MAY_HAVE_AVX2=OFF ;; *) exec "$REAL" "$@" ;; esac\n'
  } > "$XWIN_TOOLS/cmake-sona"
  chmod +x "$XWIN_TOOLS/cmake-sona"
}

build_exe() {
  ensure_exe_prereqs
  log "building Windows NSIS installer (cross, cargo-xwin)"
  # Beside the program, in its folder. Read by the tauri CLI for a Windows target alone.
  local doc="$DESKTOP/src-tauri/target/doc-windows" wconf="$DESKTOP/src-tauri/tauri.windows.conf.json"
  notices windows "$doc/$NOTICES"
  printf '{ "bundle": { "resources": { "%s": "LICENSE.txt", "%s": "%s" } } }\n' \
    "$REPO/LICENSE" "$doc/$NOTICES" "$NOTICES" > "$wconf"
  local stamp; stamp="$(mktemp)"
  ( cd "$DESKTOP" && \
    env PATH="$XWIN_TOOLS:$HOME/.local/bin:$PATH" \
        NSIS_PATH="$NSIS_PREFIX/usr/share/nsis" \
        TARGET_CFLAGS="-FIintrin.h" \
        CMAKE="$XWIN_TOOLS/cmake-sona" \
        cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis ) 1>&2 \
    || { rm -f "$wconf"; die "windows cross-build failed"; }
  # It names files in target/: left here it would stop every later build for Windows without them.
  rm -f "$wconf"
  local exe
  exe="$(pick_fresh "$stamp" ".exe" "$DESKTOP"/src-tauri/target/x86_64-pc-windows-msvc/release/bundle/nsis/*.exe)"
  cp "$exe" "$DEST/"
  echo "$exe"
}

# ---- whose work is in it ---------------------------------------------------------------
# packaging/licenses/collect.py keeps the list the app shows (Settings); every package has it as
# a text of its own as well, for whoever looks into the package and not into the app.
NOTICES=THIRD-PARTY-LICENSES.txt
notices() { # notices <linux|windows|android> <file>
  mkdir -p "$(dirname "$2")"
  python3 "$REPO/packaging/licenses/collect.py" --text "$1" > "$2" && [ -s "$2" ] || die "no license texts for $1"
}

# ---- artifact selection ---------------------------------------------------------------
# Pick the newest match, and REFUSE one that predates this build. A stage that fails but
# still exits 0 (tauri has done exactly that on a cross-build compile error) would
# otherwise hand back the PREVIOUS release's file and it would ship as the new version —
# which is how a stale 0.1.14 Windows installer once came out of a 0.1.15 release run.
pick_fresh() { # pick_fresh <stamp-file> <what> <glob...>
  local stamp="$1" what="$2"; shift 2
  local f
  f="$(ls -t "$@" 2>/dev/null | head -1)"
  [ -n "$f" ] && [ -f "$f" ] || die "no $what produced"
  [ "$f" -nt "$stamp" ] || die "$what is STALE: $f predates this run — the build stage failed silently"
  printf '%s\n' "$f"
}

# ---- the .deb on an older system (unless --host-base) -----------------------------------
# A binary needs at least the glibc it was linked against, and this machine's is newer than
# what Ubuntu 22.04 and Debian 12 have. So compile where it is old. The tree is mounted at its
# own path and the build runs as this user; its target directory is its own, because cargo
# cannot tell that C code compiled against another glibc, or by another compiler, must not be
# linked in.
OLD_BASE_CACHE="${SONA_OLD_BASE_CACHE:-$HOME/.cache/sona-old-base}"
old_base_versions() {
  RUST_PIN="$(sed -n 's/^channel = "\(.*\)"$/\1/p' "$REPO/rust-toolchain.toml")"
  TAURI_PIN="$(cargo tauri --version | awk '{print $2}')"
  # A change to the Dockerfile is another image, and another target directory (below).
  OLD_BASE_ID="rust$RUST_PIN-tauri$TAURI_PIN-$(sha256sum "$REPO/packaging/deb/Dockerfile" | head -c 8)"
  OLD_BASE_IMAGE="sona-deb-base:$OLD_BASE_ID"
}
ensure_old_base() {
  old_base_versions
  [ -n "$RUST_PIN" ] && [ -n "$TAURI_PIN" ] || die "cannot tell the Rust or the tauri-cli version to build with"
  mkdir -p "$OLD_BASE_CACHE"
  docker image inspect "$OLD_BASE_IMAGE" >/dev/null 2>&1 && return
  log "building the image $OLD_BASE_IMAGE (once; it compiles the tauri CLI)"
  docker build --build-arg RUST_VERSION="$RUST_PIN" --build-arg TAURI_CLI_VERSION="$TAURI_PIN" \
    ${CARGO_BUILD_JOBS:+--build-arg CARGO_BUILD_JOBS} \
    -t "$OLD_BASE_IMAGE" "$REPO/packaging/deb" 1>&2 || die "no image to build in"
}
deb_in_old_base() {
  old_base_versions
  local target="$DESKTOP/src-tauri/target/old-base/$OLD_BASE_ID" out="$DESKTOP/src-tauri/target/release/bundle/deb" pass=() v
  # The update channel's settings are compiled in.
  while IFS= read -r v; do pass+=(-e "$v"); done < <(compgen -e SONA_)
  rm -rf "$target/release/bundle/deb"
  docker run --rm --init --name "sona-deb-build-$$" --user "$(id -u):$(id -g)" \
    -v "$REPO:$REPO" -v "$OLD_BASE_CACHE:$OLD_BASE_CACHE" -w "$DESKTOP" \
    --cpus "${SONA_OLD_BASE_CPUS:-$(nproc)}" --cpu-shares 256 ${SONA_OLD_BASE_MEMORY:+--memory "$SONA_OLD_BASE_MEMORY"} "${pass[@]}" -e HOME="$OLD_BASE_CACHE" -e CARGO_HOME="$OLD_BASE_CACHE/cargo" \
    -e RUSTUP_TOOLCHAIN="$RUST_PIN" -e CARGO_TARGET_DIR="$target" -e CARGO_BUILD_JOBS \
    "$OLD_BASE_IMAGE" cargo tauri build --bundles deb || return 1
  mkdir -p "$out"
  cp "$target"/release/bundle/deb/*.deb "$out/"
}

build_deb() {
  log "building desktop .deb"
  # Files of the package that tauri.conf.json cannot name, in tauri.linux.conf.json: the
  # licenses, and what makes it a self-enrolling deb (Chrome/VS Code model): ship the apt source + archive keyring so
  # installed machines get every future version through plain `apt upgrade`. Generated
  # into tauri.linux.conf.json (gitignored, auto-merged by the tauri CLI on Linux
  # bundles only) so the public repo stays free of any operator-specific host.
  local lconf="$DESKTOP/src-tauri/tauri.linux.conf.json" doc="$DESKTOP/src-tauri/target/doc"
  notices linux "$doc/$NOTICES"
  cat > "$doc/copyright" <<EOF
Sona, https://github.com/dkirichev/Sona

Sona is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License, version 3 or (at your option) any later version. On Debian systems
its text is in /usr/share/common-licenses/GPL-3.

What is in it by others, and their licenses: $NOTICES in this directory.
EOF
  local files=(
    "/usr/share/doc/sona/copyright" "$doc/copyright"
    "/usr/share/doc/sona/$NOTICES" "$doc/$NOTICES"
  )
  if [ -n "${SONA_UPDATE_BASE:-}" ] && [ -n "${SONA_APT_KEYRING:-}" ] && [ -f "${SONA_APT_KEYRING:-}" ]; then
    local enroll="$DESKTOP/src-tauri/target/apt-enroll"
    mkdir -p "$enroll"
    printf 'deb [arch=amd64 signed-by=/usr/share/keyrings/sona-archive.gpg] %s/apt stable main\n' \
      "${SONA_UPDATE_BASE%/}" > "$enroll/sona.list"
    cp "$SONA_APT_KEYRING" "$enroll/sona-archive.gpg"
    files+=(
      "/etc/apt/sources.list.d/sona.list" "$enroll/sona.list"
      "/usr/share/keyrings/sona-archive.gpg" "$enroll/sona-archive.gpg"
    )
    log "deb self-enrolls apt repo: ${SONA_UPDATE_BASE%/}/apt"
  else
    log "no SONA_UPDATE_BASE/SONA_APT_KEYRING — plain deb (no apt enrollment)"
  fi
  {
    printf '{ "bundle": { "linux": { "deb": { "files": {\n'
    printf '  "%s": "%s",\n' "${files[@]}" | sed '$ s/,$//'
    printf '} } } } }\n'
  } > "$lconf"
  local stamp; stamp="$(mktemp)"
  if [ -n "$OLD_BASE" ]; then
    deb_in_old_base 1>&2 || die ".deb build failed (in the container)"
    deliver_deb "$stamp"
    return
  fi
  # opusic-sys builds Opus via cmake here too, and would take the first on the PATH.
  local CMAKE_BIN; CMAKE_BIN="$(pick_cmake)" || die "no usable cmake found"
  ensure_linux_prereqs 1>&2
  ( cd "$DESKTOP" && CMAKE="$CMAKE_BIN" cargo tauri build --bundles deb ) 1>&2 || die ".deb build failed"
  deliver_deb "$stamp"
}

# OpenH264's build goes on without a word when it cannot assemble: the program works, and
# needs several times the processor for every picture of a call.
has_assembly() { grep -qa WelsSampleSad16x16_sse2 "$1"; }

deliver_deb() { # deliver_deb <stamp-file>
  local deb tmp
  deb="$(pick_fresh "$1" ".deb" "$DESKTOP"/src-tauri/target/release/bundle/deb/*.deb)"
  tmp="$(mktemp -d)"
  dpkg-deb -x "$deb" "$tmp" || die "cannot unpack $deb"
  has_assembly "$tmp/usr/bin/sona-desktop" \
    || { rm -rf "$tmp"; die "the .deb's video code was built without its assembly (is nasm there?)"; }
  rm -rf "$tmp"
  cp "$deb" "$DEST/"
  echo "$deb"
}

# The Arch package is the .deb's files under a pacman header: no second compile, no docker
# (packaging/arch/build-package.sh says why). It fails on a library no Arch package has been
# named for, which is why it comes right after the deb: name it in packaging/arch/sonames
# (commit that) and run again with SONA_NO_BUMP=1.
build_pkg() { # build_pkg <deb>
  log "building Arch package"
  local pkg
  pkg="$("$REPO/packaging/arch/build-package.sh" "$1" "$DESKTOP/src-tauri/target/release/bundle/pacman")" \
    || die "Arch package failed (the .deb itself is fine: $1)"
  cp "$pkg" "$DEST/"
  echo "$pkg"
}

# Refuse an APK whose native libraries cannot be loaded on a 16 KB-page device.
# Android 15+ devices may run with 16 KB pages; a .so with 4 KB-aligned LOAD segments
# fails to map there and the app dies at startup. build.rs asks the linker for 16 KB,
# but the alignment used to depend silently on the NDK (r28+ default 16 KB, r27 4 KB) —
# 0.1.62 was first built on an r27 box and came out 4 KB where 0.1.61 had been 16 KB,
# and only a size comparison of the two APKs gave it away. So it is checked, on the
# artifact that ships.
check_16k_pages() { # check_16k_pages <apk> <ndk>
  local apk="$1" ndk="$2" readelf tmp lib bad=0
  readelf="$(ls "$ndk"/toolchains/llvm/prebuilt/*/bin/llvm-readelf 2>/dev/null | head -1)"
  [ -x "$readelf" ] || { log "WARNING: no llvm-readelf in the NDK — 16 KB alignment NOT checked"; return 0; }
  tmp="$(mktemp -d)"
  unzip -q -o "$apk" 'lib/*' -d "$tmp" || die "cannot unpack $apk to check its libraries"
  local align
  while IFS= read -r lib; do
    # Not a reason to refuse the APK: it works, it is only some 18 MB bigger.
    if "$readelf" -SW "$lib" | grep -q '\.symtab'; then
      log "WARNING: ships with its symbols (gradle did not strip it): ${lib#"$tmp"/}"
    fi
    # The last column of each LOAD line is the segment's alignment, in hex. Compared in
    # the shell: `strtonum` is gawk-only and this box's awk is mawk.
    while IFS= read -r align; do
      if [ "$(( align ))" -lt 16384 ]; then
        log "NOT 16 KB aligned ($align): ${lib#"$tmp"/}"
        bad=1
        break
      fi
    done < <("$readelf" -lW "$lib" | awk '$1=="LOAD"{print $NF}')
  done < <(find "$tmp/lib" -name '*.so')
  rm -rf "$tmp"
  [ "$bad" -eq 0 ] || die "the APK has native libraries a 16 KB-page device cannot load"
  log "native libraries are 16 KB aligned"
}

# Like build_deb/build_exe this runs inside $(…): its stdout IS its return value (the
# artifact path), so every tool it runs is sent to stderr. They used not to be, and the
# closing summary printed the hardening script's chatter where the APK path belonged.
build_apk() {
  local JDK CMAKE_BIN NDK
  JDK="$(pick_jdk)"   || die "no JDK 17/21 found (JDK 25 breaks Gradle/AGP)"
  CMAKE_BIN="$(pick_cmake)" || die "no usable cmake found"
  NDK="$(pick_ndk)"  || die "no Android NDK found"
  log "JDK=$JDK"
  log "CMAKE=$CMAKE_BIN ($("$CMAKE_BIN" --version | head -1))"
  log "NDK=$NDK"

  export JAVA_HOME="$JDK"
  export PATH="$JDK/bin:$PATH"
  export CMAKE="$CMAKE_BIN"
  export ANDROID_NDK_ROOT="$NDK" ANDROID_NDK="$NDK"
  # The tauri CLI wants these two by name and does not guess them; a shell that never
  # had them exported (nothing in ~/.bashrc on a machine set up through Android Studio)
  # fails `android init` before anything is built.
  export ANDROID_HOME="${ANDROID_HOME:-$HOME/Android/Sdk}"
  export NDK_HOME="${NDK_HOME:-$NDK}"

  # FCM identifiers (public, but kept out of the repo for reproducible builds).
  # Without them the APK builds fine — push modes P/C+P are simply unavailable.
  if [ -f "$DESKTOP/.env.fcm" ]; then
    log "sourcing FCM build fields from clients/desktop/.env.fcm"
    set -a; . "$DESKTOP/.env.fcm"; set +a
  else
    log "no clients/desktop/.env.fcm — building without FCM (push modes disabled)"
  fi

  # The Android project (gen/android) is generated per machine, not committed — a fresh
  # or recreated tree has none, and hardening edits files that init produces. Generate it
  # first when absent. (Signing still needs gen/android/keystore.properties per machine.)
  if [ ! -d "$DESKTOP/src-tauri/gen/android/app" ]; then
    log "generating Android project (cargo tauri android init)"
    ( cd "$DESKTOP" && cargo tauri android init ) 1>&2
  fi

  # `android init` ships STOCK Tauri launcher icons; stamp the Sona icon into the fresh
  # res/mipmap-* so the APK isn't ugly. `tauri icon` also re-encodes the committed
  # desktop/iOS icons — revert those, leaving only the (gitignored) gen/android mipmaps.
  log "stamping Sona launcher icons"
  ( cd "$DESKTOP" && cargo tauri icon src-tauri/icons/icon.png >/dev/null 2>&1 )
  git -C "$REPO" checkout -- clients/desktop/src-tauri/icons 2>/dev/null || true

  log "applying Android hardening"
  ( cd "$DESKTOP" && bash scripts/harden-android.sh ) 1>&2
  # Pin the cleartext placeholder to literal false (generated manifest; regenerated on init).
  local manifest="$DESKTOP/src-tauri/gen/android/app/src/main/AndroidManifest.xml"
  [ -f "$manifest" ] && sed -i 's/android:usesCleartextTraffic="${usesCleartextTraffic}"/android:usesCleartextTraffic="false"/' "$manifest" || true
  ( cd "$DESKTOP" && bash scripts/harden-android.sh --check ) 1>&2 || die "hardening check failed"

  notices android "$DESKTOP/src-tauri/gen/android/app/src/main/assets/$NOTICES"

  # Restore the release signing config from its DURABLE home (kept with the other release
  # keys outside the repo — the gen/ copy is regenerated on every init and was lost when
  # the working dir was deleted, which is why 0.1.7's key became unrecoverable). Harden
  # step 12 wired gradle to read gen/android/keystore.properties; supply it here. Override
  # the source with SONA_KEYSTORE_PROPS.
  local ks_props="${SONA_KEYSTORE_PROPS:-$HOME/.config/sona-release/android-keystore.properties}"
  if [ -f "$ks_props" ]; then
    cp "$ks_props" "$DESKTOP/src-tauri/gen/android/keystore.properties"
    log "restored release signing config from $ks_props"
  else
    log "WARNING: no keystore.properties at $ks_props — the APK will build UNSIGNED"
  fi

  # Fresh opus dirs avoid a stale CMakeCache pinning a bad install prefix.
  rm -rf "$DESKTOP"/src-tauri/target/*-linux-android*/release/build/opusic-sys-* 2>/dev/null || true

  log "building arm64 .apk"
  local stamp; stamp="$(mktemp)"
  ( cd "$DESKTOP" && cargo tauri android build --target aarch64 --apk ) 1>&2 || die ".apk build failed"
  local apk
  apk="$(pick_fresh "$stamp" ".apk" "$DESKTOP"/src-tauri/gen/android/app/build/outputs/apk/universal/release/*.apk)"
  check_16k_pages "$apk" "$NDK"
  # Gradle's libraries are in no lock file: they are known by the marks they leave.
  python3 "$REPO/packaging/licenses/collect.py" --check-apk "$apk" 1>&2 \
    || log "WARNING: the license list lacks a library of the APK (above)"
  cp "$apk" "$DEST/Sona-${VERSION}-arm64.apk"
  echo "$apk"
}

# Runs a build step and puts the path it answers with into a variable. The answer is the last
# line of the step's stdout, and has to be a file: a tool that prints there one day must not
# turn the path into two lines, and a step whose inner check failed can still end with
# status 0 and no path (`set -e` does not reach into $(…)). By now the version bump is
# committed, so a failure says how to go on without another.
built() { # built <variable> <step> [argument...]
  local var="$1" out; shift
  if ! out="$("$@")" || ! { out="${out##*$'\n'}"; [ -f "$out" ]; }; then
    die "$1 failed. v$VERSION is already committed: fix the cause, then run
       SONA_NO_BUMP=1 $REPO/.claude/skills/sona-build/build.sh $MODE"
  fi
  printf -v "$var" '%s' "$out"
}

load_update_env
preflight
[ -z "$CHECK_ONLY" ] || { log "nothing in the way of: build.sh $MODE"; exit 0; }
mkdir -p "$DEST"
# What a build fetches or unpacks for itself comes before the bump as well.
if [ -n "$OLD_BASE" ]; then ensure_old_base; elif builds deb; then ( ensure_linux_prereqs ) 1>&2; fi
if builds exe; then ensure_exe_prereqs 1>&2; fi
bump_version
DEB_OUT="" PKG_OUT="" APK_OUT="" EXE_OUT=""
case "$MODE" in
  deb) built DEB_OUT build_deb ;;
  apk) built APK_OUT build_apk ;;
  exe) built EXE_OUT build_exe ;;
  pkg) built DEB_OUT build_deb; built PKG_OUT build_pkg "$DEB_OUT" ;;
  all) built DEB_OUT build_deb; built APK_OUT build_apk ;;
  release)
    built DEB_OUT build_deb
    built PKG_OUT build_pkg "$DEB_OUT"
    built APK_OUT build_apk
    built EXE_OUT build_exe
    ;;
esac

echo
log "done. artifacts:"
[ -n "$DEB_OUT" ] && echo "  .deb: $DEB_OUT  (copied to $DEST/)"
[ -n "$PKG_OUT" ] && echo "  Arch: $PKG_OUT  (copied to $DEST/)"
[ -n "$APK_OUT" ] && echo "  .apk: $APK_OUT  (copied to $DEST/Sona-${VERSION}-arm64.apk)"
[ -n "$EXE_OUT" ] && echo "  .exe: $EXE_OUT  (copied to $DEST/)"
exit 0
