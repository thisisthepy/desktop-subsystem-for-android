//! Pieces of a pool side by side on Windows: one placeholder for all of them, cut into one for
//! each piece, and a view of the piece's own section put in place of each.
//!
//! A lent piece's section has its pages reserved, and they are committed in it when they are
//! first touched (`Pool::reserve`). The host refuses a touch of one in a view of this process,
//! and a handler of this process's commits the piece there and has the touch done again
//! ([`watch`]). Every view of the piece has its pages from then on.

use crate::{Pool, VIEW};
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS,
};
use windows_sys::Win32::System::Memory::{
    MapViewOfFile3, UnmapViewOfFile, VirtualAlloc, VirtualAlloc2, VirtualFree,
    MEMORY_MAPPED_VIEW_ADDRESS, MEM_COMMIT, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE,
    MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const CONTINUE_EXECUTION: i32 = -1;
const CONTINUE_SEARCH: i32 = 0;

/// The ranges of this process whose pieces are committed when they are touched, by where they
/// begin: how long each is, and the access its pages are committed with.
static WATCHED: Mutex<BTreeMap<usize, (usize, u32)>> = Mutex::new(BTreeMap::new());

/// Whether the handler that commits them is there: added once, for the life of the process.
static HANDLER: OnceLock<bool> = OnceLock::new();

/// Has a touch of a reserved page in the `len` bytes at `base` (views of lent pieces side by
/// side from there) commit that piece, with the access `protect`, until [`unwatch`].
pub(super) fn watch(base: *mut u8, len: usize, protect: u32) -> Result<()> {
    let added = *HANDLER.get_or_init(|| {
        // SAFETY: `touched` is a handler for the life of the process, and is never removed.
        !unsafe { AddVectoredExceptionHandler(1, Some(touched)) }.is_null()
    });
    if !added {
        return Err(Error::other(
            "the handler that commits lent memory as it is touched could not be added",
        ));
    }
    let mut watched = WATCHED.lock().unwrap_or_else(|held| held.into_inner());
    watched.insert(base as usize, (len, protect));
    Ok(())
}

/// The range at `base` is not watched any more.
pub(super) fn unwatch(base: *mut u8) {
    let mut watched = WATCHED.lock().unwrap_or_else(|held| held.into_inner());
    watched.remove(&(base as usize));
}

/// Commits the piece that holds `address`, if it is in a watched range. Whether it is there now.
fn commit_at(address: usize) -> bool {
    let watched = WATCHED.lock().unwrap_or_else(|held| held.into_inner());
    let Some((&base, &(len, protect))) = watched.range(..=address).next_back() else {
        return false;
    };
    if address - base >= len {
        return false;
    }
    let piece = VIEW as usize;
    let at = base + (address - base) / piece * piece;
    // SAFETY: a view of a lent piece in a range this process watches. A place that holds no view
    // (a placeholder) refuses the call.
    let done = unsafe {
        VirtualAlloc(
            at as *const _,
            piece.min(base + len - at),
            MEM_COMMIT,
            protect,
        )
    };
    !done.is_null()
}

/// A touch the host refused is done again when it was of a page of a watched range, which is
/// there now. Anything else is left to whoever handles it next.
unsafe extern "system" fn touched(exception: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes a record that lives until this returns.
    let record = unsafe { &*(*exception).ExceptionRecord };
    // The processor says whether it was a read (0), a write (1) or code (8), then where.
    let watched = record.ExceptionCode == EXCEPTION_ACCESS_VIOLATION
        && record.NumberParameters >= 2
        && record.ExceptionInformation[0] <= 1
        && commit_at(record.ExceptionInformation[1]);
    if watched {
        CONTINUE_EXECUTION
    } else {
        CONTINUE_SEARCH
    }
}

pub(super) struct View {
    base: *mut u8,
    /// How many pieces have a view of the section; the placeholders of the rest are still there.
    shown: usize,
    pieces: usize,
}

// SAFETY: the view is raw memory reached through pointers its users answer for.
unsafe impl Send for View {}
// SAFETY: as above.
unsafe impl Sync for View {}

impl View {
    pub(super) fn new(pool: &Pool, pieces: &[u64]) -> Result<Self> {
        // Each piece of the pool is a section of its own, which this process has while the
        // kernel uses the piece. A view keeps its section's pages even after the pool closes it.
        let sections = pieces
            .iter()
            .map(|&piece| {
                pool.piece(piece)
                    .map(|(section, _)| section)
                    .ok_or_else(|| {
                        Error::new(ErrorKind::NotFound, "a piece of the pool has no memory yet")
                    })
            })
            .collect::<Result<Vec<usize>>>()?;
        Self::sections(&sections, PAGE_READWRITE)
    }

    /// Views of `sections`, each [`VIEW`] bytes, side by side, with the access `protect`. The
    /// sections stay the caller's: the views keep their pages after the caller closes them.
    pub(super) fn sections(sections: &[usize], protect: u32) -> Result<Self> {
        let pieces = sections;
        let piece = VIEW as usize;
        // SAFETY: a new range anywhere the system chooses; nothing of this process is touched.
        let base: *mut u8 = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                pieces.len() * piece,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        }
        .cast();
        if base.is_null() {
            return Err(Error::last_os_error());
        }
        let mut view = Self {
            base,
            shown: 0,
            pieces: pieces.len(),
        };
        for (index, &section) in pieces.iter().enumerate() {
            // SAFETY: inside the range made above.
            let at = unsafe { base.add(index * piece) };
            // The last piece is what is left of the placeholder, already of its own size.
            if index + 1 < pieces.len() {
                // SAFETY: the rest of the range from here is one placeholder.
                if unsafe { VirtualFree(at.cast(), piece, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) }
                    == 0
                {
                    return Err(Error::last_os_error());
                }
            }
            // SAFETY: `section` is a section of one piece's size, open while this runs (the view
            // keeps it after), and `at` is a placeholder of exactly one piece.
            let mapped = unsafe {
                MapViewOfFile3(
                    section as HANDLE,
                    GetCurrentProcess(),
                    at.cast(),
                    0,
                    piece,
                    MEM_REPLACE_PLACEHOLDER,
                    protect,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if mapped.Value.is_null() {
                return Err(Error::last_os_error());
            }
            view.shown += 1;
        }
        // A piece that was lent before anything was written there has its pages reserved.
        watch(base, pieces.len() * piece, protect)?;
        Ok(view)
    }

    pub(super) fn base(&self) -> *mut u8 {
        self.base
    }
}

impl Drop for View {
    fn drop(&mut self) {
        unwatch(self.base);
        let piece = VIEW as usize;
        for index in 0..self.pieces {
            // SAFETY: the range is this value's own: a view of a piece where one was shown, and a
            // placeholder where none was, which the view's addresses are released with.
            unsafe {
                let at = self.base.add(index * piece);
                if index < self.shown {
                    UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at.cast() });
                } else {
                    VirtualFree(at.cast(), 0, MEM_RELEASE);
                }
            }
        }
    }
}
