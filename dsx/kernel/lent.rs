//! Memory a program of the guest makes for its connection to a program of the host that runs in
//! another process, and how that program is given it.
//!
//! The program of the guest maps its socket ([`super::Links::share`]). The kernel takes the pages
//! for it in pieces of [`super::SHARED_PIECE`] bytes, each of which is memory of the host's own (on
//! Windows a section of the paging file), and the guest's pages are those pieces: the memory is
//! there once, and nothing copies it. The program of the host is given those pieces and nothing
//! else of the kernel's memory, with the access it takes, and maps them side by side.
//!
//! A program of the host takes memory only when the host says so when it starts the kernel
//! ([`super::Program::memory`]). On each connection to such a program the kernel speaks first,
//! before anything the guest's program sends: a [`Head`] that names the pieces, or says there are
//! none. The guest's program cannot write it, since it comes before the first byte the guest
//! sends, and the guest maps the socket before it sends anything. When the head names pieces, the
//! program of the host takes them and then says [`TAKEN`], before anything it sends; the kernel
//! takes that word, and the guest's program never sees it. The kernel keeps its own handles of the
//! pieces until then, or until the connection ends from the program's side, so a handle the head
//! names is the piece's for as long as the program may take it.
//!
//! From then on the program keeps its pieces for as long as it wants, also after the connection
//! ends: they are its own. Once the guest's program has let go of its mapping too, the kernel
//! gives its pages back to the host and has new memory there, so nothing the kernel uses later is
//! ever in a piece the program still holds.
//!
//! The head, with every number in eight bytes, lowest byte first: [`HEAD`], how many bytes of
//! memory (0 for none), the access (1 for reading, 2 for reading and writing), how many pieces,
//! for each piece, in order, its handle in the kernel's process, and then for each piece, in the
//! same order, its place in the kernel's memory. The places let the program say which of the
//! kernel's pages it shows where, when the host counts each page that processes share once.
//!
//! On Linux each connection's memory is one file of the host's own (a memfd) that holds its
//! pieces one after another, and the kernel's process maps it in place of its own pages there. The
//! file comes with the head's first byte, as a descriptor the socket carries, and each piece's
//! handle is where the piece is in that file.
//!
//! A program of the host does all of this with [`receive`] (or [`receive_pieces`], to map the
//! pieces itself), on the stream it accepted, before anything else it reads or writes.

use std::io::{self, Read};

#[cfg(windows)]
#[path = "lent.mingw.rs"]
mod host;
#[cfg(target_os = "linux")]
#[path = "lent.linux.rs"]
mod host;
#[cfg(target_os = "linux")]
pub use host::lend_file;
#[cfg(windows)]
pub use host::{lend_sections, take};
#[cfg(any(windows, target_os = "linux"))]
pub use host::{Pieces, Stream, Taken};

/// Takes the memory the kernel gives on `stream`, a connection a program of the host accepted,
/// and maps it side by side: reads the kernel's head, takes the pieces it names and says
/// [`TAKEN`]. `None` when the head says there is no memory. Nothing else may be read from or
/// written to the stream before.
#[cfg(any(windows, target_os = "linux"))]
pub fn receive<S: Stream + ?Sized>(stream: &mut S) -> io::Result<Option<Taken>> {
    receive_pieces(stream)?.map(Pieces::map).transpose()
}

/// As [`receive`], but leaves the pieces unmapped, for a program that maps each one where it
/// wants it ([`Pieces`]).
#[cfg(any(windows, target_os = "linux"))]
pub fn receive_pieces<S: Stream + ?Sized>(stream: &mut S) -> io::Result<Option<Pieces>> {
    let Some((head, given)) = host::read_head(stream)? else {
        return Ok(None);
    };
    let pieces = host::take_pieces(stream, &head, given)?;
    stream.write_all(&TAKEN)?;
    stream.flush()?;
    Ok(Some(pieces))
}

/// What a program of the host may do with the memory it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Read it: what the guest's program writes there comes to the host.
    Read,
    /// Read and write it: both sides write there.
    Write,
}

impl Access {
    fn word(self) -> u64 {
        match self {
            Access::Read => 1,
            Access::Write => 2,
        }
    }

    fn of_word(word: u64) -> Option<Self> {
        match word {
            1 => Some(Access::Read),
            2 => Some(Access::Write),
            _ => None,
        }
    }

