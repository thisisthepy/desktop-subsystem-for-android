//! Memory a program of the guest makes for its connection to a program of the host in another
//! process: the program is given the pieces themselves, maps them, and nothing is copied.
#![cfg(windows)]

use dsx_kernel::links::lent::{self, Access, Head, Lent, TAKEN};
use dsx_kernel::links::{Keeper, Links, Program, BROKEN, BYTES, ENDED, MADE, SHARED_PIECE, SPACE};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, VirtualQuery, FILE_MAP_WRITE,
    MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY, PAGE_READWRITE,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};

const SOON: Duration = Duration::from_secs(10);
const PIECE: usize = SHARED_PIECE as usize;
const NOT_HERE: i32 = 95;
const BUSY: i32 = 16;

/// A piece of memory of the host's own, as each piece of the kernel's memory is, and the
/// kernel's view of it: the guest's pages.
struct Piece {
    section: HANDLE,
    view: *mut u8,
}

impl Piece {
    fn new() -> Self {
        // SAFETY: plain values; memory of the paging file of one piece's size.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PIECE as u32,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null());
        // SAFETY: the section made above.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PIECE) };
        assert!(!view.Value.is_null());
        Piece {
            section,
            view: view.Value.cast(),
        }
    }
}

impl Drop for Piece {
    fn drop(&mut self) {
        // SAFETY: the view and the handle are this value's own.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.view.cast(),
            });
            CloseHandle(self.section);
        }
    }
}

// SAFETY: raw memory and a handle that this test reaches through pointers it answers for.
unsafe impl Send for Piece {}
// SAFETY: as above.
unsafe impl Sync for Piece {}

/// The kernel's handles of what it lends, with word of when they go.
struct Watched {
    lent: Box<dyn Lent>,
    gone: Arc<AtomicBool>,
}

impl Lent for Watched {
    fn values(&self) -> &[u64] {
        self.lent.values()
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Release);
    }
}

/// The kernel's side, with its memory in pieces at places 0, `SHARED_PIECE`, and so on.
struct Guest {
    links: Links,
    raised: Receiver<()>,
    pieces: Arc<Vec<Piece>>,
    /// Whether the kernel's handles of what it lent last are gone.
    gone: Arc<AtomicBool>,
}

