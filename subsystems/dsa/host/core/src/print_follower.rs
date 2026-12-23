//! The follower that shows the host's print dialog for the print jobs of the user's Android,
//! the same on every host.
//!
//! It watches the print jobs over the local API, with no time limit, and reconnects whenever
//! the connection ends; the stop ends the watch at once through the connection's closer. Each
//! job an app starts gets a [`PrintJobLink`] and a thread of its own, on which the host's
//! [`PrintRun`] shows its dialog, so the watch goes on while a dialog is open. The dialog asks
//! for the app's document through the link each time the user's choices change it, and waits
//! for it there; the follower hands each document, failed layout and withdrawal that comes on
//! the watch to the link of its job, which wakes the dialog. What became of the job goes back to
//! Android through a new connection.
//!
//! A document that lies in the memory Android shares for print documents comes as its place
//! there. The follower maps it in this process's own view of that memory ([`PrintRegions`]) and
//! hands the dialog the bytes where they lie: nothing copies them. When the last reference to the
//! document goes (a newer layout's document replaced it, or the job ended), its pages in the view
//! are given back and the service is told it may lend that memory again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dsa_transport::{Connector, Stop};

use crate::follower::{Reconnect, ServiceStarts};
use crate::host_api::{ClientError, HostApiClient, UNTIL_CLOSED};
use crate::print::{PrintEvent, PrintOutcome, PrintPdf, PrintRequest};
use crate::print_link::PrintLinks;
use crate::print_region::RegionPdf;
use crate::video_slots::SharedRegion;

pub use dsx_hal::print_job::{LinkError, PrintJobLink};

/// Shows the host's print dialog for one job and prints it, and says what became of it. It
/// asks for the document through the link, and may block until the user answers.
pub type PrintRun = Arc<dyn Fn(Arc<PrintJobLink>) -> PrintOutcome + Send + Sync>;

/// Where a message to the log goes.
pub type PrintLog = Arc<dyn Fn(&str) + Send + Sync>;

/// The connector to the service that the follower and its jobs share; each connection is made
/// while it is held, and used without it.
pub type PrintConnect = Arc<Mutex<Box<dyn Connector>>>;

/// A new connection to the service.
fn client(
    connect: &PrintConnect,
    following: &PrintFollowing,
) -> Result<HostApiClient, ClientError> {
    let mut connector = connect.lock().unwrap_or_else(|e| e.into_inner());
    HostApiClient::connect(&mut **connector, following.build, following.answer)
}

/// Maps this process's view of the memory Android shares for print documents, or says why it
/// cannot (the platform has none, or the service did not make it). Asked when a document lies
/// there, and again when the view it gave is of another boot's memory.
pub type PrintRegionOpen = Arc<dyn Fn() -> Result<Arc<dyn SharedRegion>, String> + Send + Sync>;

/// This process's view of the memory Android shares for print documents, mapped the first time a
/// document lies there and kept while it is the memory the documents name.
pub struct PrintRegions {
    open: PrintRegionOpen,
    view: Option<Arc<dyn SharedRegion>>,
    /// The memory of the documents that come through a link of their own, where the guest's
    /// kernel is a program of the host ([`crate::print_link`]).
    links: Option<Arc<PrintLinks>>,
}

impl PrintRegions {
    pub fn new(open: PrintRegionOpen) -> PrintRegions {
        PrintRegions {
            open,
            view: None,
            links: None,
        }
    }

    /// Reads the documents whose memory came through the `print` link in what `links` took,
    /// before it looks in the memory the guest shares.
    pub fn with_links(mut self, links: Arc<PrintLinks>) -> PrintRegions {
        self.links = Some(links);
        self
    }

    /// A platform without such memory: every document comes in pieces.
    pub fn none() -> PrintRegions {
        PrintRegions::new(Arc::new(|| {
            Err("this desktop session shares no memory with Android for print documents".into())
        }))
    }

