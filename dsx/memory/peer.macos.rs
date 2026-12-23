//! Another process on macOS: the guest process meets the kernel's process once, over Mach, and
//! each hands the other the memory entries the two share.
//!
//! Descriptors reach a process the kernel's process starts at fixed numbers, but memory entries
//! are Mach ports, which only a Mach message carries. The kernel's process checks in a name of
//! its own with the host's bootstrap server, `org.thisisthepy.dsx.kernel.<its process id>`, and
//! one thread of it waits on that name for as long as it runs. A guest process looks the name of
//! its parent up, sends its own pages' entry with a port to answer on, and is answered with the
//! entries of the pool. The host stamps every message with the sender's process id, and only a
//! process the kernel's process started and expects is answered: any other is dropped unanswered.
//!
//! The kernel's process maps the guest process's own entry once, to read and write the pages the
//! process keeps of its own ([`Peer::read`], [`Peer::write`]). The pages are the process's: it
//! made the entry, and the host counts them in its footprint, not the kernel's.

use crate::mach::{self, Port};
use std::collections::HashMap;
use std::io::{Error, ErrorKind, Result};
use std::process::Child;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

const KERN_SUCCESS: i32 = 0;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;
const MACH_MSG_TYPE_MOVE_SEND_ONCE: u32 = 18;
const MACH_MSG_TYPE_COPY_SEND: u32 = 19;
const MACH_MSG_TYPE_MAKE_SEND_ONCE: u32 = 21;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_SEND_MSG: i32 = 0x1;
const MACH_RCV_MSG: i32 = 0x2;
/// The host adds who sent a message (`MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) |
/// MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)`).
const AUDIT_TRAILER: i32 = 3 << 24;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_MSG_OOL_PORTS_DESCRIPTOR: u8 = 2;
/// What a guest process's message is, and what the answer is.
const ASK: i32 = 0x6473_7801;
const ANSWER: i32 = 0x6473_7802;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    bits: u32,
    size: u32,
    remote: Port,
    local: Port,
    voucher: Port,
    id: i32,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct PortDescriptor {
    name: Port,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    kind: u8,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct PortsDescriptor {
    address: *mut Port,
    deallocate: u8,
    copy: u8,
    disposition: u8,
    kind: u8,
    count: u32,
}

/// What a guest process sends: its own pages' entry.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Ask {
    header: Header,
    count: u32,
    own: PortDescriptor,
}

/// What the kernel's process answers: the pool's entries.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Answer {
    header: Header,
    count: u32,
    entries: PortsDescriptor,
}

