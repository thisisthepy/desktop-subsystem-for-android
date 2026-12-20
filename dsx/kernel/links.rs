//! Connections between a program of the guest and a program of the host.
//!
//! The guest's program asks its kernel for one by name, and has a stream socket. What it sends
//! is copied once, into the room this file keeps for the host to take it from, and what comes
//! is copied once out of such room: the kernel is in this process, so it is told where the
//! bytes are instead of being handed them. Nothing waits here. Whatever the host does for a
//! connection it does in its own time, and the kernel is told by an interrupt that there is
//! something to look at.
//!
//! A connection that leaves the computer is the same thing over a socket of the host's. The
//! guest's kernel has made no packet of it: the host's own network does all of that.
//!
//! How the host carries the bytes is its own (`links.mingw.rs`: a named pipe, and
//! `sockets.mingw.rs`; `links.posix.rs`: a Unix socket, and `sockets.posix.rs`). A program of
//! the host that runs in this process is reached without either ([`served`]).

use crate::datagrams::{Datagrams, Wanted};
use crate::echoes::{Asker, Came, Echoes, Request};
use crate::guard::{Guard, Peers};
use crate::listens::Listens;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::mem::MaybeUninit;
use std::net::{IpAddr, SocketAddr};
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

#[cfg(windows)]
#[path = "links.mingw.rs"]
pub(crate) mod host;
/// Opens a pipe of the host for this process's own use, as the guest's connections are opened.
#[cfg(windows)]
pub use host::open_own;
/// Says, for a program of the host, that it listens again ([`listens_name`]).
#[cfg(windows)]
pub use host::{listening_again, reach, Inside};
#[cfg(unix)]
#[path = "links.posix.rs"]
pub(crate) mod host;
/// Has the loop that carries the guest's connections say when a descriptor of this process's is
/// ready to be read, each time, with no thread of its own.
#[cfg(unix)]
pub use host::{hear, Hearing};
/// Opens a Unix socket of the host for this process's own use, as the guest's connections are
/// opened, and says, for a program of the host, that it listens again ([`listens_name`]) and,
/// over what that gives, when it has room again.
#[cfg(unix)]
pub use host::{listening_again, open_own, reach, Listening};
#[path = "lent.rs"]
pub mod lent;
#[path = "served.rs"]
pub mod served;
#[cfg(windows)]
#[path = "sockets.mingw.rs"]
pub(crate) mod sockets;
#[cfg(unix)]
#[path = "sockets.posix.rs"]
pub(crate) mod sockets;
#[cfg(not(any(windows, unix)))]
mod sockets {
    //! No guest process runs on these hosts yet, so there is no socket of one.
    use super::{Link, SocketAddr, UNREACHABLE};
    use std::sync::Arc;

    pub(super) fn connect(
        _: &Arc<Link>,
        _: usize,
        _: Option<SocketAddr>,
        _: SocketAddr,
    ) -> Result<(), i32> {
        Err(UNREACHABLE)
    }

    pub(super) fn accepted(_: &Arc<Link>, _: usize) -> Result<SocketAddr, i32> {
        Err(UNREACHABLE)
    }

    pub(super) fn close(_: usize) {}
}
#[cfg(not(any(windows, unix)))]
mod host {
    //! No guest process runs on these hosts yet, so nothing asks for a connection.
    use super::{Link, Program};
    use std::sync::Arc;

    pub(super) fn carry(link: &Arc<Link>, _: &Program, _: Option<&Returns>) {
        link.refused();
    }

    pub(super) fn over(_: usize) -> std::io::Result<Box<dyn super::Carrier>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Nothing serves the guest on these hosts, so nothing comes back either.
    pub(super) struct Returns;

    pub(super) fn returns(_: &Program, _: &Arc<super::Presence>) -> Option<Returns> {
        None
    }

    /// Nothing reaches the guest on these hosts.
    pub(super) struct Door;

    pub(super) fn door(
        _: usize,
        _: &str,
        _: super::Keeper,
        _: &Arc<super::Shared>,
    ) -> std::io::Result<Door> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// How many bytes wait in each direction at most.
pub const ROOM: usize = 64 * 1024;

/// What a connection is in now, for the kernel: its `HOSTED_LINK_*`.
pub const BYTES: u64 = 1;
/// More can be sent.
pub const SPACE: u64 = 2;
/// The host's program answered.
pub const MADE: u64 = 4;
/// Nothing comes after the bytes that wait.
pub const ENDED: u64 = 8;
/// What is sent goes nowhere.
pub const BROKEN: u64 = 16;

/// The kernel's error number for a program that did not say what it had to (`EPROTO`).
const PROTOCOL: i32 = 71;

/// The kernel's error number for a network that cannot be reached (`ENETUNREACH`).
#[cfg_attr(
    any(windows, unix),
    expect(dead_code, reason = "the host says why itself")
)]
const UNREACHABLE: i32 = 101;

/// What can be set of a connection that leaves the computer, as the kernel numbers it
/// (`HOSTED_SOCKET_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// Send small pieces at once, and do not wait to send them together.
    NoDelay(bool),
    /// Ask now and then whether the other side is still there, or never.
    KeepAlive(Option<KeepAlive>),
    /// Closing it breaks the connection off, and the other side sees it as broken.
    Reset,
    /// Datagrams go as they are or not at all, and never in pieces.
    Whole(bool),
    /// Datagrams may go to everybody on a network at once.
    Broadcast(bool),
    /// How datagrams to a group go.
    Group(Group),
}

/// When the other side of a quiet connection is asked whether it is still there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepAlive {
    /// After so many seconds in which nothing was heard of it.
    pub quiet: u32,
    /// Again after so many seconds without an answer.
    pub again: u32,
    /// It is gone when so many questions had no answer.
    pub questions: u32,
}

/// How datagrams to the groups of one kind of addresses go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Group {
    pub ipv6: bool,
    /// The host's number for the network they go out on, 0 for the one it chooses.
    pub network: u32,
    /// How many networks they cross at most.
    pub hops: u8,
    /// Whether the members on this computer get them too.
    pub here: bool,
}

/// Who runs a program of the host that the guest reaches. Anyone may have taken its place, so the
/// host is asked whose the place is before the guest has the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keeper {
    /// The user this process runs for.
    User,
    /// The host's own service, as whom no user's program can run.
    Service,
}

/// A program of the host that the guest can reach.
#[derive(Debug, Clone)]
pub struct Program {
    /// What the guest calls it.
    pub name: String,
    /// Where it answers: on Windows, the whole name of a named pipe.
    pub place: String,
    pub keeper: Keeper,
    /// Whether it takes memory the guest's program makes for a connection, and what it may do
    /// with it ([`lent`]). One that does hears the kernel first on each connection.
    pub memory: Option<lent::Access>,
}

/// A socket of the guest that programs of the host connect to through this process: each
/// connection that comes to its place is one to the guest's socket at `path`, which the kernel
/// makes itself. Nothing in this process or in the guest stands between the two and keeps what
/// goes over it.
///
/// Who may connect is the host's to say, and it says it of each connection: this process's user
/// and the host's own service, nobody else, and no program inside this process's container. A
/// connection that nobody makes costs nothing: no thread waits for one, and the host says when
/// one comes.
///
/// What goes over a connection to a stream socket of the guest are its bytes. A socket of the
/// guest that keeps its messages apart (a sequenced-packet socket) has each message go behind its
/// length in four bytes, lowest byte first, both ways.
///
/// What waits for a program of the host has a fixed size: the room this process keeps for the
/// connection ([`ROOM`]) and the guest's socket's own buffer. A connection that `drops` does not
/// hold the guest's program back once both are full: the oldest message that waits goes, and the
/// program of the host is told how many went in their place, before the next message it gets
/// ([`Taken::Dropped`]). It is driven by the guest's program sending and the host's program
/// taking, never by a clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// Where programs of the host find it. On Windows the name of a named pipe this process
    /// makes among its own (under `\\.\pipe\LOCAL\`), which a program outside reaches by the
    /// session and the container this process runs in (`Inside`); on Linux the path of a Unix
    /// socket this process makes.
    pub place: String,
    /// The guest's Unix socket, by its path in the guest.
    pub path: String,
    /// Whether messages the program of the host is not ready for are dropped rather than hold
    /// the guest's program back, for a socket that keeps its messages apart. A stream's bytes
    /// are never dropped.
    pub drops: bool,
    /// Who may connect. [`Keeper::User`]: the user this process runs for, and the host's
    /// service. [`Keeper::Service`]: the host's service alone, for a socket no user's program
    /// may reach by itself; the service connects and hands the connection on to whom it may.
    pub keeper: Keeper,
}

