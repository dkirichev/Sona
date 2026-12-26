//! A group whose devices tell each other what they do, in any order: histories, and the posts on
//! their way between them. Ann (the admin) and Bob have a second device each; Dana and Eli one.
//!
//! What one device posts to another arrives in the order it was posted; between two senders any order
//! is possible. Nothing here reads first what waits at the relay, as the shell does: what is shown
//! with this holds without that as well.

use std::collections::VecDeque;

use super::claims_tests::{learn, own, reopened, roster};
use super::known_names_tests::list;
use super::*;
use crate::ChatPayload;

pub(super) const G: &str = "g";
pub(super) const PEOPLE: [(&str, &[&str]); 4] = [
    ("ann", &["ann", "ann-tablet"]),
    ("bob", &["bob", "bob-tablet"]),
    ("dana", &["dana"]),
    ("eli", &["eli"]),
];

/// One post on its way.
#[derive(Clone)]
pub(super) struct Post {
    pub(super) from: String,
    id: String,
    payload: ChatPayload,
}

pub(super) struct Circle {
    pub(super) devices: HashMap<String, History>,
    /// To a device, from another.
    pub(super) under_way: HashMap<(String, String), VecDeque<Post>>,
    /// Devices of v0.1.75: they neither say nor hear when something was set, nor which list a leave
    /// or a member belongs to.
    pub(super) older: HashSet<String>,
    seq: u64,
}

fn person_of(device: &str) -> &'static str {
    let mut people = PEOPLE.iter();
    let of = people.find(|(_, devices)| devices.contains(&device));
    of.expect("a device of theirs").0
}

/// `payload` as v0.1.75 writes, or reads, it.
fn as_older(payload: ChatPayload) -> ChatPayload {
    let mut value = serde_json::to_value(payload).unwrap();
    let kind = value["t"].as_str().unwrap().to_string();
    let fields = value.as_object_mut().unwrap();
    fields.remove("beside");
    if kind == "group_leave" {
        fields.remove("epoch");
    }
    if kind != "group_edit" {
        fields.remove("at");
    }
    serde_json::from_value(value).unwrap()
}

/// The admin's signing key.
pub(super) fn ann_signs() -> String {
    list(0, &[("ann", "ann")]).admin_key
}

impl Circle {
    /// The devices of `members`, all in the group, with the message `m` of Bob's in it. Eli and
    /// whoever else is missing know the others.
    pub(super) fn of(members: &[&str], older: &[&str]) -> Self {
        let mut devices = HashMap::new();
        for (person, its) in PEOPLE {
            for device in its {
                let mut h = History::new();
                h.set_request_prefs(false, true);
                h.set_self_primary_key(person);
                h.set_self_device(if *device == person { "0" } else { "t" }, *device == person);
                h.know_this_device(device, &format!("{device}/sig"));
                for (name, its) in PEOPLE {
                    let its: Vec<RosterDevice> = its
                        .iter()
                        .enumerate()
                        .map(|(n, key)| own(if n == 0 { "0" } else { "t" }, key))
                        .collect();
                    learn(&mut h, name, &roster(0, 0, &its));
                }
                devices.insert(device.to_string(), h);
            }
        }
        let mut circle = Self {
            devices,
            under_way: HashMap::new(),
            older: older.iter().map(|d| d.to_string()).collect(),
            seq: 0,
        };
        let all: Vec<(&str, &str)> = members.iter().map(|m| (*m, *m)).collect();
        let ann = circle.at("ann");
        ann.start_group(&list(0, &all), "walks", 1).unwrap();
        circle.settle();
        for h in circle.devices.values_mut() {
            h.record_group_message(G, "bob", "m", "hi", 1, None, None);
        }
        circle
    }

    pub(super) fn at(&mut self, device: &str) -> &mut History {
        self.devices.get_mut(device).expect("a device")
    }

    pub(super) fn is_in(&self, device: &str) -> bool {
        let group = self.devices[device].group(G);
        group.is_some_and(|g| !g.left && self.devices[device].lists_us(&g.members))
    }