/// Who sent a message, as the host stamps it (`mach_msg_audit_trailer_t`).
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Trailer {
    kind: u32,
    size: u32,
    sequence: u32,
    sender: [u32; 2],
    audit: [u32; 8],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Asked {
    ask: Ask,
    trailer: Trailer,
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Answered {
    answer: Answer,
    trailer: Trailer,
}

extern "C" {
    static mach_task_self_: Port;
    static bootstrap_port: Port;
    fn bootstrap_check_in(bootstrap: Port, name: *const libc::c_char, service: *mut Port) -> i32;
    fn bootstrap_look_up(bootstrap: Port, name: *const libc::c_char, service: *mut Port) -> i32;
    fn mach_msg(
        message: *mut Header,
        option: i32,
        send_size: u32,
        receive_limit: u32,
        receive_name: Port,
        timeout: u32,
        notify: Port,
    ) -> i32;
    fn mach_port_allocate(task: Port, right: u32, name: *mut Port) -> i32;
    fn mach_port_mod_refs(task: Port, name: Port, right: u32, delta: i32) -> i32;
    fn mach_vm_deallocate(task: Port, address: u64, size: u64) -> i32;
}

fn task() -> Port {
    // SAFETY: the host sets the word before the program runs and never changes it.
    unsafe { mach_task_self_ }
}

fn failed(call: &str, code: i32) -> Error {
    Error::other(format!("{call} failed with Mach error {code:#x}"))
}

/// The name the kernel's process with the process id `pid` waits on.
fn name_of(pid: u32) -> std::ffi::CString {
    std::ffi::CString::new(format!("org.thisisthepy.dsx.kernel.{pid}")).expect("no zero byte")
}

/// The pages a guest process keeps of its own, as the kernel's process maps them.
struct Own {
    base: usize,
    len: u64,
}

// SAFETY: the mapping is only read and written through copies, and it stays while this lives.
unsafe impl Send for Own {}
// SAFETY: as above.
unsafe impl Sync for Own {}

impl Drop for Own {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `Meeting::serve`, which nothing reaches after this.
        unsafe { libc::munmap(self.base as *mut _, self.len as usize) };
    }
}

/// What the kernel's process expects of a guest process it started.
struct Expected {
    /// The pool's entries, to answer with.
    entries: Vec<Port>,
    len: u64,
    own: Arc<OnceLock<Own>>,
}

/// The kernel's side of the meetings: the processes it expects, and those that asked before it
/// knew their process id (a process may be quicker than its parent's return from starting it).
#[derive(Default)]
struct Waiting {
    expected: HashMap<u32, Expected>,
    early: HashMap<u32, (Port, Port)>,
}

struct Meeting {
    waiting: Mutex<Waiting>,
}

impl Meeting {
    /// The meetings of this process, from its first guest process on: the name is checked in,
    /// and a thread waits on it.
    fn here() -> Result<&'static Meeting> {
        static HERE: OnceLock<std::result::Result<&'static Meeting, String>> = OnceLock::new();
        HERE.get_or_init(|| {
            let mut service: Port = 0;
            let name = name_of(std::process::id());
            // SAFETY: a name that ends in zero; the call makes a receive right of this task's.
            let code = unsafe { bootstrap_check_in(bootstrap_port, name.as_ptr(), &mut service) };
            if code != KERN_SUCCESS {
                return Err(format!("bootstrap_check_in failed with error {code:#x}"));
            }
            let meeting: &'static Meeting = Box::leak(Box::new(Meeting {
                waiting: Mutex::default(),
            }));
            std::thread::Builder::new()
                .name("guest process meetings".into())
                .spawn(move || meeting.serve(service))
                .map_err(|error| error.to_string())?;
            Ok(meeting)
        })
        .as_ref()
        .copied()
        .map_err(|why| Error::other(why.clone()))
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for messages on `service` for as long as the process runs.
    fn serve(&self, service: Port) -> ! {
        loop {
            let mut asked = Asked::default();
            // SAFETY: a buffer as large as said; the host fills it with one message.
            let code = unsafe {
                mach_msg(
                    &mut asked.ask.header,
                    MACH_RCV_MSG | AUDIT_TRAILER,
                    0,
                    size_of::<Asked>() as u32,
                    service,
                    0,
                    0,
                )
            };
            if code != KERN_SUCCESS {
                continue;
            }
            let Asked { ask, trailer } = asked;
            let header = ask.header;
            let own = ask.own.name;
            let well_formed = header.id == ASK
                && header.bits & MACH_MSGH_BITS_COMPLEX != 0
                && { ask.count } == 1
                && ask.own.kind == MACH_MSG_PORT_DESCRIPTOR;
            if !well_formed {
                drop_ports(header.remote, own);
                continue;
            }
            let pid = trailer.audit[5];
            let mut waiting = self.waiting();
            match waiting.expected.remove(&pid) {
                Some(expected) => {
                    drop(waiting);
                    answer(header.remote, own, expected);
                }
                // Only a child of this process is kept for later: whatever else asks is not
                // one this process started.
                None if child_of_this(pid) => {
                    if let Some((reply, own)) = waiting.early.insert(pid, (header.remote, own)) {
                        drop_ports(reply, own);
                    }
                }
                None => drop_ports(header.remote, own),
            }
        }
    }
}

