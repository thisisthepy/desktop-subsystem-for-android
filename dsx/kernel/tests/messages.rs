//! The messages of a guest's socket that keeps them apart, as a program of the host sends and
//! takes them over its connection through the kernel.

use dsx_kernel::links::{send_message, take_message, Keeper, Reach, Taken};
use std::io::{Cursor, ErrorKind};

#[test]
fn fr21_each_message_goes_behind_its_length() {
    let mut wire = Vec::new();
    send_message(&mut wire, b"stream lids=0,2,3").unwrap();
    send_message(&mut wire, b"").unwrap();
    assert_eq!(&wire[..4], &17u32.to_le_bytes());
    let mut from = Cursor::new(wire);
    let mut message = vec![9; 40];
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Message
    );
    assert_eq!(message, b"stream lids=0,2,3");
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Message
    );
    assert!(message.is_empty());
    // The end between two messages is the connection's end.
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Ended
    );
}

#[test]
fn fr21_a_message_cut_short_or_too_long_is_an_error() {
    let mut wire = Vec::new();
    send_message(&mut wire, b"entry").unwrap();
    let cut = Cursor::new(wire[..7].to_vec());
    let error = take_message(&mut { cut }, &mut Vec::new(), 64).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::UnexpectedEof);
    let error = take_message(&mut Cursor::new(wire), &mut Vec::new(), 4).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
}

#[test]
fn fr21_the_messages_dropped_for_a_slow_reader_are_counted_in_their_place() {
    // As the kernel writes it: a message, the count of those that went after it, the next one.
    let mut wire = Vec::new();
    send_message(&mut wire, b"before").unwrap();
    wire.extend_from_slice(&((1u32 << 31) | 1234).to_le_bytes());
    send_message(&mut wire, b"after").unwrap();
    let mut from = Cursor::new(wire);
    let mut message = Vec::new();
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Message
    );
    assert_eq!(message, b"before");
    // The count is no message, however large, and leaves the one before where it was.
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Dropped(1234)
    );
    assert_eq!(message, b"before");
    assert_eq!(
        take_message(&mut from, &mut message, 64).unwrap(),
        Taken::Message
    );
    assert_eq!(message, b"after");
}

#[test]
fn fr21_a_reach_says_on_the_command_line_whether_it_drops() {
    let reach = Reach {
        place: "dsa.1.logdr".into(),
        path: "/dev/socket/logdr".into(),
        drops: true,
        keeper: Keeper::User,
    };
    assert_eq!(reach.argument(), "dsa.1.logdr=/dev/socket/logdr,drops");
    assert_eq!(Reach::from_argument(&reach.argument()), Some(reach.clone()));
    let kept = Reach {
        drops: false,
        ..reach
    };
    assert_eq!(kept.argument(), "dsa.1.logdr=/dev/socket/logdr");
    assert_eq!(Reach::from_argument(&kept.argument()), Some(kept));
    assert_eq!(Reach::from_argument("=/dev/socket/logdr"), None);
    assert_eq!(Reach::from_argument("place=dev/socket/logdr"), None);
}

#[test]
fn pr1_a_reach_says_on_the_command_line_that_only_the_service_connects() {
    let reach = Reach {
        place: "dsa.1.logdr".into(),
        path: "/dev/socket/logdr".into(),
        drops: true,
        keeper: Keeper::Service,
    };
    assert_eq!(
        reach.argument(),
        "dsa.1.logdr=/dev/socket/logdr,drops,service"
    );
    assert_eq!(Reach::from_argument(&reach.argument()), Some(reach.clone()));
    let kept = Reach {
        drops: false,
        ..reach
    };
    assert_eq!(kept.argument(), "dsa.1.logdr=/dev/socket/logdr,service");
    assert_eq!(Reach::from_argument(&kept.argument()), Some(kept));
    // Something after the path that the kernel does not know is no reach at all, rather than
    // one that lets in more than was meant.
    assert_eq!(Reach::from_argument("p=/dev/socket/logdr,servce"), None);
    assert_eq!(
        Reach::from_argument("p=/dev/socket/logdr,service,service"),
        None
    );
}
