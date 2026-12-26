# Sona Threat Model

What we defend against, what we don't, and how. The guiding assumption is that **the
server is untrusted** — even though you self-host it. If security depended on trusting the
operator, none of the cryptography would be necessary.

## Assets

* Message **content** (highest value).
* The **social graph** (who talks to whom, when).
* Long-term **identity keys** (at rest on a device).
* Account **availability**.

## Adversaries & defenses

### Honest-but-curious server
*Can:* read everything it stores; observe timing and recipient hashes.
*Defended:* messages are end-to-end encrypted (Olm Double Ratchet); the server holds only
ciphertext, public keys, and hashes. It never sees plaintext or usernames.

### Malicious / compromised / coerced server
*Can:* forge a key on lookup; drop, reorder, or withhold messages; try to rewrite history;
try to show different people different logs.
*Defended:*
* **Key forgery → Key Transparency.** Bindings are self-signed and logged append-only; the
  server can't forge an entry or hijack a username. Clients verify inclusion against a
  **pinned** tree-head key before trusting any key. (See `KEY_TRANSPARENCY.md`.)
* **Rogue key under your name → self-audit.** A client periodically audits its own log
  entry (`Client::audit_own_key`); a different key published for its username is detected.
* **Silent key swap → key-change detection.** `Client::add_contact_checked` compares the
  offered key against the pinned one and refuses to auto-start a session on a change —
  the user must compare the new safety number and accept first.
* **One-time-key-drain DoS → fallback key + a per-recipient drain floor.** An attacker
  fetching a victim's bundle repeatedly consumes one one-time key per call; a reusable,
  signed **fallback key** is then served so sessions still start. (Clients also replenish
  one-time keys.) Because pinning a victim on that one reusable key degrades forward
  secrecy for every session started meanwhile, the *rate* is bounded per **recipient
  mailbox** as well: once a mailbox's stock falls into the reserve band the relay hands out
  only a few fresh keys per window and serves the fallback beyond that, so a drain spread
  over many addresses — which the per-client limit cannot see — can no longer empty a
  stock in minutes or empty an offline user's at all. It bounds the drain, not the race:
  under a sustained flood new sessions still use the fallback key, but the stock survives
  and recovers as soon as the flood stops.
* **History rewrite → consistency proofs.** A pinned client detects any non-append-only
  change.
* **Equivocation (split view) → gossip + independent auditors.** Clients witness the log
  over time and compare the heads they were shown (`Client::advance_witness` /
  `compare_foreign_head`); additionally, anyone can run the standalone **`sona-auditor`**
  daemon (`crates/auditor`) against a relay — it pins the KT key, demands an append-only
  consistency proof for every head change, and on violation writes an evidence file with
  both signed heads. A server that signed two conflicting histories is caught with
  non-repudiable proof.
* **Withholding/DoS → partial.** A server *can* refuse to deliver; that is recoverable
  (transient) and detectable, unlike silent reading. Availability is explicitly weaker
  than confidentiality in our model.

### Network attacker (passive or active)
*Can:* read/modify traffic.
*Defended:* TLS (terminated by the reverse proxy) for confidentiality of metadata; the
auth scheme additionally needs no TLS to stay unforgeable — login is a signature over a
single-use server nonce, so a captured frame can't be replayed. Message integrity comes
from the ratchet regardless of TLS.

### Server disk / backup theft (seizure, leaked backup)
*Can:* read the relay's database at rest.
*Defended:* everything the relay stores except the public KT log is an AEAD blob
(XChaCha20-Poly1305) under a key held **off the data disk** (env/secrets manager) — message
bodies, push endpoints, directory records, call-key bindings — so a stolen DB is
undecryptable; and the content was end-to-end encrypted before it ever reached the server
anyway. **Mailbox hashes are not stored either**: every hash column holds a keyed blind
index (`HMAC-SHA256` under a key derived from the same off-disk key), which answers the
relay's equality lookups but is a PRF to anyone without the key. `messages.msg_id` is
keyed jointly with the target hash, because a sender knows the ids it minted and could
otherwise find one of its own rows and read off the victim's index.