/// Whether the process pid is a child of this one.
fn child_of_this(pid: u32) -> bool {
    // SAFETY: zeros are a record of nothing, which the call fills.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: a record of the size said.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::from_mut(&mut info).cast(),
            size,
        )
    };
    got == size && info.pbi_ppid == std::process::id()
}

/// Lets go of the rights a message carried that is not answered.
fn drop_ports(reply: Port, own: Port) {
    for port in [reply, own] {
        if port != 0 {
            mach::release(port);
        }
    }
}

/// Maps the process's `own` entry and answers on `reply` with the pool's entries.
fn answer(reply: Port, own: Port, expected: Expected) {
    let len = expected.len.next_multiple_of(mach::host_page());
    match mach::map_anywhere(own, 0, len, mach::VM_PROT_READ | mach::VM_PROT_WRITE) {
        Ok(base) => {
            let _ = expected.own.set(Own {
                base: base as usize,
                len,
            });
        }
        Err(error) => eprintln!("a guest process's own pages cannot be reached: {error}"),
    }
    mach::release(own);
    let mut message = Answer {
        header: Header {
            bits: MACH_MSG_TYPE_MOVE_SEND_ONCE | MACH_MSGH_BITS_COMPLEX,
            size: size_of::<Answer>() as u32,
            remote: reply,
            local: 0,
            voucher: 0,
            id: ANSWER,
        },
        count: 1,
        entries: PortsDescriptor {
            address: expected.entries.as_ptr().cast_mut(),
            deallocate: 0,
            copy: 0,
            disposition: MACH_MSG_TYPE_COPY_SEND as u8,
            kind: MACH_MSG_OOL_PORTS_DESCRIPTOR,
            count: expected.entries.len() as u32,
        },
    };
    // SAFETY: a whole message; the entries stay while the call copies them.
    let code = unsafe {
        mach_msg(
            &mut message.header,
            MACH_SEND_MSG,
            size_of::<Answer>() as u32,
            0,
            0,
            0,
            0,
        )
    };
    if code != KERN_SUCCESS {
        mach::release(reply);
    }
}

pub(crate) struct Peer {
    pid: u32,
    own: Arc<OnceLock<Own>>,
}

impl Peer {
    /// Expects `child` to meet this process, and answers it with `entries`, the entries of a
    /// pool of `len` bytes, when it does.
    pub(crate) fn meet(child: &Child, entries: &[Port], len: u64) -> Result<Self> {
        let meeting = Meeting::here()?;
        let pid = child.id();
        let own = Arc::new(OnceLock::new());
        let expected = Expected {
            entries: entries.to_vec(),
            len,
            own: own.clone(),
        };
        let mut waiting = meeting.waiting();
        match waiting.early.remove(&pid) {
            Some((reply, theirs)) => {
                drop(waiting);
                answer(reply, theirs, expected);
            }
            None => {
                waiting.expected.insert(pid, expected);
            }
        }
        Ok(Self { pid, own })
    }

    pub(crate) fn fetch(&self, _handle: usize) -> Result<usize> {
        Err(ErrorKind::Unsupported.into())
    }

    fn reach(&self, address: u64, len: usize) -> Result<*mut u8> {
        let own = self.own.get().ok_or_else(|| {
            Error::new(
                ErrorKind::NotConnected,
                "the process has not met the kernel yet",
            )
        })?;
        let end = address.checked_add(len as u64);
        if end.is_none_or(|end| end > own.len) {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "part of the memory was not there",
            ));
        }
        Ok((own.base + address as usize) as *mut u8)
    }

    pub(crate) fn read(&self, address: u64, into: &mut [u8]) -> Result<()> {
        let from = self.reach(address, into.len())?;
        // SAFETY: inside the mapping, which stays while this lives.
        unsafe { std::ptr::copy_nonoverlapping(from, into.as_mut_ptr(), into.len()) };
        Ok(())
    }

    pub(crate) fn write(&self, address: u64, bytes: &[u8]) -> Result<()> {
        let to = self.reach(address, bytes.len())?;
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        Ok(())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if let Ok(meeting) = Meeting::here() {
            let mut waiting = meeting.waiting();
            waiting.expected.remove(&self.pid);
            if let Some((reply, own)) = waiting.early.remove(&self.pid) {
                drop_ports(reply, own);
            }
        }
    }
}

