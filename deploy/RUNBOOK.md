# Runbook — deploying the relay to a VPS

Concrete companion to the generic `docs/DEPLOYMENT.md`. Placeholders used throughout:
`YOUR-VPS` = your ssh alias (key-only root), `your.relay.domain` = the public DNS name,
`YOUR.VPS.IP` = the box's address. Public URL: **`https://your.relay.domain`**.

## Design in one picture

```
clients ── https://your.relay.domain ─▶ YOUR.VPS.IP   (DNS-only / grey cloud if Cloudflare)
                                        Caddy :443  ──TLS ends HERE──▶ relay 127.0.0.1:5002
                                        :4443/udp   ───────────────▶ relay (QUIC calls)
                                        /apt /updates ─▶ static update channel (pre-signed)
```

* **No Docker on the VPS.** Relay + auditor run as sandboxed systemd services.
* **TLS terminates on the box** (Caddy + Let's Encrypt). If DNS is on Cloudflare, the
  record MUST stay grey-cloud (Proxied OFF) or ACME breaks and Cloudflare re-enters the wire.
* **Deploys are manual, from your laptop** (`push.sh`, `SONA_SSH_HOST=YOUR-VPS`). No SSH
  key lives in GitHub; CI stays a pure quality gate. A compromised GitHub account cannot
  reach the VPS.
* **Binaries are built in a Debian-bookworm container** so their glibc matches the VPS.
* **The update channel is static files** (`/srv/sona-www`), signed on your laptop by
  `deploy/publish-updates.sh` — the VPS never holds a signing key.

## Prerequisites

* Laptop: `docker` + a working `ssh YOUR-VPS` alias.
* DNS: `A  your.relay.domain → YOUR.VPS.IP`, grey cloud if Cloudflare.

## One-time setup

0. **Write your operator config** (gitignored; every deploy script reads it):

   ```sh
   cat > deploy/.env.publish <<EOF
   SONA_SSH_HOST=YOUR-VPS
   SONA_DOMAIN=your.relay.domain
   SONA_UPDATE_BASE=https://your.relay.domain
   EOF
   ```

1. **Prepare the server** (opens 2 ports, installs Caddy, generates secrets, installs units):

   ```sh
   . deploy/.env.publish && ssh "$SONA_SSH_HOST" "SONA_DOMAIN=$SONA_DOMAIN bash -s" < deploy/bootstrap-vps.sh
   ```

   Re-runnable and non-destructive — it never overwrites an existing `/etc/sona/relay.env`.

2. **Ship the binaries and start it** (from the repo root on your laptop):

   ```sh
   ./deploy/push.sh
   ```

3. **Grab the KT public key** (the pin you distribute to users out-of-band):

   ```sh
   ssh YOUR-VPS 'journalctl -u sona-relay --no-pager | grep -i "KT"'
   # or: curl -sS https://your.relay.domain/v1/kt/pubkey
   ```

4. **Back up `KT_SIGNING_KEY` offline** (password manager / printout). It is the relay's
   identity and the one secret you cannot regenerate:

   ```sh
   ssh YOUR-VPS 'grep KT_SIGNING_KEY /etc/sona/relay.env'
   ```

5. **Point a client at it:** `base_url = https://your.relay.domain`, and pin the KT pubkey
   from step 3.

6. **(Optional) set up the update channel** — generates the two signing keys and prints
   the `.env.update` lines that build.sh bakes into clients:

   ```sh
   ./deploy/publish-updates.sh --init
   ```

## Every subsequent deploy

```sh
# 1. a copy of the database, made by SQLite itself (a plain cp of a running relay's file misses its log)
ssh YOUR-VPS 'mkdir -p -m 700 /root/sona-backup &&
              sqlite3 /var/lib/sona/relay.sqlite ".backup /root/sona-backup/relay-$(date +%F-%H%M).sqlite"'
# 2. build (bookworm container) → scp → keep the installed pair → atomic swap → restart
./deploy/push.sh
```

(`apt install sqlite3` on the server, once.) `--build` builds without touching the VPS; `--clean` drops
the container build cache. The binaries that were installed stay beside the new ones as
`/usr/local/bin/sona-relay.previous` and `sona-auditor.previous`: one pair, the last one that
was different. The script waits until the relay answers and fails if it does not run.

After it: `journalctl -u sona-relay -n 20` shows the `[KT]` line (as many records as before),
`[queue] … messages wait in … mailboxes`, and no `[drop]`. A `[drop]` line later on counts messages
the relay let go of to stay in its bounds, or sockets that did not keep up; one now and then is a
device that is never coming back, one every minute is worth a look.

## Publishing a client release

```sh
bash .claude/skills/sona-build/build.sh --check release   # can it start? writes nothing
bash .claude/skills/sona-build/build.sh release   # one version bump, builds deb + Arch package + apk + exe
./packaging/deb/check-package.sh <the .deb>       # installs and starts it on Ubuntu 22.04/24.04, Debian 12/13
./deploy/publish-updates.sh                   # sign + assemble apt repo & manifest, rsync
```

Clients then update via Settings → "Check for updates" (Windows/Android/Arch Linux) or
`apt upgrade` (Debian and relatives, self-enrolled by the deb).

The deb is compiled in an Ubuntu 22.04 container, so that one file starts on every system the README
names; docker has to be running. The first build with a new `packaging/deb/Dockerfile` takes some
ten minutes more, for the image.

The Arch package is made from the deb's own files by `packaging/arch/build-package.sh`: no
docker, no network. It stops the build when the binary is linked against a library that
`packaging/arch/sonames` has no Arch package for; add the line, commit it and build again
with `SONA_NO_BUMP=1`. After such a change, or any other to what the app needs, prove it on a
real Arch system: `./packaging/arch/check-package.sh --container <package>` (needs docker).

A release published without one of the artifacts is still a release for the others: the
platform is left out of the manifest and its clients are not offered the version.

After changing `publish-updates.sh`, run `./scripts/test-publish-updates.sh`: the real script
with throwaway keys and a local directory for a server.

**From a second build machine.** The apt archive key exists only on the machine it was
generated on (`--init`), and never travels — so a laptop that was handed the minisign key
can build and sign, but cannot publish the apt repository, and must not run `--init`
(that mints a *new* archive key, which every installed deb would reject). There:

```sh
./deploy/publish-updates.sh --mirror-only    # signed artifacts -> GitHub release, nothing else
```

That puts the deb/exe/apk/Arch package on the GitHub release for manual install and leaves the update
channel on the previous version, so no client is offered a build whose apt package does
not exist. Follow it with an ordinary publish from the machine that holds both keys.

## Verifying it's up

```sh
curl -sS https://your.relay.domain/v1/kt/pubkey        # JSON with the KT key = healthy
ssh YOUR-VPS 'systemctl status sona-relay --no-pager'
ssh YOUR-VPS 'journalctl -u sona-relay -n 50 --no-pager'
```

## Firewall state after setup

`ufw` allows only: `22/tcp` (SSH, unchanged), `443/tcp` (Caddy/TLS), `4443/udp` (QUIC).
Everything else stays default-deny. The relay's HTTP port `5002` is loopback-only.

## Important caveats

* **Grey cloud is load-bearing.** If a Cloudflare record is ever switched to Proxied
  (orange), Let's Encrypt's TLS-ALPN challenge fails AND Cloudflare re-enters the wire and
  starts seeing client IPs. Keep it DNS-only.
* **Independent auditing.** The co-located auditor is a smoke check only. For real
  split-view detection, run `sona-auditor` on a *different* machine with `SONA_KT_PUBKEY`
  set to the pinned key from step 3. See `docs/DEPLOYMENT.md` → "Being auditable".
* **A private relay's auditor needs the token too.** With `ACCESS_MODE=token` or `stealth`,
  put the same token in `/etc/sona/auditor.env` (`SONA_ACCESS_TOKEN=…`, mode 600) and
  `systemctl restart sona-auditor` — and again whenever the token is rotated. Without it
  the relay answers 401 and the auditor restarts every 30 s, witnessing nothing. Check
  with `journalctl -u sona-auditor -n 5`: a healthy one logs `log unchanged: head matches`
  or `log grew … verified` every five minutes.
* **QUIC is best-effort.** If `4443/udp` is blocked anywhere on the path, calls silently
  fall back to WebSocket through Caddy — still E2EE, just higher latency on lossy links.
* **Restores are incidents, not routine.** Restoring the SQLite DB rolls the KT log back;
  auditors and clients treat that as misbehavior. Back up continuously; see DEPLOYMENT.md.
* **Reproducible-build note.** The published `deploy/Dockerfile` builds on Debian *trixie*;
  this bare-metal path builds on *bookworm*, so the shipped binary's `sha256` won't match a
  trixie rebuild. If you want to publish a verifiable hash, either align the Dockerfile to
  bookworm or run the relay under the trixie Docker image instead.

## Rollback

### The binaries

```sh
./deploy/push.sh --rollback
```

The previous relay and auditor take the place of the current ones and are restarted; the current ones become
the previous, so the same command goes forward again. It needs no build and no docker. By hand, on
the server:

```sh
cd /usr/local/bin
cp -p sona-relay sona-relay.failed && cp -p sona-relay.previous .r && mv .r sona-relay
cp -p sona-auditor sona-auditor.failed && cp -p sona-auditor.previous .a && mv .a sona-auditor
systemctl restart sona-relay sona-auditor
```

(`cp` into a new name and `mv` over the old one: a running program cannot be written over.) To go back further
than one release, check out its tag and `./deploy/push.sh` that.

Clients notice nothing: they ask the relay what it can do, and go by the answer.

### The database: leave it

The older relay runs on the database as the newer one left it, unless the notes of the release say
otherwise. **Do not put the copy back just because the binaries went back.** Between the copy and
now people registered, linked devices and changed keys, and every client and auditor has seen
the log that says so. With the copy in its place

* the key log is shorter than one they have already seen. That is what a dishonest relay looks like, and they
  say so; it cannot be taken back;
* accounts and devices made since then are gone, and renames undone;
* messages that waited are lost, and messages that were read come a second time.

The copy goes back in one case only: the file itself is damaged (`sqlite3 relay.sqlite "PRAGMA
integrity_check"` does not say `ok`, or the relay cannot open it). Try what is left of the damaged file
first; the log is the table `kt_entries`, and every row of it that can be saved is worth it:

```sh
systemctl stop sona-relay
cd /var/lib/sona && mkdir -m 700 /root/sona-damaged && cp -p relay.sqlite* /root/sona-damaged/
sqlite3 relay.sqlite ".recover" | sqlite3 /root/recovered.sqlite
sqlite3 /root/recovered.sqlite "PRAGMA integrity_check; PRAGMA user_version; SELECT COUNT(*) FROM kt_entries"
# the recovered file if it is whole, has the same user_version as the copy and at least as many
# entries, else the copy (also if this sqlite3 does not know .recover):
sqlite3 /root/sona-backup/relay-….sqlite "PRAGMA user_version; SELECT COUNT(*) FROM kt_entries"
cp /root/recovered.sqlite relay.sqlite.new
chown --reference=relay.sqlite relay.sqlite.new && chmod --reference=relay.sqlite relay.sqlite.new
rm -f relay.sqlite-wal relay.sqlite-shm && mv relay.sqlite.new relay.sqlite
systemctl start sona-relay && journalctl -u sona-relay -n 20 --no-pager
```

(The `-wal` and `-shm` files belong to the old file. Left beside another one they damage it.) If the log got
shorter by that, tell the people who use the relay before they find out.

`STORAGE_KEY` and `KT_SIGNING_KEY` in `/etc/sona/relay.env` belong to the database: a copy of it is worth
nothing without them.

### Taking the relay down

```sh
ssh YOUR-VPS 'systemctl disable --now sona-relay sona-auditor caddy
              ufw delete allow 443/tcp; ufw delete allow 4443/udp'
# secrets in /etc/sona and the systemd unit files remain until you remove them by hand.
```
