//! The echo requests of ICMP that a guest's program sends, as `ping` does.
//!
//! The host gives a program without privileges no socket for ICMP, but it sends an echo request
//! for any program and says what came back for it. So the guest's kernel says what a request
//! carries, and the program's own host process sends it ([`serve`]): to the host it is that
//! program that sends it. Windows' handle for echo requests is that process's alone, so the
//! kernel's process hands it each request over a pipe, and hears back over the same pipe
//! ([`asker`]). Linux and macOS give such a program a socket for ICMP, which can be handed over, so
//! there the kernel's process sends with the socket that the program's process made. What came back
//! waits here until the kernel takes it, and the kernel is told when there is something, once it
//! asked in vain.

use crate::links::Shared;
use std::collections::{BTreeMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

#[cfg(windows)]
#[path = "echoes.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "echoes.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "echoes.macos.rs"]
mod host;
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod host {
    //! No guest process runs on these hosts yet, so there is no process to send requests.
    use super::Asker;

    pub(super) fn asker(_: usize, _: bool) -> Result<Box<dyn Asker>, i32> {
        Err(super::UNREACHABLE)
    }

    pub(super) fn serve(_: bool) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// The kernel's error number for a network that cannot be reached (`ENETUNREACH`).
#[cfg_attr(
    any(windows, target_os = "linux", target_os = "macos"),
    expect(dead_code, reason = "the host says why itself")
)]
const UNREACHABLE: i32 = 101;
/// The kernel's error number for what cannot be done without waiting (`EAGAIN`).
pub const AGAIN: i32 = 11;
/// The kernel's error number for a socket that is not there (`EBADF`).
const GONE: i32 = 9;

/// The most bytes of options that an IPv4 header has.
pub const OPTIONS: usize = 40;

/// One echo request, as the kernel says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// Where it goes. The port means nothing.
    pub to: SocketAddr,
    /// The request's number, as the program gave it, which its answer has too.
    pub sequence: u16,
    /// How many networks it may cross.
    pub hops: u8,
    /// The type of service (IPv4) or the traffic class (IPv6).
    pub tos: u8,
    /// It goes whole or not at all.
    pub whole: bool,
    /// The options of IPv4 it goes with, as its header has them: the first `options_length`
    /// bytes. IPv6 has none for it.
    pub options: [u8; OPTIONS],
    pub options_length: usize,
    /// How many bytes the requests of its socket that wait for their answers may keep: the
    /// socket's send buffer, as its program set it. When they keep that much, the oldest are
    /// given up on.
    pub room: usize,
}

/// What came back for a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Came {
    /// Who answered, or who told of the error. The port means nothing.
    pub from: SocketAddr,
    /// Where the request went.
    pub to: SocketAddr,
    pub sequence: u16,
    /// How many networks the answer could still have crossed, 0 when the host does not say.
    pub hops: u8,
    pub what: What,
    /// The options of IPv4 the answer came with, as its header has them.
    pub options: Vec<u8>,
    /// What the answer brought back.
    pub bytes: Vec<u8>,
}

/// An answer, or an error that another computer told of, as ICMP of the request's kind numbers
/// them (ICMPv6 for IPv6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Reply,
    Error {
        kind: u8,
        code: u8,
        /// What the error says more: the size that fits, or 0.
        info: u32,
    },
}

impl What {
    /// The ICMP type of an echo reply, for IPv6 or IPv4.
    pub fn reply_kind(ipv6: bool) -> u8 {
        if ipv6 {
            129
        } else {
            0
        }
    }
}

/// The host's side of a socket's echo requests: one handle of the host's, whose requests end
/// together when it is closed. A socket has one or a few: requests go out with the newest, and
/// closing the oldest is how the room that requests keep while they wait is given back.
pub trait Asker: Send + Sync {
    /// How many bytes a request with `length` bytes after its header keeps while it waits.
    fn room(&self, length: usize) -> usize;
    /// Sends the request with `bytes` after its header. `answer` is given what came back, or
    /// nothing, once the host is done with the request: also when this is closed meanwhile.
    fn send(&self, request: &Request, bytes: &[u8], answer: Answer) -> Result<(), i32>;
    /// Ends every request that still waits, and the handle.
    fn close(&self);
    /// Whether nothing can be sent with it any more, as when the process that sent its
    /// requests ended while the socket lives on in another.
    fn ended(&self) -> bool {
        false
    }
}

