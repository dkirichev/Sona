//! The stand-in relay's delivery socket: a device's mailbox, handed out as the relay does — what
//! is queued first, then `ready`, then what comes in — each message until it is acknowledged, to
//! every socket that is opened anew.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

/// A device's mailbox.
#[derive(Clone, Default)]
pub(crate) struct Mail(Arc<StdMutex<Box_>>);

#[derive(Default)]
struct Box_ {
    /// Handed out at all (else there is no such socket, as in tests that do not ask for one).
    open: bool,
    /// Held: id and frame, oldest first.
    held: Vec<(String, String)>,
    /// Acknowledged, in the order it was heard.
    acked: Vec<String>,
    /// Acknowledgements are lost on their way.
    deaf: bool,
    /// Pings heard, and how long an answer to one takes.
    pings: usize,
    slow: Duration,
    /// The sockets up to this one stay open and do nothing: their network is gone.
    frozen: usize,
    /// `ready` is not said yet: what is queued is still coming, for all a device knows.
    not_ready: bool,
    /// Sockets opened, and those to be cut.
    sockets: usize,
    cut: usize,
}

impl Mail {
    pub(crate) fn open(&self) {
        self.0.lock().unwrap().open = true;
    }

    pub(super) fn is_open(&self) -> bool {
        self.0.lock().unwrap().open
    }

    pub(crate) fn put(&self, envelope: &client_core::Envelope) {
        let frame = serde_json::json!({ "type": "message", "envelope": envelope }).to_string();
        let mut mail = self.0.lock().unwrap();
        mail.held.push((envelope.msg_id.clone(), frame));
    }

    /// The frames it holds.
    pub(crate) fn held(&self) -> Vec<String> {
        let mail = self.0.lock().unwrap();
        mail.held.iter().map(|(_, frame)| frame.clone()).collect()
    }

    pub(crate) fn acked(&self) -> Vec<String> {
        self.0.lock().unwrap().acked.clone()
    }

    pub(crate) fn lose_acks(&self, lose: bool) {
        self.0.lock().unwrap().deaf = lose;
    }

    pub(crate) fn sockets(&self) -> usize {
        self.0.lock().unwrap().sockets
    }

    pub(crate) fn pings(&self) -> usize {
        self.0.lock().unwrap().pings
    }

    /// From here on a ping is answered this much later.
    pub(crate) fn answer_after(&self, slow: Duration) {
        self.0.lock().unwrap().slow = slow;
    }

    /// From here on every socket takes nothing and says nothing.
    pub(crate) fn freeze(&self) {
        self.0.lock().unwrap().frozen = usize::MAX;
    }

    /// Those there are now, that is: one opened later is not dead.
    pub(crate) fn freeze_these(&self) {
        let mut mail = self.0.lock().unwrap();
        mail.frozen = mail.sockets;
    }

    /// The network of those is back.
    pub(crate) fn thaw(&self) {
        self.0.lock().unwrap().frozen = 0;
    }

    /// Whether a socket that has not heard `ready` yet has to go on waiting for it.
    pub(crate) fn hold_ready(&self, hold: bool) {
        self.0.lock().unwrap().not_ready = hold;
    }

    /// Every socket there is ends.
    pub(crate) fn cut(&self) {
        let mut mail = self.0.lock().unwrap();
        mail.cut = mail.sockets;
    }