    /// The view whose header carries `region_id`, mapped again when the one held is of another
    /// boot's memory.
    fn view(&mut self, region_id: u64) -> Result<Arc<dyn SharedRegion>, String> {
        let current = |view: &Arc<dyn SharedRegion>| {
            crate::print_region::region_id(view.as_ref()).ok() == Some(region_id)
        };
        if let Some(view) = self.view.as_ref().filter(|view| current(view)) {
            return Ok(Arc::clone(view));
        }
        self.view = None;
        let view = (self.open)()?;
        let id = crate::print_region::region_id(view.as_ref())?;
        if id != region_id {
            return Err(format!(
                "the document lies in shared memory {region_id:x}, but this desktop session \
                 sees {id:x}"
            ));
        }
        self.view = Some(Arc::clone(&view));
        Ok(view)
    }

    /// The document as the dialog reads it: a document that lies in the shared memory becomes
    /// its bytes in this process's view, read where they lie, and `release` runs once the last
    /// reference to it goes. A document that cannot be read here becomes a failed layout, and
    /// `release` runs at once. Any other event is passed on as it is.
    pub fn map(&mut self, event: PrintEvent, release: Box<dyn FnOnce() + Send>) -> PrintEvent {
        let PrintEvent::Document(mut document) = event else {
            return event;
        };
        let PrintPdf::InRegion {
            region_id,
            offset,
            size,
        } = document.pdf
        else {
            return PrintEvent::Document(document);
        };
        let (job_id, layout_id) = (document.job_id, document.layout_id);
        let failed = |why: String| PrintEvent::LayoutFailed {
            job_id,
            layout_id,
            why: format!("the app's document could not be read: {why}"),
        };
        // The memory of a document of its own link is this document's alone: the agent wrote
        // the PDF there, which the service did not look at.
        if let Some(memory) = (self.links.as_ref()).and_then(|links| links.take(region_id)) {
            return match RegionPdf::new(memory, region_id, offset, size, release) {
                Ok(pdf) if pdf.starts_with(b"%PDF-") => {
                    document.pdf = PrintPdf::Mapped(Arc::new(pdf));
                    PrintEvent::Document(document)
                }
                Ok(_) => failed("it is not a PDF".into()),
                Err(why) => failed(why),
            };
        }
        let view = match self.view(region_id) {
            Ok(view) => view,
            Err(why) => {
                // Nothing will read it here: the service may lend its memory again.
                release();
                return failed(why);
            }
        };
        match RegionPdf::new(view, region_id, offset, size, release) {
            Ok(pdf) => {
                document.pdf = PrintPdf::Mapped(Arc::new(pdf));
                PrintEvent::Document(document)
            }
            Err(why) => failed(why),
        }
    }
}

/// How a host's follower talks to the service.
pub struct PrintFollowing {
    /// What the follower calls itself to the service.
    pub build: &'static str,
    /// How long a request to the service is waited for.
    pub answer: Duration,
    /// The name of each job's thread.
    pub thread_name: &'static str,
}

/// The open jobs' links, by the service's number for the job.
type Links = Arc<Mutex<HashMap<u32, Arc<PrintJobLink>>>>;

fn links_of(links: &Links) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<PrintJobLink>>> {
    links.lock().unwrap_or_else(|e| e.into_inner())
}

/// Withdraws every open job: their dialogs close.
fn withdraw_all(links: &Links) {
    let open: Vec<(u32, Arc<PrintJobLink>)> = links_of(links).drain().collect();
    for (job_id, link) in open {
        link.deliver(PrintEvent::Withdrawn { job_id });
    }
}

