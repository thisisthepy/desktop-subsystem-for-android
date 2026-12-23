//! Memory a program of the guest makes for its connection to a program of the host in another
//! process, on a Linux host: the pieces move out of the kernel's one file of memory into a file of
//! their own, the program is given that file over its socket, and nothing is copied.
#![cfg(target_os = "linux")]

use dsx_kernel::links::lent::{self, Access, Lent};
use dsx_kernel::links::{Keeper, Links, Program, BROKEN, BYTES, ENDED, MADE, SHARED_PIECE, SPACE};
use dsx_memory::Pool;
use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SOON: Duration = Duration::from_secs(10);
const PIECE: usize = SHARED_PIECE as usize;

/// The kernel's descriptor of what it lends, with word of when it goes.
struct Watched {
    lent: Box<dyn Lent>,
    gone: Arc<AtomicBool>,
}

impl Lent for Watched {
    fn values(&self) -> &[u64] {
        self.lent.values()
    }

    fn file(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.lent.file()
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Release);
    }
}

/// The kernel's side, with its memory in one pool of `pieces` pieces, as the kernel's is.
struct Guest {
    links: Links,
    raised: Receiver<()>,
    memory: Arc<Pool>,
    gone: Arc<AtomicBool>,
}

impl Guest {
    fn new(place: &str, memory: Option<Access>, pieces: u64) -> Self {
        let (raise, raised) = channel();
        let raise = Mutex::new(raise);
        let program = Program {
            name: "takes".to_owned(),
            place: place.to_owned(),
            keeper: Keeper::User,
            memory,
        };
        let pool = Arc::new(Pool::create(pieces * SHARED_PIECE).unwrap());
        let gone = Arc::new(AtomicBool::new(false));
        let lend: lent::Lend = Box::new({
            let pool = Arc::clone(&pool);
            let gone = Arc::clone(&gone);
            move |at: &[u64], access| {
                let file = pool.lend(at)?;
                Ok(Box::new(Watched {
                    lent: lent::lend_file(file.as_fd(), at.len(), access)?,
                    gone: Arc::clone(&gone),
                }) as Box<dyn Lent>)
            }
        });
        let links = Links::new(&[program], move || {
            let _ = raise.lock().unwrap().send(());
        })
        .with_lending(Some(lend));
        Guest {
            links,
            raised,
            memory: pool,
            gone,
        }
    }

    fn wait(&self, link: u64, states: u64) -> u64 {
        loop {
            let state = self.links.state(link);
            if state & states != 0 {
                return state;
            }
            self.raised.recv_timeout(SOON).expect("nobody was told");
            let mut news = [0; 4];
            while self.links.news(&mut news) > 0 {}
        }
    }

    fn send(&self, link: u64, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            assert_eq!(self.wait(link, SPACE | BROKEN) & BROKEN, 0);
            let (to, room) = self.links.space(link);
            let count = room.min(bytes.len());
            // SAFETY: the room is this side's until it says `sent`.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, count) };
            self.links.sent(link, count);
            bytes = &bytes[count..];
        }
    }

    fn receive(&self, link: u64, length: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while bytes.len() < length && self.wait(link, BYTES | ENDED) & BYTES != 0 {
            let (from, count) = self.links.waiting(link);
            // SAFETY: the bytes stay until this side says `taken`.
            bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(from, count) });
            self.links.taken(link, count);
        }
        bytes
    }

    /// The guest's byte at `at` of the kernel's memory, through the kernel's own view.
    fn byte(&self, at: usize) -> *mut u8 {
        self.memory.address(at as u64)
    }
}

fn place(name: &str) -> PathBuf {
    let place = std::env::temp_dir().join(format!("dsx-lent-{name}-{}", std::process::id()));
    let _ = std::fs::remove_file(&place);
    place
}