/// What follows a reach's path on the kernel program's command line when it drops
/// ([`Reach::argument`]).
const DROPS_SAID: &str = "drops";

/// What follows a reach's path on the kernel program's command line when only the host's
/// service may connect ([`Reach::argument`]).
const SERVICE_SAID: &str = "service";

impl Reach {
    /// How the kernel program's command line gives it: `<place>=<path>`, then `,drops` for one
    /// that drops and `,service` for one only the host's service may connect to.
    pub fn argument(&self) -> String {
        let mut said = format!("{}={}", self.place, self.path);
        if self.drops {
            said = format!("{said},{DROPS_SAID}");
        }
        if self.keeper == Keeper::Service {
            said = format!("{said},{SERVICE_SAID}");
        }
        said
    }

    /// The reach the kernel program's command line gives as `said` ([`Reach::argument`]).
    /// `None` when it names no place, no path from the guest's root, or something after the
    /// path that is not one of the above.
    pub fn from_argument(said: &str) -> Option<Reach> {
        let (place, rest) = said.split_once('=')?;
        let mut parts = rest.split(',');
        let path = parts.next()?;
        let mut reach = Reach {
            place: place.to_owned(),
            path: path.to_owned(),
            drops: false,
            keeper: Keeper::User,
        };
        for part in parts {
            match part {
                DROPS_SAID if !reach.drops => reach.drops = true,
                SERVICE_SAID if reach.keeper == Keeper::User => reach.keeper = Keeper::Service,
                _ => return None,
            }
        }
        (!place.is_empty() && path.starts_with('/')).then_some(reach)
    }
}

/// What a message's length takes before it, on a connection to a guest's socket that keeps its
/// messages apart.
const MESSAGE_HEAD: usize = 4;

/// The bit of a length that says it is no message's: the other bits count the messages that
/// were dropped there ([`Reach::drops`]).
const DROPPED: u32 = 1 << 31;

/// What came next from a guest's socket that keeps its messages apart ([`take_message`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// A message, which is where it was asked to be put.
    Message,
    /// This many messages were dropped here, because the program of the host did not take them
    /// in time ([`Reach::drops`]).
    Dropped(u32),
    /// The guest's program ended the connection between two messages.
    Ended,
}

/// Sends one message to a guest's socket that keeps its messages apart, behind its length
/// ([`Reach`]).
pub fn send_message(to: &mut impl io::Write, message: &[u8]) -> io::Result<()> {
    let length = u32::try_from(message.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    to.write_all(&length.to_le_bytes())?;
    to.write_all(message)?;
    to.flush()
}

/// Takes what comes next from a guest's socket that keeps its messages apart ([`Reach`]): a
/// message, put into `message` in place of what it held; how many messages were dropped there;
/// or the end, once the guest's program ended the connection between two messages. An error when
/// it ended in one, or when a message is longer than `most`.
pub fn take_message(
    from: &mut impl io::Read,
    message: &mut Vec<u8>,
    most: usize,
) -> io::Result<Taken> {
    let mut head = [0; MESSAGE_HEAD];
    let mut got = 0;
    while got < MESSAGE_HEAD {
        match from.read(&mut head[got..]) {
            Ok(0) if got == 0 => return Ok(Taken::Ended),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => got += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let head = u32::from_le_bytes(head);
    if head & DROPPED != 0 {
        return Ok(Taken::Dropped(head & !DROPPED));
    }
    let length = head as usize;
    if length > most {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a message of {length} bytes is longer than the {most} bytes expected"),
        ));
    }
    message.resize(length, 0);
    from.read_exact(message)?;
    Ok(Taken::Message)
}

/// What a program of the host that serves the guest at `place` is told to say it listens again
/// by: the last part of its place, with `.listens` after it. The kernel's process has a pipe of
/// that name among its own (on Windows, under `\\.\pipe\LOCAL\`), and the program opens it once
/// and closes it right after it has begun to listen, also when it started again. On Linux the
/// program keeps that connection for as long as it listens instead, and says over it when it has
/// room again for a connection that found its queue full. `None` for a place that has no last
/// part.
pub fn listens_name(place: &str) -> Option<String> {
    let last = place.rsplit(['\\', '/']).next()?;
    (!last.is_empty()).then(|| format!("{last}.listens"))
}

/// Whether a program of the host is there for the guest to connect to, as far as the host
/// knows, and how often it went away. The guest hears of each change by the same interrupt as
/// of its connections ([`Links::presence_news`]), and asks [`Links::presence`].
///
/// It goes away when a connection to it ends from its side, or when it took no connection: what
/// either says is news only while it says it of the program as it was when the connection
/// began. It is there again when it says it listens again, or when it took a connection.
pub(crate) struct Presence {
    /// Its place among the programs, as [`Links::name`] counts them.
    index: usize,
    links: Weak<Shared>,
    state: Mutex<PresenceState>,
}

struct PresenceState {
    /// How often it said it listens again.
    listened: u64,
    here: bool,
    /// How often it went away, also unseen: when it says it listens again while it was here.
    gone: u64,
}

impl Presence {
    fn state(&self) -> MutexGuard<'_, PresenceState> {
        self.state.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// What a connection that begins now goes by.
    fn listened(&self) -> u64 {
        self.state().listened
    }

    /// The program said it listens again.
    #[cfg_attr(
        not(any(windows, unix)),
        expect(
            dead_code,
            reason = "only a host with programs that serve the guest hears it"
        )
    )]
    pub(crate) fn listens(&self) {
        let mut state = self.state();
        state.listened += 1;
        // It started again while the guest still had it as there: the program it had is gone.
        if state.here {
            state.gone += 1;
        }
        state.here = true;
        drop(state);
        self.tell();
    }

    /// A connection to it was made.
    fn reached(&self) {
        let mut state = self.state();
        let was = std::mem::replace(&mut state.here, true);
        drop(state);
        if !was {
            self.tell();
        }
    }

    /// A connection that began when it had said it listens `listened` times ended from its side,
    /// or was not taken.
    fn lost(&self, listened: u64) {
        let mut state = self.state();
        if state.listened != listened || !state.here {
            return;
        }
        state.here = false;
        state.gone += 1;
        drop(state);
        self.tell();
    }

    /// How often it went away, times two, and 1 when it is there.
    fn word(&self) -> u64 {
        let state = self.state();
        state.gone << 1 | u64::from(state.here)
    }

    fn tell(&self) {
        if let Some(links) = self.links.upgrade() {
            links.changed(self.index);
        }
    }
}

