//! The pictures of stickers on the disk: sealed, there as long as something needs them, gone
//! when nothing does, and the collection's order through a restart.

use client_core::sticker::FALLBACK;

use super::*;
use crate::call::group_test_mesh::account;
use crate::cutout::encode_sticker;

const BOB: &str = "bob-key";

/// A picture of its own for every `seed`.
pub(crate) fn picture(seed: u8) -> Sticker {
    let (w, h) = (48u32, 40u32);
    let mut rgba = Vec::new();
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        let inside = (4..44).contains(&x) && (4..36).contains(&y);
        rgba.extend([
            seed,
            (x * 5) as u8,
            (y * 6) as u8,
            if inside { 255 } else { 0 },
        ]);
    }
    let made = encode_sticker(&rgba, w, h, 24_000).unwrap();
    Sticker {
        w: made.w,
        h: made.h,
        webp: made.webp,
    }
}

fn session() -> Session {
    let id = client_core::callstate::random_call_id();
    let s = Session {
        data_dir: std::env::temp_dir().join(format!("sona-stickers-{id}")),
        account: Some(account("alice")),
        ..Session::default()
    };
    std::fs::create_dir_all(&s.data_dir).unwrap();
    s
}

/// The session as the next start of the app finds it.
fn again(s: Session) -> Session {
    let account = s.account.unwrap();
    let history = std::fs::read(s.data_dir.join("history.bin"));
    Session {
        history: history.map_or_else(
            |_| History::new(),
            |sealed| History::open(&account.data_key(), &sealed),
        ),
        data_dir: s.data_dir,
        account: Some(account),
        ..Session::default()
    }
}

fn from_bob(id: &str, sticker: &Sticker) -> InboundEvent {
    InboundEvent::Message {
        sender_identity_key: BOB.into(),
        sender_username: "bob".into(),
        msg_id: id.into(),
        body: FALLBACK.into(),
        sent_at: now_secs(),
        reply: None,
        expire_secs: None,
        forwarded: false,
        sticker: Some(sticker.clone()),
    }
}

/// `event` as the delivery loop takes it.
fn receive(s: &mut Session, mut event: InboundEvent) {
    s.history.pin_contact("bob", BOB, false);
    take_in(s, &mut event);
    s.history.apply(&event);
    s.persist().unwrap();
}

fn mine(s: &Session, seed: u8) -> String {
    let picture = picture(seed);
    let hash = s.keep_sticker(&picture.webp).unwrap();
    s.add_my_sticker(picture.reference()).unwrap();
    hash
}

fn read(s: &Session, hash: &str) -> Option<Vec<u8>> {
    s.sticker_picture(hash).unwrap().read()
}

fn files(s: &Session) -> Vec<String> {
    let dir = std::fs::read_dir(s.stickers_dir()).into_iter().flatten();
    let names = dir.map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|n| n != INDEX).collect();
    names.sort();
    names
}

fn order(s: &Session) -> Vec<String> {
    let mine = s.my_stickers().unwrap();
    mine.into_iter().map(|m| m.hash).collect()
}

#[test]
fn a_picture_is_sealed_on_the_disk_under_a_name_that_gives_nothing_away() {
    let mut s = session();
    let sent = picture(1);
    receive(&mut s, from_bob("m1", &sent));
    let hash = sent.reference().hash;
    assert_eq!(read(&s, &hash).unwrap(), sent.webp);
    let [name] = &files(&s)[..] else {
        panic!("one file")
    };
    assert!(!hash.starts_with(name) && !name.contains(&hash[..8]));
    let path = s.stickers_dir().join(name);
    let sealed = std::fs::read(&path).unwrap();
    assert!(!sealed.windows(4).any(|w| w == b"RIFF" || w == b"WEBP"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(&s.stickers_dir())), (0o600, 0o700));
    }
    // Another account's key opens neither, and the same picture is another file for it.
    let other = Session {
        data_dir: s.data_dir.clone(),
        account: Some(account("mallory")),
        ..Session::default()
    };
    assert_eq!(read(&other, &hash), None);
    // A file put in another's place is not taken for it.
    let second = mine(&s, 2);
    let names = files(&s);
    let theirs = names.iter().find(|n| *n != name).unwrap();
    std::fs::copy(&path, s.stickers_dir().join(theirs)).unwrap();
    assert_eq!(read(&s, &second), None);
}

