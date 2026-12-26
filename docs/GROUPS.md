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
  device, admin actions are primary-device-only (like a username rename). When the
  account's primary role moves to another device, the one that had it hands the group
  over: it signs one more epoch, which names the account's new key.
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
race: an add epoch can land *after* the new member's first message, and a member may have
linked a device since we last looked them up. So content from a device that speaks for no
member is **quarantined, not dropped**: held encrypted-at-rest per group and never
rendered. It is applied, in order, if a signed epoch admits the sender, or if a look at
every member's published devices (made at once, and again until each of them could be
asked) finds the device to be a member's. What is still nobody's after such a look expires
10 minutes after it came; what nobody could be asked about yet, and content for a group
we've never seen — the invite race — is kept for 7 days. Caps bound what a spammer can
park.

The same holds for the whole-group race: content for an unknown `group_id` waits for its
genesis epoch (the invite) and replays on adoption. A removed member's messages stop
rendering the moment the removal epoch is adopted — the kick applies to the *validated
epoch*, not to whoever relayed it.

## Who gets what you send

The member list names each member by username *and* key. Before anything is sent, the key a
username is bound to in the public KT log is compared with the listed one. A member whose
primary device changed is still that member (the new key was signed by the old one) and
gets everything. A username that belongs to somebody else by now gets nothing: the others
get the message, and the group's thread says once whom it does not reach, so that the admin
can remove the entry and add the person again under the name they use now. A member whose
username cannot be looked up never keeps a message from the rest. Nor does one for whom the
relay has no keys (a deleted account, a device not set up yet): everybody else gets the message
at once, that member is owed it, and after four minutes of the relay saying so the group's
thread notes, once, that nothing reaches them until it has some.

## Changes to a group

