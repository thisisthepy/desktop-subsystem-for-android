//! The service asks a process where it shows shared memory, and the process answers, over the
//! in-memory transport.

use std::thread;

use dsx_protocol::host_api::types::{MemoryViewKind, MemoryViews};
use dsx_protocol::memory_views::{accept, answer, ask, process_views, Shows};
use dsx_transport::memory::connection_pair;
use dsx_transport::Connection;

const BUILD: &str = "test";

fn said() -> MemoryViews {
    MemoryViews {
        processes: vec![
            process_views(
                40,
                [
                    (0x10_0000, 0x2_0000, Shows::KernelMemory(0x4_0000)),
                    (0x30_0000, 0x1000, Shows::File(0x7000)),
                ],
            ),
            process_views(41, []),
        ],
    }
}

#[test]
fn nfr1_a_process_answers_where_it_shows_shared_memory_each_time_it_is_asked() {
    let (process, mut service) = connection_pair();
    let answering = thread::spawn(move || answer(Box::new(process), BUILD, &said, &|_| {}));
    accept(&mut service, BUILD).unwrap();
    for _ in 0..2 {
        let views = ask(&mut service).unwrap();
        assert_eq!(views, said());
        let first = &views.processes[0].views[0];
        assert_eq!(first.kind, MemoryViewKind::KernelMemory as i32);
        assert_eq!(
            (first.address, first.length, first.offset),
            (0x10_0000, 0x2_0000, 0x4_0000)
        );
        assert_eq!(
            views.processes[0].views[1].kind,
            MemoryViewKind::File as i32
        );
    }
    // The process ends its answers when the service lets go of the connection.
    service.close();
    answering.join().unwrap();
}

#[test]
fn nfr1_a_process_that_is_gone_answers_nothing() {
    let (process, mut service) = connection_pair();
    let answering = thread::spawn(move || answer(Box::new(process), BUILD, &said, &|_| {}));
    accept(&mut service, BUILD).unwrap();
    service.close();
    answering.join().unwrap();
    assert!(ask(&mut service).is_err());
}
