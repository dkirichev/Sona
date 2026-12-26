#!/usr/bin/env bash
# Manual deploy for the relay VPS. Runs ENTIRELY FROM YOUR LAPTOP — no CI, no SSH key
# ever stored in GitHub. It:
#
#   1. builds the relay + auditor in a pinned Debian-bookworm container (so the binary's
#      glibc matches the VPS; a binary built on your Mint host would fail there), then
#   2. ships the two binaries over your existing ssh alias (SONA_SSH_HOST), keeps the pair that
#      was installed beside them (*.previous), swaps them atomically, and restarts the
#      systemd services.
#
# Prereqs on the laptop: docker + a working ssh alias for the VPS (set SONA_SSH_HOST).
# Run the one-time server setup first: deploy/bootstrap-vps.sh (see deploy/RUNBOOK.md).
#
#   ./deploy/push.sh            # build + deploy
#   ./deploy/push.sh --build    # build only, don't touch the VPS
#   ./deploy/push.sh --rollback # put the previous pair back; builds nothing (deploy/RUNBOOK.md,
#                               # "Rollback"; the database stays as it is)
#   ./deploy/push.sh --clean    # drop the container build cache and exit
#
# SONA_BIN_DIR: where the binaries live on the server (default /usr/local/bin, as in the units).
set -euo pipefail

REPO_EARLY="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# Operator config (gitignored): SONA_SSH_HOST / SONA_DOMAIN / SONA_UPDATE_BASE live in
# deploy/.env.publish so no deploy script needs them passed by hand (file wins, same
# as publish-updates.sh).
# shellcheck source=/dev/null
[ -f "$REPO_EARLY/deploy/.env.publish" ] && { set -a; . "$REPO_EARLY/deploy/.env.publish"; set +a; }
SSH_HOST="${SONA_SSH_HOST:?set SONA_SSH_HOST=your-vps-ssh-alias (deploy/.env.publish)}"
RUST_IMAGE="rust:1.96.0-slim-bookworm"   # bookworm == Debian 12 == the VPS glibc (2.36)
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CARGO_CACHE="${SONA_CARGO_CACHE:-$HOME/.cache/sona-vps-cargo}"
TARGET_DIR="$REPO/target/vps"            # kept out of the normal ./target (different ABI)

BIN_DIR="${SONA_BIN_DIR:-/usr/local/bin}"

log() { printf '\033[1;36m==>\033[0m %s\n' "$*"; }

if [[ "${1:-}" == "--clean" ]]; then
	log "removing container build cache: $CARGO_CACHE and $TARGET_DIR"
	rm -rf "$CARGO_CACHE" "$TARGET_DIR"
	exit 0
fi