/// A guest process's side: meets the kernel's process that started this one, hands it `own`, the
/// entry of this process's own pages, and returns the entries of the pool.
pub fn meet(own: Port) -> Result<Vec<Port>> {
    // SAFETY: a plain query.
    let parent = unsafe { libc::getppid() } as u32;
    let name = name_of(parent);
    let mut service: Port = 0;
    // SAFETY: a name that ends in zero; the call makes a send right of this task's.
    let code = unsafe { bootstrap_look_up(bootstrap_port, name.as_ptr(), &mut service) };
    if code != KERN_SUCCESS {
        return Err(failed("bootstrap_look_up", code));
    }
    let mut reply: Port = 0;
    // SAFETY: the call makes a receive right of this task's.
    let code = unsafe { mach_port_allocate(task(), MACH_PORT_RIGHT_RECEIVE, &mut reply) };
    if code != KERN_SUCCESS {
        mach::release(service);
        return Err(failed("mach_port_allocate", code));
    }
    let mut ask = Ask {
        header: Header {
            bits: MACH_MSG_TYPE_COPY_SEND
                | (MACH_MSG_TYPE_MAKE_SEND_ONCE << 8)
                | MACH_MSGH_BITS_COMPLEX,
            size: size_of::<Ask>() as u32,
            remote: service,
            local: reply,
            voucher: 0,
            id: ASK,
        },
        count: 1,
        own: PortDescriptor {
            name: own,
            pad1: 0,
            pad2: 0,
            disposition: MACH_MSG_TYPE_COPY_SEND as u8,
            kind: MACH_MSG_PORT_DESCRIPTOR,
        },
    };
    // SAFETY: a whole message, then a buffer as large as said for the answer.
    let sent = unsafe {
        mach_msg(
            &mut ask.header,
            MACH_SEND_MSG,
            size_of::<Ask>() as u32,
            0,
            0,
            0,
            0,
        )
    };
    mach::release(service);
    let close_reply = || {
        // SAFETY: the receive right made above, which nothing else uses.
        unsafe { mach_port_mod_refs(task(), reply, MACH_PORT_RIGHT_RECEIVE, -1) };
    };
    if sent != KERN_SUCCESS {
        close_reply();
        return Err(failed("mach_msg", sent));
    }
    let mut answered = Answered {
        answer: Answer {
            header: Header::default(),
            count: 0,
            entries: PortsDescriptor {
                address: std::ptr::null_mut(),
                deallocate: 0,
                copy: 0,
                disposition: 0,
                kind: 0,
                count: 0,
            },
        },
        trailer: Trailer::default(),
    };
    // SAFETY: as above. The kernel's process answers once, or is gone and the right dies with it.
    let received = unsafe {
        mach_msg(
            &mut answered.answer.header,
            MACH_RCV_MSG,
            0,
            size_of::<Answered>() as u32,
            reply,
            0,
            0,
        )
    };
    close_reply();
    if received != KERN_SUCCESS {
        return Err(failed("mach_msg", received));
    }
    let answer = answered.answer;
    let descriptor = answer.entries;
    if answer.header.id != ANSWER
        || { answer.count } != 1
        || descriptor.kind != MACH_MSG_OOL_PORTS_DESCRIPTOR
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "the kernel's process answered with something other than the pool",
        ));
    }
    let count = descriptor.count as usize;
    let address = descriptor.address;
    // SAFETY: the host put `count` names there, in memory of this process's that it allocated.
    let entries = unsafe { std::slice::from_raw_parts(address, count) }.to_vec();
    // SAFETY: the host's allocation, read above and not after.
    unsafe { mach_vm_deallocate(task(), address as u64, (count * size_of::<Port>()) as u64) };
    Ok(entries)
}
