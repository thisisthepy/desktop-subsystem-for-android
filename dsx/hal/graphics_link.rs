//! The guest's graphics memory where its kernel is a program of the host: what the renderer and
//! the kernel say on the `graphics-memory` link, and the renderer's side of it.
//!
//! The guest's processes reach the memory through `/dev/dsa_graphics_memory`, which the kernel
//! serves itself, with the same grants table and release slots a VM's kernel has
//! ([`crate::graphics_memory`]). The memory is the kernel's own, lent to the renderer: nothing is
//! reserved, and the window is only the renderer's address space.
//!
//! 1. The first time a guest process opens the device, the kernel connects and lends the
//!    renderer the table's first unit ([`crate::graphics_memory::TABLE_UNIT_BYTES`]: the grants
//!    table's first unit, then the release slots' first unit), then says [`TABLE`]. The renderer
//!    writes the table's header there and answers [`READY`] with the window's size and the most
//!    units the table may grow to. That connection then carries the renderer's requests and the
//!    kernel's refusals.
//! 2. For each piece of the window the renderer asks for ([`GROW_PIECE`]), the kernel makes the
//!    memory and lends it on a connection of its own, at most [`PART_MOST`] bytes on each, and
//!    says [`PIECE`] with the part's offset and length after it. A unit of the table
//!    ([`GROW_UNIT`]) comes the same way with [`UNIT`]. What the kernel cannot make it says
//!    [`REFUSED`] for, on the first connection.
//! 3. The renderer drops a piece or a unit ([`DROP_PIECE`], [`DROP_UNIT`]) once nothing of the
//!    guest's holds it: the kernel lets go of its pages, and the renderer of its own handles, so
//!    the memory goes back to the host at once.
//!
//! Every record is four numbers of eight bytes, lowest byte first: what it is, then three values.
//! The renderer numbers each request (the third value), and the kernel's answers carry the number:
//! the connections come on their own, so memory may come after the kernel refused the request it
//! was for, and is then let go rather than taken for another request.
//!
//! [`GraphicsLink`] is the renderer's side, whatever its memory is: the platform takes each
//! connection's memory (on Windows and Linux with `dsx_kernel::links::lent`) and maps it where the
//! renderer's reservations want it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// The host's program the kernel connects to for its graphics memory: the renderer.
pub const LINK_NAME: &str = "graphics-memory";

/// Kernel: this connection's memory is the table's first unit.
pub const TABLE: u64 = 1;
/// Kernel: this connection's memory is the part of a piece at the first value, of the second
/// value's bytes, for the request the third value numbers.
pub const PIECE: u64 = 2;
/// Kernel: this connection's memory is the table's unit the first value names, for the request
/// the third value numbers.
pub const UNIT: u64 = 3;
/// Kernel: the request the third value numbers is not made; the first value is [`PIECE`] or
/// [`UNIT`], the second its offset or number.
pub const REFUSED: u64 = 4;
/// Renderer: the header is written; the first value is the window's bytes, the second the most
/// units the table may grow to.
pub const READY: u64 = 8;
/// Renderer: back the second value's bytes at the first value of the window; the third value
/// numbers the request.
pub const GROW_PIECE: u64 = 9;
/// Renderer: drop the piece at the first value.
pub const DROP_PIECE: u64 = 10;
/// Renderer: back the table's unit the first value names; the third value numbers the request.
pub const GROW_UNIT: u64 = 11;
/// Renderer: drop the table's unit the first value names.
pub const DROP_UNIT: u64 = 12;

/// The most one connection lends: a piece larger than this comes in parts.
pub const PART_MOST: u64 = 256 << 20;

/// One record on the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record {
    pub what: u64,
    pub a: u64,
    pub b: u64,
    /// The request's number, where the record is of one.
    pub c: u64,
}

/// A record's bytes.
pub const RECORD_BYTES: usize = 32;

impl Record {
    pub fn new(what: u64, a: u64, b: u64, c: u64) -> Self {
        Record { what, a, b, c }
    }