/// Takes the bytes of one connection between this process's memory and the host. Each call
/// starts something, or says why not as the kernel's error number, 0 for none; [`Link::came`] or
/// [`Link::went`] then says once how it ended, from a thread of the host's, never from inside the
/// call. The memory is the connection's, which the carrier keeps until then.
trait Carrier: Send + Sync {
    fn read(&self, link: &Arc<Link>, to: *mut u8, room: usize) -> Result<(), i32>;
    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32>;
    /// Whether [`Carrier::read`] needs no memory, and only has [`Link::stirred`] called once
    /// there is something to [`Carrier::take`].
    fn watches(&self) -> bool {
        false
    }
    /// Takes what is there already, without waiting: so many bytes, 0 at the stream's end, or
    /// `None` when there is nothing after all.
    fn take(&self, _to: *mut u8, _room: usize) -> Result<Option<usize>, i32> {
        Ok(None)
    }
    /// Has what was started end soon.
    fn cancel(&self);
    /// Whether the other side may still take bytes when none come from it any more.
    fn one_way(&self) -> bool {
        false
    }
    /// Nothing more is written. Only for a carrier that goes on [`Carrier::one_way`].
    fn finish(&self) {}
    fn set(&self, _: Setting) {}
    /// The program's side, when the program runs in this process.
    fn served(&self) -> Option<&Arc<served::Pipe>> {
        None
    }
    /// The socket it is carried by, if it is one.
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only Windows asks a carrier for its socket")
    )]
    fn socket(&self) -> Option<usize> {
        None
    }
    /// Sends `file` with the next byte it writes, where the connection carries descriptors (a
    /// Unix socket). `false`, and the file closes, where it does not.
    #[cfg(unix)]
    fn attach(&self, _file: std::os::fd::OwnedFd) -> bool {
        false
    }
    /// The other side sees the end. Nothing that was started goes on.
    fn close(&self);
}

/// Bytes that wait, round and round in the same memory. The memory is there while bytes wait or
/// are being put: most connections of most programs are quiet nearly always.
#[derive(Default)]
struct Ring {
    bytes: Option<Box<[MaybeUninit<u8>]>>,
    from: usize,
    length: usize,
}

impl Ring {
    /// Gives the memory back if no bytes wait. Nobody may have a place in it.
    fn rest(&mut self) {
        if self.length == 0 {
            *self = Self::default();
        }
    }

    /// The first of the bytes that wait, as many as lie together.
    fn waiting(&mut self) -> (*mut u8, usize) {
        if self.length == 0 {
            return (ptr::null_mut(), 0);
        }
        let together = self.length.min(ROOM - self.from);
        (self.at(self.from), together)
    }

    /// Where the next bytes go, as much as lies together.
    fn space(&mut self) -> (*mut u8, usize) {
        let end = (self.from + self.length) % ROOM;
        let together = (ROOM - self.length).min(ROOM - end);
        (self.at(end), together)
    }

    fn at(&mut self, offset: usize) -> *mut u8 {
        let bytes = (self.bytes).get_or_insert_with(|| Box::new_uninit_slice(ROOM));
        // SAFETY: an offset into the memory.
        unsafe { bytes.as_mut_ptr().add(offset).cast() }
    }

    fn put(&mut self, count: usize) {
        self.length += count.min(ROOM - self.length);
    }

    fn take(&mut self, count: usize) {
        let count = count.min(self.length);
        self.from = (self.from + count) % ROOM;
        self.length -= count;
    }
}

struct State {
    out: Ring,
    back: Ring,
    reading: bool,
    writing: bool,
    /// The kernel has a place in `out` that it is putting bytes to.
    putting: bool,
    made: bool,
    /// What goes are messages behind their length in two bytes, over something that has no end for
    /// one direction alone: a message of no length says it ([`Links::finish`]).
    messages: bool,
    /// The guest's side sends nothing more.
    finish: bool,
    finished: bool,
    /// Why it ended, as the kernel's error number, when it did not end well. 0 when it did, or
    /// when the kernel has been told.
    error: i32,
    /// This side's address, of a connection that leaves the computer.
    here: Option<SocketAddr>,
    /// The guest's side is done: it ends once what it sent is on its way.
    over: bool,
    ended: bool,
    broken: bool,
    closed: bool,
    /// Its program was taken as gone for its end: once for each connection.
    lost: bool,
    /// What its program may do with memory it takes, when it takes any ([`lent`]).
    memory: Option<lent::Access>,
    /// What the kernel has said first to a program that takes memory.
    head: Head,
}

/// What the kernel has said first on a connection to a program that takes memory ([`lent`]).
enum Head {
    /// Nothing yet: the head comes before anything the guest sends.
    Owed,
    /// It said what it had to, or has nothing to say.
    Said,
    /// It named pieces, whose handles it keeps until the program says it took them: they close
    /// when this goes.
    Lent(#[expect(dead_code, reason = "held for its drop alone")] Box<dyn lent::Lent>),
}

impl State {
    fn fresh() -> Self {
        State {
            out: Ring::default(),
            back: Ring::default(),
            reading: false,
            writing: false,
            putting: false,
            made: false,
            messages: false,
            finish: false,
            finished: false,
            error: 0,
            here: None,
            over: false,
            ended: false,
            broken: false,
            closed: false,
            lost: false,
            memory: None,
            head: Head::Said,
        }
    }

    /// Whether the program's word that it took the memory is still to come.
    fn lent(&self) -> bool {
        matches!(self.head, Head::Lent(_))
    }

    /// Puts `bytes` to be sent before anything else, into an empty ring.
    fn put_first(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let (to, room) = self.out.space();
            let count = room.min(bytes.len());
            // SAFETY: room in the ring, which nobody else puts bytes to meanwhile.
            unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), to, count) };
            self.out.put(count);
            bytes = &bytes[count..];
        }
    }

    /// The head that says there is no memory, if it is still owed.
    fn say_none(&mut self) {
        if matches!(self.head, Head::Owed) {
            self.put_first(&lent::Head::none());
            self.head = Head::Said;
        }
    }

    /// `count` bytes came from the program, 0 for its end. A program that speaks before the
    /// guest's program made memory has the head that says there is none: the guest's program
    /// cannot make it any more.
    fn heard(&mut self, count: usize) {
        if count > 0 {
            self.say_none();
        }
        self.hear_taken();
    }

    /// Takes the program's word that it took the memory, which comes before anything it sends.
    /// The kernel's handles of the pieces go then. A program that says something else is done
    /// with: what it sends is not what the guest's program expects, and nothing of it reaches
    /// the guest.
    fn hear_taken(&mut self) {
        if !self.lent() {
            return;
        }
        if self.back.length < lent::TAKEN.len() {
            // A program that ended before it said so took nothing: nobody takes the handles now.
            if self.ended {
                self.head = Head::Said;
            }
            return;
        }
        let mut word = [0u8; 8];
        for (at, byte) in word.iter_mut().enumerate() {
            let place = (self.back.from + at) % ROOM;
            // SAFETY: a byte that came and was not taken.
            *byte = unsafe { self.back.at(place).read() };
        }
        self.head = Head::Said;
        if word == lent::TAKEN {
            self.back.take(word.len());
        } else {
            let all = self.back.length;
            self.back.take(all);
            self.ended = true;
            self.fail(PROTOCOL);
        }
    }

    /// Nothing sent goes anywhere any more.
    fn fail(&mut self, error: i32) {
        // What was cancelled because the guest is done is nobody's news.
        if !self.over && !self.broken {
            self.error = error;
        }
        self.broken = true;
    }
}

/// One connection.
struct Link {
    number: u64,
    links: Weak<Shared>,
    carrier: std::sync::OnceLock<Box<dyn Carrier>>,
    state: Mutex<State>,
    /// What a connection that a proxy of the guest's makes waits for, until it is carried.
    way: Option<Way>,
    /// The connection this one asks its way for ([`Way`]), which is told of what comes here.
    asker: Weak<Link>,
    /// The program of the host it goes to, and how often that program had said it listens again
    /// when it began.
    program: Option<(Arc<Presence>, u64)>,
}

/// A connection that goes where the beginning of what is sent over it says, as a proxy finds
/// out ([`Links::through`]). Another connection asks a program of the host for the way there and
/// gets a socket that goes it.
struct Way {
    /// The connection to the program that is asked, which no number names.
    asked: Mutex<Option<Arc<Link>>>,
    /// Makes a handle of this process's own of the program's socket.
    fetch: Fetch,
    /// What was set before there was a socket.
    settings: Mutex<Vec<Setting>>,
}