/// Where what came back for one request goes. Dropped without [`Answer::give`], nothing came.
pub struct Answer(Option<Box<dyn FnOnce(Option<Came>) + Send>>);

impl Answer {
    /// An answer that `give` takes, once: what came back, or nothing.
    pub fn to(give: impl FnOnce(Option<Came>) + Send + 'static) -> Self {
        Self(Some(Box::new(give)))
    }

    /// This came back for the request, if anything did.
    pub fn give(mut self, came: Option<Came>) {
        if let Some(give) = self.0.take() {
            give(came);
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(give) = self.0.take() {
            give(None);
        }
    }
}

/// A handle of the host's for a socket's requests, and the room its waiting requests keep.
struct Generation {
    number: u64,
    asker: Arc<dyn Asker>,
    waiting: usize,
}

struct State {
    came: VecDeque<Came>,
    /// The kernel asked in vain, and is to be told of what comes next.
    watching: bool,
    /// The handles whose requests may still be answered, the newest last.
    live: VecDeque<Generation>,
    next: u64,
    over: bool,
}

/// One socket's requests.
struct Place {
    number: u64,
    links: Weak<Shared>,
    state: Mutex<State>,
}

impl Place {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn add(&self, asker: Arc<dyn Asker>) {
        let mut state = self.state();
        let number = state.next;
        state.next += 1;
        state.live.push_back(Generation {
            number,
            asker,
            waiting: 0,
        });
    }

    /// Sends the request. A ping socket of the kernel's own keeps nothing of a request once it
    /// went, and takes an answer whenever it comes; here a request keeps room until its answer
    /// comes. So when the room that the socket's send buffer gives (`request.room`) is used up,
    /// the oldest requests are given up on, by closing the handle they went with, and sending
    /// never fails for it. Once the newest handle's requests keep half of that room, the next
    /// go with a new handle, from `open`, so that there is an older one to close.
    fn send(
        self: &Arc<Self>,
        request: &Request,
        bytes: &[u8],
        open: &mut dyn FnMut() -> Result<Box<dyn Asker>, i32>,
    ) -> Result<(), i32> {
        let half = (request.room / 2).max(1);
        let ended: Vec<Generation>;
        let fresh = {
            let mut state = self.state();
            if state.over {
                return Err(GONE);
            }
            // Requests go on with a handle of the process that sends now. Those that ended go
            // once this is let go of, as anything they still give back takes it.
            let live = std::mem::take(&mut state.live);
            let (gone, live): (Vec<_>, Vec<_>) = live.into_iter().partition(|it| it.asker.ended());
            ended = gone;
            state.live = live.into();
            state
                .live
                .back()
                .is_none_or(|newest| newest.waiting >= half)
        };
        drop(ended);
        if fresh {
            self.add(Arc::from(open()?));
        }
        let mut retired = Vec::new();
        let (answer, asker) = {
            let mut state = self.state();
            let newest = state.live.back().ok_or(GONE)?;
            let room = newest.asker.room(bytes.len());
            let kept = |state: &State| state.live.iter().map(|it| it.waiting).sum::<usize>();
            while state.live.len() > 1 && kept(&state) + room > request.room {
                retired.extend(state.live.pop_front().map(|oldest| oldest.asker));
            }
            let newest = state.live.back_mut().ok_or(GONE)?;
            newest.waiting += room;
            let (place, generation) = (self.clone(), newest.number);
            let answer = Answer::to(move |came| place.answered(generation, room, came));
            (answer, newest.asker.clone())
        };
        // Their requests end with them, and give their room back as they do.
        for asker in retired {
            asker.close();
        }
        asker.send(request, bytes, answer)
    }

