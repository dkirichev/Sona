//! What a block took back (`history::taken_back`), told again.

use super::*;

impl Client {
    /// Tell the devices of `convo`'s contact that are in `routes` how that stands which a block took
    /// back, into the outbox: behind the messages they are owed there. Nothing while the contact is
    /// blocked. A device there is no session with is told once there is one. True if the history
    /// changed: the caller writes it, and drains the outbox after that.
    pub fn say_again(
        &self,
        routes: &FanRoutes,
        account: &mut Account,
        history: &mut History,
        convo: &str,
    ) -> Result<bool> {
        let settings = history.taken_back_in(convo);
        if settings.is_empty() {
            return Ok(false);
        }
        let theirs = self.all_targets(routes, history)?.0.concat();
        let mut changed = false;
        for t in &settings {
            let Some(payload) = history.as_it_stands(convo, &t.what, now()) else {
                history.told_again(t, Vec::new(), true);
                changed = true;
                continue;
            };
            let (mut told, mut all) = (Vec::new(), true);
            for to in theirs.iter().filter(|to| !t.told.contains(to)) {
                let first = history.owed_first(convo, &to.1);
                if first || !account.ratchet_ref().has_session(&to.1) {
                    all = false;
                    continue;
                }
                let copy = seal_payload_to(account, &to.0, &to.1, &payload, &random_msg_id())?;
                history.outbox_push_setting(convo, &t.what, vec![copy]);
                told.push(to.clone());
            }
            changed |= all || !told.is_empty();
            history.told_again(t, told, all);
        }
        Ok(changed)
    }
}

#[cfg(test)]
#[path = "taken_back_tests.rs"]
mod tests;