/// Has a handle of another program's be this process's own, or says why not.
pub type Fetch = Box<dyn Fn(usize) -> io::Result<usize> + Send + Sync>;

/// How long the beginning of what is sent to a proxy may be.
const LONGEST_HEAD: usize = 32 * 1024;

/// Where the beginning of a request ends, after its empty line.
fn end_of_head(bytes: &[u8]) -> Option<usize> {
    (bytes.windows(4).position(|four| four == b"\r\n\r\n")).map(|at| at + 4)
}

/// What the program of the host says of a way: the socket that goes there, or 0 for none, then
/// how many bytes of what to tell the guest's program follow.
const ANSWER_HEAD: usize = 12;

#[cfg_attr(
    not(any(windows, unix)),
    expect(dead_code, reason = "only a host that carries bytes says how it went")
)]
impl Link {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The host's program answered.
    fn answered(self: &Arc<Self>, carrier: Box<dyn Carrier>) {
        let _ = self.carrier.set(carrier);
        self.taken();
    }

    /// The host's program took the connection, whose carrier is set already.
    fn taken(self: &Arc<Self>) {
        if let Some((program, _)) = &self.program {
            program.reached();
        }
        self.reached(None);
    }

    /// The connection ended from the program's side, unless the guest's side was done already:
    /// the program is not there any more, as far as the host knows.
    fn lost(&self, state: &mut State) {
        if state.over || std::mem::replace(&mut state.lost, true) {
            return;
        }
        if let Some((program, listened)) = &self.program {
            program.lost(*listened);
        }
    }

    /// The other side answered, and this side's address is `here`.
    fn reached(self: &Arc<Self>, here: Option<SocketAddr>) {
        let mut state = self.state();
        state.made = true;
        state.writing = false;
        state.here = here;
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// There is no such program, or it takes no one, or the guest gave up waiting for it. A
    /// carrier that was set while it was waited for is closed.
    fn refused(self: &Arc<Self>) {
        let mut state = self.state();
        state.writing = false;
        state.ended = true;
        state.broken = true;
        self.lost(&mut state);
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// The other side of a connection that leaves the computer did not answer.
    fn unreached(self: &Arc<Self>, error: i32) {
        let mut state = self.state();
        state.writing = false;
        state.ended = true;
        state.broken = true;
        state.error = error;
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// What [`Carrier::read`] or [`Carrier::write`] started did not end well, and nothing goes
    /// either way any more.
    fn failed(self: &Arc<Self>, reads: bool, error: i32) {
        let mut state = self.state();
        if reads {
            state.reading = false;
        } else {
            state.writing = false;
        }
        state.fail(error);
        self.lost(&mut state);
        let other = if reads { state.writing } else { state.reading };
        state.ended = true;
        if let Some(carrier) = self.carrier.get().filter(|_| other) {
            carrier.cancel();
        }
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// What [`Carrier::read`] started ended: so many bytes are there, 0 for the stream's end.
    fn came(self: &Arc<Self>, count: usize) {
        let mut state = self.state();
        state.reading = false;
        state.back.put(count);
        if count == 0 {
            state.ended = true;
            state.broken |= !(self.carrier.get()).is_some_and(|carrier| carrier.one_way());
            self.lost(&mut state);
        }
        state.heard(count);
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// There is something to take for a carrier that only [`Carrier::watches`].
    fn stirred(self: &Arc<Self>) {
        let mut state = self.state();
        state.reading = false;
        let (to, room) = state.back.space();
        match self
            .carrier
            .get()
            .map_or(Ok(None), |carrier| carrier.take(to, room))
        {
            Ok(None) => {}
            Ok(Some(0)) => {
                state.ended = true;
                state.heard(0);
            }
            Ok(Some(count)) => {
                state.back.put(count);
                state.heard(count);
            }
            Err(error) => {
                drop(state);
                return self.failed(true, error);
            }
        }
        self.go_on(&mut state);
        drop(state);
        self.tell();
    }

    /// What [`Carrier::write`] started ended: so many bytes went, 0 when none can any more.
    fn went(self: &Arc<Self>, count: usize) {
        let mut state = self.state();
        state.writing = false;
        let was_full = state.out.length == ROOM;
        state.out.take(count);
        if count == 0 {
            state.broken = true;
            self.lost(&mut state);
        }
        let broken = state.broken;
        self.go_on(&mut state);
        drop(state);
        if was_full || broken {
            self.tell();
        }
    }

    /// Starts what there is to do for the connection as it is now.
    fn go_on(self: &Arc<Self>, state: &mut State) {
        let Some(carrier) = self.carrier.get() else {
            return self.ask_way(state);
        };
        // Nothing is carried yet, and to write is to wait for the other side's answer.
        if !state.made && !state.broken {
            if state.over {
                carrier.cancel();
            }
            return;
        }
        if !state.broken && !state.writing && state.out.length > 0 {
            let (from, length) = state.out.waiting();
            match carrier.write(self, from, length) {
                Ok(()) => state.writing = true,
                Err(error) => state.fail(error),
            }
        }
        let all_went = !state.writing && (state.broken || state.out.length == 0);
        // A program that was named pieces may still take them: the kernel's handles stay, and
        // so does the connection, until it says it did or ends.
        if state.over && all_went && !(state.ended && state.broken) && !state.lent() {
            state.ended = true;
            state.broken = true;
            carrier.cancel();
        }
        if state.finish && all_went && !state.broken && !state.finished {
            state.finished = true;
            carrier.finish();
        }
        if !state.ended && !state.reading && state.back.length < ROOM && carrier.watches() {
            // What the program queued while nobody read is taken now: it does not wait for the
            // program's next frame to say so.
            let (to, room) = state.back.space();
            match carrier.take(to, room) {
                Ok(None) => {}
                Ok(Some(0)) => state.ended = true,
                Ok(Some(count)) => {
                    state.back.put(count);
                    state.heard(count);
                    // Only the kernel's news, which takes no connection's state.
                    if let Some(links) = self.links.upgrade() {
                        links.tell(self.number);
                    }
                }
                Err(error) => {
                    state.ended = true;
                    state.fail(error);
                }
            }
        }
        if !state.ended && !state.reading && state.back.length < ROOM {
            let (to, room) = if carrier.watches() {
                (ptr::null_mut(), 0)
            } else {
                state.back.space()
            };
            match carrier.read(self, to, room) {
                Ok(()) => state.reading = true,
                Err(error) => {
                    state.ended = true;
                    state.fail(error);
                }
            }
        }
        // However it ended from the program's side: also when a read or a write could not even
        // begin, because the program had let go of the pipe already.
        if state.ended || state.broken {
            self.lost(state);
            // Nobody takes the pieces any more.
            if state.lent() {
                state.head = Head::Said;
            }
        }
        if state.ended && state.broken && !state.reading && !state.writing && !state.closed {
            state.closed = true;
            carrier.close();
        }
        if !state.reading || carrier.watches() {
            state.back.rest();
        }
        if !state.writing && !state.putting {
            state.out.rest();
        }
    }

    /// Has the kernel look at the connection again, or the connection this one asks for.
    fn tell(&self) {
        if let Some(asker) = self.asker.upgrade() {
            return asker.answered_way(self);
        }
        if let Some(links) = self.links.upgrade() {
            links.tell(self.number);
        }
    }

    /// The whole of what is sent, as far as it lies in the ring.
    fn sent_bytes(state: &mut State) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(state.out.length);
        let (from, length) = state.out.waiting();
        // SAFETY: the bytes that wait, which only the kernel puts and nothing takes meanwhile.
        bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(from, length) });
        if length < state.out.length {
            let rest = state.out.length - length;
            // SAFETY: as above: what wraps around lies from the ring's beginning.
            bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(state.out.at(0), rest) });
        }
        bytes
    }

