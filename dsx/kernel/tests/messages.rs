//! The messages of a guest's socket that keeps them apart, as a program of the host sends and
//! takes them over its connection through the kernel.

use dsx_kernel::links::{send_message, take_message};
use std::io::{Cursor, ErrorKind};

#[test]
fn fr21_each_message_goes_behind_its_length() {
    let mut wire = Vec::new();
    send_message(&mut wire, b"stream lids=0,2,3").unwrap();
    send_message(&mut wire, b"").unwrap();
    assert_eq!(&wire[..4], &17u32.to_le_bytes());
    let mut from = Cursor::new(wire);
    let mut message = vec![9; 40];
    assert!(take_message(&mut from, &mut message, 64).unwrap());
    assert_eq!(message, b"stream lids=0,2,3");
    assert!(take_message(&mut from, &mut message, 64).unwrap());
    assert!(message.is_empty());
    // The end between two messages is the connection's end.
    assert!(!take_message(&mut from, &mut message, 64).unwrap());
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
