//! What the relay dropped to stay in its bounds, said in the log.
//!
//! What waits for a device is kept within bounds, and so is what a delivery socket has not read
//! yet. Letting go of something for that is no error, and it is what an operator wants to know of
//! when somebody misses a message. So it is counted, and said: at once when it begins, then once
//! in [`EVERY_SECS`] for as long as it goes on.
//!
//! Counts only. Not whose mailbox, not from where, not which message.

use crate::store::Stored;

/// At most one line in this time.
pub const EVERY_SECS: u64 = 60;

/// How much of what.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct What {
    /// Messages out of a mailbox that was full.
    pub full: usize,
    /// Messages let go for the bounds of the whole (`MAX_QUEUE_BYTES`).
    pub shed: usize,
    /// Messages out of mailboxes nobody has a record for.
    pub unclaimed: usize,
    /// Delivery sockets too far behind with reading.
    pub behind: usize,
    /// Delivery sockets not taken, their address having enough.
    pub refused: usize,
}

impl What {
    /// What went for a message that came.
    pub fn of(stored: &Stored) -> Self {
        Self {
            full: stored.evicted.len(),
            shed: stored.shed.len(),
            unclaimed: stored.unclaimed.len(),
            ..Self::default()
        }
    }

    fn add(&mut self, more: What) {
        self.full += more.full;
        self.shed += more.shed;
        self.unclaimed += more.unclaimed;
        self.behind += more.behind;
        self.refused += more.refused;
    }

    fn line(&self) -> String {
        let all = [
            (self.full, "messages from full mailboxes"),
            (self.shed, "messages over MAX_QUEUE_BYTES"),
            (
                self.unclaimed,
                "messages from mailboxes without a directory record",
            ),
            (self.behind, "delivery sockets that did not keep up"),
            (self.refused, "delivery sockets over their address's limit"),
        ];
        let some = all.iter().filter(|(count, _)| *count > 0);
        let some: Vec<String> = some.map(|(n, of)| format!("{n} {of}")).collect();
        format!("[drop] {}", some.join(", "))
    }
}

/// What was dropped and not said yet.
#[derive(Debug, Default)]
pub struct DropLog {
    unsaid: What,
    /// When the last line was.
    said: Option<u64>,
}

impl DropLog {
    /// Count it, and say it if there was no line for a while.
    pub fn note(&mut self, what: What, now: u64) {
        self.unsaid.add(what);
        self.tick(now);
    }

    /// Say what is left unsaid, if it is time (the relay's reaper asks every minute).
    pub fn tick(&mut self, now: u64) {
        if let Some(line) = self.due(now) {
            println!("{line}");
        }
    }

    /// What was counted since the last line.
    pub fn unsaid(&self) -> What {
        self.unsaid
    }

    fn due(&mut self, now: u64) -> Option<String> {
        let quiet = |said: u64| now.saturating_sub(said) >= EVERY_SECS;
        if self.unsaid == What::default() || !self.said.is_none_or(quiet) {
            return None;
        }
        self.said = Some(now);
        Some(std::mem::take(&mut self.unsaid).line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thousand drops in a minute are two lines, and every one of them is counted in one.
    #[test]
    fn what_is_dropped_is_said_once_a_minute_and_all_of_it() {
        let mut log = DropLog::default();
        let mut lines = Vec::new();
        let full = What {
            full: 1,
            ..What::default()
        };
        assert_eq!(log.due(1000), None, "nothing to say");
        for i in 0..1000 {
            log.unsaid.add(full);
            lines.extend(log.due(1000 + i * 59 / 1000));
        }
        assert_eq!(lines, ["[drop] 1 messages from full mailboxes"]);
        log.unsaid.add(What {
            shed: 7,
            behind: 1,
            ..What::default()
        });
        assert_eq!(log.due(1059), None);
        assert_eq!(
            log.due(1060).unwrap(),
            "[drop] 999 messages from full mailboxes, 7 messages over MAX_QUEUE_BYTES, \
             1 delivery sockets that did not keep up"
        );
        assert_eq!(log.due(5000), None, "said");
    }
}
