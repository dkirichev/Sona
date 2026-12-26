//! The pictures of stickers on this device: the user's own collection, and those of stickers
//! that were sent and received.
//!
//! One file each, sealed like the history under the account's data key, in `stickers/`. A
//! file's name is derived from the picture *and* the key, so that whoever looks into the
//! directory cannot tell which pictures are there by trying some they have. The history only
//! names pictures (`client_core::sticker`): it is written whole on every change.
//!
//! **A picture stays as long as something needs it**: a message that shows it, one that has
//! still to go out with it, or the collection. Nothing counts. What the history names is
//! compared with what is here, and what neither it nor the collection names is deleted —
//! whichever of the many ways a message goes away was taken — where the history as it is then
//! has just been written, and only there ([`Session::persist`]): a picture is on the disk before
//! a message that shows it, and deleted after the last one is gone from it. (The history written
//! while the session is in use, `saving`, may be an older one than the session's by then.)
//!
//! The collection is one more sealed file, a list in the order it is shown. A device that is
//! linked gets it with the chats, sealed like them (`cmd::handover`); from then on each device
//! has its own.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;

use client_core::sticker::{hash_of, Sticker, StickerRef};
use crypto_core::localbox;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::*;

/// How many stickers of one's own there can be.
pub(crate) const MAX_MINE: usize = 500;

const INDEX: &str = "mine.bin";

type Key = Zeroizing<[u8; 32]>;

/// The pictures of the account that is unlocked, if one is.
#[derive(Default)]
pub(crate) struct Stickers(StdMutex<Option<Store>>);

struct Store {
    dir: PathBuf,
    key: Key,
    /// The names of the files that are there.
    files: HashSet<String>,
    /// The user's own, in the order they are shown.
    mine: Vec<StickerRef>,
}

/// The collection as it is written.
#[derive(Serialize, Deserialize)]
struct Index {
    v: u8,
    mine: Vec<StickerRef>,
}

/// One picture's file, to be read without holding anything.
pub(crate) struct Picture {
    path: PathBuf,
    key: Key,
    hash: String,
}

impl Picture {
    /// The WebP file. `None`: not here, or not what it should be.
    pub(crate) fn read(&self) -> Option<Vec<u8>> {
        let sealed = std::fs::read(&self.path).ok()?;
        localbox::open(&self.key, &sealed).filter(|webp| hash_of(webp) == self.hash)
    }
}

impl Session {
    /// The pictures' directory.
    pub(crate) fn stickers_dir(&self) -> PathBuf {
        self.data_dir.join("stickers")
    }