/// Shows the host's print dialog for the jobs of the user's Android until `stop`, reconnecting
/// to the service whenever the connection ends, as [`Reconnect`] says: a service that is away
/// wakes nothing until `starts` says it listens. Documents that lie in the memory Android
/// shares for print documents are read in `regions`.
pub fn follow_print_jobs(
    connect: PrintConnect,
    starts: &mut dyn ServiceStarts,
    following: &'static PrintFollowing,
    run: &PrintRun,
    stop: &Stop,
    log: &PrintLog,
    regions: PrintRegions,
) {
    let mut regions = regions;
    let links: Links = Arc::new(Mutex::new(HashMap::new()));
    let mut last_error = String::new();
    let mut reach = Reconnect::new(starts);
    while reach.next(stop) {
        let stream = client(&connect, following)
            .and_then(|client| client.watch_print_jobs())
            .and_then(|stream| stream.closer().map(|closer| (stream, closer)));
        let (mut stream, closer) = match stream {
            Ok(stream) => stream,
            Err(error) => {
                let error = error.to_string();
                if error != last_error {
                    log(&format!("printing cannot reach the service: {error}"));
                    last_error = error;
                }
                continue;
            }
        };
        last_error.clear();
        let _closing = stop.close_on_stop(closer);
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(PrintEvent::Job(request))) => {
                    let link = job_link(request, &connect, following);
                    links_of(&links).insert(link.request().job_id, Arc::clone(&link));
                    start_job(link, &connect, following, run, &links, log);
                }
                Ok(Some(PrintEvent::Withdrawn { job_id })) => {
                    let link = links_of(&links).remove(&job_id);
                    if let Some(link) = link {
                        link.deliver(PrintEvent::Withdrawn { job_id });
                    }
                }
                Ok(Some(event)) => {
                    let release = release_document(&event, &connect, following, log);
                    let event = regions.map(event, release);
                    let link = links_of(&links).get(&event.job_id()).cloned();
                    if let Some(link) = link {
                        link.deliver(event);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if !stop.is_stopped() {
                        log(&format!(
                            "the print jobs' connection to the service ended: {error}"
                        ));
                    }
                    break;
                }
            }
        }
        // The service that carried the open jobs is gone, and their documents with it.
        withdraw_all(&links);
        reach.ended();
    }
    withdraw_all(&links);
}

/// What tells the service that the event's document, when it lies in the shared memory, is read
/// no more: a new connection that releases it.
fn release_document(
    event: &PrintEvent,
    connect: &PrintConnect,
    following: &'static PrintFollowing,
    log: &PrintLog,
) -> Box<dyn FnOnce() + Send> {
    let PrintEvent::Document(document) = event else {
        return Box::new(|| {});
    };
    let (job_id, layout_id) = (document.job_id, document.layout_id);
    let (connect, log) = (Arc::clone(connect), Arc::clone(log));
    Box::new(move || {
        let released = client(&connect, following)
            .and_then(|mut client| client.release_print_job_document(job_id, layout_id));
        if let Err(error) = released {
            // The service releases it anyway when the job is answered or the watch ends.
            log(&format!(
                "the memory of print job {job_id}'s document was not released: {error}"
            ));
        }
    })
}

/// The link of a job that asks for its layouts through new connections made with `connect`.
fn job_link(
    request: PrintRequest,
    connect: &PrintConnect,
    following: &'static PrintFollowing,
) -> Arc<PrintJobLink> {
    let job_id = request.job_id;
    let connect = Arc::clone(connect);
    PrintJobLink::new(request, move |layout_id, layout| {
        client(&connect, following)
            .and_then(|mut client| client.lay_out_print_job(job_id, layout_id, layout))
            .map_err(|error| format!("Android could not be asked for the document: {error}"))
    })
}

