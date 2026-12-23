//! Where a process shows memory that other processes of its guest share, as it says when the
//! host counts each such page once.

use dsx_memory::views::{decode, encode, joined, register, registered_views, Key, View, MOST};
use dsx_memory::VIEW;

#[test]
fn nfr1_a_view_made_where_the_program_wanted_is_said_until_it_goes() {
    // An address no other test of this file uses.
    let at = 0x7100_0000_0000;
    let recorded = register(at, vec![Key::Kernel(5 * VIEW), Key::Kernel(2 * VIEW)]);
    let said: Vec<View> = (registered_views().into_iter())
        .filter(|view| (at..at + 2 * VIEW).contains(&view.address))
        .collect();
    assert_eq!(
        said,
        [
            View {
                address: at,
                length: VIEW,
                key: Key::Kernel(5 * VIEW),
            },
            View {
                address: at + VIEW,
                length: VIEW,
                key: Key::Kernel(2 * VIEW),
            },
        ]
    );
    drop(recorded);
    assert!(registered_views()
        .iter()
        .all(|view| !(at..at + 2 * VIEW).contains(&view.address)));
}

#[test]
fn nfr1_views_that_follow_each_other_in_both_places_are_one_run() {
    let view = |address, key| View {
        address,
        length: VIEW,
        key,
    };
    let joined = joined(vec![
        view(3 * VIEW, Key::Kernel(11 * VIEW)),
        view(VIEW, Key::Kernel(9 * VIEW)),
        view(2 * VIEW, Key::Kernel(10 * VIEW)),
        // Next in the process, but another place of the pool: a run of its own.
        view(4 * VIEW, Key::Kernel(40 * VIEW)),
        // Next in the process and the same place, but of a file.
        view(5 * VIEW, Key::File(41 * VIEW)),
    ]);
    assert_eq!(
        joined,
        [
            View {
                address: VIEW,
                length: 3 * VIEW,
                key: Key::Kernel(9 * VIEW),
            },
            view(4 * VIEW, Key::Kernel(40 * VIEW)),
            view(5 * VIEW, Key::File(41 * VIEW)),
        ]
    );
}

#[test]
fn nfr1_views_go_over_a_pipe_as_they_are() {
    let views = vec![
        View {
            address: 0x1_0000,
            length: 3 * VIEW,
            key: Key::Kernel(7 * VIEW),
        },
        View {
            address: 0x9_0000,
            length: 4096,
            key: Key::File(12 * 4096),
        },
    ];
    let bytes = encode(&views);
    assert_eq!(decode(&mut bytes.as_slice()).unwrap(), views);
    assert_eq!(decode(&mut encode(&[]).as_slice()).unwrap(), []);

    // An answer cut short, one with what is neither memory nor file, and one that says more
    // views than any process has are refused.
    assert!(decode(&mut &bytes[..bytes.len() - 1]).is_err());
    let mut strange = bytes.clone();
    strange[8 + 16..8 + 24].copy_from_slice(&3u64.to_le_bytes());
    assert!(decode(&mut strange.as_slice()).is_err());
    let too_many = (MOST + 1).to_le_bytes();
    assert!(decode(&mut too_many.as_slice()).is_err());
}