    /// Do `f` with the pictures of the account that is unlocked.
    fn with_stickers<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
        let account = self.account.as_ref().ok_or("locked")?;
        let key = Zeroizing::new(account.data_key());
        let mut store = self.stickers.0.lock().unwrap_or_else(|e| e.into_inner());
        if store.as_ref().is_none_or(|s| s.key != key) {
            let needed = self.history.sticker_pictures();
            *store = Some(Store::open(self.stickers_dir(), key, &needed)?);
        }
        Ok(f(store.as_mut().expect("opened above")))
    }

    /// Have the pictures at hand, for a caller that is about to borrow the session in parts.
    pub(crate) fn open_stickers(&self) {
        if let Err(e) = self.with_stickers(|_| ()) {
            crate::diag!("[stickers] {e}");
        }
    }

    /// Keep a picture. The caller then writes what needs it: a picture nothing needs goes with
    /// the next write.
    pub(crate) fn keep_sticker(&self, webp: &[u8]) -> Result<String, String> {
        self.with_stickers(|s| s.put(webp))?
            .map_err(|e| format!("could not be saved: {e}"))
    }

    /// One picture, to be read once the session is let go of.
    pub(crate) fn sticker_picture(&self, hash: &str) -> Result<Picture, String> {
        self.with_stickers(|s| s.picture(hash))
    }

    /// The user's own, in the order they are shown.
    pub(crate) fn my_stickers(&self) -> Result<Vec<StickerRef>, String> {
        self.with_stickers(|s| s.mine.clone())
    }

    /// Every picture that is needed here, to be read without the session.
    pub(crate) fn sticker_files(&self) -> HashMap<String, Picture> {
        let files = self.with_stickers(|s| {
            let mine = s.mine.iter().map(|m| m.hash.as_str());
            let needed = self.history.sticker_pictures().into_iter().chain(mine);
            needed.map(|h| (h.to_string(), s.picture(h))).collect()
        });
        files.unwrap_or_default()
    }

    /// Another device of ours brought these along with its chats, and the user's own (the last
    /// one first): the chats are in the history already. What is here stays as it is.
    pub(crate) fn take_stickers(&self, stickers: &[Sticker], mine: Vec<StickerRef>) {
        for sticker in stickers {
            if let Err(e) = self.keep_sticker(&sticker.webp) {
                crate::diag!("[stickers] one from another device {e}");
            }
        }
        for sticker in mine {
            let new = self.with_stickers(|s| {
                let has = s.mine.iter().any(|m| m.hash == sticker.hash);
                !has && s.picture(&sticker.hash).read().is_some()
            });
            if new == Ok(true) {
                let _ = self.add_my_sticker(sticker);
            }
        }
    }

    /// Put `sticker`, whose picture is here, first in the collection.
    pub(crate) fn add_my_sticker(&self, sticker: StickerRef) -> Result<(), String> {
        self.with_stickers(|s| {
            let mut mine = s.mine.clone();
            mine.retain(|m| m.hash != sticker.hash);
            if mine.len() >= MAX_MINE {
                return Err(format!(
                    "You have {MAX_MINE} stickers, which is as many as there can be. Delete one first."
                ));
            }
            mine.insert(0, sticker);
            s.set_mine(mine)
        })?
    }

    /// Put one of the user's own first in the collection.
    pub(crate) fn raise_my_sticker(&self, hash: &str) -> Result<(), String> {
        self.with_stickers(|s| {
            let at = s.mine.iter().position(|m| m.hash == hash);
            let Some(at) = at.filter(|at| *at > 0) else {
                return Ok(());
            };
            let mut mine = s.mine.clone();
            mine[..=at].rotate_right(1);
            s.set_mine(mine)
        })?
    }

    /// Take one out of the collection. Its picture stays while a message shows it.
    pub(crate) fn remove_my_sticker(&self, hash: &str) -> Result<(), String> {
        self.with_stickers(|s| {
            let mut mine = s.mine.clone();
            mine.retain(|m| m.hash != hash);
            s.set_mine(mine)
        })??;
        self.persist()
    }

    /// The history as it is now is on the disk: delete the pictures nothing needs any more. For
    /// [`Session::persist`].
    pub(crate) fn sweep_stickers(&self) {
        let _ = self.with_stickers(|s| {
            if !s.files.is_empty() {
                s.sweep(&self.history.sticker_pictures());
            }
        });
    }
}

impl Stickers {
    /// The vault locked: forget the key, and what is here.
    pub(crate) fn close(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A sticker with its picture, as it is sent. `None`: the picture is not here. (With the
    /// pictures open: [`Session::open_stickers`].)
    pub(crate) fn picture_of(&self, sticker: &StickerRef) -> Option<Arc<Sticker>> {
        let picture = {
            let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
            store.as_ref()?.picture(&sticker.hash)
        };
        Some(Arc::new(Sticker {
            w: sticker.w,
            h: sticker.h,
            webp: picture.read()?,
        }))
    }

    #[cfg(test)]
    pub(crate) fn picture_file(&self, hash: &str) -> PathBuf {
        let store = self.0.lock().unwrap_or_else(|e| e.into_inner());
        store.as_ref().expect("open").picture(hash).path
    }

    /// `m` as it is to be sealed: with its sticker's picture, if it is one.
    pub(crate) fn with_picture<'a>(
        &self,
        m: &'a client_core::Unsent,
    ) -> std::borrow::Cow<'a, client_core::Unsent> {
        use std::borrow::Cow;
        let Some(sticker) = &m.sticker else {
            return Cow::Borrowed(m);
        };
        let mut m = m.clone();
        m.picture = self.picture_of(sticker);
        Cow::Owned(m)
    }
}

impl Store {
    /// Open the directory, which need not be there. `needed`: what the history names. An error
    /// (and nothing deleted, nothing written) if the collection's list is there and cannot be
    /// read just now.
    fn open(dir: PathBuf, key: Key, needed: &HashSet<&str>) -> Result<Self, String> {
        let mut store = Self {
            files: HashSet::new(),
            mine: Vec::new(),
            dir,
            key,
        };
        for entry in std::fs::read_dir(&store.dir)
            .into_iter()
            .flatten()
            .flatten()
        {
            match entry.file_name().into_string() {
                Ok(name) if is_picture(&name) => {
                    store.files.insert(name);
                }
                // What a write that was cut off left beside its file.
                Ok(name) if name.ends_with(".new") => {
                    let _ = std::fs::remove_file(entry.path());
                }
                _ => {}
            }
        }
        match std::fs::read(store.dir.join(INDEX)) {
            Ok(sealed) => match store.read_index(&sealed) {
                Some(mine) => store.mine = mine,
                None => store.rebuild(needed),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("your stickers cannot be read: {e}")),
        }
        Ok(store)
    }