    /// Asks the way once the beginning of the request is there. Whether it was asked or there is
    /// nothing to ask.
    fn ask_way(self: &Arc<Self>, state: &mut State) {
        let Some(way) = &self.way else {
            return;
        };
        let asked = way
            .asked
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .clone();
        let Some(asked) = asked else {
            return;
        };
        if state.over {
            *way.asked.lock().unwrap_or_else(|held| held.into_inner()) = None;
            let mut theirs = asked.state();
            theirs.over = true;
            asked.go_on(&mut theirs);
            return;
        }
        if state.out.length == 0 || state.ended {
            return;
        }
        let bytes = Self::sent_bytes(state);
        let Some(end) = end_of_head(&bytes).filter(|end| *end <= LONGEST_HEAD) else {
            // What no proxy would read, or the rest of which never comes.
            if bytes.len() > LONGEST_HEAD || state.finish {
                state.ended = true;
                state.broken = true;
            }
            return;
        };
        let mut theirs = asked.state();
        if theirs.out.length != 0 || theirs.finish {
            return;
        }
        let question = [&(end as u32).to_le_bytes()[..], &bytes[..end]].concat();
        let (to, _) = theirs.out.space();
        // SAFETY: an empty ring has room for all of it, and only this puts bytes there.
        unsafe { ptr::copy_nonoverlapping(question.as_ptr(), to, question.len()) };
        theirs.out.put(question.len());
        theirs.finish = true;
        asked.go_on(&mut theirs);
        state.out.take(end);
    }

    /// The program of the host said something of the way, over `asked`.
    fn answered_way(self: &Arc<Self>, asked: &Link) {
        let Some(way) = &self.way else {
            return;
        };
        let answer = {
            let mut theirs = asked.state();
            let (from, length) = theirs.back.waiting();
            // SAFETY: the bytes that came, which stay until they are taken. An answer is no
            // longer than the ring, so it lies together.
            let bytes = if length == 0 {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(from, length) }.to_vec()
            };
            let length = (bytes.get(8..ANSWER_HEAD))
                .and_then(|it| it.try_into().ok())
                .map(|it| u32::from_le_bytes(it) as usize);
            match length {
                Some(length) if bytes.len() >= ANSWER_HEAD + length => {
                    let socket = bytes[..8].try_into().map_or(0, u64::from_le_bytes);
                    Some((socket as usize, bytes[ANSWER_HEAD..][..length].to_vec()))
                }
                // What does not fit in the ring is no answer, and neither is an end before one.
                Some(length) if ANSWER_HEAD + length > ROOM => Some((0, Vec::new())),
                _ if theirs.ended => Some((0, Vec::new())),
                _ => None,
            }
        };
        let Some((socket, mut told)) = answer else {
            return;
        };
        let Some(asked) = (way.asked.lock())
            .unwrap_or_else(|held| held.into_inner())
            .take()
        else {
            return;
        };
        if socket == 0 && told.is_empty() {
            told = b"HTTP/1.1 502 Bad Gateway
Connection: close
Content-Length: 0

"
            .to_vec();
        }
        let gone = {
            let mut state = self.state();
            told.truncate(ROOM - state.back.length);
            for byte in told {
                let (to, _) = state.back.space();
                // SAFETY: there is room for it, and nothing else puts bytes there.
                unsafe { to.write(byte) };
                state.back.put(1);
            }
            state.over
        };
        let carried = if socket == 0 || gone {
            false
        } else {
            match (way.fetch)(socket) {
                Ok(socket) => sockets::accepted(self, socket).is_ok(),
                Err(_) => false,
            }
        };
        let mut state = self.state();
        if carried {
            // The program spoke to the guest's own address, which stays its side's.
            state.here = None;
            let settings =
                std::mem::take(&mut *way.settings.lock().unwrap_or_else(|held| held.into_inner()));
            if let Some(carrier) = self.carrier.get() {
                for setting in settings {
                    carrier.set(setting);
                }
            }
        } else {
            state.ended = true;
            state.broken = true;
        }
        self.go_on(&mut state);
        drop(state);
        // The program of the host lets go of its socket once this side has let go of the pipe.
        let mut theirs = asked.state();
        theirs.over = true;
        theirs.broken = true;
        asked.go_on(&mut theirs);
        drop(theirs);
        self.tell();
    }
}

pub(crate) struct Shared {
    open: Mutex<(u64, BTreeMap<u64, Arc<Link>>)>,
    news: Mutex<BTreeSet<u64>>,
    /// What the kernel knows memory it shared by, of memory the host has let go of.
    gone: Mutex<Vec<u64>>,
    /// The programs whose [`Presence`] changed since the kernel last asked, a bit for each by its
    /// place; the last bit also stands for those after it.
    changed: Mutex<u64>,
    /// The connections that came to the guest's sockets ([`Reach`]) since the kernel last asked:
    /// each one's number, and the socket's place among them.
    reached: Mutex<std::collections::VecDeque<(u64, u64)>>,
    raise: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn open(&self) -> MutexGuard<'_, (u64, BTreeMap<u64, Arc<Link>>)> {
        self.open.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// A number no connection had.
    pub(crate) fn number(&self) -> u64 {
        let mut open = self.open();
        open.0 += 1;
        open.0
    }

    /// Has the kernel look at the connection `number`.
    pub(crate) fn tell(&self, number: u64) {
        self.news().insert(number);
        (self.raise)();
    }

    fn news(&self) -> MutexGuard<'_, BTreeSet<u64>> {
        self.news.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn gone(&self) -> MutexGuard<'_, Vec<u64>> {
        self.gone.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// The host has let go of the memory the kernel knows by `cookie`.
    pub(crate) fn let_go(&self, cookie: u64) {
        self.gone().push(cookie);
        (self.raise)();
    }

    /// A program of the host connected to the guest's socket `index` ([`Reach`]), over
    /// `carrier`: the connection is made from this side, and the kernel connects it to the
    /// guest's socket once it hears of it ([`Links::reached`]).
    #[cfg_attr(
        not(any(windows, unix)),
        expect(
            dead_code,
            reason = "only a host with programs that reach the guest has them"
        )
    )]
    fn reached(self: &Arc<Self>, index: usize, carrier: Box<dyn Carrier>) {
        let link = Arc::new(Link {
            number: self.number(),
            links: Arc::downgrade(self),
            carrier: std::sync::OnceLock::new(),
            state: Mutex::new(State::fresh()),
            way: None,
            asker: Weak::new(),
            program: None,
        });
        self.open().1.insert(link.number, link.clone());
        (self.reached.lock())
            .unwrap_or_else(|held| held.into_inner())
            .push_back((link.number, index as u64));
        // What the program sends waits from here on, and the kernel is told.
        link.answered(carrier);
    }

    /// The program at `index` is there again, or went away.
    fn changed(&self, index: usize) {
        *self.changed.lock().unwrap_or_else(|held| held.into_inner()) |= 1 << index.min(63);
        (self.raise)();
    }
}

/// Shows pieces of the kernel's memory, each a place in it that is a multiple of
/// [`SHARED_PIECE`], side by side in this process.
pub type Gather =
    Box<dyn Fn(&[u64]) -> io::Result<Box<dyn dsx_transport::SharedMemory>> + Send + Sync>;

/// How many bytes each piece of memory the kernel shares has.
pub const SHARED_PIECE: u64 = 64 * 1024;

/// The connections of one kernel.
pub struct Links {
    programs: Vec<Program>,
    served: Vec<served::Served>,
    gather: Option<Gather>,
    /// Gives the pieces of memory the guest makes to programs of the host in other processes.
    lend: Option<lent::Lend>,
    shared: Arc<Shared>,
    datagrams: Datagrams,
    /// Keeps the guest from the host's own services, where this process does.
    guard: Option<Guard>,
    echoes: Echoes,
    listens: Listens,
    /// Whether each of `programs` is there, by the same place.
    presences: Vec<Arc<Presence>>,
    /// What hears each of `programs` say that it listens again, by the same place, for those the
    /// host can hear.
    returns: Vec<Option<host::Returns>>,
    /// The guest's sockets that programs of the host connect to.
    reaches: Vec<Reach>,
    /// What takes the connections to each of `reaches`, by the same place, for those the host
    /// could make a place for.
    doors: Vec<Option<host::Door>>,
}

