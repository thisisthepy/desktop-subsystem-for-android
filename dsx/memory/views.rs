//! Where this process shows memory that other processes of the same guest show too, so that a
//! count of the host's memory takes each such page once.
//!
//! A host counts a page that several processes map in each of them. The pages a guest's
//! processes share are pages of the kernel's memory (the pool) and pages of host files, and each
//! process that shows one knows which it is: the pool's place of it, or the file's. A process
//! says so only when it is asked ([`View`]); nothing here is kept for that, but for views that
//! another part of the program makes where it wants them ([`register`]), whose place in the
//! kernel's memory nothing else keeps.
//!
//! What a view shows is the same page in every process that shows the same place:
//!
//! - [`Key::Kernel`]: the kernel's memory at a place, whichever process maps it and wherever.
//! - [`Key::File`]: a host file at a place. Which file is the view's own to say (the host reads
//!   it from the view), so only the place is here.

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::VIEW;

/// What a run of pages shows, by the place of its first page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// The kernel's memory, from this place in it.
    Kernel(u64),
    /// A host file, from this place in it.
    File(u64),
}

impl Key {
    /// The same key `bytes` further on.
    pub fn after(self, bytes: u64) -> Key {
        match self {
            Key::Kernel(at) => Key::Kernel(at + bytes),
            Key::File(at) => Key::File(at + bytes),
        }
    }
}

/// A run of pages this process shows: `length` bytes at `address`, both whole pages, showing
/// what `key` names from its first page on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct View {
    pub address: u64,
    pub length: u64,
    pub key: Key,
}

/// Views made where another part of the program wanted them, by address: each piece's key, a
/// piece being [`VIEW`] bytes. Only views whose places nothing else in the process keeps are
/// here, for as long as they are there.
static REGISTERED: Mutex<BTreeMap<u64, Vec<Key>>> = Mutex::new(BTreeMap::new());

/// What [`register`] keeps; the view leaves the record when this is dropped.
#[derive(Debug)]
pub struct Registration(u64);

impl Drop for Registration {
    fn drop(&mut self) {
        registered().remove(&self.0);
    }
}

fn registered() -> std::sync::MutexGuard<'static, BTreeMap<u64, Vec<Key>>> {
    REGISTERED.lock().unwrap_or_else(|held| held.into_inner())
}

/// Records that the pieces `keys` name are shown one after another from `address`, each
/// [`VIEW`] bytes, until the returned value is dropped.
pub fn register(address: u64, keys: Vec<Key>) -> Registration {
    registered().insert(address, keys);
    Registration(address)
}

/// The views [`register`] recorded and that are still there, a piece each.
pub fn registered_views() -> Vec<View> {
    let mut views = Vec::new();
    for (&address, keys) in registered().iter() {
        for (index, &key) in keys.iter().enumerate() {
            views.push(View {
                address: address + index as u64 * VIEW,
                length: VIEW,
                key,
            });
        }
    }
    views
}

/// Joins views that follow each other in the process and in what they show into one, so an
/// answer names runs instead of pages. `views` is in no order.
pub fn joined(mut views: Vec<View>) -> Vec<View> {
    views.sort_by_key(|view| view.address);
    let mut out: Vec<View> = Vec::with_capacity(views.len());
    for view in views {
        if let Some(last) = out.last_mut() {
            if last.address + last.length == view.address && last.key.after(last.length) == view.key
            {
                last.length += view.length;
                continue;
            }
        }
        out.push(view);
    }
    out
}

/// The most views one answer may carry: more than any process has, and a bound on what a broken
/// answer makes the reader allocate.
pub const MOST: u64 = 1 << 20;

/// `views` as bytes, for an answer that goes over a pipe: how many, then for each its address,
/// its length, what it shows (1 the kernel's memory, 2 a file) and the place, each eight bytes,
/// least significant first.
pub fn encode(views: &[View]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 + 32 * views.len());
    bytes.extend_from_slice(&(views.len() as u64).to_le_bytes());
    for view in views {
        let (kind, at) = match view.key {
            Key::Kernel(at) => (1u64, at),
            Key::File(at) => (2u64, at),
        };
        for word in [view.address, view.length, kind, at] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    bytes
}

/// The views that [`encode`] wrote, read from `from`.
pub fn decode(from: &mut impl std::io::Read) -> std::io::Result<Vec<View>> {
    let mut word = [0u8; 8];
    let mut next = |from: &mut dyn std::io::Read| -> std::io::Result<u64> {
        from.read_exact(&mut word)?;
        Ok(u64::from_le_bytes(word))
    };
    let count = next(from)?;
    if count > MOST {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "an answer says it has more views than any process has",
        ));
    }
    let mut views = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let (address, length, kind, at) = (next(from)?, next(from)?, next(from)?, next(from)?);
        let key = match kind {
            1 => Key::Kernel(at),
            2 => Key::File(at),
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "a view shows something that is neither the kernel's memory nor a file",
                ))
            }
        };
        views.push(View {
            address,
            length,
            key,
        });
    }
    Ok(views)
}
