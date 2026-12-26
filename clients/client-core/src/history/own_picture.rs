//! Our own picture, the same on all of our devices: the one that was set last.

use super::*;

impl History {
    /// Our picture was set here: our other devices are told, also those that are not there now.
    pub fn picture_set_here(&mut self) {
        let last = self.own_settings.picture.as_ref().map_or(0, |(at, _)| *at);
        let at = unix_now_ms().max(last.saturating_add(1));
        self.own_settings.picture = Some((at, self.self_device_id()));
        if self.has_other_devices() {
            self.tell_of_picture();
        }
    }

    /// Our picture as `from` has it, the history of the device that this one is linked by.
    pub(in crate::history) fn take_picture(&mut self, from: &History) {
        self.my_avatar = from.my_avatar.clone();
        self.own_settings.picture = from.own_settings.picture.clone();
    }

    /// When our picture was set, and on which device.
    pub(crate) fn picture_set(&self) -> Option<(u64, String)> {
        self.own_settings.picture.clone()
    }

    /// Another of our devices has this picture of ours. One that does not say since when (from
    /// v0.1.75 and before) replaces what is here.
    pub(in crate::history) fn picture_from_own_device(
        &mut self,
        avatar: Option<String>,
        set: Option<(u64, String)>,
    ) {
        if set.is_some() && self.own_settings.picture >= set {
            return;
        }
        self.own_settings.picture = set.or(self.own_settings.picture.take());
        self.set_my_avatar(avatar);
    }
}
