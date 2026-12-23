//! The control protocol in Rust: the generated message types, the frame codec and the
//! connection handshake. [`host_api`] holds the same for the local API, [`window_host`] for
//! the connection between the window manager and the app window hosts, and [`renderer`] for
//! the connection between the window manager and the graphics renderer process.
//!
//! The message types come from `dsx/protocol/control.proto` through
//! `dsx-protocol-codegen`; nothing in [`control`] is written by hand. Every frame on the
//! control channel is one [`control::Envelope`].
//!
//! [`queue`] is a queue whose waiting reader a [`dsx_transport::Closer`] ends at once, for
//! the threads that serve a connection.

use std::fmt;

/// The generated message types.
#[allow(clippy::all)]
pub mod control {
    include!("generated/dsa.control.v1.rs");
}

#[allow(clippy::all)]
mod schema {
    include!("generated/schema.rs");
}

pub mod auth;
pub mod handshake;
pub mod host_api;
pub mod memory_views;
pub mod queue;
pub mod renderer;
pub mod window_host;

pub use schema::{SCHEMA_HASH, SCHEMA_HASH_HEX};

use control::Envelope;
use prost::bytes::{Buf, BufMut, Bytes};
use prost::Message;

/// The protocol version of this build, from the definition's `ProtocolVersion` enum.
pub const PROTOCOL_VERSION: u32 = control::ProtocolVersion::Current as u32;

/// A frame that is not a valid `Envelope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a valid control message: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Encodes one envelope as one frame.
pub fn encode(envelope: &Envelope) -> Vec<u8> {
    envelope.encode_to_vec()
}

/// Decodes one frame. Malformed input is an error, never a panic.
pub fn decode(frame: &[u8]) -> Result<Envelope, DecodeError> {
    Envelope::decode(frame).map_err(|error| DecodeError(error.to_string()))
}

/// Decodes one frame held as shared bytes ([`dsx_transport::Connection::recv_bytes`]). The
/// devices' large data (a piece of sound, a packet, a picture) is a slice of `frame`, not a copy:
/// where the frame lies in memory both ends map, it is that memory, held for as long as the slice
/// is.
pub fn decode_bytes(frame: Bytes) -> Result<Envelope, DecodeError> {
    Envelope::decode(frame).map_err(|error| DecodeError(error.to_string()))
}

/// The parts of a frame long enough to be sent where they are rather than copied into the
/// frame's other bytes.
const OWN_PART: usize = 1024;

/// One frame as parts for [`dsx_transport::Connection::send_parts`]: the bytes the encoder made,
/// and between them the devices' large data where the sender has it.
#[derive(Debug, Default)]
pub struct Parts(Vec<Bytes>);

impl Parts {
    /// The parts in their order.
    pub fn slices(&self) -> Vec<&[u8]> {
        self.0.iter().map(|part| &part[..]).collect()
    }

    /// How many bytes the frame has.
    pub fn len(&self) -> usize {
        self.0.iter().map(Bytes::len).sum()
    }

    /// Whether the frame has no bytes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Where the generated encoder writes an envelope for [`encode_parts`]: its own bytes go one
/// after the other, and a long shared byte string becomes a part of its own, not copied.
#[derive(Default)]
struct PartsWriter {
    parts: Vec<Bytes>,
    current: Vec<u8>,
}

impl PartsWriter {
    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.parts
                .push(Bytes::from(std::mem::take(&mut self.current)));
        }
    }
}

// SAFETY: every method is the vector's own, which upholds the trait's rules, except `put`, which
// either gives the vector the bytes or keeps them whole as a part of their own.
unsafe impl BufMut for PartsWriter {
    fn remaining_mut(&self) -> usize {
        self.current.remaining_mut()
    }

    unsafe fn advance_mut(&mut self, count: usize) {
        // SAFETY: as the caller promises the vector.
        unsafe { self.current.advance_mut(count) }
    }

    fn chunk_mut(&mut self) -> &mut prost::bytes::buf::UninitSlice {
        self.current.chunk_mut()
    }

    fn put<T: Buf>(&mut self, mut src: T)
    where
        Self: Sized,
    {
        if src.remaining() < OWN_PART {
            return self.current.put(src);
        }
        self.flush();
        // A shared byte string hands over its bytes without copying them.
        let whole = src.remaining();
        self.parts.push(src.copy_to_bytes(whole));
    }
}

/// Encodes one envelope as parts of one frame, for a sender whose transport writes each part
/// straight where the frame goes ([`dsx_transport::Connection::send_parts`]): the encoder is the
/// generated one, and the devices' large data stays where the sender has it, so it is copied
/// once, by the transport. Their concatenation is what [`encode`] gives.
pub fn encode_parts(envelope: &Envelope) -> Parts {
    let mut writer = PartsWriter::default();
    envelope.encode_raw(&mut writer);
    writer.flush();
    Parts(writer.parts)
}

/// Calls `f` with `data` as shared bytes that are `data` itself, not a copy: for a message whose
/// large data the sender has only for a while (a device's buffer), encoded with
/// [`encode_parts`] and sent within `f`. The process ends at once if `f` kept a copy of the
/// bytes past its return, since they would name memory the caller may reuse.
pub fn with_borrowed<R>(data: &[u8], f: impl FnOnce(Bytes) -> R) -> R {
    struct Borrowed {
        at: *const u8,
        len: usize,
        _alive: std::sync::Arc<()>,
    }
    // SAFETY: the bytes are read only, and only while `with_borrowed` runs, as checked there.
    unsafe impl Send for Borrowed {}
    impl AsRef<[u8]> for Borrowed {
        fn as_ref(&self) -> &[u8] {
            // SAFETY: `data`, which outlives every holder of these bytes, as checked below.
            unsafe { std::slice::from_raw_parts(self.at, self.len) }
        }
    }
    let alive = std::sync::Arc::new(());
    let bytes = Bytes::from_owner(Borrowed {
        at: data.as_ptr(),
        len: data.len(),
        _alive: std::sync::Arc::clone(&alive),
    });
    let result = f(bytes);
    if std::sync::Arc::strong_count(&alive) != 1 {
        // Someone kept bytes that would outlive `data`: nothing safe can follow.
        std::process::abort();
    }
    result
}

/// Lower-case hexadecimal of a hash, for error messages.
pub(crate) fn handshake_hex(hash: &[u8]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}