    /// The admin signs that `members` are in the group.
    pub(super) fn sign(&mut self, members: &[&str]) {
        let seq = self.at("ann").group_admin(G).unwrap().epoch_seq + 1;
        let all: Vec<(&str, &str)> = members.iter().map(|m| (*m, *m)).collect();
        self.at("ann").hand_on_epoch(&list(seq, &all), 1).unwrap();
    }

    pub(super) fn members(&self, device: &str) -> Vec<String> {
        let group = self.devices[device].group(G);
        let members = group.into_iter().flat_map(|g| &g.members);
        members.map(|m| m.identity_key.clone()).collect()
    }

    /// The admin adds, or removes, `who`.
    pub(super) fn change_members(&mut self, who: &str, there: bool) {
        let mut members = self.members("ann");
        members.retain(|m| m != who);
        if there {
            members.push(who.to_string());
        }
        let members: Vec<&str> = members.iter().map(String::as_str).collect();
        self.sign(&members);
    }

    /// `device` leaves, as the shell has it do.
    pub(super) fn leave(&mut self, device: &str) {
        let h = self.at(device);
        assert!(h.tell_group(G, GroupNews::Left, 1));
        h.delete_group(G);
    }

    /// What is put down on `device` is posted.
    pub(super) fn tell(&mut self, device: &str) {
        let h = self.at(device);
        h.groups_with_news();
        h.lists_as_of_now(G, 1);
        for c in h.group_changes_in(G) {
            let payload = c.payload().unwrap();
            let me = person_of(device);
            let mut to: Vec<&str> = c.to.iter().map(|m| person_of(&m.identity_key)).collect();
            to.push(me);
            to.sort_unstable();
            to.dedup();
            let its = PEOPLE.iter().filter(|(person, _)| to.contains(person));
            for other in its.flat_map(|(_, devices)| *devices) {
                if *other == device {
                    continue;
                }
                let older = self.older.contains(device) || self.older.contains(*other);
                let payload = payload.clone();
                let post = Post {
                    from: device.to_string(),
                    id: format!("{}-{}", c.id, self.seq),
                    payload: if older { as_older(payload) } else { payload },
                };
                self.seq += 1;
                let way = (other.to_string(), device.to_string());
                self.under_way.entry(way).or_default().push_back(post);
            }
            self.at(device).group_change_done(&c.id);
        }
    }

    /// The next post from `from` arrives at `to`. False if there is none.
    pub(super) fn arrives(&mut self, to: &str, from: &str) -> bool {
        let way = (to.to_string(), from.to_string());
        let post = self.under_way.get_mut(&way).and_then(VecDeque::pop_front);
        let Some(post) = post else {
            return false;
        };
        let event = post.payload.into_event(post.from, &post.id);
        self.at(to).apply(&event);
        true
    }

    /// Everything from `from` arrives at `to`.
    pub(super) fn all_from(&mut self, to: &str, from: &str) {
        while self.arrives(to, from) {}
    }

    /// The admin's device signs what it is to sign by itself. Whether there was something.
    pub(super) fn renew(&mut self) -> bool {
        let signs = ann_signs();
        let Some(due) = self.at("ann").new_list(G, "ann", &signs, "ann") else {
            return false;
        };
        let members: Vec<&str> = due.members.iter().map(|m| &*m.identity_key).collect();
        self.sign(&members);
        true
    }

    /// Everything is told, and arrives, until nothing is left to tell.
    pub(super) fn settle(&mut self) {
        for _ in 0..20 {
            let mut all: Vec<String> = self.devices.keys().cloned().collect();
            all.sort();
            all.iter().for_each(|device| self.tell(device));
            let mut ways: Vec<_> = self.under_way.keys().cloned().collect();
            ways.sort();
            let mut any = false;
            for (to, from) in ways {
                while self.arrives(&to, &from) {
                    any = true;
                }
            }
            if !any && !self.renew() {
                return;
            }
        }
        panic!("they never come to an end");
    }

    pub(super) fn reopen(&mut self, device: &str) {
        let h = reopened(&self.devices[device], false);
        self.devices.insert(device.to_string(), h);
        self.at(device)
            .know_this_device(device, &format!("{device}/sig"));
    }
}