impl Links {
    /// `raise` is called, on any thread, when [`Links::news`] or [`Links::presence_news`] has
    /// something.
    pub fn new(programs: &[Program], raise: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            open: Mutex::default(),
            news: Mutex::default(),
            gone: Mutex::default(),
            changed: Mutex::default(),
            reached: Mutex::default(),
            raise: Box::new(raise),
        });
        let presences: Vec<_> = (0..programs.len())
            .map(|index| {
                Arc::new(Presence {
                    index,
                    links: Arc::downgrade(&shared),
                    // Taken as there until a connection says otherwise: it may have listened
                    // before the kernel started.
                    state: Mutex::new(PresenceState {
                        listened: 0,
                        here: true,
                        gone: 0,
                    }),
                })
            })
            .collect();
        let returns = (programs.iter().zip(&presences))
            .map(|(program, presence)| host::returns(program, presence))
            .collect();
        Self {
            programs: programs.to_vec(),
            served: Vec::new(),
            gather: None,
            lend: None,
            shared,
            datagrams: Datagrams::default(),
            guard: None,
            echoes: Echoes::default(),
            listens: Listens::default(),
            presences,
            returns,
            reaches: Vec::new(),
            doors: Vec::new(),
        }
    }

    /// With the guest's sockets that programs of the host connect to, by name ([`Reach`]). One
    /// whose place the host cannot make is said why of and left out: nobody reaches it.
    pub fn with_reaches(mut self, reaches: &[Reach]) -> Self {
        self.doors = (reaches.iter().enumerate())
            .map(|(index, reach)| {
                match host::door(index, &reach.place, reach.keeper, &self.shared) {
                    Ok(door) => Some(door),
                    Err(why) => {
                        eprintln!(
                            "programs of the host cannot reach the guest's {} at {}: {why}",
                            reach.path, reach.place
                        );
                        None
                    }
                }
            })
            .collect();
        self.reaches = reaches.to_vec();
        self
    }

    /// The path in the guest of the guest's socket `index`, counted from 0 as they were given
    /// ([`Links::with_reaches`]).
    pub fn reach_path(&self, index: usize) -> Option<&str> {
        self.reaches.get(index).map(|reach| reach.path.as_str())
    }

    /// Whether the connections to the guest's socket `index` drop messages rather than hold the
    /// guest's program back ([`Reach::drops`]). False for one that is not there.
    pub fn reach_drops(&self, index: usize) -> bool {
        self.reaches.get(index).is_some_and(|reach| reach.drops)
    }

    /// Takes the connections that came to the guest's sockets, as many as fit: each one's number
    /// in `links`, and its socket's place in `places`, counted as [`Links::reach_path`] counts.
    /// How many. The connection is made from the host's side, and what its program sent waits
    /// already; it ends when the kernel closes it, as any other.
    pub fn reached(&self, links: &mut [u64], places: &mut [u64]) -> usize {
        let mut reached = (self.shared.reached.lock()).unwrap_or_else(|held| held.into_inner());
        let mut count = 0;
        for (link, place) in links.iter_mut().zip(places.iter_mut()) {
            let Some((number, index)) = reached.pop_front() else {
                break;
            };
            (*link, *place) = (number, index);
            count += 1;
        }
        count
    }

    /// Whether the host's program `index` is there, counted as [`Links::name`] counts: bit 0 is
    /// set while the host takes it as listening, and the bits above count how often it went
    /// away. A program that runs in this process is always there.
    pub fn presence(&self, index: usize) -> u64 {
        self.presences
            .get(index)
            .map_or(1, |presence| presence.word())
    }

    /// Takes which programs' [`Links::presence`] changed since this was last asked: a bit for
    /// each by its place, the last bit for all from there on.
    pub fn presence_news(&self) -> u64 {
        std::mem::take(
            &mut *self
                .shared
                .changed
                .lock()
                .unwrap_or_else(|held| held.into_inner()),
        )
    }

    /// With the programs of the host in this process that the guest can reach as well, after
    /// the others. Memory the guest shares with one is shown by `gather`.
    pub fn with_served(mut self, served: &[served::Served], gather: Option<Gather>) -> Self {
        self.served = served.to_vec();
        self.gather = gather;
        self
    }

    /// With memory the guest makes given, by `lend`, to the programs of the host that take it
    /// ([`Program::memory`]).
    pub fn with_lending(mut self, lend: Option<lent::Lend>) -> Self {
        self.lend = lend;
        self
    }

    /// With `guard` asked before each connection and each datagram: what is to go to the host's
    /// own services is refused, and nothing of it reaches the host.
    pub fn with_guard(mut self, guard: Guard) -> Self {
        self.datagrams.guard = Some(guard.clone());
        self.guard = Some(guard);
        self
    }

    /// What the guest calls the host's program `index`, counted from 0.
    pub fn name(&self, index: usize) -> Option<&str> {
        let mut names = (self.programs.iter().map(|program| program.name.as_str()))
            .chain(self.served.iter().map(|served| served.name.as_str()));
        names.nth(index)
    }

    /// Begins a connection to the host's program of that name, and returns its number. Its state
    /// says [`MADE`] when the program answered, and [`ENDED`] without it when none did.
    pub fn open(&self, name: &[u8]) -> io::Result<u64> {
        if let Some(served) = (self.served.iter()).find(|known| known.name.as_bytes() == name) {
            let link = self.begin();
            if !served.open() {
                link.refused();
                return Ok(link.number);
            }
            let pipe = served::Pipe::new(&link);
            link.answered(Box::new(served::ServedCarrier(Arc::clone(&pipe))));
            // A program that stopped taking connections meanwhile has ended this one.
            served.hand(pipe);
            return Ok(link.number);
        }
        let index = (self.programs.iter())
            .position(|known| known.name.as_bytes() == name)
            .ok_or(io::ErrorKind::NotFound)?;
        let presence = &self.presences[index];
        let link = self.begin_for(None, Some((presence.clone(), presence.listened())));
        if let Some(access) = self.programs[index].memory {
            let mut state = link.state();
            state.memory = Some(access);
            state.head = Head::Owed;
        }
        host::carry(&link, &self.programs[index], self.returns[index].as_ref());
        Ok(link.number)
    }

    /// A connection to whoever has the other end of the host's `pipe`, which is this function's to
    /// close. It is [`MADE`] already. What goes over it are messages behind their length in two
    /// bytes, and one of no length is the last.
    pub fn over(&self, pipe: usize) -> io::Result<u64> {
        let carrier = host::over(pipe)?;
        let link = self.begin();
        link.state().messages = true;
        link.answered(carrier);
        Ok(link.number)
    }

    fn begin(&self) -> Arc<Link> {
        self.begin_for(None, None)
    }

    fn begin_for(&self, way: Option<Way>, program: Option<(Arc<Presence>, u64)>) -> Arc<Link> {
        let link = Arc::new(Link {
            number: self.shared.number(),
            links: Arc::downgrade(&self.shared),
            carrier: std::sync::OnceLock::new(),
            state: Mutex::new(State::fresh()),
            way,
            asker: Weak::new(),
            program,
        });
        self.shared.open().1.insert(link.number, link.clone());
        link
    }

    /// A connection to a proxy that this process is for the guest's program: once the beginning
    /// of a request is sent, a program of the host is asked over `pipe`, which is this function's
    /// to close, for the way where it goes. It gives a socket of its own, which `fetch` has be
    /// this process's, and says what the guest's program is told first. The connection is that
    /// socket's from then on, and ends after what is told when there is none. It is [`MADE`]
    /// already.
    ///
    /// What goes over the pipe is the request's beginning behind its length in four bytes, and
    /// back the socket's handle in the program, in eight, the length of what is told, in four,
    /// and that. Numbers are written lowest byte first.
    pub fn through(&self, pipe: usize, fetch: Fetch) -> io::Result<u64> {
        let carrier = host::over(pipe)?;
        let way = Way {
            asked: Mutex::new(None),
            fetch,
            settings: Mutex::new(Vec::new()),
        };
        let link = self.begin_for(Some(way), None);
        let asked = Arc::new(Link {
            number: 0,
            links: Weak::new(),
            carrier: std::sync::OnceLock::new(),
            state: Mutex::new(State::fresh()),
            way: None,
            asker: Arc::downgrade(&link),
            program: None,
        });
        if let Some(way) = &link.way {
            *way.asked.lock().unwrap_or_else(|held| held.into_inner()) = Some(asked.clone());
        }
        link.state().made = true;
        asked.answered(carrier);
        Ok(link.number)
    }

    /// Begins a TCP connection to `to`, from the address `from` if one is asked for, with the
    /// host's `socket`, and returns its number, or the kernel's error number. The socket is this
    /// function's to close. The state says [`MADE`] when the other side answered, and [`ENDED`]
    /// without it when it did not, with [`Links::error`].
    pub fn connect(
        &self,
        socket: usize,
        from: Option<SocketAddr>,
        to: SocketAddr,
    ) -> Result<u64, i32> {
        if let Some(guard) = &self.guard {
            // It heard from nobody: it makes one connection, and has made none.
            if let Err(refused) = guard.check(to, &Peers::default()) {
                sockets::close(socket);
                return Err(refused);
            }
        }
        let link = self.begin();
        sockets::connect(&link, socket, from, to)
            .map(|()| link.number)
            .inspect_err(|_| {
                self.shared.open().1.remove(&link.number);
            })
    }

    /// Has the host's `socket` be at `at`, where nobody else is then, and returns a number as for
    /// a connection. With port 0 the host chooses one; [`Links::here`] says. With `ipv6_alone` an
    /// address that stands for all is not for IPv4 as well. The socket is this function's to
    /// close.
    pub fn bind(&self, socket: usize, at: SocketAddr, ipv6_alone: bool) -> Result<u64, i32> {
        self.listens.bind(&self.shared, socket, at, ipv6_alone)
    }

    /// Whether the sockets given to [`Links::listen`] and [`Links::accept`] for `place` are to be
    /// for IPv6. `None` when there is no such place.
    pub fn ipv6(&self, place: u64) -> Option<bool> {
        self.listens.ipv6(place)
    }

    /// Whether [`Links::listen`] and [`Links::accept`] take a socket for who comes next, made
    /// before by the guest process that listens. A host that makes the socket of who came itself
    /// takes none, and nothing is made for it.
    pub fn takes_sockets_for_listens(&self) -> bool {
        Listens::given()
    }

    /// Others can connect to `place` from now on, of whom the host keeps `backlog`. The first one
    /// gets the host's `socket`, which is this function's to close, or one the host makes when it
    /// takes none ([`Links::takes_sockets_for_listens`]).
    pub fn listen(&self, place: u64, socket: Option<usize>, backlog: i32) -> Result<(), i32> {
        let listens = self.listens.listen(place, backlog);
        // Without a socket given, it is closed.
        self.listens.provide(place, socket).and(listens)
    }

    /// The connection of who came to `place`, and whose it is. The next one gets the host's
    /// `socket`, which is this function's to close, as for [`Links::listen`].
    /// [`crate::listens::AGAIN`] when nobody came, which the state says by [`BYTES`], and
    /// [`crate::listens::WENT`] when they left again.
    pub fn accept(&self, place: u64, socket: Option<usize>) -> Result<(u64, SocketAddr), i32> {
        let came = self.listens.take(place);
        // What is wrong with it is heard of when the next one is asked for.
        let _ = self.listens.provide(place, socket);
        let link = self.begin();
        came.and_then(|came| sockets::accepted(&link, came))
            .map(|peer| (link.number, peer))
            .inspect_err(|_| {
                self.shared.open().1.remove(&link.number);
            })
    }

    /// Has the host's `socket` send and take datagrams at `at`, and returns a number as for a
    /// connection. The host chooses the port when `at` has none, or when it has given that one
    /// away and the socket is not `wanted` with that one alone; [`Links::here`] says. The socket
    /// is this function's to close.
    pub fn datagrams(&self, socket: usize, at: SocketAddr, wanted: Wanted) -> Result<u64, i32> {
        self.datagrams.open(&self.shared, socket, at, wanted)
    }

    /// Datagrams come from `to` alone and go there when no one else is named. `None`: from
    /// anyone again.
    pub fn peer(&self, link: u64, to: Option<SocketAddr>) -> Result<(), i32> {
        self.datagrams.peer(link, to)
    }

    /// Sends one datagram, or says why not as the kernel's error number:
    /// [`crate::datagrams::AGAIN`] while the host takes no more. The state says [`SPACE`] when
    /// it does.
    pub fn send(&self, link: u64, to: Option<SocketAddr>, bytes: &[u8]) -> Result<(), i32> {
        self.datagrams.send(link, to, bytes)
    }

    /// The socket for datagrams hears what is sent to `group` on the host's network of that number
    /// from here on, or not any more.
    pub fn group(&self, link: u64, group: IpAddr, network: u32, join: bool) -> Result<(), i32> {
        self.datagrams.group(link, group, network, join)
    }

    /// Takes the next datagram: how long it is and whose. [`crate::datagrams::AGAIN`] when there
    /// is none. Only who heard that is told of the next.
    pub fn receive(&self, link: u64, to: &mut [u8]) -> Result<(usize, SocketAddr), i32> {
        self.datagrams.receive(link, to)
    }

    /// Has the host send echo requests of ICMP with `asker` (see [`crate::echoes::asker`]),
    /// and returns a number as for a connection.
    pub fn echoes(&self, asker: Box<dyn Asker>) -> u64 {
        self.echoes.open(&self.shared, asker)
    }

    /// Sends one echo request with these bytes after its header, or says why not as the
    /// kernel's error number. `open` gives another handle of the host's for the socket's
    /// requests, when there is to be one (see [`Asker`]).
    pub fn echo(
        &self,
        link: u64,
        request: &Request,
        bytes: &[u8],
        open: &mut dyn FnMut() -> Result<Box<dyn Asker>, i32>,
    ) -> Result<(), i32> {
        self.echoes.send(link, request, bytes, open)
    }

    /// Takes what came back for a request next. [`crate::echoes::AGAIN`] when nothing is there.
    /// Only who heard that is told of the next.
    pub fn echoed(&self, link: u64) -> Result<Came, i32> {
        self.echoes.receive(link)
    }

    /// Why the connection ended when it did not end well, as the kernel's error number, and 0
    /// from then on.
    pub fn error(&self, link: u64) -> i32 {
        self.link(link)
            .map_or(0, |link| std::mem::take(&mut link.state().error))
    }

    /// This side's address of a connection that leaves the computer, once it is made.
    pub fn here(&self, link: u64) -> Option<SocketAddr> {
        match self.link(link) {
            Some(link) => link.state().here,
            None => (self.datagrams.here(link)).or_else(|| self.listens.here(link)),
        }
    }

    /// How many bytes came and were not taken, and how many were sent and have not gone.
    pub fn counts(&self, link: u64) -> (usize, usize) {
        self.link(link).map_or((0, 0), |link| {
            let state = link.state();
            (state.back.length, state.out.length)
        })
    }

    pub fn set(&self, link: u64, setting: Setting) {
        match self.link(link) {
            Some(link) => match (link.carrier.get(), &link.way) {
                (Some(carrier), _) => carrier.set(setting),
                (None, Some(way)) => (way.settings.lock())
                    .unwrap_or_else(|held| held.into_inner())
                    .push(setting),
                (None, None) => {}
            },
            None => self.datagrams.set(link, setting),
        }
    }

    /// The guest's side sends nothing more, and still takes what comes. The other side sees the
    /// end after what was sent.
    pub fn finish(&self, link: u64) {
        if let Some(link) = self.link(link) {
            let mut state = link.state();
            if state.messages && !state.finish && state.out.length + 2 <= ROOM {
                for _ in 0..2 {
                    let (end, _) = state.out.space();
                    // SAFETY: there is room for it, and only this puts bytes now.
                    unsafe { end.write(0) };
                    state.out.put(1);
                }
            }
            state.finish = true;
            link.go_on(&mut state);
        }
    }

    fn link(&self, link: u64) -> Option<Arc<Link>> {
        self.shared.open().1.get(&link).cloned()
    }

    /// [`BYTES`], [`SPACE`], [`MADE`], [`ENDED`] and [`BROKEN`], those that hold.
    pub fn state(&self, link: u64) -> u64 {
        let Some(link) = self.link(link) else {
            return match self.listens.ipv6(link) {
                Some(_) => self.listens.state(link),
                None if self.echoes.has(link) => MADE | SPACE,
                None => self.datagrams.state(link),
            };
        };
        let state = link.state();
        [
            // What comes before the program's word that it took the memory is the kernel's.
            (state.back.length > 0 && !state.lent(), BYTES),
            (state.out.length < ROOM, SPACE),
            (state.made, MADE),
            (state.ended, ENDED),
            (state.broken, BROKEN),
        ]
        .into_iter()
        .filter_map(|(holds, bit)| holds.then_some(bit))
        .sum()
    }

    /// Where to put bytes to be sent, and how many. Where there is room, [`Links::sent`] says
    /// how many were put, also when it is none; until then nobody else touches that memory.
    pub fn space(&self, link: u64) -> (*mut u8, usize) {
        (self.link(link)).map_or((ptr::null_mut(), 0), |link| {
            let mut state = link.state();
            // The program hears from the kernel before anything the guest sends.
            state.say_none();
            if state.out.length == ROOM {
                return (ptr::null_mut(), 0);
            }
            state.putting = true;
            state.out.space()
        })
    }

    pub fn sent(&self, link: u64, count: usize) {
        if let Some(link) = self.link(link) {
            let mut state = link.state();
            state.putting = false;
            state.out.put(count);
            link.go_on(&mut state);
        }
    }

    /// Where bytes that came are, and how many. They stay until [`Links::taken`].
    pub fn waiting(&self, link: u64) -> (*const u8, usize) {
        (self.link(link)).map_or((ptr::null(), 0), |link| {
            let mut state = link.state();
            if state.lent() {
                return (ptr::null(), 0);
            }
            let (at, length) = state.back.waiting();
            (at.cast_const(), length)
        })
    }

    pub fn taken(&self, link: u64, count: usize) {
        if let Some(link) = self.link(link) {
            let mut state = link.state();
            state.back.take(count);
            link.go_on(&mut state);
        }
    }

    /// The guest's side sends nothing more and takes nothing more. What it sent still goes, and
    /// then the host's program sees the end.
    pub fn end(&self, link: u64) {
        if let Some(link) = self.link(link) {
            let mut state = link.state();
            state.over = true;
            link.go_on(&mut state);
        }
    }

    /// As [`Links::end`], and the number means nothing any more.
    pub fn close(&self, link: u64) {
        self.end(link);
        self.datagrams.close(link);
        self.echoes.close(link);
        self.listens.close(link);
        self.shared.open().1.remove(&link);
        self.shared.news().remove(&link);
    }

    /// Has the host show the memory the guest made for connection `link`, pieces of the kernel's
    /// memory at `pieces`, to the program that serves it. Until the host says it has let go of
    /// them ([`Links::shares_gone`], which then gives `cookie`), they are the host's.
    ///
    /// A program in this process maps them, and lets go once it and the connection both have. A
    /// program in another process that takes memory ([`Program::memory`]) is given the pieces
    /// themselves ([`lent`]), and keeps them for as long as it wants: the kernel's pages are the
    /// host's no longer than this call. Or the kernel's error number: `EOPNOTSUPP` for a program
    /// that takes no memory, `EBUSY` for a connection that has memory already, or that has sent
    /// or heard something, to or from a program in another process.
    pub fn share(&self, link: u64, pieces: &[u64], cookie: u64) -> Result<(), i32> {
        const NOT_HERE: i32 = 95;
        const OUT_OF_MEMORY: i32 = 12;
        const BUSY: i32 = 16;
        const INVALID: i32 = 22;
        let link = self.link(link).ok_or(NOT_HERE)?;
        let Some(pipe) = (link.carrier.get()).and_then(|carrier| carrier.served()) else {
            let lend = self.lend.as_ref().ok_or(NOT_HERE)?;
            let mut state = link.state();
            let access = state.memory.ok_or(NOT_HERE)?;
            if !matches!(state.head, Head::Owed) {
                return Err(BUSY);
            }
            if pieces.is_empty() || pieces.len() > lent::MOST_PIECES {
                return Err(INVALID);
            }
            let lent = lend(pieces, access).map_err(|_| OUT_OF_MEMORY)?;
            // Where the pieces are one file, the file goes with the head's first byte.
            #[cfg(unix)]
            if let Some(file) = lent.file() {
                let file = file.try_clone_to_owned().map_err(|_| OUT_OF_MEMORY)?;
                if !(link.carrier.get()).is_some_and(|carrier| carrier.attach(file)) {
                    return Err(NOT_HERE);
                }
            }
            let head = lent::Head {
                length: pieces.len() as u64 * SHARED_PIECE,
                access,
                handles: lent.values().to_vec(),
                places: pieces.to_vec(),
            };
            state.put_first(&head.encode());
            state.head = Head::Lent(lent);
            link.go_on(&mut state);
            drop(state);
            // The pages are the program's own pieces now: the kernel may have them back once the
            // guest's program lets go of its mapping too.
            self.shared.let_go(cookie);
            return Ok(());
        };
        let gather = self.gather.as_ref().ok_or(NOT_HERE)?;
        // A connection that has memory already, or has ended, is refused before anything is
        // mapped for it.
        pipe.may_share()?;
        let memory = gather(pieces).map_err(|_| OUT_OF_MEMORY)?;
        let region = served::Region::new(memory, cookie, Arc::downgrade(&self.shared));
        pipe.share(region)
    }

    /// Takes what the kernel knows memory by that the host has let go of, as much as fits; how
    /// much.
    pub fn shares_gone(&self, cookies: &mut [u64]) -> usize {
        let mut gone = self.shared.gone();
        let count = gone.len().min(cookies.len());
        for (slot, cookie) in cookies.iter_mut().zip(gone.drain(..count)) {
            *slot = cookie;
        }
        count
    }

    /// Takes the numbers of connections to look at again, as many as fit; how many.
    pub fn news(&self, links: &mut [u64]) -> usize {
        let mut news = self.shared.news();
        let mut count = 0;
        for slot in links {
            let Some(link) = news.pop_first() else { break };
            *slot = link;
            count += 1;
        }
        count
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        // Nobody else comes in.
        self.doors.clear();
        // The guest is gone, so nobody takes what comes or waits for what went.
        let open = std::mem::take(&mut self.shared.open().1);
        for link in open.into_values() {
            let mut state = link.state();
            state.over = true;
            state.broken = true;
            link.go_on(&mut state);
            if let Some(carrier) = link.carrier.get() {
                carrier.cancel();
            }
            drop(state);
            let asked = (link.way.as_ref()).and_then(|way| {
                (way.asked.lock())
                    .unwrap_or_else(|held| held.into_inner())
                    .take()
            });
            if let Some(asked) = asked {
                let mut theirs = asked.state();
                theirs.over = true;
                theirs.broken = true;
                asked.go_on(&mut theirs);
                if let Some(carrier) = asked.carrier.get() {
                    carrier.cancel();
                }
            }
        }
    }
}