    /// The record as it goes on the link.
    pub fn encode(&self) -> [u8; RECORD_BYTES] {
        let mut bytes = [0; RECORD_BYTES];
        for (at, value) in [self.what, self.a, self.b, self.c].into_iter().enumerate() {
            bytes[at * 8..at * 8 + 8].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// The next record on `from`; `None` when the connection ended before one began.
    pub fn read(from: &mut (impl Read + ?Sized)) -> io::Result<Option<Record>> {
        let mut bytes = [0; RECORD_BYTES];
        let mut got = 0;
        while got < RECORD_BYTES {
            match from.read(&mut bytes[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the connection ended inside a record",
                    ))
                }
                Ok(read) => got += read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let value = |at: usize| u64::from_le_bytes(bytes[at * 8..at * 8 + 8].try_into().unwrap());
        Ok(Some(Record::new(value(0), value(1), value(2), value(3))))
    }
}

/// What the memory of one of the kernel's connections backs, as the kernel says after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Backs {
    /// The table's first unit: the connection that carries the requests.
    Table,
    /// A part of a piece of the window, for the request `request`: its offset and length.
    Piece {
        offset: u64,
        length: u64,
        request: u64,
    },
    /// A unit of the table past the first, for the request `request`.
    Unit { unit: u64, request: u64 },
}

impl Backs {
    /// What `record` says a connection's memory backs, if it says that.
    pub fn of(record: Record) -> Option<Backs> {
        match record.what {
            TABLE => Some(Backs::Table),
            PIECE if record.b > 0 => Some(Backs::Piece {
                offset: record.a,
                length: record.b,
                request: record.c,
            }),
            UNIT if record.a > 0 => Some(Backs::Unit {
                unit: record.a,
                request: record.c,
            }),
            _ => None,
        }
    }
}

/// Why a piece or a unit was not backed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unbacked {
    /// The kernel could not make the memory.
    Refused,
    /// No kernel is connected, or it went while the renderer waited.
    Gone,
}

/// The renderer's side of the link: it sends the renderer's requests on the kernel's first
/// connection and hands each request the memory the kernel lent for it. `M` is a connection's
/// memory as the platform took it.
///
/// A request waits for the kernel's answer with no time limit: the kernel answers each one,
/// with memory or a refusal, and when it ends, every request that waits is told it went.
pub struct GraphicsLink<M> {
    state: Mutex<State<M>>,
    changed: Condvar,
}

struct State<M> {
    /// The kernel's first connection, to write requests on; `None` while no kernel is
    /// connected.
    requests: Option<Box<dyn Write + Send>>,
    /// Which connection of the kernel's this is, so the end of one before does not end it.
    generation: u64,
    /// The last request's number.
    last: u64,
    /// The requests that wait for the kernel.
    waiting: BTreeSet<u64>,
    /// Memory that came for a request that waits, by request and offset (a unit's at 0): its
    /// length and the memory.
    came: BTreeMap<(u64, u64), (u64, M)>,
    /// The requests the kernel refused, which their waiters have not heard yet.
    refused: BTreeSet<u64>,
}

