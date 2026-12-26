//! Who a 1:1 call is with, as the call screen shows them: the picture and the name this
//! device has for the contact, and whether they are speaking right now.
//!
//! All of it is what the device already knows: nothing is asked of anybody for it, and
//! neither the picture nor the light around it leaves here.

use serde::Serialize;

use crate::state::{eng, AppState, Session};

#[derive(Serialize, Debug, PartialEq)]
pub struct CallFace {
    /// The user's own name for them, else the username.
    display: String,
    /// Their picture (a `data:` URI), if they have shared one.
    avatar: Option<String>,
}

/// The contact of a 1:1 call, by username. Somebody who is no contact has only their name.
#[tauri::command]
pub async fn call_face(
    state: tauri::State<'_, AppState>,
    username: String,
) -> Result<CallFace, String> {
    let s = state.inner.lock().await;
    s.account.as_ref().ok_or("locked")?;
    Ok(face(&s, &username))
}

fn face(s: &Session, username: &str) -> CallFace {
    let pin = s.history.contact_pins().find(|(name, _)| *name == username);
    CallFace {
        display: pin
            .and_then(|(_, p)| p.nickname.clone())
            .unwrap_or_else(|| username.to_string()),
        avatar: pin.and_then(|(_, p)| p.avatar.clone()),
    }
}

/// The other person started or stopped speaking (`MediaEvent::PeerSpeaking`): the page's
/// event. A page that was not there learns it with the next change, a sentence away.
pub(super) fn speaking(on: bool) {
    eng().emit("call", serde_json::json!({ "kind": "speaking", "on": on }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contact_is_shown_by_the_users_own_name_and_picture_for_them() {
        let mut s = Session::default();
        let nobody = CallFace {
            display: "theo".to_string(),
            avatar: None,
        };
        assert_eq!(face(&s, "theo"), nobody, "no contact: only the name");
        s.history.pin_contact("theo", "theo-key", false);
        assert_eq!(face(&s, "theo"), nobody);
        let picture = "data:image/png;base64,AAAA".to_string();
        assert!(s
            .history
            .set_contact_avatar("theo-key", Some(picture.clone())));
        s.history
            .with_contact_mut("theo", |c| c.nickname = Some("Dad".to_string()));
        let dad = CallFace {
            display: "Dad".to_string(),
            avatar: Some(picture),
        };
        assert_eq!(face(&s, "theo"), dad);
        assert_eq!(face(&s, "ines").avatar, None, "nobody else has it");
    }
}
