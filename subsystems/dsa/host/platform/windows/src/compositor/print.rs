//! Printing from the apps in the user's Android as a Windows app prints.
//!
//! The window manager watches the print jobs of the user's Android over the local API
//! ([`serve`]). When an app starts printing, Windows' print dialog opens at once
//! (`WindowsPrinter`, in the shared device layer: [`dsx_hal::print::host`]), and what became of
//! the job goes back to Android. Nothing about a job ends the window manager.
//!
//! What stays here is what needs the local API and the guest: [`serve`], and the `print` link on
//! which the agent hands over each document's memory ([`PrintLinks`]).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_host_core::print_follower::{
    follow_print_jobs, PrintConnect, PrintFollowing, PrintLog, PrintRegions, PrintRun,
};
use dsa_host_core::print_link::PrintLinks;
use dsa_transport::{Connector, Stop};

#[cfg(windows)]
pub use dsx_hal::print::host::*;
pub use dsx_hal::print_job::Printer;

use crate::compositor::log::{note, CompositorLogger};

/// How the follower talks to the service.
static FOLLOWING: PrintFollowing = PrintFollowing {
    build: "dsa-wm print",
    answer: Duration::from_secs(5),
    thread_name: "dsa-wm-print",
};

/// Shows the print dialog for the jobs of the user's Android until `stop`, reconnecting to the
/// service whenever the connection ends. Each dialog runs on a thread of its own. A document the
/// agent put in a link memory of its own is read in the memory this process took on the `print`
/// link, which it serves for the guest `vm` follows; any other comes in pieces.
pub fn serve(
    connector: Box<dyn Connector>,
    printer: Arc<dyn Printer>,
    vm: crate::guest_listener::GuestSlot,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    let links = PrintLinks::new();
    #[cfg(windows)]
    serve_links(vm, Arc::clone(&links), logger.clone());
    #[cfg(not(windows))]
    let _ = vm;
    let run: PrintRun = Arc::new(move |link| printer.print(link));
    let log: PrintLog = Arc::new(move |line| note(logger.as_deref(), line));
    let connect: PrintConnect = Arc::new(Mutex::new(connector));
    follow_print_jobs(
        connect,
        &mut crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME),
        &FOLLOWING,
        &run,
        &stop,
        &log,
        PrintRegions::none().with_links(links),
    );
}

/// Takes the agent's connections to the `print` link of the guest `vm` follows, and serves each on
/// a thread of its own: the memory the kernel
/// lends on it is filed in `links` until the dialog takes it ([`PrintLinks::serve`]). The thread
/// that takes them sleeps in the pipe's accept and wakes for a connection or a new guest.
#[cfg(windows)]
fn serve_links(
    vm: crate::guest_listener::GuestSlot,
    links: Arc<PrintLinks>,
    logger: Option<Arc<CompositorLogger>>,
) {
    use crate::guest_address::{pass_on, GuestAddress};
    use crate::guest_listener::GuestBoundListener;
    use crate::pipe::PipeStream;
    use dsa_host_core::vsock_ports::device;
    use dsa_transport::accept_wait::accept_until_stopped;
    use dsa_transport::stream::StreamSocket;
    use dsa_transport::TransportError;

    let serving = logger.clone();
    let mut listener = GuestBoundListener::new(
        vm,
        Box::new(move |guest| {
            let GuestAddress::Kernel(kernel, session) = guest;
            let (links, logger) = (Arc::clone(&links), serving.clone());
            pass_on(kernel, session, device::PRINT, move |handle| {
                let (links, serving) = (Arc::clone(&links), logger.clone());
                let started = std::thread::Builder::new()
                    .name("dsa-wm-print-link".into())
                    .spawn(move || {
                        let served = PipeStream::new(handle)
                            .map_err(|e| format!("the connection could not be read: {e}"))
                            .and_then(|mut pipe| {
                                let closer = pipe
                                    .closer()
                                    .map_err(|e| format!("the connection has no closer: {e}"))?;
                                links.serve(&mut pipe, Box::new(move || closer.close()))
                            });
                        if let Err(why) = served {
                            note(
                                serving.as_deref(),
                                &format!("a print document's memory was not taken: {why}"),
                            );
                        }
                    });
                if let Err(why) = started {
                    note(
                        logger.as_deref(),
                        &format!("a print document's connection has no thread: {why}"),
                    );
                }
            })
        }),
    );
    let unstarted = logger.clone();
    let started = std::thread::Builder::new()
        .name("dsa-wm-print-links".into())
        .spawn(move || {
            let failed = |error: &TransportError| {
                note(
                    logger.as_deref(),
                    &format!("the agent's print documents cannot be taken: {error}"),
                )
            };
            // Nothing stops it before the process ends.
            let _ = accept_until_stopped(&mut listener, &Stop::new(), failed, |_, _| {});
        });
    if let Err(why) = started {
        note(
            unstarted.as_deref(),
            &format!("the agent's print documents have no thread: {why}"),
        );
    }
}
