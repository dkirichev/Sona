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
pub mod group_end;
mod group_offer;
mod group_signal;
pub mod identity;
pub mod reconnect;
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
pub mod unlock;
pub mod volume;
