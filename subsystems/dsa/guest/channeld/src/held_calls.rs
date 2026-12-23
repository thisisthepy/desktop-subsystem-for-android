//! The calls to one guest client that it cannot take yet, kept in their order.
//!
//! A one-way call fails when the client's binder buffer for one-way calls is full, as it is
//! while the client is slow to take them (a long garbage collection, say). The call is then
//! kept, with every later one, in their order, and handed over when the client next calls the
//! daemon or the next call to it goes through. Dropping it instead lost a piece of an APK in the
//! middle of an install.
//!
//! A call that waits for the client to take it uses no part of that buffer, so what is held goes
//! the same way before it. The client may call the daemon while it takes one, so nothing is
//! locked meanwhile; what comes for the client from another thread then is held, and follows.
//!
//! How a call is made is the caller's (`binder`, on Android), so the order is tested anywhere.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::router::Delivery;

/// The most a one-way call can carry: half of a process's binder buffer (1 MiB less two
/// pages), which one-way calls to it share. A larger call never goes through, however long
/// it waits, so it is not held.
pub const LARGEST_ONE_WAY: usize = (1024 * 1024 - 2 * 4096) / 2;

/// How a call to a client is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// It returns at once, and waits in the client's binder buffer.
    OneWay,
    /// It returns once the client has taken it.
    Waiting,
}

/// The calls held for one client.
#[derive(Default)]
pub struct HeldCalls {
    calls: Mutex<Calls>,
}

#[derive(Default)]
struct Calls {
    held: VecDeque<Vec<u8>>,
    /// Whether calls that wait are being made: what comes meanwhile goes after them.
    waiting: bool,
}

impl Calls {
    /// Makes the held calls one way from the first; `None` once none is left or one fails, or
    /// what became of a client that is gone, for which nothing is held any more.
    fn send(&mut self, call: &impl Fn(Way, &[u8]) -> Delivery) -> Option<Delivery> {
        while let Some(frame) = self.held.front() {
            match call(Way::OneWay, frame) {
                Delivery::Delivered => {
                    self.held.pop_front();
                }
                Delivery::Gone => {
                    self.held.clear();
                    return Some(Delivery::Gone);
                }
                Delivery::Failed => return None,
            }
        }
        None
    }
}

impl HeldCalls {
    /// Hands over `frame` one way, after every frame held before it; holds it if it does not go
    /// through.
    pub fn hand(&self, frame: &[u8], call: impl Fn(Way, &[u8]) -> Delivery) -> Delivery {
        if frame.len() >= LARGEST_ONE_WAY {
            eprintln!(
                "a call of {} bytes is larger than a client's binder buffer takes one way",
                frame.len()
            );
            return Delivery::Failed;
        }
        let mut calls = self.calls.lock().unwrap();
        if !calls.waiting {
            if let Some(delivery) = calls.send(&call) {
                return delivery;
            }
            if calls.held.is_empty() {
                match call(Way::OneWay, frame) {
                    Delivery::Failed => {
                        eprintln!("a client is not taking calls now; keeping them until it does")
                    }
                    delivery => return delivery,
                }
            }
        }
        calls.held.push_back(frame.to_vec());
        Delivery::Delivered
    }

    /// Hands over the frames held, in order, up to the first that does not go through.
    pub fn take_held(&self, call: impl Fn(Way, &[u8]) -> Delivery) {
        let mut calls = self.calls.lock().unwrap();
        if !calls.waiting {
            calls.send(&call);
        }
    }

    /// Hands over `frame` and returns once the client has it, after every frame held before it,
    /// which go the same way. What was held meanwhile follows one way. One thread at a time
    /// calls this for a client.
    pub fn hand_waiting(&self, frame: &[u8], call: impl Fn(Way, &[u8]) -> Delivery) -> Delivery {
        let mut before = {
            let mut calls = self.calls.lock().unwrap();
            calls.waiting = true;
            std::mem::take(&mut calls.held)
        };
        let mut delivery = Delivery::Delivered;
        while let Some(earlier) = before.front() {
            delivery = call(Way::Waiting, earlier);
            if delivery != Delivery::Delivered {
                break;
            }
            before.pop_front();
        }
        if delivery == Delivery::Delivered {
            delivery = call(Way::Waiting, frame);
        }
        let mut calls = self.calls.lock().unwrap();
        calls.waiting = false;
        // What did not go through stays before what was held meanwhile.
        before.append(&mut calls.held);
        calls.held = before;
        if delivery == Delivery::Gone {
            calls.held.clear();
            return Delivery::Gone;
        }
        calls.send(&call).unwrap_or(delivery)
    }
}