#[test]
fn a_picture_goes_with_the_last_message_that_shows_it() {
    let mut s = session();
    let sent = picture(1);
    let hash = sent.reference().hash;
    receive(&mut s, from_bob("m1", &sent));
    receive(&mut s, from_bob("m2", &sent));
    assert_eq!(files(&s).len(), 1);
    s.history.delete_message(BOB, "m1");
    s.persist().unwrap();
    assert!(read(&s, &hash).is_some(), "the other one shows it");
    s.history.delete_conversation(BOB);
    s.persist().unwrap();
    assert!(files(&s).is_empty());
    // One the history never took in (a stranger's, held back whole) leaves nothing either.
    let mut event = from_bob("m3", &picture(3));
    take_in(&s, &mut event);
    assert_eq!(files(&s).len(), 1);
    s.persist().unwrap();
    assert!(files(&s).is_empty());
}

#[test]
fn the_collection_keeps_its_pictures_and_its_order() {
    let s = session();
    assert!(s.my_stickers().unwrap().is_empty());
    let (a, b, c) = (mine(&s, 1), mine(&s, 2), mine(&s, 3));
    assert_eq!(order(&s), [&*c, &*b, &*a]);
    s.raise_my_sticker(&a).unwrap();
    s.raise_my_sticker("not there").unwrap();
    // The one there already, added again, only comes first.
    s.add_my_sticker(picture(2).reference()).unwrap();
    s.persist().unwrap();
    let mut s = again(s);
    assert_eq!(order(&s), [&*b, &*a, &*c]);
    assert_eq!(read(&s, &a).unwrap(), picture(1).webp);
    // Taken out of the collection while a message shows it, and one that none does.
    receive(&mut s, from_bob("m1", &picture(1)));
    s.remove_my_sticker(&a).unwrap();
    s.remove_my_sticker(&c).unwrap();
    assert_eq!(order(&s), [&*b]);
    assert!(read(&s, &a).is_some());
    assert_eq!((read(&s, &c), files(&s).len()), (None, 2));
    s.history.delete_message(BOB, "m1");
    s.persist().unwrap();
    assert_eq!(read(&s, &a), None);
    assert!(read(&s, &b).is_some());
}

#[test]
fn there_can_be_so_many_and_no_more() {
    let s = session();
    let first = mine(&s, 1);
    s.with_stickers(|store| {
        while store.mine.len() < MAX_MINE {
            let hash = format!("{:064x}", store.mine.len());
            store.mine.push(StickerRef { hash, w: 1, h: 1 });
        }
    })
    .unwrap();
    let refused = s.add_my_sticker(picture(2).reference()).unwrap_err();
    assert!(refused.contains("500"), "{refused}");
    // One of them can still be put first.
    s.add_my_sticker(picture(1).reference()).unwrap();
    assert_eq!(order(&s)[0], first);
    assert_eq!(order(&s).len(), MAX_MINE);
}

/// What a kill, a full disk or a stray copy can leave.
#[test]
fn a_damaged_list_and_leftovers_cost_nobody_a_sticker() {
    let mut s = session();
    let (a, b) = (mine(&s, 1), mine(&s, 2));
    receive(&mut s, from_bob("m1", &picture(3)));
    let dir = s.stickers_dir();
    std::fs::write(dir.join(INDEX), b"torn").unwrap();
    std::fs::write(dir.join(format!("{INDEX}.new")), b"half").unwrap();
    std::fs::write(dir.join("0".repeat(32)), b"another account's").unwrap();
    let s = again(s);
    let mut found = order(&s);
    found.sort();
    let mut both = vec![a, b];
    both.sort();
    assert_eq!(
        found, both,
        "the collection, without what a message brought"
    );
    s.persist().unwrap();
    assert_eq!(files(&s).len(), 3, "what nobody can open is gone");
    assert!(!dir.join(format!("{INDEX}.new")).exists());
    // And the list is a list again.
    assert_eq!(order(&again(s)).len(), 2);
}

#[test]
fn what_is_no_sticker_is_its_words() {
    let mut s = session();
    let mut lies = picture(1);
    lies.w += 1;
    receive(&mut s, from_bob("m1", &lies));
    let garbage = Sticker {
        w: 10,
        h: 10,
        webp: vec![7; 300],
    };
    receive(&mut s, from_bob("m2", &garbage));
    for id in ["m1", "m2"] {
        let m = s.history.message(BOB, id).unwrap();
        assert_eq!((m.text(), &m.sticker), (FALLBACK, &None));
    }
    assert!(files(&s).is_empty());
}

#[test]
fn locked_there_is_nothing_and_wiped_there_is_nothing_left() {
    let mut s = session();
    let a = mine(&s, 1);
    s.persist().unwrap();
    let account = s.account.take();
    s.stickers.close();
    assert!(s.my_stickers().is_err() && s.sticker_picture(&a).is_err());
    s.sweep_stickers();
    s.account = account;
    assert_eq!(order(&s), [a]);
    wipe(&s.stickers_dir());
    assert!(!s.stickers_dir().exists());
}