impl<M: Send> GraphicsLink<M> {
    pub fn new() -> Arc<Self> {
        Arc::new(GraphicsLink {
            state: Mutex::new(State {
                requests: None,
                generation: 0,
                last: 0,
                waiting: BTreeSet::new(),
                came: BTreeMap::new(),
                refused: BTreeSet::new(),
            }),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State<M>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the kernel's first connection, whose memory the caller has made the table's first
    /// unit and written the header into: answers [`READY`] with the window's bytes and the most
    /// units of the table on `requests`, which carries the renderer's requests from then on.
    /// Its number, for [`GraphicsLink::ended`].
    pub fn open(
        &self,
        mut requests: Box<dyn Write + Send>,
        window_bytes: u64,
        units_most: u64,
    ) -> io::Result<u64> {
        requests.write_all(&Record::new(READY, window_bytes, units_most, 0).encode())?;
        requests.flush()?;
        let mut state = self.lock();
        state.generation += 1;
        state.requests = Some(requests);
        state.came.clear();
        state.refused.clear();
        let generation = state.generation;
        drop(state);
        // A request of the kernel before hears it went.
        self.changed.notify_all();
        Ok(generation)
    }

    /// Reads the kernel's answers on its first connection, `answers`, until it ends, then
    /// [`GraphicsLink::ended`]. Call it on a thread of its own, after [`GraphicsLink::open`]
    /// gave `generation`.
    pub fn follow(&self, answers: &mut (impl Read + ?Sized), generation: u64) {
        while let Ok(Some(record)) = Record::read(answers) {
            if record.what != REFUSED {
                continue;
            }
            let mut state = self.lock();
            if state.generation == generation && state.waiting.contains(&record.c) {
                state.refused.insert(record.c);
                drop(state);
                self.changed.notify_all();
            }
        }
        self.ended(generation);
    }

    /// The kernel's first connection `generation` ended: requests go nowhere, and each one that
    /// waits hears that the kernel went.
    pub fn ended(&self, generation: u64) {
        let mut state = self.lock();
        if state.generation != generation {
            return;
        }
        state.requests = None;
        state.came.clear();
        state.refused.clear();
        drop(state);
        self.changed.notify_all();
    }

    /// Whether a kernel is connected.
    pub fn is_open(&self) -> bool {
        self.lock().requests.is_some()
    }

    /// Memory of one of the kernel's connections came, for what `backs` says. Memory for a
    /// request nobody waits for (the kernel refused it, or the renderer that asked went) is let
    /// go at once. The table's first unit is not this: it comes with [`GraphicsLink::open`].
    pub fn came(&self, backs: Backs, memory: M) {
        let (key, length) = match backs {
            Backs::Table => return,
            Backs::Piece {
                offset,
                length,
                request,
            } => ((request, offset), length),
            Backs::Unit { request, .. } => ((request, 0), 0),
        };
        let mut state = self.lock();
        if !state.waiting.contains(&key.0) || state.refused.contains(&key.0) {
            return;
        }
        state.came.insert(key, (length, memory));
        drop(state);
        self.changed.notify_all();
    }

    /// Sends `record` for a new request; its number, or `None` when no kernel is connected.
    fn ask(state: &mut State<M>, what: u64, a: u64, b: u64) -> Option<u64> {
        state.last += 1;
        let request = state.last;
        Self::send(state, Record::new(what, a, b, request)).then(|| {
            state.waiting.insert(request);
            request
        })
    }

    fn send(state: &mut State<M>, record: Record) -> bool {
        let Some(requests) = state.requests.as_mut() else {
            return false;
        };
        let sent = requests
            .write_all(&record.encode())
            .and_then(|()| requests.flush());
        if sent.is_err() {
            state.requests = None;
        }
        sent.is_ok()
    }

    /// Waits until `done` finds the request's answer in the state, the kernel refuses it, or it
    /// goes; the request is over then, and what came for it and was not taken is let go.
    fn wait<T>(
        &self,
        mut state: MutexGuard<'_, State<M>>,
        request: u64,
        mut done: impl FnMut(&mut State<M>) -> Option<T>,
    ) -> Result<T, Unbacked> {
        let generation = state.generation;
        let answer = loop {
            if state.generation != generation || state.requests.is_none() {
                break Err(Unbacked::Gone);
            }
            if state.refused.remove(&request) {
                break Err(Unbacked::Refused);
            }
            if let Some(answer) = done(&mut state) {
                break Ok(answer);
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        };
        state.waiting.remove(&request);
        let left: Vec<(u64, u64)> = (state.came.range((request, 0)..=(request, u64::MAX)))
            .map(|(&key, _)| key)
            .collect();
        for key in left {
            state.came.remove(&key);
        }
        answer
    }

    /// Asks the kernel to back `length` bytes of the window at `offset`, and waits for its
    /// memory: each part's, in order, as `(offset, length, memory)`.
    pub fn grow_piece(&self, offset: u64, length: u64) -> Result<Vec<(u64, u64, M)>, Unbacked> {
        let mut state = self.lock();
        let request = Self::ask(&mut state, GROW_PIECE, offset, length).ok_or(Unbacked::Gone)?;
        self.wait(state, request, |state| {
            if !covered(&state.came, request, offset, length) {
                return None;
            }
            let mut parts = Vec::new();
            let mut at = offset;
            while at < offset + length {
                let (part, memory) = state.came.remove(&(request, at))?;
                parts.push((at, part, memory));
                at += part;
            }
            Some(parts)
        })
    }

    /// Tells the kernel to drop the piece at `offset`, which the renderer no longer maps.
    pub fn drop_piece(&self, offset: u64) {
        let mut state = self.lock();
        Self::send(&mut state, Record::new(DROP_PIECE, offset, 0, 0));
    }

    /// Asks the kernel to back the table's unit `unit`, and waits for its memory.
    pub fn grow_unit(&self, unit: u64) -> Result<M, Unbacked> {
        let mut state = self.lock();
        let request = Self::ask(&mut state, GROW_UNIT, unit, 0).ok_or(Unbacked::Gone)?;
        self.wait(state, request, |state| {
            state.came.remove(&(request, 0)).map(|(_, memory)| memory)
        })
    }

    /// Tells the kernel to drop the table's unit `unit`, which the renderer no longer maps.
    pub fn drop_unit(&self, unit: u64) {
        let mut state = self.lock();
        Self::send(&mut state, Record::new(DROP_UNIT, unit, 0, 0));
    }
}

/// Whether the parts that came for `request` cover `length` bytes from `offset`, one after the
/// other.
fn covered<M>(
    came: &BTreeMap<(u64, u64), (u64, M)>,
    request: u64,
    offset: u64,
    length: u64,
) -> bool {
    let mut at = offset;
    while at < offset + length {
        match came.get(&(request, at)) {
            Some(&(part, _)) if part > 0 => at += part,
            _ => return false,
        }
    }
    at == offset + length
}

/// Takes the memory of one of the kernel's connections, `stream`, accepted by a program of the
/// host, and what the kernel says it backs. Nothing may be read from or written to the stream
/// before.
#[cfg(any(windows, target_os = "linux"))]
pub fn take<S: dsx_kernel::links::lent::Stream + ?Sized>(
    stream: &mut S,
) -> io::Result<(dsx_kernel::links::lent::Pieces, Backs)> {
    let pieces = dsx_kernel::links::lent::receive_pieces(stream)?
        .ok_or_else(|| io::Error::other("the kernel lent no memory on the connection"))?;
    let record = Record::read(stream)?
        .ok_or_else(|| io::Error::other("the kernel did not say what the memory backs"))?;
    let backs = Backs::of(record).ok_or_else(|| {
        io::Error::other(format!(
            "the kernel said {} {} {} of a connection's memory",
            record.what, record.a, record.b
        ))
    })?;
    Ok((pieces, backs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    /// One way of an in-memory connection.
    struct Sink(mpsc::Sender<Vec<u8>>);

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .send(bytes.to_vec())
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct Source {
        from: mpsc::Receiver<Vec<u8>>,
        held: Vec<u8>,
    }

    impl Read for Source {
        fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
            if self.held.is_empty() {
                match self.from.recv() {
                    Ok(bytes) => self.held = bytes,
                    Err(_) => return Ok(0),
                }
            }
            let count = into.len().min(self.held.len());
            into[..count].copy_from_slice(&self.held[..count]);
            self.held.drain(..count);
            Ok(count)
        }
    }

    fn pipe() -> (Sink, Source) {
        let (to, from) = mpsc::channel();
        (
            Sink(to),
            Source {
                from,
                held: Vec::new(),
            },
        )
    }

    /// A kernel that answers the renderer's requests on its first connection, as the hosted
    /// kernel's driver does, with memory named by a number.
    struct FakeKernel {
        requests: Source,
        answers: Sink,
    }

    impl FakeKernel {
        fn next(&mut self) -> Option<Record> {
            Record::read(&mut self.requests).unwrap()
        }
    }

    fn connected(link: &Arc<GraphicsLink<&'static str>>) -> (FakeKernel, thread::JoinHandle<()>) {
        let (to_kernel, requests) = pipe();
        let (answers, from_kernel) = pipe();
        let generation = link.open(Box::new(to_kernel), 32 << 30, 65).unwrap();
        let follower = {
            let link = Arc::clone(link);
            thread::spawn(move || {
                let mut from_kernel = from_kernel;
                link.follow(&mut from_kernel, generation)
            })
        };
        (FakeKernel { requests, answers }, follower)
    }

    fn piece(offset: u64, length: u64, request: u64) -> Backs {
        Backs::Piece {
            offset,
            length,
            request,
        }
    }

    #[test]
    fn pr7_records_are_four_numbers_lowest_byte_first() {
        let record = Record::new(GROW_PIECE, 0x1_0000, 0x20_0000, 7);
        let bytes = record.encode();
        assert_eq!(bytes[..8], 9u64.to_le_bytes());
        assert_eq!(bytes[8..16], 0x1_0000u64.to_le_bytes());
        assert_eq!(bytes[16..24], 0x20_0000u64.to_le_bytes());
        assert_eq!(bytes[24..], 7u64.to_le_bytes());
        assert_eq!(Record::read(&mut &bytes[..]).unwrap(), Some(record));
        assert_eq!(Record::read(&mut &[][..]).unwrap(), None);
        assert!(Record::read(&mut &bytes[..10]).is_err());
        assert_eq!(
            Backs::of(Record::new(PIECE, 0x40_0000, 0x1_0000, 3)),
            Some(piece(0x40_0000, 0x1_0000, 3))
        );
        assert_eq!(
            Backs::of(Record::new(UNIT, 3, 0, 4)),
            Some(Backs::Unit {
                unit: 3,
                request: 4
            })
        );
        assert_eq!(Backs::of(Record::new(TABLE, 0, 0, 0)), Some(Backs::Table));
        // The first unit comes with the table, and a piece has bytes.
        assert_eq!(Backs::of(Record::new(UNIT, 0, 0, 1)), None);
        assert_eq!(Backs::of(Record::new(PIECE, 0, 0, 1)), None);
        assert_eq!(Backs::of(Record::new(READY, 0, 0, 0)), None);
    }

    #[test]
    fn pr7_the_renderer_says_the_window_once_the_kernel_lent_the_table() {
        let link = GraphicsLink::<&'static str>::new();
        assert!(!link.is_open());
        let (mut kernel, _follower) = connected(&link);
        assert!(link.is_open());
        assert_eq!(kernel.next(), Some(Record::new(READY, 32 << 30, 65, 0)));
    }

    #[test]
    fn pr7_a_piece_the_renderer_asks_for_is_the_memory_the_kernel_lent_for_it() {
        let link = GraphicsLink::<&'static str>::new();
        let (mut kernel, _follower) = connected(&link);
        kernel.next();
        let asked = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_piece(0x10_0000, 0x4_0000))
        };
        let request = kernel.next().unwrap();
        assert_eq!(
            (request.what, request.a, request.b),
            (GROW_PIECE, 0x10_0000, 0x4_0000)
        );
        // Memory for another request is not this one's.
        link.came(piece(0x10_0000, 0x4_0000, request.c + 1), "other");
        link.came(piece(0x10_0000, 0x4_0000, request.c), "lent");
        assert_eq!(
            asked.join().unwrap(),
            Ok(vec![(0x10_0000, 0x4_0000, "lent")])
        );
        link.drop_piece(0x10_0000);
        assert_eq!(
            kernel.next(),
            Some(Record::new(DROP_PIECE, 0x10_0000, 0, 0))
        );
    }

    #[test]
    fn pr7_a_piece_larger_than_a_connection_lends_comes_in_parts_in_order() {
        let link = GraphicsLink::<&'static str>::new();
        let (mut kernel, _follower) = connected(&link);
        kernel.next();
        let length = PART_MOST + 0x10_0000;
        let asked = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_piece(0, length))
        };
        let request = kernel.next().unwrap();
        assert_eq!(
            (request.what, request.a, request.b),
            (GROW_PIECE, 0, length)
        );
        // The connections come on their own: the second part may come first.
        link.came(piece(PART_MOST, 0x10_0000, request.c), "second");
        link.came(piece(0, PART_MOST, request.c), "first");
        assert_eq!(
            asked.join().unwrap(),
            Ok(vec![
                (0, PART_MOST, "first"),
                (PART_MOST, 0x10_0000, "second")
            ])
        );
    }

    #[test]
    fn pr7_a_piece_the_kernel_cannot_make_is_refused_and_what_came_of_it_let_go() {
        let link = GraphicsLink::<&'static str>::new();
        let (mut kernel, _follower) = connected(&link);
        kernel.next();
        let asked = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_piece(0, 2 * PART_MOST))
        };
        let refused = kernel.next().unwrap().c;
        link.came(piece(0, PART_MOST, refused), "made");
        kernel
            .answers
            .write_all(&Record::new(REFUSED, PIECE, 0, refused).encode())
            .unwrap();
        assert_eq!(asked.join().unwrap(), Err(Unbacked::Refused));
        // The next request there takes nothing of the refused one, also what comes late.
        let again = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_piece(0, PART_MOST))
        };
        let request = kernel.next().unwrap().c;
        assert_ne!(request, refused);
        link.came(piece(0, PART_MOST, refused), "late");
        link.came(piece(0, PART_MOST, request), "new");
        assert_eq!(again.join().unwrap(), Ok(vec![(0, PART_MOST, "new")]));
    }

    #[test]
    fn pr7_a_unit_of_the_table_comes_and_goes_as_the_renderer_asks() {
        let link = GraphicsLink::<&'static str>::new();
        let (mut kernel, _follower) = connected(&link);
        kernel.next();
        let asked = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_unit(1))
        };
        let request = kernel.next().unwrap();
        assert_eq!((request.what, request.a), (GROW_UNIT, 1));
        link.came(
            Backs::Unit {
                unit: 1,
                request: request.c,
            },
            "unit",
        );
        assert_eq!(asked.join().unwrap(), Ok("unit"));
        link.drop_unit(1);
        assert_eq!(kernel.next(), Some(Record::new(DROP_UNIT, 1, 0, 0)));
        let refused = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_unit(2))
        };
        let request = kernel.next().unwrap().c;
        kernel
            .answers
            .write_all(&Record::new(REFUSED, UNIT, 2, request).encode())
            .unwrap();
        assert_eq!(refused.join().unwrap(), Err(Unbacked::Refused));
    }

    #[test]
    fn pr7_a_request_waiting_when_the_kernel_goes_is_told_it_went() {
        let link = GraphicsLink::<&'static str>::new();
        let (mut kernel, follower) = connected(&link);
        kernel.next();
        let asked = {
            let link = Arc::clone(&link);
            thread::spawn(move || link.grow_piece(0, 0x1_0000))
        };
        kernel.next();
        drop(kernel);
        follower.join().unwrap();
        assert_eq!(asked.join().unwrap(), Err(Unbacked::Gone));
        assert!(!link.is_open());
        // With no kernel, nothing waits.
        assert_eq!(link.grow_unit(1), Err(Unbacked::Gone));
    }

    #[test]
    fn pr7_the_end_of_a_kernel_before_does_not_end_the_next_one() {
        let link = GraphicsLink::<&'static str>::new();
        let (to_kernel, _requests) = pipe();
        let first = link.open(Box::new(to_kernel), 1 << 30, 9).unwrap();
        let (mut kernel, _follower) = connected(&link);
        kernel.next();
        link.ended(first);
        assert!(link.is_open());
    }
}