Be precise about what that does and does not buy. A mailbox address is an *unsalted*
`SHA-256(username)`, and it cannot be salted — senders must be able to compute it from
the username alone. SHA-256 is only one-way over unpredictable inputs, and usernames are
short, human-chosen, and published on purpose (they are the discovery handle), so a
thief recovers the membership list offline: a wordlist of real handles takes seconds, and
the whole ≤8-character lowercase-alphanumeric space is under a minute on one GPU. Device
mailboxes are no better — `device_mailbox_hash` mixes in a random device id, but rosters
are published in the public KT log. **The blind index does not change that**, and it is
not meant to: the KT log is plaintext by design, so *who has an account* is public
regardless. What it changes is the **linkage** — the thief can no longer say which stored
rows belong to which of those accounts, so per-user message counts and timing stop being
attributable. Assume a disk thief learns *who has an account*, plus aggregate volume and
timing they cannot pin on anyone.

Two limits worth stating plainly. This is a **cold disk / backup** defence only: a live
host compromise, and the operator, have the key in process memory. And it is not
retroactive — backups taken before the blind-index migration still hold the plaintext
columns.

The bedrock is unchanged and is "inability, not good faith": the operator cannot hand over
message content or sender identities because the server never had them in a readable form.

### Device thief (offline access to a *client* disk)
*Can:* read the on-disk vault and try to brute-force it.
*Defended:* the vault is Argon2id (memory-hard) → XChaCha20-Poly1305; a weak password is
refused at creation. Keys are zeroized in memory on lock. Where an OS keyring is
available the vault is additionally **device-bound** (format v2): the wrapping key mixes
in a random 32-byte device key held in the keyring (Linux Secret Service / Windows
Credential Manager; Android Keystore on Android), so the stolen blob alone cannot be
brute-forced on the password at all — the attacker needs the keyring secret too. See
`crypto-core::vault` and `client-core::devicekey`.

**Quick unlock (PIN / fingerprint / auto-unlock)** does not change any of the above: the
vault format and its password derivation are untouched. Each method stores a *wrapped
copy of the vault seal key* (`crypto_core::quick`) next to the vault:

* *PIN (4–8 chars):* wrapped under `HKDF(Argon2id(PIN) || device key)`. The device key is
  **mandatory**, so the low-entropy PIN can never be brute-forced offline — an attacker
  must guess on-device, where 5 wrong entries wipe the PIN blob (leaving the password
  path). The attempt counter lives in plaintext `prefs.json`; a root attacker can reset
  it, but a root attacker on an unlocked device is out of scope anyway, and *offline* the
  counter is irrelevant (the device key is unavailable).
