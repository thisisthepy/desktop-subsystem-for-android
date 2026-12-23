//! Print documents through a link of their own, where the guest's kernel is a program of the
//! host: the memory of each document is the agent's link memory, which the window manager takes.
//!
//! The guest's agent opens the host's `print` link ([`LINK_NAME`]) for each document it writes
//! and maps the connection's memory before it sends anything, so the kernel gives the pages to the
//! window manager, which takes them (`dsx_kernel::links::lent`). The agent writes the print
//! documents' header at the start ([`crate::print_region::write_header`], with the id the layout
//! named and the memory's length) and the document from
//! [`SLOTS_START`](crate::print_region::SLOTS_START). Then it sends the id, in
//! eight bytes, lowest first. The window manager reads the header, files the memory under that id
//! and answers [`FILED`]; the agent says the document lies in its slot only after that, so the
//! window manager has it by the time the service names it. Nothing copies the document: the
//! service passes on where it lies, and the window manager reads it in the memory it took.
//!
//! The agent cannot know how large an app's document is before the app has written it, so it maps
//! room for the largest one. That costs only what is written: the kernel commits each piece of a
//! link's memory when it is first touched, and the whole of it goes back when it is let go.
//!
//! The window manager keeps a document's memory until its dialog lets go of it, then ends the
//! connection, so the agent lets go too and the pages go back to the host. A connection the agent
//! ends first (a newer layout replaced the document before it was named, or the job ended) takes
//! its memory out of the registry unless the dialog has it already.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use crate::print_region::{read_header, MIN_REGION_BYTES};
use crate::video_slots::SharedRegion;

/// The link the agent opens for each print document: the guest's `/dev/host-print`.
pub const LINK_NAME: &str = "print";

/// What the window manager answers once it filed a document's memory.
pub const FILED: u8 = 1;

/// Ends a connection from the window manager's side.
pub type Close = Box<dyn FnOnce() + Send>;

/// The memory of the documents the guest's agent made, by the id each one's header carries, until
/// the window manager's dialog takes it.
#[derive(Default)]
pub struct PrintLinks {
    filed: Mutex<HashMap<u64, Filed>>,
}

struct Filed {
    memory: Arc<dyn SharedRegion>,
    close: Close,
    /// Which connection it came on, so the end of another one with the same id leaves it.
    connection: u64,
}

/// A document's memory as the dialog holds it: once the last reference goes, the connection
/// ends and the agent lets go of the memory too.
struct Held {
    memory: Arc<dyn SharedRegion>,
    close: Mutex<Option<Close>>,
}

impl SharedRegion for Held {
    fn as_ptr(&self) -> *mut u8 {
        self.memory.as_ptr()
    }

    fn len(&self) -> usize {
        self.memory.len()
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let close = self.close.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(close) = close {
            close();
        }
    }
}

impl PrintLinks {
    pub fn new() -> Arc<PrintLinks> {
        Arc::new(PrintLinks::default())
    }