    fn read_index(&self, sealed: &[u8]) -> Option<Vec<StickerRef>> {
        let index: Index = serde_json::from_slice(&localbox::open(&self.key, sealed)?).ok()?;
        Some(index.mine)
    }

    /// The list of the collection does not open. A picture that opens and that the history
    /// does not name can only have been in it.
    fn rebuild(&mut self, needed: &HashSet<&str>) {
        crate::diag!("[stickers] the collection's list does not open: made again");
        let shown: HashSet<String> = needed.iter().map(|h| self.name(h)).collect();
        for name in &self.files {
            let sealed = std::fs::read(self.dir.join(name)).unwrap_or_default();
            let Some(webp) = localbox::open(&self.key, &sealed).filter(|_| !shown.contains(name))
            else {
                continue;
            };
            self.mine.extend(reference_to(&webp));
        }
        let mine = self.mine.clone();
        let _ = self.set_mine(mine);
    }

    /// The name of the file of the picture `hash`.
    fn name(&self, hash: &str) -> String {
        let mut name = Sha256::new();
        name.update(b"sona sticker file 1");
        name.update(self.key.as_slice());
        name.update(hash.as_bytes());
        hex::encode(&name.finalize()[..16])
    }

    fn picture(&self, hash: &str) -> Picture {
        Picture {
            path: self.dir.join(self.name(hash)),
            key: self.key.clone(),
            hash: hash.to_string(),
        }
    }

    fn put(&mut self, webp: &[u8]) -> std::io::Result<String> {
        let hash = hash_of(webp);
        let name = self.name(&hash);
        let path = self.dir.join(&name);
        if !(self.files.contains(&name) && path.exists()) {
            crate::privfile::create_dir_private(&self.dir)?;
            crate::privfile::write_private(&path, &localbox::seal(&self.key, webp))?;
            self.files.insert(name);
        }
        Ok(hash)
    }

    fn set_mine(&mut self, mine: Vec<StickerRef>) -> Result<(), String> {
        let index = Index { v: 1, mine };
        let plain = serde_json::to_vec(&index).map_err(|e| e.to_string())?;
        crate::privfile::create_dir_private(&self.dir)
            .and_then(|()| {
                let sealed = localbox::seal(&self.key, &plain);
                crate::privfile::write_private(&self.dir.join(INDEX), &sealed)
            })
            .map_err(|e| format!("could not be saved: {e}"))?;
        self.mine = index.mine;
        Ok(())
    }

    fn sweep(&mut self, needed: &HashSet<&str>) {
        let mine = self.mine.iter().map(|m| m.hash.as_str());
        let keep: HashSet<&str> = needed.iter().copied().chain(mine).collect();
        let keep: HashSet<String> = keep.into_iter().map(|h| self.name(h)).collect();
        let dir = self.dir.clone();
        self.files.retain(|name| {
            keep.contains(name) || {
                // One that cannot be deleted now is found again at the next unlock.
                let _ = std::fs::remove_file(dir.join(name));
                false
            }
        });
    }
}

/// A reference to a picture that is here, its size read from the file.
pub(crate) fn reference_to(webp: &[u8]) -> Option<StickerRef> {
    let decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(webp)).ok()?;
    let (w, h) = decoder.dimensions();
    crate::cutout::check_sticker(webp, w, h).then(|| StickerRef {
        hash: hash_of(webp),
        w,
        h,
    })
}

/// Is `name` that of a picture's file?
fn is_picture(name: &str) -> bool {
    name.len() == 32 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Delete every picture on this device, whoever's: the account is gone.
pub(crate) fn wipe(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

/// Whoever sent it, it must not end the delivery loop: that would be given it again.
pub(crate) fn can_be_shown(sticker: &Sticker) -> bool {
    let fine = std::panic::catch_unwind(|| {
        crate::cutout::check_sticker(&sticker.webp, sticker.w, sticker.h)
    });
    fine.unwrap_or(false)
}

/// An inbound event, its sticker checked and kept. One that is not what a sticker may be is
/// taken out of it: the message is then its words. Called with an event that is about to be
/// applied, whoever sent it.
pub(crate) fn take_in(s: &Session, event: &mut InboundEvent) {
    let Some(slot) = event.sticker_mut() else {
        return;
    };
    let Some(sticker) = slot.as_ref() else {
        return;
    };
    if !can_be_shown(sticker) {
        crate::diag!("[stickers] a received sticker is not a picture that can be shown");
        *slot = None;
    } else if let Err(e) = s.keep_sticker(&sticker.webp) {
        // The message says it is one; its picture is missing.
        crate::diag!("[stickers] a received sticker {e}");
    }
}

#[cfg(test)]
#[path = "stickers_tests.rs"]
pub(crate) mod tests;