/// Shows the dialog for one job on a thread of its own, and passes what became of it to the
/// service.
fn start_job(
    link: Arc<PrintJobLink>,
    connect: &PrintConnect,
    following: &'static PrintFollowing,
    run: &PrintRun,
    links: &Links,
    log: &PrintLog,
) {
    let job_id = link.request().job_id;
    let (connect, run, links, log) = (
        Arc::clone(connect),
        Arc::clone(run),
        Arc::clone(links),
        Arc::clone(log),
    );
    let report_log = Arc::clone(&log);
    let report = move |outcome: PrintOutcome| {
        let result = client(&connect, following)
            .and_then(|mut client| client.report_print_job(job_id, &outcome));
        if let Err(error) = result {
            report_log(&format!(
                "what became of print job {job_id} did not reach Android: {error}"
            ));
        }
    };
    let failed = report.clone();
    let spawned = thread::Builder::new()
        .name(following.thread_name.into())
        .spawn(move || {
            let title = link.request().title_for(crate::IDENTITY.guest);
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(Arc::clone(&link))))
                    .unwrap_or_else(|_| PrintOutcome::Failed("the printing code failed".into()));
            links_of(&links).remove(&job_id);
            match &outcome {
                PrintOutcome::Failed(why) => log(&format!("{title} was not printed: {why}")),
                PrintOutcome::Canceled => log(&format!("printing {title} was canceled")),
                PrintOutcome::Printed => {}
            }
            // A withdrawn job's outcome is not wanted.
            if !link.is_withdrawn() {
                report(outcome);
            }
        });
    if let Err(error) = spawned {
        failed(PrintOutcome::Failed(format!(
            "printing could not start: {error}"
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print::{PageRange, PrintDocument, PrintLayout};

    fn request() -> PrintRequest {
        PrintRequest {
            job_id: 4,
            package_name: "com.example.docs".into(),
            app_label: "Docs".into(),
            document_name: "Report".into(),
        }
    }

    fn document(layout_id: u32) -> PrintEvent {
        PrintEvent::Document(PrintDocument {
            job_id: 4,
            layout_id,
            page_count: 1,
            written: vec![PageRange::new(0, 0)],
            pdf: Arc::new(b"%PDF-1.7".to_vec()).into(),
        })
    }

    /// The layouts a dialog asked for, each with its id, in the order it asked.
    type Asked = Arc<Mutex<Vec<(u32, PrintLayout)>>>;

    fn recording() -> (Arc<PrintJobLink>, Asked) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let link = PrintJobLink::new(request(), move |id, layout| {
            seen.lock().unwrap().push((id, layout.clone()));
            Ok(())
        });
        (link, asked)
    }

    fn in_region(region_id: u64, offset: u64, size: u64) -> PrintEvent {
        PrintEvent::Document(PrintDocument {
            job_id: 4,
            layout_id: 1,
            page_count: 1,
            written: Vec::new(),
            pdf: PrintPdf::InRegion {
                region_id,
                offset,
                size,
            },
        })
    }

    fn released() -> (Arc<Mutex<usize>>, Box<dyn FnOnce() + Send>) {
        let count = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&count);
        (count, Box::new(move || *seen.lock().unwrap() += 1))
    }

    #[test]
    fn nfr3_a_document_in_shared_memory_is_read_where_the_agent_wrote_it() {
        use crate::print_region::{memory_region, SLOTS_START};
        let region = memory_region(8 << 20, 0x5150);
        // The agent's one write: the PDF lands in the slot.
        let pdf = b"%PDF-1.7 the whole document %%EOF";
        // SAFETY: inside the region, which nothing else touches in this test.
        unsafe {
            std::ptr::copy_nonoverlapping(pdf.as_ptr(), region.as_ptr().add(SLOTS_START), pdf.len())
        };
        let view: Arc<dyn SharedRegion> = region.clone();
        let mut regions = PrintRegions::new(Arc::new(move || Ok(Arc::clone(&view))));
        let (count, release) = released();
        let event = regions.map(
            in_region(0x5150, SLOTS_START as u64, pdf.len() as u64),
            release,
        );
        let PrintEvent::Document(document) = event else {
            panic!("the document maps: {event:?}");
        };
        // The dialog reads the bytes where they lie: the same memory, not a copy of it.
        assert_eq!(document.pdf.as_ptr(), unsafe {
            region.as_ptr().add(SLOTS_START) as *const u8
        });
        assert_eq!(&document.pdf[..], &pdf[..]);
        let (link, _) = recording();
        let id = link.lay_out(&PrintLayout::default()).unwrap();
        assert_eq!(id, 1);
        link.deliver(PrintEvent::Document(document));
        let held = link.document(1).unwrap();
        assert_eq!(
            *count.lock().unwrap(),
            0,
            "released only once nothing reads it"
        );
        // A newer document replaces it; the last reference goes with the dialog's.
        link.deliver(document_bytes(2));
        assert_eq!(*count.lock().unwrap(), 0);
        drop(held);
        assert_eq!(*count.lock().unwrap(), 1);
        assert!(region.discarded().contains(&(SLOTS_START, pdf.len())));
    }

    #[test]
    fn fr26_pr7_a_document_of_its_own_link_is_read_in_the_memory_the_window_manager_took() {
        use crate::print_link::{PrintLinks, FILED};
        use crate::print_region::{memory_region, MIN_REGION_BYTES, SLOTS_START};
        use std::io::{Read, Write};
        let links = PrintLinks::new();
        let memory = memory_region(MIN_REGION_BYTES as usize, 0x77);
        let pdf = b"%PDF-1.7 written once by the agent";
        // SAFETY: inside the memory, which nothing else touches in this test.
        unsafe {
            std::ptr::copy_nonoverlapping(pdf.as_ptr(), memory.as_ptr().add(SLOTS_START), pdf.len())
        };
        let start = memory.as_ptr() as usize + SLOTS_START;
        // The agent's connection: it names the document, hears it filed, and stays open until
        // the window manager ends it.
        struct Agent {
            said: Vec<u8>,
            filed: std::sync::mpsc::Sender<u8>,
            ended: std::sync::mpsc::Receiver<()>,
        }
        impl Read for Agent {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.said.is_empty() {
                    let _ = self.ended.recv();
                    return Ok(0);
                }
                let count = self.said.len().min(buf.len());
                buf[..count].copy_from_slice(&self.said[..count]);
                self.said.drain(..count);
                Ok(count)
            }
        }
        impl Write for Agent {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                buf.iter().for_each(|&byte| {
                    let _ = self.filed.send(byte);
                });
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (filed, heard) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel();
        let serving = {
            let links = Arc::clone(&links);
            std::thread::spawn(move || {
                let mut agent = Agent {
                    said: 0x77u64.to_le_bytes().to_vec(),
                    filed,
                    ended,
                };
                let close = Box::new(move || {
                    let _ = end.send(());
                });
                links.serve_taken(memory, &mut agent, close).unwrap();
            })
        };
        assert_eq!(heard.recv().unwrap(), FILED);
        let mut regions = PrintRegions::none().with_links(links);
        let (count, release) = released();
        let event = regions.map(
            in_region(0x77, SLOTS_START as u64, pdf.len() as u64),
            release,
        );
        let PrintEvent::Document(document) = event else {
            panic!("the document maps: {event:?}");
        };
        assert_eq!(
            document.pdf.as_ptr() as usize,
            start,
            "the same memory, not a copy"
        );
        assert_eq!(&document.pdf[..], &pdf[..]);
        drop(document);
        assert_eq!(*count.lock().unwrap(), 1);
        // The window manager let go, so the connection ends and the agent lets go too.
        serving.join().unwrap();
    }

    fn document_bytes(layout_id: u32) -> PrintEvent {
        document(layout_id)
    }

    #[test]
    fn fr26_a_document_in_memory_this_session_cannot_see_fails_its_layout_and_is_released() {
        let mut regions = PrintRegions::none();
        let (count, release) = released();
        let event = regions.map(in_region(0x5150, 65536, 10), release);
        assert!(matches!(
            event,
            PrintEvent::LayoutFailed { layout_id: 1, .. }
        ));
        assert_eq!(*count.lock().unwrap(), 1);
        // Another boot's memory: the view is mapped again, and still not the document's.
        let region = crate::print_region::memory_region(8 << 20, 0x7777);
        let view: Arc<dyn SharedRegion> = region;
        let mut regions = PrintRegions::new(Arc::new(move || Ok(Arc::clone(&view))));
        let (count, release) = released();
        let event = regions.map(in_region(0x5150, 65536, 10), release);
        assert!(matches!(event, PrintEvent::LayoutFailed { .. }));
        assert_eq!(*count.lock().unwrap(), 1);
    }
}