#[test]
fn pr7_a_program_in_another_process_maps_the_guests_memory_without_a_copy_on_linux() {
    let place = place("both");
    let listener = UnixListener::bind(&place).unwrap();
    let guest = Guest::new(place.to_str().unwrap(), Some(Access::Write), 4);
    let host = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let taken = lent::receive(&mut stream)
            .unwrap()
            .expect("memory comes first");
        assert_eq!(taken.len(), 2 * PIECE);
        assert_eq!(taken.access(), Access::Write);
        let mut said = [0; 5];
        stream.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"wrote");
        // SAFETY: inside the memory taken, which lives until the end of this thread.
        unsafe {
            assert_eq!(taken.as_ptr().add(3).read_volatile(), 0x33);
            assert_eq!(taken.as_ptr().add(PIECE + 7).read_volatile(), 0x77);
            taken.as_ptr().add(PIECE + 9).write_volatile(0x99);
        }
        stream.write_all(b"done").unwrap();
        // The memory stays the program's after the connection ends.
        assert!(stream.read(&mut [0]).map_or(true, |count| count == 0));
        // SAFETY: as above.
        assert_eq!(unsafe { taken.as_ptr().add(3).read_volatile() }, 0x33);
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    let (first, second) = (3 * SHARED_PIECE, SHARED_PIECE);
    guest
        .links
        .share(link, &[first, second], 41)
        .expect("a program that takes memory is given it");
    // A guest process that maps those pages maps them from the lent file, where the kernel's
    // view has them too.
    let (file, from) = guest.memory.file_at(second + 5).expect("a lent page");
    assert_ne!(file, guest.memory.handle() as u32);
    assert_eq!(from, SHARED_PIECE + 5);
    assert_eq!(guest.memory.file_at(0), None, "a piece that is not lent");
    // SAFETY: the guest's pages, in the order it was given them.
    unsafe {
        guest.byte(first as usize + 3).write_volatile(0x33);
        guest.byte(second as usize + 7).write_volatile(0x77);
    }
    guest.send(link, b"wrote");
    assert_eq!(guest.receive(link, 4), b"done");
    assert!(
        guest.gone.load(Ordering::Acquire),
        "the kernel's descriptor goes once it was taken"
    );
    // SAFETY: as above.
    assert_eq!(
        unsafe { guest.byte(second as usize + 9).read_volatile() },
        0x99
    );
    guest.links.close(link);
    host.join().unwrap();
    // Retired, the pieces are the pool's again, of zeros, and the lent file goes from the
    // kernel's process once no piece is in it.
    let gone = guest.memory.retire(second, SHARED_PIECE).unwrap();
    assert!(gone.is_empty(), "one piece is still in the file");
    let gone = guest.memory.retire(first, SHARED_PIECE).unwrap();
    assert_eq!(gone.len(), 1);
    assert_eq!(guest.memory.file_at(second), None);
    // SAFETY: as above.
    assert_eq!(unsafe { guest.byte(first as usize + 3).read_volatile() }, 0);
    let _ = std::fs::remove_file(&place);
}

#[test]
fn pr7_a_program_that_reads_is_given_no_more_than_reading_on_linux() {
    let place = place("reads");
    let listener = UnixListener::bind(&place).unwrap();
    let guest = Guest::new(place.to_str().unwrap(), Some(Access::Read), 2);
    let host = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let pieces = lent::receive_pieces(&mut stream)
            .unwrap()
            .expect("memory comes first");
        assert_eq!(pieces.access(), Access::Read);
        // SAFETY: a new mapping anywhere; it is refused.
        let writable = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                PIECE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                pieces.file().as_raw_fd(),
                0,
            )
        };
        assert_eq!(writable, libc::MAP_FAILED, "the file only reads");
        let taken = pieces.map().unwrap();
        let mut said = [0; 1];
        stream.read_exact(&mut said).unwrap();
        // SAFETY: inside the memory taken.
        assert_eq!(unsafe { taken.as_ptr().add(11).read_volatile() }, 0x11);
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    guest.links.share(link, &[SHARED_PIECE], 5).unwrap();
    // SAFETY: the guest's page.
    unsafe { guest.byte(PIECE + 11).write_volatile(0x11) };
    guest.send(link, b"!");
    host.join().unwrap();
    guest.links.close(link);
    let _ = std::fs::remove_file(&place);
}

#[test]
fn pr7_a_program_that_takes_no_memory_is_given_none_on_linux() {
    let place = place("none");
    let listener = UnixListener::bind(&place).unwrap();
    let guest = Guest::new(place.to_str().unwrap(), None, 1);
    let host = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut said = [0; 5];
        stream.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"plain");
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    assert_eq!(guest.links.share(link, &[0], 1), Err(95));
    guest.send(link, b"plain");
    host.join().unwrap();
    guest.links.close(link);
    let _ = std::fs::remove_file(&place);
}
