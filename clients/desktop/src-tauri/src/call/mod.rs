pub mod accept;
mod auth;
#[cfg(test)]
mod auth_tests;
pub mod capsule;
// The camera and share switches, and a capture that stops by itself.
pub mod capsule_apply;
pub mod capsule_send;
pub mod capture;
pub mod claim;
// How long a call was connected: what its history chip says.
pub(crate) mod clock;
// A 1:1 call that rang while this device was in another: missed, unless a sibling took it.
pub(crate) mod busy_ring;
// Two people calling each other at once: one of the two calls goes, the other rings.
#[cfg(test)]
mod busy_ring_tests;
#[cfg(test)]
mod clock_tests;
pub mod cmd;
// What a call sends reaches the device it is for: a linked one has a mailbox of its own.
#[cfg(test)]
mod device_mailbox_tests;
pub(crate) mod glare;
#[cfg(test)]
mod glare_tests;
// A call we placed whose process ended, and a device that calls again.
pub(crate) mod placed;
#[cfg(test)]
mod placed_tests;
// The frame channel and what the page says about the frames it paints.
pub mod engine;
pub mod face;
pub mod frame_cmd;
pub mod group;
mod group_control;
// An answer to a group's ring, until the relay has it.
mod group_answer;
#[cfg(test)]
mod group_answer_tests;
// …and what a group call takes along from one to the next, and what it owes who was busy.
#[cfg(test)]
mod group_carried_tests;
// A group's ring whose process ended, and the group's button pressed in the next one.
#[cfg(test)]
mod group_kept_tests;
// A network cut early in a group call, and its no-answer timeout.
#[cfg(test)]
mod group_call_age_tests;
pub mod group_end;
// An answer to a group ring whose winner never comes: in by itself, as "Join call" gets in.
mod group_fallback;
#[cfg(test)]
mod group_fallback_tests;
// One install of a group call is not the next install of the same call.
#[cfg(test)]
mod group_install_tests;
// Joining a group call this device answered: the won claim until the call is installed.
mod group_join;
#[cfg(test)]
mod group_join_tests;
// A join ended before our offers are out: the coordinator is told.
#[cfg(test)]
mod group_join_end_tests;
// The starter leaving a group call others are in: a leave, not the end of the call.
mod group_leave;
#[cfg(test)]
mod group_leave_tests;
// Several calls of one group at once: which of them goes on, and everybody into it.
pub(crate) mod group_glare;
#[cfg(test)]
mod group_glare_tests;
#[cfg(test)]
mod group_world;
// When members left, for the offers they sent before.
mod group_left;
#[cfg(test)]
mod group_left_tests;
// A pair leg dropping and coming back.
#[cfg(test)]
mod group_elsewhere_tests;
mod group_legs;
#[cfg(test)]
mod group_legs_tests;
// A group ring with nobody left in the call to join: it stops.
mod group_nobody;
#[cfg(test)]
mod group_nobody_tests;
// Which engine runs a group call's media, and what it is started with.
pub(crate) mod group_media;
// The group media engine wired up in the shell, driven by a scripted engine.
#[cfg(test)]
mod group_media_tests;
mod group_offer;
pub mod group_other;
#[cfg(test)]
mod group_other_tests;
pub mod outcall;
#[cfg(test)]
mod outcall_tests;
// Who is in a group call and how each stands, for the page's tiles.
pub mod group_people;
// A member who rings the group while a call of it runs is shown into that call.
mod group_redirect;
#[cfg(test)]
mod group_redirect_tests;
// One account in a group call on two devices: the newer one takes it over.
pub(crate) mod group_takeover;
#[cfg(test)]
mod group_takeover_seen_tests;
#[cfg(test)]
mod group_takeover_tests;
// The one camera or screen this device watches in a group call.
pub mod group_watch;
// A member who changed their username, in calls of a group that lists the old one.
#[cfg(test)]
mod group_rename_tests;
// Two devices of one account answering in the same moment: every word opens where it lands.
#[cfg(test)]
mod group_winner_tests;
// A group call's engine events, turned into the page's and the session's.
pub(crate) mod group_pump;
#[cfg(test)]
mod group_pump_tests;
// A dropped pair, brought back as persistently as a 1:1 call is resumed.
pub(crate) mod group_recover;
#[cfg(test)]
mod group_recover_mesh;
#[cfg(test)]
mod group_recover_tests;
// Getting (back) into a group call that runs without us, and what we know of such calls.
pub(crate) mod group_rejoin;
#[cfg(test)]
mod group_rejoin_mesh;
#[cfg(test)]
mod group_rejoin_tests;
pub(crate) mod group_seen;
// Screen sharing in group calls (behind `SONA_GROUP_SHARE`): who can see a share, the
// switches a share command reaches, and the members' stream ids.
pub mod group_share;
#[cfg(test)]
mod group_share_tests;
mod group_signal;
// A group call's stage: members' streams by id, the page's focus, share volumes, reach.
pub(crate) mod group_stage;
// Starting a group call: from its offers going out to its call being installed.
mod group_start;
#[cfg(test)]
mod group_start_tests;
// A small group-call mesh the shell's group tests run against.
pub mod group_streams;
#[cfg(test)]
pub(crate) mod group_test_mesh;
pub mod identity;
// The phone's own lock, opened for an answer: the human check of that answer.
pub(crate) mod keyguard;
#[cfg(test)]
mod keyguard_tests;
pub mod reconnect;
// A ring whose process ended while it rang: written down as missed by the next one.
pub(crate) mod ring_kept;
#[cfg(test)]
mod ring_kept_tests;
// …and what ends one that rings on several devices, one of them linked a moment ago.
#[cfg(test)]
mod new_sibling_tests;
// A call we placed, while it rings out: how long it waits for an answer, and its end.
pub(crate) mod ring_out;
// Placing a 1:1 call, from the button to its room being up.
mod start;
#[cfg(test)]
mod start_tests;
// A call pressed while the relay answers "later".
pub(crate) mod relay_busy;
#[cfg(test)]
mod relay_busy_tests;
#[cfg(test)]
mod ring_out_tests;
mod sounds;
// The vault locking during a group call: the others hear a leave.
#[cfg(test)]
mod group_lock_tests;
// The re-dialling end of a resume: offering it until the call is back or its window closes.
#[cfg(test)]
mod resume_hangup_tests;
mod resume_offer;
pub mod route;
// …for several accounts at once, and begun before it is needed.
pub mod self_signal;
pub mod share_audio;
pub mod signal;
pub mod store;
pub mod store_locked;
pub(crate) mod warm;
#[cfg(test)]
mod warm_tests;
// Who else in the call is muted, as their voice frames say it.
pub(crate) mod peer_mic;
// What the user has switched on in a call, kept for the whole call (across a silent
// resume), and the capture that ends with it.
pub mod switches;
pub mod system;
// A stand-in relay for the call tests: one per device, and that device's network…
#[cfg(test)]
pub(crate) mod test_relay;
// …and its mailbox, over the delivery socket.
#[cfg(test)]
pub(crate) mod test_mail;
pub mod unlock;
pub mod volume;
// What is watched in a 1:1 call, and the previews of what is not.
pub mod watch;