* *Fingerprint (Android):* wrapped by a non-exportable Keystore AES key requiring a
  BIOMETRIC_STRONG (class 3 — fingerprint; camera face unlock doesn't qualify) auth per
  use, invalidated by new fingerprint enrollment.
* *Auto-unlock (opt-in, default off):* wrapped under the device key alone — possession of
  the unlocked OS session becomes the gate. Useless off-device; the user is warned.

**The call-control subsystem (Android) is not a fourth quick-unlock method.** So a
locked phone can ring, stop ringing, and decline, it holds a scoped call-only identity
whose secret is sealed under a key derived from the **device key** — deliberately not the
vault seal key, which is what a quick-unlock blob wraps. The distinction is the whole
security argument: that identity is not a ratchet identity, signs nothing else, and
cannot open the vault, decrypt chat or group content, send a message or receipt, read
history, touch account state, or satisfy "Require app unlock to answer". What it can
decrypt is a capsule carrying no media capability — enough to present or cancel a ring
and nothing more. Its store is bounded, sealed with its own domain separation, excluded
from Android backup, and destroyed with the account on deletion or KT-verified
revocation. Off-device the sealed blob is useless: the device key is Keystore-held.

Answering still costs a human unlock (`Require app unlock to answer calls`, default on):
the platform answer is accepted immediately so the ringtone stops, but the answer claim,
the microphone and the media room all wait for the vault, correlated to that exact call
and ring — a stale unlock cannot answer a later one, and a timeout disconnects only this
device rather than declining a call a sibling could still take. With the vault already open,
the phone's own lock is the check: a PIN or fingerprint the phone asks for after Answer was
pressed counts for that call, and for nothing else. A lock screen that only has to be swiped
away does not: Android's own check, or Sona's PIN or password, is asked for after it.

A password change rotates the seal key, instantly invalidating every quick-unlock blob
(PIN/auto are re-wrapped inside the ceremony; biometric must be re-enabled). Username and
password changes are gated by a three-factor ceremony re-verified atomically in Rust:
current password → OS presence check (fingerprint, else device credential, skipped only
when the device has neither; Android only) → the app PIN (6+ chars required).
`prefs.json` is plaintext by necessity (the lock screen reads it before unlock); it
reveals *that* a PIN/biometric is configured, never anything that helps open the vault.

### Metadata adversary
*Can:* try to learn who talks to whom.
*Defended:* **sealed sender** (envelopes name only the recipient hash; the sender is
recovered cryptographically by the recipient, never exposed to the server) + hash-only
addressing + **message-length padding** (payloads are bucketed before encryption, so the
ciphertext length no longer reveals the message length; attachment blobs are padded too).
Residual leak: the server still sees recipient hashes and timing. For up to an hour after a
message was acknowledged it remembers, in memory only, the message's id and a digest of its
ciphertext, to know a repeat of it. Its log counts messages and sockets it dropped, never
whose. **Content-free push**
is implemented end-to-end: an offline recipient's registered endpoint gets a constant
wake — no content, no sender, no identity — and the client pulls ciphertext over the
authenticated channel. Registration requires a signed single-use challenge per mailbox
(nobody can subscribe to another user's message *timing*; a linked device registers its
own device mailbox), wakes are debounced, endpoints are stored AEAD-encrypted at rest,
and in production only public HTTPS endpoints are accepted (SSRF hardening); `fcm:`
endpoints never touch the URL fetcher.

**Push-wake metadata (deliberate, bounded).** Making messages/calls arrive with the
app closed adds exactly three metadata facts, each chosen over a worse alternative:

1. *Wake class → relay.* Every envelope carries one sender-declared coarse class
   (`none` / `normal` / `call` / `call_control`) the relay reads ONLY to decide
   whether/how to fire a wake. `call_control` is urgent but **silent**: it exists
   because a sleeping phone must wake to *stop* ringing when the call was answered
   elsewhere or cancelled, and a class that could ring would let a cancellation be
   mistaken for an offer. It carries no identifier and is strictly less than Signal's per-envelope
   `urgent` flag. Without it, either every receipt would burn a battery wake or calls
   could not ring through Doze.
2. *Wake class + timing → push broker.* The FCM payload is a constant `{"t":"m"}`,
   `{"t":"c"}` or `{"t":"x"}`, data-only, high priority; TTL 60 s for calls / 24 h for
   messages. Google learns "this device was poked (message|call|call-control) at time
   T" — compare Signal, which ships the sealed envelope bytes *through* FCM. The
   `"t":"c"` bit exists so a locked-vault (PIN/password-only) device can still ring
   without decrypting anything, and `"t":"x"` so it can stop; users who reject even
   that stay on connection mode, which involves no third party at all.
3. *FCM token ↔ mailbox hash → relay DB.* Stored AEAD-encrypted at rest, deleted on
   unregister/revocation, self-purged when FCM reports the token dead. Google already
   knows the device; the relay already knows the mailbox — the link is the only new
   fact, and it never leaves the relay.

Wake-flood/battery-DoS: per-recipient min-intervals per class on the relay (messages
debounced 30 s; calls 2 s) on top of the sender envelope rate limits; the client
coalesces any number of queued wakes into one drain. A malicious push broker replaying
wakes only makes the client drain an empty mailbox — the constant body carries nothing
to amplify.

### Voice calls
*Can:* an observer/relay try to learn who calls whom, when, and what is said.
*Defended:* call signaling (offer/answer/hangup) travels **inside the Double Ratchet** —
the relay never sees it. Media is end-to-end encrypted (XChaCha20-Poly1305, per-call
random key from the offer, HKDF per-direction keys, AEAD-bound strictly-increasing
sequence numbers), **relay-routed, never peer-to-peer** — the parties never learn each
other's IP addresses and there is no STUN/ICE surface. The media room is joined by a
random 128-bit capability id (from inside the ratchet), *deliberately unauthenticated*:
the relay cannot link a call to the identities in it, only "two sockets shared a room".
Frames are constant-size (CBR Opus + padding) at a constant 20 ms cadence in both
directions — silence and mute included — so traffic analysis of the stream yields
nothing beyond the call's existence and duration, which the relay necessarily observes.
Whether a participant is muted is said to the others inside that constant-size, sealed
frame, on the cadence it already has: pressing mute sends nothing, and changes neither the
size nor the time of anything that is sent. The people in the call learn it; the relay
cannot.
Call keys live only in memory and die at hangup (per-call forward secrecy).
What a group call has to look up about its members before it can ring — their entries in the
key log, their call keys — a client asks for all at once (from 0.1.76; one after the other
before). That these belong together the relay could tell either way: they come from one
client within a moment. While two calls of a group run side by side, whoever answers into
one is sent one sealed envelope by each member of the other, which looks like any other call
signal to the relay.

*Answer arbitration.* An account's devices all ring, and the **caller** picks the
winner: each device sends a claim carrying its own nonce and device id, and only the
device named by the caller's acknowledgement may start media. A device that merely
sent a claim never joins the room, so two devices cannot both believe they answered,
and a claim replayed by a hostile relay wins nothing — the nonce is single-use and the
acknowledgement names an exact device from the KT-verified roster.

*Ordering and expiry.* Every offer, claim, winner and terminal carries an absolute
deadline and a call-scale envelope TTL, so a control captured and released later is
dead on arrival rather than able to ring a phone or revive a finished call. Terminal
outcomes write bounded tombstones, so a delayed offer that lost its race is
acknowledged and silently discarded instead of ringing for its full timeout. Those
deadlines are expressed in the relay's time, which each device reads from a signed tree
head (see PROTOCOL.md): two devices whose own clocks disagree still judge a signal's
freshness identically. This adds no trust in the relay — it could always delay or drop a
call signal, and a relay that lies about the time can do no more than that: make a ring
late, or keep a dead offer alive long enough to ring for a call nobody is on. It cannot
forge, replay or redirect one.

*Resume after a drop.* A 1:1 call whose connection drops is resumed silently, and the
resumed call starts with the user's own switches — muted if they were, camera and
screen share back on if they were — with nobody pressing anything. So a resume is
accepted only inside the ratchet, only by a device holding that dropped call, naming its
room and call, and only from the exact device that was in it: another device of the
same account, or an older resume replayed by the relay, is ignored. Every resume uses a
fresh room and key (see PROTOCOL.md, "Silent resume after a drop").

### Video calls & screen share
*Can:* an observer/relay try to learn who shares what with whom; a hostile relay try to
inject/replay media; the share itself leak the app's own screen.
*Defended:* the same properties as voice — signaling and the per-call key inside the
ratchet, relay-routed (no IP exposure), unauthenticated capability rooms, per-track ×
per-direction AEAD keys with strictly-increasing AEAD-bound sequences (replay, reorder,
forgery, and cross-track splices are all dropped), keys die at hangup. Video/screen
tracks are enabled only when both peers advertise `media2` *inside the ratchet* and the
relay allows it — a downgrade only ever yields a voice call, never a weaker video path.
On Android the app's own window is FLAG_SECURE, so a screen share shows Sona itself as
black: sharing your screen cannot leak your chats. The share picker names the exact
screen or window it is about to send before anything is captured, so a share is never
wider than what was chosen. On Wayland, where no app may see what there is to share, the
desktop's own dialog does the naming and gives Sona that one source and nothing else.
From then on the desktop counts it as shared (and shows that it is), so Sona already
receives the picture and shows it to you, but sends nothing until you press Share;
closing the picker gives the source back. Capture ends with the call, whichever way the
call ends (a hang-up by either side, a resume given up, the vault locking); through
v0.1.66 the Android camera and MediaProjection were stopped only by the user's own
button, and a call that ended any other way left them running. Where a GPU encoder is
used it sits **before** sealing — it receives pixels and returns an H.264 access unit,
which the media layer then seals with the per-call, per-track key — so no key, no
plaintext frame and no ciphertext is ever handed to a driver. The pixels themselves are
already the GPU's: that is where the screen was captured from.
*Accepted (and documented):* the QUIC media path is visible as QUIC-on-UDP to an
on-path observer (vs. WebSocket blending into HTTPS TCP) — same endpoints, same
"a call is happening" information, so nothing new is learned; networks that block UDP
simply get the WebSocket path. The QUIC certificate is pinned by exact hash fetched
over the trusted HTTPS channel, and media stays end-to-end encrypted above the
transport either way. Video is bursty. Cells are padded to coarse (1 KiB)
buckets and encoders are bitrate-capped, with keyframes only when a receiver asks for one
(or every 15 s to a peer that does not report), but the relay
can still distinguish "voice call" from "call with video-class bandwidth" and can see
track on/off transitions as bandwidth changes. A cell's track byte is authenticated but
not encrypted, so it can also tell a screen share from a camera, per direction — and,
since both people in a 1:1 call may now share at once, that both are sharing, and when
each started and stopped. Hiding that would cost constant
multi-hundred-kb/s cover traffic for every voice call; we choose to state the leak
instead. Voice frames remain perfectly uniform even during video.

Since v0.1.76 a 1:1 call is watch-on-demand, like a group call: a camera or a screen is sent only
while the other person watches it, one at a time, unless one of the two is on an older version. So
the relay can also tell, by the bandwidth, when somebody starts and stops watching, and which of
the two. What is on and not watched costs one control cell as it starts, one three seconds later
and one every two minutes, the same size as any other, among those that every call sends. That
cell is a preview, 64 numbers that give the picture's colors and rough light and dark and no more, made on the sender's device: until the other person clicks, nothing
sharper leaves it, but for what may be under way in the instant before their device has said that
it does not watch (the video waits for that at the start of a call's first camera or share; the
share's sound does not). Your client learns from the other's `want` whether they watch your camera
or your screen, and when that changes, and may show you.

### Group calls, cameras & screen share
*Can:* the relay try to learn who is in a group call and who watches whom; a
member learn more about the others than the call needs.
*Defended:* a group call is a mesh of ordinary 1:1 call rooms, one per pair of members,
each with its own key from inside that pair's ratchet — everything under "Voice calls"
and "Video calls & screen share" holds per pair, and there is no group key. Capabilities
travel inside the ratchet, in the group-call offer, never as a hello on the media path:
while nobody has a camera or a share on, a group leg carries exactly what a 1:1 voice leg
carries, and a leg to a member whose device cannot take part in group share never carries
anything but voice frames. A camera or a share in a group call is stopped when the call
ends, whichever way it ends, as in a 1:1 call. Nobody is shown a picture they did not ask
for, and a camera that is on while nobody watches it is encoded for nobody: what leaves the device is
a very blurry preview, 64 numbers every two minutes, to each member who could watch it.

Group share is on by default. The `SONA_GROUP_SHARE` environment variable switches it (`0` off, `1` on; on Android the system property `debug.sona.gshare`); with it off a
device runs voice-only group calls and advertises nothing.

*Accepted (and documented):* watch-on-demand. In a group call a camera or a screen is sent
only to the members who watch it, over each pair's own room, and each member watches one at
a time. The relay cannot see any of it, but it sees the bandwidth, and which track a cell
belongs to. So for each pair room it can tell that one of the two watches the other, whether
a camera or a screen, and when that starts and stops: within about a second of the click,
both ways. (Through v0.1.75 a share taken off the stage kept being sent for some twenty
seconds, which hid quick changes; what is not watched is now not sent, so it does not.) A
camera or a share that is on and not watched over a room costs it a few control messages and a
preview every two minutes ("Video calls & screen share" above), each one control cell padded like
all others, and no stream. The small picture a member is held on when a link
cannot carry the full one, and the one members on older versions get of every shared screen
unasked (about one picture a second), is a shape a 1:1 call does not produce, so while it is
sent the relay can likely tell those rooms belong to a group call; so it can from several
rooms of one address carrying the same stream's bursts at once. Watching is the member's
click, not their attention: it goes on while the window is minimized or the call is folded
into its corner bubble. The relay does not know who is in a room, but all of a member's
rooms come from the same network address at the same time, so an operator able to tie
addresses to people can tell who is watching whom. It never learns what is on any camera or
screen. Hiding this would mean sending every camera and share at full size to every member,
which most home connections cannot carry for more than two or three people.

*What members learn about each other.* Beyond what a voice-only group call tells them —
nothing of this reaches anyone outside the call; it travels inside each pair's encrypted
control track or offer:
* Every member's client learns from the offers whether each other member's device can
  take part in group share and in cameras (which says something about the version it runs);
  with group share on, the app marks those that cannot.
* While your camera or share is on, your client learns from each viewer's request (`want`)
  whether that member watches it, and when that changes, and shows you: who watches your
  camera, who watches your screen. You are told of nobody else's viewers, and nobody else of
  yours.
* A viewer learns from the sender's `serving` when it is sent the small picture although it
  asked for the full stream: that the sender's upload, or the link between them, is
  constrained.

### Endpoint compromise (malware on a logged-in device)
*Can:* read live plaintext and keys while unlocked.
*Out of scope to prevent* — no messenger can. Blast radius is bounded by the ratchet's
**post-compromise security**: once the attacker loses access, future messages heal as new
ratchet steps run. Forward secrecy protects past messages.

### Multi-device (Signal-style linking)

*Can:* an account runs on several devices; each has its **own** Olm identity and prekeys
(no shared long-term key, no shared ratchet state — one device's compromise never exposes
another's history). A device roster is published in the **same append-only KT log** as the
key bindings, signed by the account key, with a per-device proof-of-possession.
*Defended:*
* **Rogue device injection → account-signed roster in KT.** The relay cannot add a device:
  it lacks the account key to sign a roster, and a device record without a valid
  proof-of-possession (bound to the account username hash) is rejected. Any device the
  account *did* sign is permanent, public, auditable evidence (`Client::audit_own_roster`).
* **Roster rollback / downgrade → monotonic epoch pinning.** Each client pins the highest
  roster epoch it has seen per contact; a relay that later serves a **lower** epoch (to
  resurrect a revoked device) or **deletes** a roster (append-only rosters never vanish, to
  downgrade a multi-device account to primary-only) is caught and the send **fails closed**
  (`RosterRollback`). This is the tree-head monotonic-witness principle applied per-roster.
* **Device revocation.** Removing a device is a new signed epoch; the relay drops the
  device's mailbox record on publish, so its socket auth and any new inbound sessions stop
  at once, and peers drop its session on the next roster resolve. Per-device fan-out means a
  revoked device simply stops receiving.
* **History sync is gated, and the relay can't brute-force the gate.** History moves between
  a user's devices as an opaque blob sealed under `HKDF(Argon2id(account password/PIN) ||
  256-bit link secret)`. The link secret travels only over the QR/link channel, never to the
  relay, so the relay — which holds the blob — cannot brute-force the password *or* the PIN.
  A device-bound *vault* copied to another device still opens nowhere; history arrives only
  through this explicit, user-authenticated channel. A long history goes in parts, each sealed
  under a random key that lies on the relay only in the piece described above: the relay sees
  several sealed pieces of up to 4 MiB instead of one large one, and when each is put there and
  fetched. Asking for the history again needs no password on the other device, but the
  account's roster, the devices' own session, and that key: a device that shows it had the
  history before; one that was removed from the account gets nothing.
* **Call-control keys are bound the same way, and revoked the same way.** A device's
  call-control key is published under a binding signed by that device's own roster key
  and verified against the KT-verified roster, so a relay serving a key of its own has
  nothing to verify it against, and a device removed from the roster has no valid
  binding left. Publication is monotonic (`supersedes`), so a recorded older
  publication cannot be replayed to make a device listen with a key an attacker holds.
  The relay drops the call-control mailbox record on revocation and account deletion,
  exactly as it drops a device mailbox.
*New metadata exposure (accepted, documented):* the public KT log now reveals, per account
hash, device **count**, device public keys, and link/revoke **times** (never device names or
models). A device's call-control mailbox is one more mailbox the relay can group under the
account (it must, to route capsules); it is derived distinctly from the message mailbox so
a call-only key can never drain chat ciphertext, and the capsule itself is
sender-anonymous on the wire. The relay can group an account's device mailboxes (it must, to route) and learns
per-device delivery timing.

**What a second device costs against the relay's operator: a send also copies to the sender's
own other devices.** The envelope to the contact names no sender, but one to a mailbox of the
sender's account goes out beside it, and whoever sees both arrive can guess that this account
wrote to that contact. The copy of a 1:1 message therefore waits a random time of up to **one
second** after the contact's was sent off. (It was up to 25 s once, and up to 8 s until v0.1.75.) Plainly:
* That second is worth something against somebody who sees only at what moments envelopes arrive
  in which mailboxes, on a relay with many people on it: the two are not in the same instant, and
  others' messages fall between them.
* It is worth nothing against an operator who also looks at the connections. Both envelopes come
  from the same address, mostly over the same connection, and that address is also the one from
  which the account's mailbox is being read. No delay hides that; Tor, which Sona can use, takes
  the address away. The longer wait hid nothing more from such an operator, and to the other it
  gave only a wider search: whoever counts pairs over many messages finds them in either case.
* It never covered everything: what comes in is copied by its sender to all of the account's
  devices at once, and so are a group's messages, read marks and calls. The one thing it kept
  apart was the pair above, and at the price of the user's other devices always being behind.

What the user sets, deletes or reads, and which of their messages have arrived, goes to their own
devices as soon as it happens (v0.1.76 and later: `docs/MULTI_DEVICE.md` §4). That is another
envelope to a mailbox of the same account: the relay sees that the devices of this account tell
each other something, when, and how much (padded), and not what. With read receipts turned off
nobody but the user's own devices hears that something was read; that there was an envelope between
them at that moment is seen. That a device goes on to read at once what reached all of them it
could be seen to do before.

An account with one device is unaffected; a user who declines the trade simply does not link a
second device. See `docs/MULTI_DEVICE.md` §9 for the full delta.

### Relay discoverability (scrapers, scanners, unwanted users)

*Can:* fingerprint a host as a Sona relay (the endpoint shapes are public with the
source), enumerate relays at internet scale, probe them for vulnerabilities, or simply
freeload on someone's private infrastructure.
*Defended (opt-in, `ACCESS_MODE`):*
* **token** — every request, including WebSocket upgrades and the QUIC call-media join,
  must carry a shared access token; it is enforced as the *outermost* middleware, so a
  rejected request never reaches routing, body parsing, or the KT log. The point is
  containment as much as privacy: a future bug in any handler is unreachable without
  the token.
* **stealth** — additionally answers every rejected request with a bare, empty `404`,
  byte-identical to the server's unknown-path answer, and disables the QUIC endpoint
  (a QUIC handshake would answer probes before any token check). A scanner cannot
  distinguish the relay from a web server with nothing on it.
* **One shared token, never per-user credentials — deliberately.** Message submission
  is unauthenticated *by design* (sealed sender); a per-user credential on every
  request would attribute every send and destroy the anonymity set. All members present
  the same token and stay mutually indistinguishable. Eviction/re-key = token rotation
  (clients detect the gate's refusal and walk the user through reconnecting); the env
  var takes a list so old and new tokens can overlap during migration.
* **Registration invite codes** (`REGISTRATION_CODES`, independent of the mode) gate
  who may *join*: each brand-new account claim — a permanent, anonymous append to the
  KT log — consumes a single-use code. Rotations, renames, and device linking are never
  gated, so existing users cannot be locked out. Codes are single-use and their
  consumption survives restarts.
* **Anti-DoS floor** (all modes): per-address request rate limits and byte budgets,
  per-address caps on WebSockets (with a pre-auth deadline), QUIC connections and requests
  under way, bounded memory for each of them, a global storage ceiling, and
  global concurrency/timeout backstops — so even a relay that *wants* to be public
  degrades to refusals, not resource exhaustion.
*Residual:* the TLS certificate (and so the hostname) is public in Certificate
Transparency logs the moment it is issued — stealth hides *what* the host is, not
*that* it exists. Volumetric (network-layer) DDoS is out of app-layer scope. The
strongest posture is not an HTTP feature at all: bind the relay to a WireGuard
interface and the port doesn't exist publicly (`IP_ALLOWLIST` complements that setup).

## Explicit non-goals (v1)

* Anonymous network-layer routing (we minimize metadata, we don't hide your IP). The
  client *supports* the Tor route rather than providing it: a SOCKS5 proxy setting
  (Settings → Tor/SOCKS proxy; Orbot on Android) carries every relay connection —
  HTTP and WebSocket, hostnames resolved at the proxy so DNS never leaks — and while
  set, the QUIC call-media path is disabled (UDP would bypass the proxy) in favor of
  relay-bridged WebSocket media. Running/choosing the proxy remains the user's job.
  A relay may itself be an onion service (`docs/DEPLOYMENT.md`): such a relay is routed
  through Tor unconditionally — with no proxy chosen, to Tor's default port — and is
  never dialled directly, so its name is never handed to a DNS resolver.
  A link in a message is outside of that: Sona fetches nothing for one (no preview), and
  opens it only when it is tapped and its full address was shown. The system's browser
  then goes there by its own way, and Sona says so if a proxy is set.
* Defending a rooted/compromised endpoint.
* Federation across multiple trust domains.
* Protecting *availability* against a hostile server.

## Comparison to Signal

* **More private:** no phone number (anonymous usernames); self-hosted (no central
  servers); KT built in from day one.
* **At parity:** Double Ratchet (FS + PCS), sealed sender, safety-number verification;
  security-audited with all findings remediated; reproducible builds and a standalone KT
  auditor in place.
* **Behind only in reach:** adoption and third-party client ecosystem, not architecture.