    /// The request that waited with `room` bytes on the handle `generation` waits no more,
    /// and this came back for it, if anything did.
    fn answered(&self, generation: u64, room: usize, came: Option<Came>) {
        let mut state = self.state();
        if let Some(it) = state.live.iter_mut().find(|it| it.number == generation) {
            it.waiting -= room;
        }
        let Some(came) = came.filter(|_| !state.over) else {
            return;
        };
        state.came.push_back(came);
        if std::mem::take(&mut state.watching) {
            drop(state);
            if let Some(links) = self.links.upgrade() {
                links.tell(self.number);
            }
        }
    }
}

/// The host's side of echo requests of IPv6 or of IPv4, in the kernel's process: it hands them
/// over `pipe`, which [`serve`] made in a guest process and which this takes over, and the
/// process sends them.
pub fn asker(pipe: usize, ipv6: bool) -> Result<Box<dyn Asker>, i32> {
    host::asker(pipe, ipv6)
}

/// Sends the echo requests of IPv6 or of IPv4 that come over a new pipe, with a handle for echo
/// requests of this process's own, and sends back over it what came back for them. Returns this
/// process's handle of the pipe's other end, for the kernel's process to take ([`asker`]); the
/// caller closes it once the kernel's process has its own. Ends with that end: then every
/// request that still waits ends too.
pub fn serve(ipv6: bool) -> std::io::Result<usize> {
    host::serve(ipv6)
}

/// What goes over the pipe between the kernel's process and the guest process that sends its
/// requests. Each message is whole, and begins with its length and the request's number: a
/// request, with the bytes after its header, or what came back for one.
#[cfg_attr(
    not(windows),
    allow(
        dead_code,
        reason = "no guest process sends requests on these hosts yet"
    )
)]
mod wire {
    use super::OPTIONS;
    use super::{Came, IpAddr, Ipv4Addr, Ipv6Addr, Request, SocketAddr, SocketAddrV6, What};

    /// The length and the number.
    pub(super) const HEAD: usize = 8;
    /// An address: 4 or 6, the 16 bytes (the first 4 for IPv4), and the scope.
    const ADDRESS: usize = 21;
    /// A request before its bytes: the address, the number, the hops, the type of service,
    /// whether it goes whole, the options and their length, and the room.
    const REQUEST: usize = HEAD + ADDRESS + 2 + 3 + 1 + OPTIONS + 4;

    /// How long the message that begins with `head` is, all of it.
    pub(super) fn length_of(head: &[u8]) -> Option<usize> {
        Some(u32::from_le_bytes(head.get(..4)?.try_into().ok()?) as usize)
    }

    fn put_address(to: &mut Vec<u8>, address: SocketAddr) {
        let (family, octets, scope) = match address {
            SocketAddr::V4(it) => {
                let mut octets = [0; 16];
                octets[..4].copy_from_slice(&it.ip().octets());
                (4, octets, 0)
            }
            SocketAddr::V6(it) => (6, it.ip().octets(), it.scope_id()),
        };
        to.push(family);
        to.extend_from_slice(&octets);
        to.extend_from_slice(&scope.to_le_bytes());
    }

    fn address(from: &[u8]) -> Option<SocketAddr> {
        let from = from.get(..ADDRESS)?;
        let octets: [u8; 16] = from[1..17].try_into().ok()?;
        let scope = u32::from_le_bytes(from[17..21].try_into().ok()?);
        match from[0] {
            4 => {
                let ip: [u8; 4] = octets[..4].try_into().ok()?;
                Some((IpAddr::V4(Ipv4Addr::from(ip)), 0).into())
            }
            6 => Some(SocketAddrV6::new(Ipv6Addr::from(octets), 0, 0, scope).into()),
            _ => None,
        }
    }

    /// Writes the length into the message's first bytes.
    fn finished(mut message: Vec<u8>) -> Vec<u8> {
        let length = (message.len() as u32).to_le_bytes();
        message[..4].copy_from_slice(&length);
        message
    }

    pub(super) fn request(number: u32, request: &Request, bytes: &[u8]) -> Vec<u8> {
        let mut message = Vec::with_capacity(REQUEST + bytes.len());
        message.extend_from_slice(&[0; 4]);
        message.extend_from_slice(&number.to_le_bytes());
        put_address(&mut message, request.to);
        message.extend_from_slice(&request.sequence.to_le_bytes());
        message.extend_from_slice(&[request.hops, request.tos, u8::from(request.whole)]);
        message.push(request.options_length.min(OPTIONS) as u8);
        message.extend_from_slice(&request.options);
        message.extend_from_slice(&(request.room as u32).to_le_bytes());
        message.extend_from_slice(bytes);
        finished(message)
    }

