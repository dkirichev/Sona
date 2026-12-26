#!/usr/bin/env bash
# Runs deploy/push.sh for real, against nothing real.
#
#   ./scripts/test-push.sh
#
# The script is COPIED into a temporary repository, so it cannot find this one's
# deploy/.env.publish. docker, ssh and scp are stand-ins: the "container" writes two small
# scripts, the "server" is a directory. So are systemctl, journalctl, curl and sleep, which only the
# part that runs on the server calls. A relay "runs" unless its binary says broken.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
export T HOME="$T/home"
unset "${!SONA_@}" SSH_AUTH_SOCK 2>/dev/null || true
BIN="$T/server/bin"
mkdir -p "$HOME" "$T/bin" "$T/repo/deploy" "$BIN"
cp "$REPO/deploy/push.sh" "$T/repo/deploy/"
fail() { echo "FAIL: $*" >&2; [ ! -f "$T/log" ] || cat "$T/log" >&2; exit 1; }

stub() { { echo '#!/usr/bin/env bash'; cat; } > "$T/bin/$1"; chmod +x "$T/bin/$1"; }
stub docker <<'SH'
[ "$1" = run ] || exit 99
out="$T/repo/target/vps/release"; mkdir -p "$out"
cp "$T/relay" "$out/server"; cp "$T/auditor" "$out/sona-auditor"; chmod +x "$out/"*
echo built >> "$T/builds"
SH
stub scp <<'SH'
case "$2" in "test-host:$T/server/"*) cp "$1" "${2#test-host:}" ;; *) echo "scp to $2" >&2; exit 99 ;; esac
SH
stub ssh <<'SH'
[ "$1" = test-host ] || { echo "ssh to $1" >&2; exit 99; }
shift; exec bash -c "$*"
SH
stub systemctl <<'SH'
echo "$*" >> "$T/systemctl"
case "$1 ${!#}" in
  "is-active sona-relay") ! grep -q broken "$T/server/bin/sona-relay" ;;
  "is-enabled sona-auditor") [ ! -e "$T/no-auditor" ] ;;
esac
SH
stub curl <<'SH'
! grep -q mute "$T/server/bin/sona-relay"
SH
# shellcheck disable=SC2016  # the stand-in's own $2
stub journalctl <<<'echo "the last words of $2"'
stub sleep <<<'exit 0'
export PATH="$T/bin:$PATH"

push() { SONA_SSH_HOST=test-host SONA_BIN_DIR="$BIN" bash "$T/repo/deploy/push.sh" "$@" >"$T/log" 2>&1 </dev/null; }
release() { echo "relay $1" > "$T/relay"; echo "auditor ${2:-$1}" > "$T/auditor"; }
installed() { # installed <relay> <auditor> <previous relay> <previous auditor>
  local names=(sona-relay sona-auditor sona-relay.previous sona-auditor.previous) want=("relay $1" "auditor $2" "relay $3" "auditor $4") i
  for i in 0 1 2 3; do
    [ "$(cat "$BIN/${names[i]}" 2>/dev/null || true)" = "${want[i]}" ] || fail "${names[i]} is not '${want[i]}'"
  done
  [ -z "$(find "$BIN" -name '.*' -type f)" ] || fail "something half done was left behind"
}
said() { grep -qF -- "$1" "$T/log" || fail "does not say: $1"; }

release 1; push || fail "the first push"
[ "$(find "$BIN" -type f | wc -l)" = 2 ] || fail "a first push has nothing to keep"
[ -x "$BIN/sona-relay" ] || fail "not executable"
said "relay: up"; said "auditor: up"
echo "ok: a first push"

push --rollback && fail "a rollback to nothing"
said "nothing was changed"; [ "$(cat "$BIN/sona-relay")" = "relay 1" ] || fail "changed all the same"
echo "ok: no previous one, no rollback"

release 2; push || fail "the second push"; installed 2 2 1 1; said "kept: "
push || fail "the same build again"; installed 2 2 1 1
echo "ok: the pair before is kept, also when a build is pushed twice"

release 2 3; push || fail "a push that changes the auditor alone"; installed 2 3 2 2
echo "ok: the two are kept together"

release 4; push || fail "the fourth push"; installed 4 4 2 3
was=$(wc -l < "$T/builds"); : > "$T/systemctl"
push --rollback || fail "a rollback"; installed 2 3 4 4
[ "$(wc -l < "$T/builds")" = "$was" ] || fail "a rollback builds"
grep -q "^restart sona-relay" "$T/systemctl" || fail "not restarted"
push --rollback || fail "a rollback of the rollback"; installed 4 4 2 3
echo "ok: a rollback goes back one pair, and forward again"

release 5-broken; push && fail "a relay that does not run counts as a success"
said "does NOT run"; said "the last words of sona-relay"; said "push.sh --rollback"; installed 5-broken 5-broken 4 4
push --rollback || fail "the way back from it"; installed 4 4 5-broken 5-broken
echo "ok: a relay that does not run is an error, and there is a way back"

release 6-mute; push || fail "a slow start"; said "does not answer"
touch "$T/no-auditor"; release 7; push || fail "without an auditor"; said "auditor: not installed"
was=$(cat "$BIN/sona-relay"); release 8; push --build || fail "--build"
[ "$(cat "$BIN/sona-relay")" = "$was" ] || fail "--build touches the server"
push --nonsense && fail "an unknown option was accepted"
said "unknown option"
echo "ok: --build stays here, an unknown option does nothing"