    /// The access as an option of the kernel's program spells it: `read` or `write`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "read" => Some(Access::Read),
            "write" => Some(Access::Write),
            _ => None,
        }
    }

    /// As [`Access::parse`] reads it.
    pub fn name(self) -> &'static str {
        match self {
            Access::Read => "read",
            Access::Write => "write",
        }
    }
}

/// The first eight bytes of the kernel's head.
pub const HEAD: [u8; 8] = *b"DSXLMEM2";

/// What the program of the host says once it has taken the pieces, before anything it sends.
pub const TAKEN: [u8; 8] = *b"DSXLTOOK";

/// How long the head is before its handles.
pub const HEAD_LEN: usize = 32;

/// The most pieces one connection's memory has: as many as the guest may map.
pub const MOST_PIECES: usize = (256 << 20) / super::SHARED_PIECE as usize;

/// What the kernel says first on a connection to a program of the host that takes memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// How many bytes of memory the pieces are, together.
    pub length: u64,
    pub access: Access,
    /// Each piece's handle in the kernel's process, in their order.
    pub handles: Vec<u64>,
    /// Each piece's place in the kernel's memory, in the same order.
    pub places: Vec<u64>,
}

impl Head {
    /// The head that says there is no memory.
    pub fn none() -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEAD_LEN);
        bytes.extend_from_slice(&HEAD);
        bytes.extend_from_slice(&[0; HEAD_LEN - 8]);
        bytes
    }

    /// The head as it goes over the connection.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEAD_LEN + 16 * self.handles.len());
        bytes.extend_from_slice(&HEAD);
        for word in [self.length, self.access.word(), self.handles.len() as u64] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        for word in self.handles.iter().chain(&self.places) {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    /// Reads the head from the beginning of a connection: `None` when it says there is no memory.
    /// An error for what is no head, or one that names more memory than its pieces hold.
    pub fn read(from: &mut (impl Read + ?Sized)) -> io::Result<Option<Head>> {
        let mut fixed = [0u8; HEAD_LEN];
        from.read_exact(&mut fixed)?;
        Self::read_after(fixed, from)
    }

    /// As [`Head::read`], with the head's first [`HEAD_LEN`] bytes read already.
    pub fn read_after(
        fixed: [u8; HEAD_LEN],
        from: &mut (impl Read + ?Sized),
    ) -> io::Result<Option<Head>> {
        let word = |at: usize| u64::from_le_bytes(fixed[at..at + 8].try_into().expect("8 bytes"));
        let malformed = |why: &str| io::Error::new(io::ErrorKind::InvalidData, why.to_owned());
        if fixed[..8] != HEAD {
            return Err(malformed(
                "the connection does not begin with the kernel's head",
            ));
        }
        let (length, access, count) = (word(8), word(16), word(24));
        if length == 0 && access == 0 && count == 0 {
            return Ok(None);
        }
        let access = Access::of_word(access).ok_or_else(|| malformed("an unknown access"))?;
        let count = usize::try_from(count).unwrap_or(usize::MAX);
        if count == 0 || count > MOST_PIECES {
            return Err(malformed("a head with no pieces, or too many"));
        }
        if length == 0 || length > count as u64 * super::SHARED_PIECE {
            return Err(malformed(
                "a head that names more memory than its pieces hold",
            ));
        }
        let mut words = vec![0u8; 16 * count];
        from.read_exact(&mut words)?;
        let mut words = words
            .chunks_exact(8)
            .map(|word| u64::from_le_bytes(word.try_into().expect("8 bytes")));
        let handles = words.by_ref().take(count).collect();
        let places = words.collect();
        Ok(Some(Head {
            length,
            access,
            handles,
            places,
        }))
    }
}

/// The kernel's own handles of the pieces it gives a program of the host, with only the access
/// that program takes. They are closed when this is dropped.
pub trait Lent: Send {
    /// Each piece's handle in the kernel's process, in their order.
    fn values(&self) -> &[u64];

    /// The file that holds the pieces, which goes with the head's first byte, where a piece is
    /// no object of its own (Linux).
    #[cfg(unix)]
    fn file(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        None
    }
}

/// Makes [`Lent`] handles of the pieces of the kernel's memory that begin at the places given,
/// for a program of the host that takes them with that access.
pub type Lend = Box<dyn Fn(&[u64], Access) -> io::Result<Box<dyn Lent>> + Send + Sync>;