    /// Serve an upgraded connection, until it ends or `gone`.
    pub(super) fn serve(&self, mut conn: std::net::TcpStream, gone: impl Fn() -> bool) {
        let _ = conn.set_nodelay(true);
        let _ = conn.set_read_timeout(Some(Duration::from_millis(5)));
        let mut read = Vec::new();
        let mut pinged = Vec::new();
        // The signed challenge: taken as it is.
        while client_frame(&mut read, &mut pinged).is_none() {
            if gone() || !more(&mut conn, &mut read) {
                return;
            }
        }
        let me = {
            let mut mail = self.0.lock().unwrap();
            mail.sockets += 1;
            mail.sockets
        };
        let mut sent = HashSet::new();
        let mut ready = false;
        loop {
            let new: Vec<String> = {
                let mail = self.0.lock().unwrap();
                if mail.cut >= me {
                    return;
                }
                if mail.frozen >= me {
                    drop(mail);
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
                let new = mail.held.iter().filter(|(id, _)| !sent.contains(id));
                new.map(|(id, frame)| (id.clone(), frame.clone()))
                    .collect::<Vec<_>>()
            }
            .into_iter()
            .map(|(id, frame)| {
                sent.insert(id);
                frame
            })
            .collect();
            // In one piece, as a backlog comes.
            let mut out: Vec<u8> = new.iter().flat_map(|f| server_frame(f)).collect();
            let (slow, not_ready) = {
                let mail = self.0.lock().unwrap();
                (mail.slow, mail.not_ready)
            };
            if !ready && !not_ready {
                ready = true;
                out.extend(server_frame(r#"{"type":"ready"}"#));
            }
            while let Some((_, said)) = pinged.first().filter(|(at, _)| at.elapsed() >= slow) {
                self.0.lock().unwrap().pings += 1;
                out.extend([0x8a, said.len() as u8]); // pong, with what the ping said
                out.extend(said);
                pinged.remove(0);
            }
            if gone() || conn.write_all(&out).is_err() || !more(&mut conn, &mut read) {
                return;
            }
            while let Some(text) = client_frame(&mut read, &mut pinged) {
                let ack = serde_json::from_str::<serde_json::Value>(&text).unwrap_or_default();
                let mut mail = self.0.lock().unwrap();
                if let Some(id) = ack["msg_id"].as_str().filter(|_| !mail.deaf) {
                    mail.held.retain(|(held, _)| held != id);
                    mail.acked.push(id.to_string());
                }
            }
        }
    }
}

/// Read what there is. False: the connection is over.
fn more(conn: &mut std::net::TcpStream, read: &mut Vec<u8>) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    let mut buf = [0u8; 65536];
    match conn.read(&mut buf) {
        Ok(0) => false,
        Ok(n) => {
            read.extend_from_slice(&buf[..n]);
            true
        }
        Err(e) => matches!(e.kind(), WouldBlock | TimedOut),
    }
}

/// `text` as an unmasked WebSocket text frame.
fn server_frame(text: &str) -> Vec<u8> {
    let mut out = vec![0x81];
    match text.len() {
        n if n < 126 => out.push(n as u8),
        n if n < 65536 => {
            out.push(126);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(127);
            out.extend((n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(text.as_bytes());
    out
}

/// The next text frame a client sent, out of what was read; others are skipped, a ping noted.
fn client_frame(read: &mut Vec<u8>, pinged: &mut Vec<(Instant, Vec<u8>)>) -> Option<String> {
    loop {
        let (kind, short) = (*read.first()? & 0x0f, *read.get(1)? & 0x7f);
        let (len, at) = match short {
            126 => (
                u16::from_be_bytes(read.get(2..4)?.try_into().ok()?) as usize,
                4,
            ),
            127 => (
                u64::from_be_bytes(read.get(2..10)?.try_into().ok()?) as usize,
                10,
            ),
            n => (n as usize, 2),
        };
        let mask: [u8; 4] = read.get(at..at + 4)?.try_into().ok()?;
        let body = read.get(at + 4..at + 4 + len)?;
        let text: Vec<u8> = body
            .iter()
            .zip(mask.iter().cycle())
            .map(|(b, m)| b ^ m)
            .collect();
        read.drain(..at + 4 + len);
        if kind == 9 {
            pinged.push((Instant::now(), text));
            continue;
        }
        if kind == 1 {
            return Some(String::from_utf8_lossy(&text).into_owned());
        }
    }
}