    /// The number, the request and its bytes, of a whole message.
    pub(super) fn request_of(message: &[u8]) -> Option<(u32, Request, &[u8])> {
        if message.len() < REQUEST || length_of(message)? != message.len() {
            return None;
        }
        let number = u32::from_le_bytes(message[4..8].try_into().ok()?);
        let at = HEAD + ADDRESS;
        let to = address(&message[HEAD..])?;
        let options_at = at + 6;
        let room_at = options_at + OPTIONS;
        let request = Request {
            to,
            sequence: u16::from_le_bytes(message[at..at + 2].try_into().ok()?),
            hops: message[at + 2],
            tos: message[at + 3],
            whole: message[at + 4] != 0,
            options_length: usize::from(message[at + 5]).min(OPTIONS),
            options: message[options_at..room_at].try_into().ok()?,
            room: u32::from_le_bytes(message[room_at..REQUEST].try_into().ok()?) as usize,
        };
        Some((number, request, &message[REQUEST..]))
    }

    pub(super) fn answer(number: u32, came: Option<&Came>) -> Vec<u8> {
        let mut message = Vec::with_capacity(HEAD + 64);
        message.extend_from_slice(&[0; 4]);
        message.extend_from_slice(&number.to_le_bytes());
        let Some(came) = came else {
            message.push(0);
            return finished(message);
        };
        message.push(1);
        put_address(&mut message, came.from);
        put_address(&mut message, came.to);
        message.extend_from_slice(&came.sequence.to_le_bytes());
        message.push(came.hops);
        let (what, kind, code, info) = match came.what {
            What::Reply => (0, 0, 0, 0),
            What::Error { kind, code, info } => (1, kind, code, info),
        };
        message.extend_from_slice(&[what, kind, code]);
        message.extend_from_slice(&info.to_le_bytes());
        let options = &came.options[..came.options.len().min(OPTIONS)];
        message.push(options.len() as u8);
        message.extend_from_slice(options);
        message.extend_from_slice(&came.bytes);
        finished(message)
    }

    /// Whether the host took the request: 0, or the kernel's error number for why not. It is
    /// said once the host's call returned, before or after what came back.
    pub(super) fn taken(number: u32, error: i32) -> Vec<u8> {
        let mut message = Vec::with_capacity(HEAD + 5);
        message.extend_from_slice(&[0; 4]);
        message.extend_from_slice(&number.to_le_bytes());
        message.push(2);
        message.extend_from_slice(&error.to_le_bytes());
        finished(message)
    }

    /// The number, and whether the host took the request, of a whole message that says it.
    pub(super) fn taken_of(message: &[u8]) -> Option<(u32, i32)> {
        if message.len() != HEAD + 5 || length_of(message)? != message.len() || message[HEAD] != 2 {
            return None;
        }
        let number = u32::from_le_bytes(message[4..8].try_into().ok()?);
        Some((
            number,
            i32::from_le_bytes(message[HEAD + 1..].try_into().ok()?),
        ))
    }