An edit, a deletion, a reaction, a pin, a new name, picture or timer, a new member list,
leaving: each is done on your own device and written down for everybody it is for in one
step, and goes out after that — to every device of every member and your own others, in the
order things were done, before anything written later. So all of it works without a network,
but for what needs a key that is not known here (adding somebody never written to, handing
the admin's part on). Somebody who is added gets what is written from then on, not what was
written before and has yet to go out, and hears nothing of what is done to an older message: an
edit or a deletion goes to those who have the message. Your device goes by the member list it
knew as you wrote. Whoever is removed is told as well. The thread says who was added and who
was removed: every device writes that line itself, from the list it takes. Leaving deletes
the group from your device at once; what you had written to it before goes out first, then
the others hear that you left.

**When two people change the same thing.** A new name, timer or picture and each pin say when
they were made, inside the encryption. If two members change the same one at the same moment,
or one of them did it hours ago without a network, the later change stands on every device,
whoever told it first and whichever arrives first. A change made with another one in view is
the later of the two even if that device's clock is behind. The member list carries those
times along, so that whoever is let in, for the first time or again, ends with the same as
everybody else; and a member who changed something while somebody was being let in tells the
newcomer of it.

**When a leave and a new member list cross.** Somebody who leaves says which member list they
had, and the admin's device says beside each list since which one every member is in the group.
So a list signed before the admin could hear of the leave does not bring them back, whichever
of the two arrives first, and one signed to let them in again does, on all their devices. The
admin's device then signs one more list without whoever left, by itself.

## When a member changes their username

A member is who their key says, and the username is how they are reached and shown. Whoever
changes theirs tells the members of their groups; each device looks the new name up in the
public KT log, and shows the member under it once the log binds it to their key — in the
member list, on messages, in calls from the next one on. Messages and calls reach all their
devices, those linked after the change included.

The admin's device then puts the signed list right by itself, without anything being shown
for it: after checking with the log once more it signs one epoch with the names (and keys) of
now, also for the admin's own new name. Members who had not heard of the change, or whose
version of Sona goes by the list alone, have it from that epoch. While the admin's primary
device is off, the list waits for it; everybody on this version gets along without.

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

**The people in the call.** The call's screen is a tile for everybody in it, you included:
picture, name, and a ring while that person is speaking (told on your own device from the
voice you hear and from your microphone; nothing about it is sent). A crossed microphone
says that somebody has muted themselves. Whoever is not simply in the call has it in words:
"ringing…", "connecting…", "reconnecting…", and for a moment "left", "declined" or "no
answer". While a share is on the stage the tiles move beside or under it; in fullscreen and
in a call's own window they are a row of faces. Click, right-click or long-press somebody to
set how loud you hear them (0–200 %, remembered for that contact, in every later call), to
mute them for yourself for this call, and for their share's volume. Nobody is told, and
nobody else hears a difference.

**Joining a call that is already running.** A member who left a group call, declined or
missed its ring, or whose app restarted while it ran sees the group's call button read
"Join call" while their device believes the call is still going. Pressing it joins the
running call without ringing anyone; if nobody is left in it, the old call is closed and
a new one rings the group. A member who leaves mid-call is announced as "X left" (only
someone who never joined is "X declined"). A device that has heard nothing of the call —
restarted more than about a minute before, or offline throughout — cannot tell a call is
running, and rings the group as for a new call; the members in the running call answer
that ring by showing it in, and within moments the ring is called off and the device is in
the running call ("joining the call…"). Members it rang in that moment stop ringing.

**The same member on two devices.** Pressing "Join call" (or answering) on one of your
devices while another of yours is in the call moves the call to the newer one: the other
steps out quietly — "The call moved to your other device" — and its call button offers
"Join call" to take it back the same way. The other members hear you from the new device;
nobody sees you leave.

**Who is taken out of the group is out of its call.** From v0.1.76, as each device takes in the
list of members without them, it ends its connection with them both ways: no voice, camera or
screen to them or from them. Their own app leaves the call and says "You were removed from the
group"; if it was still ringing, it stops. Leaving the group while in its call does the same. Let
in again while the call runs, they join it with the group's call button like anybody. Members on
v0.1.75 and before keep their connection with somebody taken out until that one's app leaves,
which theirs does by itself from v0.1.76.

**Locking the app leaves the call.** Locking Sona while in a call (a group call or a 1:1
call, connected or reconnecting) hangs up as pressing the red button does: the others see
you leave at once, and after the unlock no call is shown. With the network down at that
moment the leave is sent when it is back; if it stays down for more than a minute nobody is
told, and the others see you drop when their own wait for you runs out.

### Cameras and screen sharing in group calls

Group share is on by default. The `SONA_GROUP_SHARE` environment variable switches it (`0` off, `1` on; on Android the system property `debug.sona.gshare`).

Any member can turn the camera on, share a screen or a window with its sound, or both at
once, using the same buttons and picker as in a 1:1 call; several members can at the same
time.

* **Click to watch.** A camera that is on and a screen that is shared are each a box in the
  call's grid, with the member's name in its corner and a very blurry preview: 64 numbers
  every two minutes, reduced to that on the sender's device. A click anywhere on a box
  watches it. You watch one stream at a time, one member's camera or one member's screen:
  choosing another ends the first, and "Stop watching" (a right-click, or a long press on a
  phone) ends it. Nothing takes the stage by itself. A 1:1 call has the same boxes. If the member's connection drops, the picture is
  back when they are, without another click.
* **Only who watches is sent the picture.** A camera or a screen is encoded once, only while
  somebody watches it, and sent to each viewer over that pair's own room. What you stop
  watching stops coming within a second. (See [`THREAT_MODEL.md`](THREAT_MODEL.md), "Group
  calls, cameras & screen share", for what the relay can infer from that.) What you watch
  keeps its full picture and sound while the window is minimized or the call is in its
  corner bubble.
* **A share's sound comes with watching it**, with its own volume and mute per sharer (50 %
  to start, for that call). Voices are not affected.
* **Who is watching.** You are told who watches your camera and who watches your screen, and
  whose device cannot see them.
* **The members' tiles** say when a member's connection dropped ("reconnecting…") and when
  their version cannot see shares or cameras.
* **Android** works like the desktop, with the same camera and screen-capture permissions as
  in a 1:1 call.

**Slow connections degrade in a fixed order.** Each pair's link is measured and paced as
in a 1:1 call (voice comes first, and the picture is held back rather than queued in front
of it); one encoder for each stream means one picture size for everyone watching it:
1. Small pictures (below) come less often — down to one every 8 s — while the sender's
   upload is queueing, or for a member whose own voice is arriving late.
2. The full picture drops size and frame rate for everyone watching it: it runs at what
   the slowest of their links carries. Somebody's camera and screen, both watched, share
   their upload by the number of people watching each.
3. The share's sound is dropped for a viewer whose link is too slow for it, as in a 1:1
   call.
4. A viewer whose own link holds everyone else down (two or more steps for 15 s, or
   under the smallest step) is moved to a small picture, about one a second, is told so,
   and is tried again after a minute, then less and less often (up to every eight minutes).
5. If the sender's own upload cannot carry the smallest step to its viewers, they all get
   the small picture, and the sender is told.

**Mixed versions.** Cameras need v0.1.76 on both sides: a member on an older version is
never told of a camera or sent one, and you see that they cannot see yours. Members on
v0.1.70 to v0.1.75 see screens the way those versions show them — a small preview of every
share without asking, the full picture of the one on their stage — and you see their shares
once you click "Watch". A member whose app cannot share in group calls at all (older still,
or group share off) stays in the call with voice, and is never sent anything else.

## Honest limits

* Fan-out costs N envelopes per message; `MAX_GROUP_MEMBERS = 256` bounds the signed
  epoch (group *calls* cap at 8).
* You see one camera or screen at a time in a group call, and hear only the sound of the
  share you watch.
* While a member's camera or screen is watched, the voice of the sender with the most viewers can
  arrive a few tens of milliseconds later than with nobody sharing (more in the share's
  first half minute, while it finds its size). A member still on v0.1.69 can keep an
  early burst of extra voice delay for the rest of the call; updating cures it.
* A sharer whose own upload suddenly falls far below what the share needs loses part of
  their voice for the first few seconds, until the share has stepped down — on a home
  router that holds half a second of traffic, three to five seconds, longer if the share
  was running at a high quality; if the upload cannot carry the share at all, the share is
  refused ("Your connection can't carry your share") and tried again later, and the try of
  its smallest picture before that refusal costs the voice another moment. On a network
  that blocks UDP (the call's legs run over WebSocket) this used to last much longer —
  most of the voice lost for up to half a minute, behind video already handed to the
  connection. Sona on Linux and Android now keeps that video out of the connection's
  buffer: the spell is shorter and most of the voice gets through it (in our tests about
  three quarters of it in the worst seconds, where a third did before), though it is
  still rougher than on a network that lets UDP through; on Windows the longer spell may
  remain (not yet changed or measured there).
* A device that heard none of the leaves (offline while everyone left) can still be
  offered "Join call" afterwards; pressing it finds nobody and starts a new call.
* Moving a call between your own devices needs both on 0.1.71 or later. If the device
  already in the call is older, you are heard twice until it leaves the call; if the device
  joining is older, the same. A member on v0.1.70 who had come back to the call with "Join
  call" may not connect to your new device at all (whether it does depends on your devices'
  and their keys): you and they do not hear each other for the rest of that call.
* Members still ringing for a call you moved to another device ring on until their ring
  ends, even once everybody else has left it (they would stop at once otherwise).
* A ring of a device that knew nothing of a running call is called off as soon as a member
  in that call answers it, but the devices it reached meanwhile (members not in the call,
  members' other devices) show a missed call. Someone who answers it in that second sees
  the call end and is offered "Join call"; if they were already in it, the two calls go on
  side by side. Members in the running call who are on v0.1.70 or older answer such a ring
  busy, as before; a ringer on v0.1.70 keeps ringing, and is offered "Join call" once its
  ring is over.
* The member who started a call can leave it like anyone else: the others go on, and the
  call ends when its last member leaves. Only while nobody else is in it does the
  starter's hang-up end it for everyone (it stops the ring). Members still ringing when
  the starter leaves can answer while the ring lasts. The starter's device decides who
  answered; when it is off, locked or out of network, the answer gets in by itself after a
  few seconds, the way "Join call" does. When the last member leaves, the rings still
  going stop within a few seconds and count as missed — on devices from v0.1.71; one on
  v0.1.70 or older rings to the end, and if answered waits alone until it gives up. A
  member on v0.1.69 who starts a call still ends it for everyone when they hang up.
* Only the device that holds the admin's key can change who is in a group. If the admin's
  primary role moved to another device and the earlier one was unlinked, lost or wiped before
  it could hand its groups over (it does that by itself, the next time Sona runs there with a
  connection), nobody can add or remove members any more; the group settings say so, and
  unlinking such a device warns of it. Messages and calls are not affected.
* Members on v0.1.74 or older see the messages a moved admin wrote before under the first
  characters of the earlier key, once the group was handed over.
* A member removed by epoch keeps the history they already decrypted — deletion of the
  past is impossible in any E2E system; the epoch chain controls the *future*.
* The relay still sees per-envelope timing and recipient hashes, the same irreducible
  floor as 1:1 traffic ([`THREAT_MODEL.md`](THREAT_MODEL.md)).