# Runs on the server: `install` puts the shipped pair in place, `rollback` the previous one.
on_server() {
	# shellcheck disable=SC2029  # both are meant to be filled in here
	ssh "$SSH_HOST" "bash -s -- $1 '$BIN_DIR'" <<'REMOTE'
set -euo pipefail
what="$1"
cd "$2"
if [ "$what" = install ]; then
	chmod 0755 .sona-relay.new .sona-auditor.new
	# What is installed becomes the previous pair, both together, so that a way back never
	# mixes two releases. Not when the same build is pushed again: the previous one stays.
	if [ -e sona-relay ] && { ! cmp -s sona-relay .sona-relay.new || ! cmp -s sona-auditor .sona-auditor.new; }; then
		for name in sona-relay sona-auditor; do
			rm -f "$name.previous"
			[ ! -e "$name" ] || cp -p "$name" "$name.previous"
		done
		echo "kept: $PWD/sona-relay.previous, $PWD/sona-auditor.previous"
	fi
	# Shipped into the same directory, so each mv is atomic; the running process keeps its old
	# inode until it restarts: there is no torn-binary window.
	mv -f .sona-relay.new sona-relay
	mv -f .sona-auditor.new sona-auditor
else
	[ -e sona-relay.previous ] || { echo "no previous relay in $PWD: nothing was changed" >&2; exit 1; }
	# They change places: a second --rollback undoes the first.
	for name in sona-relay sona-auditor; do
		[ -e "$name.previous" ] || continue
		cp -p "$name.previous" ".$name.new"
		cp -p "$name" ".$name.old"
		mv -f ".$name.new" "$name"
		mv -f ".$name.old" "$name.previous"
	done
fi
sha256sum sona-relay sona-auditor

systemctl restart sona-relay
systemctl restart sona-auditor || true
# It listens once the database is loaded. Any answer will do: a private relay says 401 or 404.
up=
for _ in $(seq 60); do
	sleep 1
	systemctl is-active -q sona-relay || break
	if curl -s -o /dev/null -m 5 http://127.0.0.1:5002/v1/kt/pubkey; then up=1; break; fi
done
if [ -n "$up" ]; then
	echo "relay: up"
elif systemctl is-active -q sona-relay; then
	echo "WARNING: the relay runs and does not answer on 127.0.0.1:5002 yet. Look at: journalctl -u sona-relay -f"
else
	echo "ERROR: the relay does NOT run. Its last words:" >&2
	journalctl -u sona-relay -n 10 --no-pager -o cat >&2 || true
	[ "$what" != install ] || echo "The way back: ./deploy/push.sh --rollback" >&2
	exit 1
fi
# The auditor exits at once when the relay refuses it (no access token, or pointed at
# the relay port instead of the public URL) and systemd restarts it every 30 s: give
# it a moment, then say so loudly — "not active" went unnoticed for months once.
if systemctl is-enabled -q sona-auditor 2>/dev/null; then
	sleep 5
	if systemctl is-active -q sona-auditor; then
		echo "auditor: up"
	else
		echo "WARNING: sona-auditor is enabled but NOT running — the KT log is not being witnessed here. Its last words:"
		journalctl -u sona-auditor -n 3 --no-pager -o cat | grep -v "^sona-auditor.service\|^Started\|^Stopped" || true
		echo "         (fix: docs/DEPLOYMENT.md, \"Auditing a private relay\")"
	fi
else
	echo "auditor: not installed/enabled on this host (fine if you run it elsewhere)"
fi
REMOTE
}

case "${1:-}" in
	'' | --build) ;;
	--rollback)
		log "back to the previous binaries on $SSH_HOST"
		on_server rollback
		log "done. The database was left as it is (deploy/RUNBOOK.md, \"Rollback\")."
		exit 0
		;;
	*) echo "unknown option: $1 (--build, --rollback, --clean)" >&2; exit 64 ;;
esac

command -v docker >/dev/null || { echo "docker not found on this laptop" >&2; exit 1; }
mkdir -p "$CARGO_CACHE"

log "building relay + auditor in $RUST_IMAGE (glibc-matched to the VPS)"
# --user keeps the produced files owned by you (not root). CARGO_HOME points at a writable
# mounted cache so the image's root-owned /usr/local/cargo isn't touched. --locked forbids
# any Cargo.lock drift, matching the reproducible container build.
docker run --rm \
	-u "$(id -u):$(id -g)" \
	-v "$REPO":/src -w /src \
	-v "$CARGO_CACHE":/cargo \
	-e CARGO_HOME=/cargo \
	-e CARGO_TARGET_DIR=/src/target/vps \
	"$RUST_IMAGE" \
	cargo build --release --locked -p server -p auditor

RELAY_BIN="$TARGET_DIR/release/server"
AUDITOR_BIN="$TARGET_DIR/release/sona-auditor"
[[ -x "$RELAY_BIN" && -x "$AUDITOR_BIN" ]] || { echo "build did not produce the binaries" >&2; exit 1; }

log "built:"
sha256sum "$RELAY_BIN" "$AUDITOR_BIN"

if [[ "${1:-}" == "--build" ]]; then
	log "build-only; not touching $SSH_HOST"
	exit 0
fi

log "shipping to $SSH_HOST"
scp "$RELAY_BIN"   "$SSH_HOST:$BIN_DIR/.sona-relay.new"
scp "$AUDITOR_BIN" "$SSH_HOST:$BIN_DIR/.sona-auditor.new"

log "swap + restart on $SSH_HOST"
on_server install

log "done. verify externally:  curl -sS https://YOUR-DOMAIN/v1/kt/pubkey"
