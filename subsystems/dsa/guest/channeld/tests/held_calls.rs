//! The order in which one guest client gets the calls it could not take at once, without binder:
//! the client is a list of what reached it.

use std::cell::{Cell, RefCell};

use dsa_guest_channeld::held_calls::{HeldCalls, Way, LARGEST_ONE_WAY};
use dsa_guest_channeld::router::Delivery;

/// A client that takes calls that wait, and one-way calls only while its buffer has room.
#[derive(Default)]
struct Client {
    took: RefCell<Vec<(Way, String)>>,
    full: Cell<bool>,
    gone: Cell<bool>,
}

impl Client {
    fn call(&self, way: Way, frame: &[u8]) -> Delivery {
        if self.gone.get() {
            return Delivery::Gone;
        }
        if way == Way::OneWay && self.full.get() {
            return Delivery::Failed;
        }
        let frame = String::from_utf8(frame.to_vec()).unwrap();
        self.took.borrow_mut().push((way, frame));
        Delivery::Delivered
    }

    fn took(&self) -> Vec<(Way, String)> {
        self.took.borrow().clone()
    }
}

fn calls(of: &[(Way, &str)]) -> Vec<(Way, String)> {
    of.iter()
        .map(|(way, frame)| (*way, frame.to_string()))
        .collect()
}

#[test]
fn fr3_a_call_that_waits_goes_after_the_calls_held_before_it() {
    let (held, client) = (HeldCalls::default(), Client::default());
    let call = |way, frame: &[u8]| client.call(way, frame);
    client.full.set(true);
    assert_eq!(held.hand(b"install", call), Delivery::Delivered);
    assert_eq!(held.hand(b"screen on", call), Delivery::Delivered);
    assert!(client.took().is_empty());

    // The buffer for one-way calls is still full: a waiting call needs none of it, nor do those
    // held before it.
    assert_eq!(held.hand_waiting(b"chunk 1", call), Delivery::Delivered);
    assert_eq!(
        client.took(),
        calls(&[
            (Way::Waiting, "install"),
            (Way::Waiting, "screen on"),
            (Way::Waiting, "chunk 1"),
        ])
    );
    // Nothing is held any more, so nothing comes twice.
    client.full.set(false);
    held.take_held(call);
    assert_eq!(client.took().len(), 3);
}

#[test]
fn fr3_what_comes_while_a_call_waits_goes_after_it() {
    let (held, client) = (HeldCalls::default(), Client::default());
    let call = |way, frame: &[u8]| client.call(way, frame);
    client.full.set(true);
    held.hand(b"install", call);
    client.full.set(false);
    // While the client takes the install, it calls the daemon, and another client's message
    // comes for it: neither overtakes the piece that waits.
    let delivery = held.hand_waiting(b"chunk 1", |way, frame| {
        if frame == b"install" {
            held.take_held(call);
            assert_eq!(held.hand(b"screen on", call), Delivery::Delivered);
        }
        call(way, frame)
    });
    assert_eq!(delivery, Delivery::Delivered);
    assert_eq!(
        client.took(),
        calls(&[
            (Way::Waiting, "install"),
            (Way::Waiting, "chunk 1"),
            (Way::OneWay, "screen on"),
        ])
    );
}

#[test]
fn fr3_a_call_that_does_not_go_through_keeps_its_place() {
    let (held, client) = (HeldCalls::default(), Client::default());
    let call = |way, frame: &[u8]| client.call(way, frame);
    client.full.set(true);
    held.hand(b"first", call);
    held.hand(b"second", call);
    // The second does not go through either way: it stays, before what comes later.
    let delivery = held.hand_waiting(b"third", |way, frame| {
        if frame == b"second" {
            Delivery::Failed
        } else {
            call(way, frame)
        }
    });
    assert_eq!(delivery, Delivery::Failed);
    client.full.set(false);
    assert_eq!(held.hand(b"fourth", call), Delivery::Delivered);
    assert_eq!(
        client.took(),
        calls(&[
            (Way::Waiting, "first"),
            (Way::OneWay, "second"),
            (Way::OneWay, "fourth"),
        ])
    );
}

#[test]
fn fr3_nothing_is_held_for_a_client_that_is_gone() {
    let (held, client) = (HeldCalls::default(), Client::default());
    let call = |way, frame: &[u8]| client.call(way, frame);
    client.full.set(true);
    held.hand(b"first", call);
    client.gone.set(true);
    assert_eq!(held.hand_waiting(b"second", call), Delivery::Gone);
    client.gone.set(false);
    client.full.set(false);
    held.take_held(call);
    assert!(client.took().is_empty());
}

#[test]
fn fr3_a_call_too_large_to_go_one_way_is_refused_not_held() {
    let (held, client) = (HeldCalls::default(), Client::default());
    let call = |way, frame: &[u8]| client.call(way, frame);
    let large = vec![b'x'; LARGEST_ONE_WAY];
    assert_eq!(held.hand(&large, call), Delivery::Failed);
    assert_eq!(held.hand(b"next", call), Delivery::Delivered);
    assert_eq!(client.took(), calls(&[(Way::OneWay, "next")]));
}
