# Groups — pairwise fan-out + signed membership epochs

How Sona does group chat **without the relay ever learning a group exists**, and without
inventing group cryptography.

## The two design pillars

1. **No shared group key.** A group message is ratchet-encrypted separately to every
   member over the existing KT-verified 1:1 Olm sessions and sent as N sealed-sender
   envelopes. The relay sees individual opaque envelopes, indistinguishable from 1:1
   traffic — no group id, no roster, no fan-out pattern it can attribute.
2. **Membership is a signed, append-only epoch chain** (`kt-log/src/group.rs`), not a
   mutable list anyone can rewrite. Same signing/rotation pattern as the public Key
   Transparency log — but exchanged **peer-to-peer inside the E2E sessions**, never
   published to the tree, because group membership is private.

## Membership epochs (`GroupEpoch`)

Each epoch carries the **complete member list** at a point in time plus the admin who
authorized it:

* `seq` — 0 for genesis (group creation), then strictly +1. Rollback = rejected.
* `admin_key` — the admin's **account Ed25519 signing key**, the same key bound to their
  username in the public KT log. Any member can independently verify "this admin key
  really belongs to that account" against KT. Because that key lives on the primary
  device, admin actions are primary-device-only (like a username rename).
* `prev_admin_key` — the continuity chain: genesis is self-signed; every later epoch must
  be signed by the admin named in the epoch *before* it. Only the current admin can
  extend the chain; admin transfer is just an epoch whose `admin_key` names the successor.
* The signature covers a domain-separated, length-prefixed payload — no field or member
  can be swapped, added, dropped, or reordered without breaking it.

Recipients validate every epoch against their pinned chain (`History::adopt_group_epoch`)
before adopting any membership change: bad signature, broken continuity, or a rollback in
`seq` is discarded. A relay (or a kicked member) can replay or reorder epochs; it cannot
forge one.

**What is admin-gated:** adding a member, removing (kicking) a member, admin transfer.
**What stays egalitarian:** rename, disappearing timer, avatar, pins, messages, and
leaving — gated on *current membership*, not on the admin.

## Membership-gating content — the quarantine

Group content (text, files, reactions, timer changes, …) is honored only from a
ratchet-authenticated sender **currently on the group roster**. But epochs and content
race: an add epoch can land *after* the new member's first message. So content from a
non-member is **quarantined, not dropped**: held encrypted-at-rest per group, never
rendered, and replayed losslessly if a signed epoch that admits the sender arrives within
the TTL (10 minutes for known groups; 7 days for a group we've never seen — the invite
race). Caps bound what a spammer can park; oldest entries evict first.

The same holds for the whole-group race: content for an unknown `group_id` waits for its
genesis epoch (the invite) and replays on adoption. A removed member's messages stop
rendering the moment the removal epoch is adopted — the kick applies to the *validated
epoch*, not to whoever relayed it.

## Everything else groups can do

Feature parity with 1:1 chats, all over the same pairwise channels: edits and
delete-for-everyone (sender-scoped), quoted replies, @mentions, reactions, pinned
messages, forwarding, per-group disappearing timers, group avatars (E2E, size- and
format-checked), drafts, and attachments — one shared ciphertext blob per file, whose key
travels only inside each pair's ratchet.

**Group calls** are a full mesh of the 1:1 blind call rooms — the relay cannot tell a
group-call leg from an ordinary voice call while nobody on it shares a screen. See the
"Group calls" section of [`PROTOCOL.md`](PROTOCOL.md) for the glare rule, key hygiene,
drop recovery, rejoining, and screen sharing on the wire.

**Joining a call that is already running.** A member who left a group call, declined or
missed its ring, or whose app restarted while it ran sees the group's call button read
"Join call" while their device believes the call is still going. Pressing it joins the
running call without ringing anyone; if nobody is left in it, the old call is closed and
a new one rings the group. A member who leaves mid-call is announced as "X left" (only
someone who never joined is "X declined"). A device that has heard nothing of the call —
restarted more than about a minute before, or offline throughout — cannot tell a call is
running, and starts a second one.

### Screen sharing in group calls

Group share is on by default. The `SONA_GROUP_SHARE` environment variable switches it (`0` off, `1` on; on Android the system property `debug.sona.gshare`).

Any member can share a screen or a window, with its sound, using the same share button
and picker as in a 1:1 call; several members can share at once.

