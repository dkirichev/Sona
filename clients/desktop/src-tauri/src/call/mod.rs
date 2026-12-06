pub mod accept;
mod auth;
pub mod capsule;
// The camera and share switches, and a capture that stops by itself.
pub mod capsule_apply;
pub mod capsule_send;
pub mod capture;
pub mod claim;
pub mod cmd;
pub mod engine;
pub mod group;
mod group_control;
// A network cut early in a group call, and its no-answer timeout.
#[cfg(test)]
mod group_call_age_tests;
pub mod group_end;
// Joining a group call this device answered: the won claim until the call is installed.
mod group_join;
#[cfg(test)]
mod group_join_tests;
// A join ended before our offers are out: the coordinator is told.
#[cfg(test)]
mod group_join_end_tests;
// A pair leg dropping and coming back.
mod group_legs;
#[cfg(test)]
mod group_legs_tests;
mod group_offer;
// A dropped pair, brought back as persistently as a 1:1 call is resumed.
pub(crate) mod group_recover;
#[cfg(test)]
mod group_recover_mesh;
#[cfg(test)]
mod group_recover_tests;
mod group_signal;
// Starting a group call: from its offers going out to its call being installed.
mod group_start;
#[cfg(test)]
mod group_start_tests;
// A small group-call mesh the shell's group tests run against.
#[cfg(test)]
pub(crate) mod group_test_mesh;
pub mod identity;
pub mod reconnect;
// The re-dialling end of a resume: offering it until the call is back or its window closes.
#[cfg(test)]
mod resume_hangup_tests;
mod resume_offer;
pub mod route;
pub mod self_signal;
pub mod share_audio;
pub mod signal;
pub mod store;
pub mod store_locked;
// What the user has switched on in a call, kept for the whole call (across a silent
// resume), and the capture that ends with it.
pub mod switches;
pub mod system;
// A stand-in relay for the call tests: one per device, and that device's network.
#[cfg(test)]
pub(crate) mod test_relay;
pub mod unlock;
pub mod volume;