    /// The number, and what came back, of a whole message.
    pub(super) fn answer_of(message: &[u8]) -> Option<(u32, Option<Came>)> {
        if message.len() <= HEAD || length_of(message)? != message.len() {
            return None;
        }
        let number = u32::from_le_bytes(message[4..8].try_into().ok()?);
        let rest = &message[HEAD + 1..];
        if message[HEAD] == 0 {
            return Some((number, None));
        }
        let from = address(rest)?;
        let to = address(rest.get(ADDRESS..)?)?;
        let at = 2 * ADDRESS;
        let fixed = rest.get(at..at + 11)?;
        let what = match fixed[3] {
            0 => What::Reply,
            _ => What::Error {
                kind: fixed[4],
                code: fixed[5],
                info: u32::from_le_bytes(fixed[6..10].try_into().ok()?),
            },
        };
        let options_length = usize::from(fixed[10]).min(OPTIONS);
        let options = rest.get(at + 11..at + 11 + options_length)?;
        let came = Came {
            from,
            to,
            sequence: u16::from_le_bytes(fixed[..2].try_into().ok()?),
            hops: fixed[2],
            what,
            options: options.to_vec(),
            bytes: rest[at + 11 + options_length..].to_vec(),
        };
        Some((number, Some(came)))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fr28_a_request_and_its_bytes_cross_the_pipe_whole() {
            let mut options = [0; OPTIONS];
            options[..3].copy_from_slice(&[7, 39, 4]);
            let to = SocketAddrV6::new("fe80::1".parse().unwrap(), 0, 0, 12).into();
            let request = Request {
                to,
                sequence: 513,
                hops: 9,
                tos: 16,
                whole: true,
                options,
                options_length: 3,
                room: 212_992,
            };
            let message = super::request(77, &request, b"from the guest");
            assert_eq!(length_of(&message), Some(message.len()));
            let (number, came, bytes) = request_of(&message).unwrap();
            assert_eq!((number, came, bytes), (77, request, &b"from the guest"[..]));
            // A part of a message is none.
            assert!(request_of(&message[..message.len() - 1]).is_none());
        }

        #[test]
        fn fr28_what_came_back_crosses_the_pipe_whole() {
            let came = Came {
                from: (Ipv4Addr::new(10, 0, 0, 2), 0).into(),
                to: (Ipv4Addr::new(10, 0, 0, 3), 0).into(),
                sequence: 4,
                hops: 63,
                what: What::Error {
                    kind: 3,
                    code: 4,
                    info: 1400,
                },
                options: vec![7, 7, 4, 10, 0, 0, 1],
                bytes: b"where".to_vec(),
            };
            let message = super::answer(5, Some(&came));
            assert_eq!(answer_of(&message), Some((5, Some(came))));
            assert_eq!(answer_of(&super::answer(6, None)), Some((6, None)));
            // Whether the host took a request is told apart from what came back.
            let taken = super::taken(7, 90);
            assert_eq!(taken_of(&taken), Some((7, 90)));
            assert_eq!(answer_of(&taken), None);
            assert_eq!(taken_of(&message), None);
        }
    }
}

/// The ping sockets of one kernel.
#[derive(Default)]
pub(crate) struct Echoes(Mutex<BTreeMap<u64, Arc<Place>>>);

impl Echoes {
    fn places(&self) -> MutexGuard<'_, BTreeMap<u64, Arc<Place>>> {
        self.0.lock().unwrap_or_else(|held| held.into_inner())
    }

    fn place(&self, number: u64) -> Option<Arc<Place>> {
        self.places().get(&number).cloned()
    }

    /// Sends requests with `asker` first.
    pub(crate) fn open(&self, links: &Arc<Shared>, asker: Box<dyn Asker>) -> u64 {
        let place = Arc::new(Place {
            number: links.number(),
            links: Arc::downgrade(links),
            state: Mutex::new(State {
                came: VecDeque::new(),
                watching: false,
                live: VecDeque::new(),
                next: 0,
                over: false,
            }),
        });
        place.add(Arc::from(asker));
        self.places().insert(place.number, place.clone());
        place.number
    }

    pub(crate) fn has(&self, number: u64) -> bool {
        self.places().contains_key(&number)
    }

    pub(crate) fn send(
        &self,
        number: u64,
        request: &Request,
        bytes: &[u8],
        open: &mut dyn FnMut() -> Result<Box<dyn Asker>, i32>,
    ) -> Result<(), i32> {
        let place = self.place(number).ok_or(GONE)?;
        place.send(request, bytes, open)
    }

    /// Takes what came back next. [`AGAIN`] when nothing is there: the kernel is told of the
    /// next then.
    pub(crate) fn receive(&self, number: u64) -> Result<Came, i32> {
        let place = self.place(number).ok_or(GONE)?;
        let mut state = place.state();
        match state.came.pop_front() {
            Some(came) => Ok(came),
            None => {
                state.watching = true;
                Err(AGAIN)
            }
        }
    }

    pub(crate) fn close(&self, number: u64) {
        let place = self.places().remove(&number);
        if let Some(place) = place {
            end(&place);
        }
    }
}

/// Nothing is sent any more, and what still comes back goes nowhere.
fn end(place: &Place) {
    let mut state = place.state();
    state.over = true;
    state.came.clear();
    let live = std::mem::take(&mut state.live);
    drop(state);
    for generation in live {
        generation.asker.close();
    }
}

impl Drop for Echoes {
    fn drop(&mut self) {
        let places = std::mem::take(&mut *self.places());
        for place in places.into_values() {
            end(&place);
        }
    }
}
