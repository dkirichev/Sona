//! The chat list's pictures, apart from the list.
//!
//! The page loads the list again for every few messages, and the pictures — up to 256 kB each,
//! one per contact and group — were in it each time: with thirty contacts who have one, half a
//! megabyte to say that one line changed. The list names them by a tag now, and the page asks
//! once for those it does not have.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use crate::*;

/// What a picture is known by to the page: another picture, another tag.
pub(crate) fn tag(picture: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    picture.hash(&mut h);
    format!("{:016x}{:x}", h.finish(), picture.len())
}

/// A row's `(avatar, avatar_tag)`: the picture itself, or only its tag.
pub(crate) fn in_row(picture: &Option<String>, lean: bool) -> (Option<String>, Option<String>) {
    match lean {
        true => (None, picture.as_deref().map(tag)),
        false => (picture.clone(), None),
    }
}

/// `(avatar, avatar_tag)` for a page that has the picture `had` names: not that one again.
pub(crate) fn unless_had(
    picture: &Option<String>,
    had: Option<String>,
) -> (Option<String>, Option<String>) {
    let tag = picture.as_deref().map(tag);
    (picture.clone().filter(|_| tag != had), tag)
}

/// Those of `history`'s pictures that have one of these tags, by tag.
pub(crate) fn tagged(history: &History, tags: &[String]) -> HashMap<String, String> {
    let wanted: HashSet<&str> = tags.iter().map(String::as_str).collect();
    let contacts = history
        .contact_pins()
        .filter_map(|(_, p)| p.avatar.as_ref());
    let groups = history
        .group_records()
        .filter_map(|(_, g)| g.avatar.as_ref());
    contacts
        .chain(groups)
        .map(|picture| (tag(picture), picture))
        .filter(|(tag, _)| wanted.contains(tag.as_str()))
        .map(|(tag, picture)| (tag, picture.clone()))
        .collect()
}

/// The pictures the chat list named by these tags. One that changed since is left out: the next
/// list names the new one.
#[tauri::command]
pub async fn conversation_pictures(
    state: tauri::State<'_, AppState>,
    tags: Vec<String>,
) -> Result<HashMap<String, String>, String> {
    Ok(tagged(&state.inner.lock().await.history, &tags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_found_by_its_tag_and_the_row_has_one_of_the_two() {
        let (a, b) = ("data:image/png;base64,AAAA", "data:image/png;base64,BBBB");
        let mut h = History::new();
        for (name, picture) in [("bob", a), ("carol", b), ("dave", b)] {
            h.pin_contact(name, &format!("{name}-key"), true);
            h.with_contact_mut(name, |c| c.avatar = Some(picture.into()));
        }
        assert_ne!(tag(a), tag(b));
        assert_eq!(in_row(&Some(a.into()), true), (None, Some(tag(a))));
        assert_eq!(in_row(&Some(a.into()), false), (Some(a.into()), None));
        assert_eq!(in_row(&None, true), (None, None));
        let had = |t: Option<&str>| unless_had(&Some(a.into()), t.map(tag));
        assert_eq!(had(Some(a)), (None, Some(tag(a))));
        assert_eq!(had(Some(b)), (Some(a.into()), Some(tag(a))));
        assert_eq!(had(None), (Some(a.into()), Some(tag(a))));
        assert_eq!(unless_had(&None, Some(tag(a))), (None, None));
        let got = tagged(&h, &[tag(b), "gone".into()]);
        assert_eq!(got, HashMap::from([(tag(b), b.to_string())]));
    }

    #[test]
    fn a_lean_list_names_the_pictures_a_full_one_has() {
        let g = crate::call::group_test_mesh::group(30);
        let mut s = Session::default();
        s.history.adopt_group_epoch(&g.epoch);
        let picture = "data:image/png;base64,AAAA";
        s.history.pin_contact("bob", "bob-key", true);
        s.history
            .with_contact_mut("bob", |c| c.avatar = Some(picture.into()));
        s.history
            .set_group_avatar(&g.group_id, Some(picture.into()));
        let rows = |s: &mut Session, lean| {
            let list = cmd::chat::chat_list(s, lean).unwrap();
            serde_json::to_value(list)
                .unwrap()
                .as_array()
                .unwrap()
                .clone()
        };
        let (lean, full) = (rows(&mut s, true), rows(&mut s, false));
        assert_eq!((lean.len(), full.len()), (2, 2));
        for row in lean {
            assert_eq!(row["avatar"], serde_json::Value::Null);
            assert_eq!(row["avatar_tag"], tag(picture));
        }
        for row in full {
            assert_eq!(row["avatar"], picture);
            assert!(row.get("avatar_tag").is_none());
        }
    }

    /// After a night, everything that waited comes at once.
    #[test]
    fn chats_whose_messages_came_together_stand_as_they_were_written() {
        let mut s = Session::default();
        let names: Vec<String> = (0..12).map(|i| format!("name{i}")).collect();
        for (i, name) in names.iter().enumerate() {
            let key = format!("{name}-key");
            s.history.pin_contact(name, &key, true);
            s.history.apply(&InboundEvent::Message {
                sender_identity_key: key,
                sender_username: name.clone(),
                msg_id: format!("m{i}"),
                body: "good night".into(),
                sent_at: now_secs() - 3600 + 60 * i as u64,
                reply: None,
                expire_secs: None,
                forwarded: false,
                sticker: None,
            });
        }
        let list = cmd::chat::chat_list(&mut s, true).unwrap();
        let shown: Vec<String> = list.into_iter().map(|c| c.username).rev().collect();
        assert_eq!(shown, names);
    }
}
