//! Where a process of a guest shows memory that other processes of it share, as the host's
//! service hears it when it counts the user's memory (`dsx_memory::views`,
//! `dsx_protocol::memory_views`).
//!
//! The kernel's process answers on a channel of its own, for itself and for each guest process.
//! A program of the host that maps memory the kernel lent it answers for itself through the
//! local API ([`offer`]).

use dsx_memory::views::{Key, View};
use dsx_protocol::host_api::types::{MemoryViews, ProcessMemoryViews};
use dsx_protocol::memory_views::{process_views, Shows};
use dsx_transport::{Connector, Stop};

use crate::follower::{Reconnect, ServiceStarts};

/// How long a try to reach the service's local API waits for its pipe or socket.
const CONNECT_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The views `views` of the process `pid`, as an answer carries them.
pub fn said(pid: u32, views: Vec<View>) -> ProcessMemoryViews {
    process_views(
        pid,
        views.into_iter().map(|view| {
            let shows = match view.key {
                Key::Kernel(at) => Shows::KernelMemory(at),
                Key::File(at) => Shows::File(at),
            };
            (view.address, view.length, shows)
        }),
    )
}

/// What this process shows of the kernel's memory now: the views it made where it wanted them
/// and recorded ([`dsx_memory::views::register`]).
pub fn this_process() -> MemoryViews {
    let views = dsx_memory::views::joined(dsx_memory::views::registered_views());
    MemoryViews {
        processes: vec![said(std::process::id(), views)],
    }
}

/// Answers the service's questions on its local API, which `connector` reaches, with
/// [`this_process`], until `stop`. A connection that ends is made again at once, and one the
/// service did not take once `starts` says the service started again: nothing waits on a timer.
/// The thread that calls it waits in a read meanwhile.
pub fn offer(
    connector: &mut dyn Connector,
    starts: &mut dyn ServiceStarts,
    build: &str,
    stop: &Stop,
    log: &dyn Fn(&str),
) {
    let mut reach = Reconnect::new(starts);
    let mut warned = false;
    while reach.next(stop) {
        let connection = match connector.connect(CONNECT_WAIT) {
            Ok(connection) => connection,
            Err(why) => {
                if !warned {
                    log(&format!(
                        "memory views: the service cannot be reached yet: {why}"
                    ));
                    warned = true;
                }
                continue;
            }
        };
        warned = false;
        let _closing = connection.closer().map(|closer| stop.close_on_stop(closer));
        if dsx_protocol::memory_views::offer(connection, build, &this_process, log) {
            reach.ended();
        }
    }
}