impl Guest {
    fn new(place: &str, memory: Option<Access>, pieces: usize) -> Self {
        let (raise, raised) = channel();
        let raise = Mutex::new(raise);
        let program = Program {
            name: "takes".to_owned(),
            place: place.to_owned(),
            keeper: Keeper::User,
            memory,
        };
        let pieces: Arc<Vec<Piece>> = Arc::new((0..pieces).map(|_| Piece::new()).collect());
        let gone = Arc::new(AtomicBool::new(false));
        let lend: lent::Lend = Box::new({
            let pieces = Arc::clone(&pieces);
            let gone = Arc::clone(&gone);
            move |at: &[u64], access| {
                let sections: Vec<usize> = at
                    .iter()
                    .map(|&at| pieces[(at / SHARED_PIECE) as usize].section as usize)
                    .collect();
                Ok(Box::new(Watched {
                    lent: lent::lend_sections(&sections, access)?,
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
            pieces,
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

    /// The guest's byte at `at` of the memory, through the kernel's own view of its pieces.
    fn byte(&self, at: usize) -> *mut u8 {
        // SAFETY: inside the piece's view, which lives as long as the guest.
        unsafe { self.pieces[at / PIECE].view.add(at % PIECE) }
    }

    /// The cookies the host let go of.
    fn let_go(&self) -> Vec<u64> {
        let mut cookies = [0; 8];
        let count = self.links.shares_gone(&mut cookies);
        cookies[..count].to_vec()
    }
}

fn place(name: &str) -> String {
    format!(r"\\.\pipe\dsx-lent-{name}-{}", std::process::id())
}

/// One pipe at `place`. The program behind it answers when it is called.
fn pipe(place: &str) -> impl FnOnce() -> File {
    let name: Vec<u16> = place.encode_utf16().chain([0]).collect();
    // SAFETY: the name ends with a zero.
    let pipe = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            4,
            4096,
            4096,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(pipe, INVALID_HANDLE_VALUE);
    // SAFETY: the handle is open and this file's alone.
    let file = unsafe { File::from_raw_handle(pipe) };
    move || {
        // SAFETY: the file's handle.
        let connected = unsafe { ConnectNamedPipe(file.as_raw_handle(), std::ptr::null_mut()) };
        // SAFETY: nothing was called since.
        assert!(connected != 0 || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED);
        file
    }
}

/// The protection of the page at `at` in this process.
fn protection(at: *const u8) -> u32 {
    // SAFETY: plain data, and zero is a valid value of it.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: any address may be asked about, and the buffer is of the size given.
    let read = unsafe { VirtualQuery(at.cast(), &mut info, std::mem::size_of_val(&info)) };
    assert_ne!(read, 0);
    info.Protect
}

#[test]
fn pr7_a_program_in_another_process_maps_the_guests_memory_without_a_copy() {
    let place = place("both");
    let answer = pipe(&place);
    let guest = Guest::new(&place, Some(Access::Write), 2);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        let head = Head::read(&mut pipe).unwrap().expect("memory comes first");
        assert_eq!(head.length, 2 * SHARED_PIECE);
        assert_eq!(head.access, Access::Write);
        assert_eq!(head.handles.len(), 2);
        let taken = lent::take(pipe.as_handle(), &head).unwrap();
        pipe.write_all(&TAKEN).unwrap();
        assert_eq!(taken.len(), 2 * PIECE);
        assert_eq!(protection(taken.as_ptr()), PAGE_READWRITE);
        // What the guest wrote is there, in its order, before the guest says so.
        let mut said = [0; 5];
        pipe.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"wrote");
        // SAFETY: inside the memory taken, which lives until the end of this thread.
        unsafe {
            assert_eq!(taken.as_ptr().add(3).read_volatile(), 0x33);
            assert_eq!(taken.as_ptr().add(PIECE + 7).read_volatile(), 0x77);
            taken.as_ptr().add(PIECE + 9).write_volatile(0x99);
        }
        pipe.write_all(b"done").unwrap();
        // The memory stays the program's after the connection ends.
        assert!(pipe.read(&mut [0]).map_or(true, |count| count == 0));
        // SAFETY: as above.
        assert_eq!(unsafe { taken.as_ptr().add(3).read_volatile() }, 0x33);
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    guest
        .links
        .share(link, &[SHARED_PIECE, 0], 41)
        .expect("a program that takes memory is given it");
    assert_eq!(guest.let_go(), [41], "the pieces are the program's own now");
    assert_eq!(
        guest.links.share(link, &[0], 42),
        Err(BUSY),
        "a connection has its memory once"
    );
    // SAFETY: the guest's pages, in the order it was given them: the second piece first.
    unsafe {
        guest.byte(PIECE + 3).write_volatile(0x33);
        guest.byte(7).write_volatile(0x77);
    }
    guest.send(link, b"wrote");
    assert_eq!(
        guest.receive(link, 4),
        b"done",
        "the program's word that it took the memory is the kernel's alone"
    );
    assert!(
        guest.gone.load(Ordering::Acquire),
        "the kernel's handles go once it was taken"
    );
    // SAFETY: as above.
    assert_eq!(unsafe { guest.byte(9).read_volatile() }, 0x99);
    guest.links.close(link);
    host.join().unwrap();
}

#[test]
fn pr7_a_program_that_reads_is_given_no_more_than_reading() {
    let place = place("reads");
    let answer = pipe(&place);
    let guest = Guest::new(&place, Some(Access::Read), 1);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        let head = Head::read(&mut pipe).unwrap().expect("memory comes first");
        assert_eq!(head.access, Access::Read);
        let taken = lent::take(pipe.as_handle(), &head).unwrap();
        pipe.write_all(&TAKEN).unwrap();
        assert_eq!(protection(taken.as_ptr()), PAGE_READONLY);
        let mut said = [0; 1];
        pipe.read_exact(&mut said).unwrap();
        // SAFETY: inside the memory taken.
        assert_eq!(unsafe { taken.as_ptr().add(11).read_volatile() }, 0x11);
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    guest.links.share(link, &[0], 5).unwrap();
    // SAFETY: the guest's page.
    unsafe { guest.byte(11).write_volatile(0x11) };
    guest.send(link, b"!");
    host.join().unwrap();
    guest.links.close(link);
}

#[test]
fn pr7_a_program_that_takes_no_memory_is_given_none() {
    let place = place("none");
    let answer = pipe(&place);
    let guest = Guest::new(&place, None, 1);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        let mut said = [0; 5];
        pipe.read_exact(&mut said).unwrap();
        // Nothing comes before what the guest sends.
        assert_eq!(&said, b"plain");
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    assert_eq!(guest.links.share(link, &[0], 1), Err(NOT_HERE));
    assert!(guest.let_go().is_empty());
    guest.send(link, b"plain");
    host.join().unwrap();
    guest.links.close(link);
}

#[test]
fn pr7_memory_comes_before_anything_else_or_not_at_all() {
    let place = place("late");
    let answer = pipe(&place);
    let guest = Guest::new(&place, Some(Access::Write), 1);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        assert_eq!(Head::read(&mut pipe).unwrap(), None, "no memory");
        let mut said = [0; 5];
        pipe.read_exact(&mut said).unwrap();
        assert_eq!(&said, b"first");
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    guest.send(link, b"first");
    assert_eq!(guest.links.share(link, &[0], 3), Err(BUSY));
    host.join().unwrap();
    guest.links.close(link);
}

#[test]
fn pr7_the_kernels_handles_go_when_the_program_ends_without_taking_them() {
    let place = place("leaves");
    let answer = pipe(&place);
    let guest = Guest::new(&place, Some(Access::Write), 1);
    let host = std::thread::spawn(move || {
        let mut pipe = answer();
        assert!(Head::read(&mut pipe).unwrap().is_some());
        // It ends without a word.
    });
    let link = guest.links.open(b"takes").unwrap();
    assert_eq!(guest.wait(link, MADE | ENDED) & (MADE | ENDED), MADE);
    guest.links.share(link, &[0], 9).unwrap();
    host.join().unwrap();
    assert_ne!(guest.wait(link, ENDED) & ENDED, 0);
    assert!(guest.gone.load(Ordering::Acquire));
    guest.links.close(link);
}

#[test]
fn pr7_a_head_says_no_more_memory_than_its_pieces_hold() {
    let head = Head {
        length: SHARED_PIECE + 1,
        access: Access::Read,
        handles: vec![4, 8],
        places: vec![0, 3 * SHARED_PIECE],
    };
    let bytes = head.encode();
    assert_eq!(Head::read(&mut bytes.as_slice()).unwrap(), Some(head));
    assert_eq!(Head::read(&mut Head::none().as_slice()).unwrap(), None);
    let mut more = Head {
        length: 3 * SHARED_PIECE,
        access: Access::Write,
        handles: vec![4, 8],
        places: vec![0, SHARED_PIECE],
    }
    .encode();
    assert!(Head::read(&mut more.as_slice()).is_err());
    more[..8].copy_from_slice(b"anything");
    assert!(
        Head::read(&mut more.as_slice()).is_err(),
        "not the kernel's head"
    );
}
