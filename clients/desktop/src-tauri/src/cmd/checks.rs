//! What is asked before a command touches a message.

use crate::*;

/// Reacting to a message or pinning it tells everyone who has it: one of ours that is not out
/// yet nobody has (the page does not offer it).
pub(crate) fn ensure_out(s: &Session, msg_id: &str) -> Result<(), String> {
    match s.history.unsent_by_id(msg_id) {
        Some(_) => Err("this message is not out yet".into()),
        None => Ok(()),
    }
}

/// A text longer than a message can be is refused before anything is recorded or uploaded.
pub(crate) fn ensure_fits(text: &str) -> Result<(), String> {
    client_core::textlimit::check_text(text).map_err(|e| e.to_string())
}

/// [`ensure_fits`] for the page, before it lets go of what the user wrote: what is wrong with
/// it, if anything is.
#[tauri::command]
pub fn text_too_long(text: String) -> Option<String> {
    ensure_fits(&text).err()
}