    fn filed(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Filed>> {
        self.filed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Serves one connection the agent made, whose memory this process took as `memory`: reads
    /// the document's id, checks it against the memory's header, files the memory under it and
    /// answers [`FILED`], then waits for the connection to end and takes the memory out of the
    /// registry unless the dialog has it. `close` ends the connection from this side. It blocks
    /// until the connection ends: the platform calls it on a thread of the connection's.
    pub fn serve_taken(
        &self,
        memory: Arc<dyn SharedRegion>,
        connection: &mut (impl Read + Write + ?Sized),
        close: Close,
    ) -> Result<(), String> {
        let mut said = [0u8; 8];
        connection
            .read_exact(&mut said)
            .map_err(|e| format!("the agent named no document: {e}"))?;
        let id = u64::from_le_bytes(said);
        let len = memory.len();
        // The dialog reads the document as it reads the print documents' region, which is never
        // smaller than this, so smaller memory is refused here rather than when it is read.
        if (len as u64) < MIN_REGION_BYTES {
            return Err(format!(
                "the agent's memory of {len} bytes is smaller than the {MIN_REGION_BYTES} a \
                 document's memory has"
            ));
        }
        // SAFETY: the memory is at least a page long and lives as long as `memory`.
        let header = unsafe { std::slice::from_raw_parts(memory.as_ptr(), 24) };
        match read_header(header) {
            Some((carried, said_len)) if carried == id && id != 0 && said_len <= len as u64 => {}
            _ => return Err(format!("the agent's memory does not carry document {id:x}")),
        }
        static CONNECTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let number = CONNECTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A document of the same id is the same layout's again: the newer connection replaces it.
        self.filed().insert(
            id,
            Filed {
                memory,
                close,
                connection: number,
            },
        );
        connection
            .write_all(&[FILED])
            .and_then(|()| connection.flush())
            .map_err(|e| format!("the agent went before its document was filed: {e}"))?;
        // Nothing more comes from the agent: a read returns at the connection's end.
        let mut rest = [0u8; 64];
        while matches!(connection.read(&mut rest), Ok(count) if count > 0) {}
        let mut filed = self.filed();
        if filed
            .get(&id)
            .is_some_and(|filed| filed.connection == number)
        {
            filed.remove(&id);
        }
        Ok(())
    }

    /// Serves one connection of the agent's to the `print` link, from its first byte: takes the
    /// memory the kernel gives on it, then as [`PrintLinks::serve_taken`].
    #[cfg(any(windows, target_os = "linux"))]
    pub fn serve<S: dsx_kernel::links::lent::Stream + ?Sized>(
        &self,
        connection: &mut S,
        close: Close,
    ) -> Result<(), String> {
        let taken = dsx_kernel::links::lent::receive(connection)
            .map_err(|e| format!("the agent's memory could not be taken: {e}"))?
            .ok_or("the agent's connection has no memory")?;
        self.serve_taken(Arc::new(Lent(taken)), connection, close)
    }

    /// The memory of document `id`, which the dialog reads from now on. The connection ends once
    /// the last reference to what this gives goes.
    pub fn take(&self, id: u64) -> Option<Arc<dyn SharedRegion>> {
        let Filed { memory, close, .. } = self.filed().remove(&id)?;
        Some(Arc::new(Held {
            memory,
            close: Mutex::new(Some(close)),
        }))
    }

    /// Whether document `id` is filed and not taken yet.
    pub fn has(&self, id: u64) -> bool {
        self.filed().contains_key(&id)
    }
}

/// Memory this process took from the kernel, as the print documents read it.
#[cfg(any(windows, target_os = "linux"))]
struct Lent(dsx_kernel::links::lent::Taken);

#[cfg(any(windows, target_os = "linux"))]
impl SharedRegion for Lent {
    fn as_ptr(&self) -> *mut u8 {
        self.0.as_ptr()
    }

    fn len(&self) -> usize {
        self.0.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print_region::{memory_region, SLOTS_START};
    use std::sync::atomic::{AtomicBool, Ordering};

    /// One side of a connection in memory: what the agent sends, read in order, and what the
    /// window manager answers.
    struct Fake {
        from_agent: std::io::Cursor<Vec<u8>>,
        answered: Vec<u8>,
    }

    impl Read for Fake {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.from_agent.read(buf)
        }
    }

    impl Write for Fake {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.answered.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn closer() -> (Close, Arc<AtomicBool>) {
        let closed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&closed);
        (
            Box::new(move || flag.store(true, Ordering::Release)),
            closed,
        )
    }

    #[test]
    fn fr26_a_document_the_agent_ends_before_it_is_named_is_not_kept() {
        let links = PrintLinks::new();
        let memory = memory_region(MIN_REGION_BYTES as usize, 7);
        let mut fake = Fake {
            from_agent: std::io::Cursor::new(7u64.to_le_bytes().to_vec()),
            answered: Vec::new(),
        };
        let (close, _) = closer();
        links.serve_taken(memory, &mut fake, close).unwrap();
        assert_eq!(fake.answered, [FILED], "filed before the agent names it");
        assert!(!links.has(7), "the connection ended, and nothing took it");
    }

    #[test]
    fn fr26_the_dialog_reads_the_document_where_the_agent_wrote_it_and_lets_it_go() {
        let links = PrintLinks::new();
        let memory = memory_region(MIN_REGION_BYTES as usize, 9);
        // SAFETY: inside the region, which nothing else writes.
        unsafe {
            std::ptr::copy_nonoverlapping(b"%PDF-".as_ptr(), memory.as_ptr().add(SLOTS_START), 5)
        };
        let first = memory.as_ptr() as usize;
        // The agent's side is still open: the registry keeps the memory while it is.
        let (tell, heard) = std::sync::mpsc::channel();
        let (answer, answered) = std::sync::mpsc::channel();
        let (close, closed) = closer();
        let serving = {
            let links = Arc::clone(&links);
            std::thread::spawn(move || {
                struct Open(
                    Option<std::sync::mpsc::Receiver<()>>,
                    Vec<u8>,
                    std::sync::mpsc::Sender<u8>,
                );
                impl Read for Open {
                    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                        if !self.1.is_empty() {
                            let count = self.1.len().min(buf.len());
                            buf[..count].copy_from_slice(&self.1[..count]);
                            self.1.drain(..count);
                            return Ok(count);
                        }
                        // The agent ends the connection once the window manager closed it.
                        if let Some(ended) = self.0.take() {
                            let _ = ended.recv();
                        }
                        Ok(0)
                    }
                }
                impl Write for Open {
                    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                        for &byte in buf {
                            let _ = self.2.send(byte);
                        }
                        Ok(buf.len())
                    }
                    fn flush(&mut self) -> std::io::Result<()> {
                        Ok(())
                    }
                }
                let mut open = Open(Some(heard), 9u64.to_le_bytes().to_vec(), answer);
                links.serve_taken(memory, &mut open, close).unwrap();
            })
        };
        assert_eq!(answered.recv().unwrap(), FILED);
        let held = links.take(9).expect("filed");
        assert_eq!(held.as_ptr() as usize, first, "the same memory, not a copy");
        // SAFETY: inside the memory, which `held` keeps.
        let start = unsafe { std::slice::from_raw_parts(held.as_ptr().add(SLOTS_START), 5) };
        assert_eq!(start, b"%PDF-");
        assert!(!closed.load(Ordering::Acquire));
        drop(held);
        assert!(
            closed.load(Ordering::Acquire),
            "the connection ends with the last reference"
        );
        tell.send(()).unwrap();
        serving.join().unwrap();
        assert!(!links.has(9));
    }

    #[test]
    fn fr26_memory_whose_header_names_another_document_is_refused() {
        let links = PrintLinks::new();
        let memory = memory_region(MIN_REGION_BYTES as usize, 3);
        let mut fake = Fake {
            from_agent: std::io::Cursor::new(4u64.to_le_bytes().to_vec()),
            answered: Vec::new(),
        };
        let (close, _) = closer();
        assert!(links.serve_taken(memory, &mut fake, close).is_err());
        assert!(fake.answered.is_empty());
        assert!(!links.has(4));
    }

    #[test]
    fn fr26_memory_too_small_for_the_dialog_to_read_is_refused() {
        let links = PrintLinks::new();
        let memory = memory_region(MIN_REGION_BYTES as usize - 4096, 5);
        let mut fake = Fake {
            from_agent: std::io::Cursor::new(5u64.to_le_bytes().to_vec()),
            answered: Vec::new(),
        };
        let (close, _) = closer();
        assert!(links.serve_taken(memory, &mut fake, close).is_err());
        assert!(fake.answered.is_empty(), "nothing is filed");
        assert!(!links.has(5));
    }
}