* **A stage and thumbnails.** One share is shown large, on the stage; every other share
  is a small live thumbnail, about one picture a second. Click a thumbnail to put it on
  the stage. The first share started takes the stage; a new share never takes it from one
  already there; your pick sticks until that share ends. At most five thumbnails on a
  desktop, two on a phone, a short window or in fullscreen; the rest behind a "+N" chip.
* **Each share is encoded once** and sent to each member over that pair's own room: the
  full picture to members who have it on their stage, the thumbnail to everyone else. A
  share you put on your stage is asked for in full after half a second and let go twenty
  seconds after it leaves the stage (see [`THREAT_MODEL.md`](THREAT_MODEL.md), "Group
  calls & group screen share", for what the relay can infer from that). The share on your
  stage keeps its full picture and sound while the window is minimised or the call is in
  its corner bubble.
* **Sound of the share on the stage only**, with its own volume and mute per sharer
  (50 % to start, for that call). Voices are not affected. A share that is not on the
  stage says "Heard when it is on the stage".
* **Who sees your share.** Your own share's tile says "Seen by k of m", and how many
  members' devices cannot see shares at all; its menu names them.
* **The member list** marks each member "sharing", "reconnecting…" (their connection
  dropped; their share tile keeps its last picture until they are back) or "can't see
  shares (update)".
* **Android** views shares like the desktop, and shares through the same screen-capture
  permission as in a 1:1 call.

**Slow connections degrade in a fixed order.** Each pair's link is measured and paced as
in a 1:1 call (voice comes first, and the picture is held back rather than queued in front
of it); one encoder means one picture size for everyone watching a share:
1. Thumbnails come less often — down to one every 8 s — while the sharer's upload is
   queueing, or for a member whose own voice is arriving late.
2. The full picture drops size and frame rate for everyone watching it: it runs at what
   the slowest of their links carries.
3. The share's sound is dropped for a viewer whose link is too slow for it, as in a 1:1
   call.
4. A viewer whose own link holds everyone else down (two or more steps for 15 s, or
   under the smallest step) is moved to the thumbnail, with "Slow connection — showing a
   preview, retrying" on the stage, and tried again after a minute, then less and less
   often (up to every eight minutes).
5. If the sharer's own upload cannot carry the smallest step to its viewers, they all get
   the thumbnail, and the sharer is told "Your connection can't carry your share to N
   people".

**Mixed versions.** A member whose app cannot share in group calls (an older version, or
group share off) stays in the call with voice, and is never sent anything else; the others
see "can't see shares (update)" on them.

## Honest limits

* Fan-out costs N envelopes per message; `MAX_GROUP_MEMBERS = 256` bounds the signed
  epoch (group *calls* cap at 8).
* Group calls carry no camera, and you hear one share's sound at a time (the one on your
  stage).
* While a member shares, the voice of the sharer with the most full-picture viewers can
  arrive a few tens of milliseconds later than with nobody sharing (more in the share's
  first half minute, while it finds its size). A member still on v0.1.69 can keep an
  early burst of extra voice delay for the rest of the call; updating cures it.
* A sharer whose own upload suddenly falls far below what the share needs loses part of
  their voice for the first few seconds, until the share has stepped down; if the upload
  cannot carry the share at all, the share is refused ("Your connection can't carry your
  share") and tried again later. On a network that blocks UDP (the call's legs run over
  WebSocket) that spell is longer — most of the sharer's voice can be lost for up to
  half a minute — because video already handed to TCP cannot be taken back.
* A member who was rung and never answered can still be offered "Join call" after
  everyone has left; pressing it finds nobody and starts a new call.
* The same member on two devices in one call (joined on one while the other is still in
  it) is heard twice; each device hangs up on its own.
* The member who started a call can leave it like anyone else: the others go on, and the
  call ends when its last member leaves. Only while nobody else is in it does the
  starter's hang-up end it for everyone (it stops the ring). Members still ringing when
  the starter leaves can answer while the ring lasts, but only if the starter's device is
  still running and unlocked (it decides who answered); otherwise their answer waits on
  "connecting" until the ring's signal runs out, and "Join call" gets them in. A member on
  v0.1.69 who starts a call still ends it for everyone when they hang up.
* A member removed by epoch keeps the history they already decrypted — deletion of the
  past is impossible in any E2E system; the epoch chain controls the *future*.
* The relay still sees per-envelope timing and recipient hashes, the same irreducible
  floor as 1:1 traffic ([`THREAT_MODEL.md`](THREAT_MODEL.md)).
