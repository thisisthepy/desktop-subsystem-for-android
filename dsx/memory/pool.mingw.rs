//! A pool on Windows: addresses for its whole length, and behind them pieces of 64 KiB, each a
//! section of the paging file of its own.
//!
//! The process that made the pool makes a piece when it first commits a page of it, and closes
//! it when the kernel frees every page of it: the host then has back both the memory and what it
//! had set aside for it. A process that opens the pool maps only the pieces it is given
//! ([`Section::give`]), and lets go of each when it is taken back. So nothing maps all of a
//! guest's memory at once, and what nobody uses is no part of anything.
//!
//! A piece lent to a program of the host is made before anything is written there, so its
//! section has its pages reserved and committed as they are first touched ([`Section::reserve`]):
//! lending it sets nothing aside either.
//!
//! A pool with room for files has its room behind the pieces: the pages of files are cut into
//! pieces as files are shown there.
//!
//! Only the maker's views allow code: a process that opens the pool maps its pieces for
//! reading and writing alone.

use crate::{PAGE, VIEW};
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_ADDRESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, DiscardVirtualMemory, MapViewOfFile3,
    MemExtendedParameterAddressRequirements, UnmapViewOfFile2, VirtualAlloc, VirtualAlloc2,
    VirtualFree, VirtualProtect, VirtualQuery, VirtualUnlock, MEMORY_BASIC_INFORMATION,
    MEMORY_MAPPED_VIEW_ADDRESS, MEM_ADDRESS_REQUIREMENTS, MEM_COMMIT, MEM_EXTENDED_PARAMETER,
    MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE,
    MEM_RESERVE_PLACEHOLDER, PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_NOACCESS,
    PAGE_READONLY, PAGE_READWRITE, SEC_RESERVE,
};
use windows_sys::Win32::System::ProcessStatus::{
    QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Joins the placeholders of a range into one (`MEM_COALESCE_PLACEHOLDERS`).
const COALESCE: u32 = 0x1;

/// How long a piece is. A call of the host takes about as long for this much as for one page.
const PART: u64 = VIEW;

/// Each piece that is made gets a number no other one had, so a view of a piece that went is
/// never taken for a view of the one made in its place.
static MADE: AtomicU64 = AtomicU64::new(0);

/// A piece in this process: its section, its number, and whether its view is there.
#[derive(Clone, Copy)]
struct Piece {
    section: HANDLE,
    made: u64,
    shown: bool,
    // A view of the kernel's image file ([`Section::show_code`]) and no piece of the pool: its
    // section is the file's, which the pool neither gives nor closes.
    file: bool,
}

pub(crate) struct Section {
    base: *mut u8,
    // Whether this process made the pool: its views may hold code, and it makes the pieces.
    code: bool,
    len: u64,
    // Which parts are committed, a bit each: those that have a piece. Only the maker knows.
    ready: Option<Vec<AtomicU64>>,
    // The pieces this process has, by part. Held while one is made, mapped or taken away, and
    // while pages have another access for a moment.
    pieces: Mutex<BTreeMap<u64, Piece>>,
    // How many times each part is held mapped whatever is attached from it ([`Section::pin`]).
    pinned: Mutex<BTreeMap<u64, u64>>,
    room: Option<Room>,
}

/// The addresses after a pool's pieces, for pages of files.
struct Room {
    base: *mut u8,
    len: usize,
    // How many bytes of pages each piece shows, by where the piece is in the room. What is
    // between two of them is one placeholder, however often pieces of it were shown: the host
    // keeps a record of each, in memory it cannot page out.
    shown: Mutex<BTreeMap<u64, usize>>,
}

// SAFETY: the views are raw memory reached through pointers the callers answer for, and the
// handles are of kernel objects any thread may use.
unsafe impl Send for Section {}
// SAFETY: as above.
unsafe impl Sync for Section {}

/// A placeholder of `len` bytes at a multiple of `block` that the system chooses. `block` is a
/// power of two and at least [`VIEW`], which is what the system aligns to by itself.
fn reserve(len: usize, block: u64) -> Result<*mut u8> {
    let mut place = MEM_ADDRESS_REQUIREMENTS {
        LowestStartingAddress: std::ptr::null_mut(),
        HighestEndingAddress: std::ptr::null_mut(),
        Alignment: block as usize,
    };
    // SAFETY: the structure is plain data, and zero is a valid value of it.
    let mut asked: MEM_EXTENDED_PARAMETER = unsafe { std::mem::zeroed() };
    asked.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    asked.Anonymous2.Pointer = (&raw mut place).cast();
    // SAFETY: a new range that the system chooses; nothing of this process is touched. The
    // parameter and what it points to are there until the call is back.
    let base: *mut u8 = unsafe {
        VirtualAlloc2(
            GetCurrentProcess(),
            std::ptr::null(),
            len,
            MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
            PAGE_NOACCESS,
            &raw mut asked,
            1,
        )
    }
    .cast();
    if base.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(base)
}

impl Section {
    pub(crate) fn create(len: u64, room: u64, block: u64) -> Result<Self> {
        let base = reserve((len + room) as usize, block)?;
        let room = match room {
            0 => None,
            room => {
                if let Err(error) = split(base, len as usize) {
                    // SAFETY: the range was made above, and is still one placeholder.
                    unsafe { VirtualFree(base.cast(), 0, MEM_RELEASE) };
                    return Err(error);
                }
                Some(Room {
                    // SAFETY: inside the range made above.
                    base: unsafe { base.add(len as usize) },
                    len: room as usize,
                    shown: Mutex::new(BTreeMap::new()),
                })
            }
        };
        Ok(Self {
            base,
            code: true,
            len,
            ready: Some(no_parts(len)),
            pieces: Mutex::default(),
            pinned: Mutex::default(),
            room,
        })
    }

    /// Addresses for a pool of `len` bytes that another process made, with no piece yet.
    pub(crate) fn open(len: u64) -> Result<Self> {
        Ok(Self {
            base: reserve(len as usize, VIEW)?,
            code: false,
            len,
            ready: None,
            pieces: Mutex::default(),
            pinned: Mutex::default(),
            room: None,
        })
    }

    pub(crate) fn show_file(
        &self,
        piece: u64,
        file: u32,
        from: u64,
        len: u64,
        write: bool,
    ) -> Result<()> {
        self.room()?.show(piece, file, from, len as usize, write)
    }

    pub(crate) fn hide_file(&self, piece: u64) -> Result<()> {
        self.room()?.hide(piece)
    }

    fn room(&self) -> Result<&Room> {
        self.room
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "the pool has no room for files"))
    }

    fn pieces(&self) -> MutexGuard<'_, BTreeMap<u64, Piece>> {
        self.pieces.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// How many bytes part `part` has: a whole piece but at the end.
    fn part_len(&self, part: u64) -> u64 {
        (self.len - part * PART).min(PART)
    }

    fn at(&self, part: u64) -> *mut u8 {
        // SAFETY: the part is inside the pool's addresses, as the callers checked.
        unsafe { self.base.add((part * PART) as usize) }
    }

    /// Maps `piece` at part `part`, which has none.
    fn map(&self, part: u64, piece: Piece, access: u32) -> Result<()> {
        let at = self.at(part);
        let len = self.part_len(part) as usize;
        // The view needs a placeholder of exactly its size. One that is that already (the part
        // had a piece before, between two that are there) is refused as one that cannot be split.
        match split(at, len) {
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        // SAFETY: the placeholder is the part's, and the section is a piece of the part's length.
        unsafe { replace(piece.section, at, 0, len, access) }
    }

    /// Takes the view of part `part` away, and makes its addresses one placeholder with the
    /// free ones around them. The caller has taken the part out of `pieces`.
    ///
    /// Only a view bounds a placeholder: a piece that is kept without one ([`Section::hide`])
    /// was joined to the placeholders around it, so the free range runs from the view before
    /// to the view after. Bounded at such a piece, the range would begin or end inside a
    /// placeholder, which the host refuses (ERROR_INVALID_ADDRESS).
    fn unmap(&self, pieces: &BTreeMap<u64, Piece>, part: u64) -> Result<()> {
        let view = MEMORY_MAPPED_VIEW_ADDRESS {
            Value: self.at(part).cast(),
        };
        // SAFETY: a view of this section begins there, and nobody reaches it by the callers'
        // contracts.
        if unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) } == 0 {
            return Err(Error::last_os_error());
        }
        let from = (pieces.range(..part).rev())
            .find(|(_, piece)| piece.shown)
            .map_or(0, |(&other, _)| other + 1);
        let to = (pieces.range(part..))
            .find(|(_, piece)| piece.shown)
            .map_or(self.len.div_ceil(PART), |(&other, _)| other);
        if to - from == 1 {
            return Ok(());
        }
        let end = (to * PART).min(self.len);
        // SAFETY: only placeholders are in the range, which begins and ends where a piece does.
        let done = unsafe {
            VirtualFree(
                self.at(from).cast(),
                (end - from * PART) as usize,
                MEM_RELEASE | COALESCE,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }

    /// The piece of the part that holds `at`, as this process has it: its handle here and its
    /// number. `None` when the part has none.
    pub(crate) fn piece(&self, at: u64) -> Option<(usize, u64)> {
        (self.pieces().get(&(at / PART)))
            .filter(|piece| !piece.file)
            .map(|piece| (piece.section as usize, piece.made))
    }

    /// Maps the piece whose handle in this process is `handle` at the part that holds `at`. It
    /// takes the place of what this process had there.
    ///
    /// # Safety
    ///
    /// `handle` is this process's own handle of a piece of the pool, of the part's length,
    /// which nothing else uses or closes.
    pub(crate) unsafe fn give(&self, at: u64, handle: usize) -> Result<()> {
        let part = at / PART;
        let mut pieces = self.pieces();
        if let Some(old) = pieces.remove(&part) {
            if old.shown {
                self.unmap(&pieces, part)?;
            }
            // SAFETY: the handle is this pool's own.
            unsafe { CloseHandle(old.section) };
        }
        let piece = Piece {
            section: handle as HANDLE,
            made: 0,
            shown: true,
            file: false,
        };
        if let Err(error) = self.map(part, piece, PAGE_READWRITE) {
            // SAFETY: the caller gave the handle to this pool.
            unsafe { CloseHandle(piece.section) };
            return Err(error);
        }
        pieces.insert(part, piece);
        Ok(())
    }

    /// Takes the piece at the part that holds `at` away from this process, if it has one, and
    /// closes it. Returns its number.
    pub(crate) fn take(&self, at: u64) -> Result<Option<u64>> {
        let part = at / PART;
        let mut pieces = self.pieces();
        // The image file's views stay as long as the pool.
        if pieces.get(&part).is_none_or(|piece| piece.file) {
            return Ok(None);
        }
        let Some(piece) = pieces.remove(&part) else {
            return Ok(None);
        };
        if let Some(ready) = &self.ready {
            ready[(part / 64) as usize].fetch_and(!(1 << (part % 64)), Ordering::Release);
        }
        if piece.shown {
            self.unmap(&pieces, part)?;
        }
        // SAFETY: the handle is this pool's own, and its view is gone.
        unsafe { CloseHandle(piece.section) };
        Ok(Some(piece.made))
    }

    /// Has the views of the pieces this process has in the `len` bytes from `at` be there. A
    /// part it has no piece of stays as it is.
    pub(crate) fn show(&self, at: u64, len: u64) -> Result<()> {
        let mut pieces = self.pieces();
        for part in at / PART..(at + len.max(1)).div_ceil(PART) {
            let Some(piece) = pieces.get(&part).copied().filter(|piece| !piece.shown) else {
                continue;
            };
            self.map(part, piece, PAGE_READWRITE)?;
            pieces.insert(
                part,
                Piece {
                    shown: true,
                    ..piece
                },
            );
        }
        Ok(())
    }

    /// Takes away this process's view of the piece at part of `at`, and keeps the piece: nothing
    /// is attached from it, and its view costs the host page tables for nothing until a page of
    /// it is attached again ([`Section::show`]). Not for the maker, nor for a pinned part.
    pub(crate) fn hide(&self, at: u64) -> Result<()> {
        let part = at / PART;
        if self.ready.is_some() || self.pinned().contains_key(&part) {
            return Ok(());
        }
        let mut pieces = self.pieces();
        let Some(piece) = pieces.get(&part).copied().filter(|piece| piece.shown) else {
            return Ok(());
        };
        pieces.remove(&part);
        let unmapped = self.unmap(&pieces, part);
        pieces.insert(
            part,
            Piece {
                shown: unmapped.is_err(),
                ..piece
            },
        );
        unmapped
    }

    /// Keeps the views of the pieces in the `len` bytes from `at` there until as many
    /// [`Section::unpin`], whatever is attached: a queue of changes is read there.
    pub(crate) fn pin(&self, at: u64, len: u64) -> Result<()> {
        self.show(at, len)?;
        let mut pinned = self.pinned();
        for part in at / PART..(at + len.max(1)).div_ceil(PART) {
            *pinned.entry(part).or_default() += 1;
        }
        Ok(())
    }

    pub(crate) fn unpin(&self, at: u64, len: u64) {
        let mut pinned = self.pinned();
        for part in at / PART..(at + len.max(1)).div_ceil(PART) {
            if let Some(count) = pinned.get_mut(&part) {
                *count -= 1;
                if *count == 0 {
                    pinned.remove(&part);
                }
            }
        }
    }

    fn pinned(&self) -> MutexGuard<'_, BTreeMap<u64, u64>> {
        self.pinned.lock().unwrap_or_else(|held| held.into_inner())
    }

    pub(crate) fn base(&self) -> *mut u8 {
        self.base
    }

    pub(crate) fn commit(&self, at: u64, len: u64) -> Result<()> {
        let Some(ready) = &self.ready else {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces",
            ));
        };
        let parts = at / PART..(at + len).div_ceil(PART);
        if parts.clone().all(|part| is_ready(ready, part)) {
            return Ok(());
        }
        let mut pieces = self.pieces();
        for part in parts.filter(|&part| !is_ready(ready, part)) {
            match pieces.get(&part) {
                // The pages of the image file's views are there already.
                Some(piece) if piece.file => continue,
                // A piece made for lending ([`Section::reserve`]): its pages are committed in
                // its own section, so every process that has a view of it has them too.
                Some(_) => {
                    // SAFETY: the part's view of a section made with its pages reserved.
                    let done = unsafe {
                        VirtualAlloc(
                            self.at(part).cast(),
                            self.part_len(part) as usize,
                            MEM_COMMIT,
                            PAGE_READWRITE,
                        )
                    };
                    if done.is_null() {
                        return Err(Error::last_os_error());
                    }
                    ready[(part / 64) as usize].fetch_or(1 << (part % 64), Ordering::Release);
                    continue;
                }
                None => {}
            }
            let piece = make(self.part_len(part))?;
            // The kernel's code is in its memory: the maker's views may be given code later
            // ([`Section::allow_code`]), and hold none before.
            let mapped = self
                .map(part, piece, PAGE_EXECUTE_READWRITE)
                .and_then(|()| {
                    let at = self.at(part);
                    protect(at, self.part_len(part), PAGE_READWRITE).map(drop)
                });
            if let Err(error) = mapped {
                // SAFETY: the handle was made above, and nothing else has it.
                unsafe { CloseHandle(piece.section) };
                return Err(error);
            }
            pieces.insert(part, piece);
            ready[(part / 64) as usize].fetch_or(1 << (part % 64), Ordering::Release);
        }
        Ok(())
    }

    /// Makes a piece for the part that holds `at`, if it has none, and commits none of it: a
    /// section whose pages are only reserved, to be lent before anything is written there. Its
    /// pages are committed a whole part at a time when they are first touched, here
    /// ([`Section::commit`]) or in another view of it ([`crate::gather::CommittedOnTouch`]), and
    /// every view has them then. For the maker.
    pub(crate) fn reserve(&self, at: u64) -> Result<()> {
        if self.ready.is_none() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool makes its pieces",
            ));
        }
        let part = at / PART;
        let mut pieces = self.pieces();
        if pieces.contains_key(&part) {
            return Ok(());
        }
        let piece = make_reserved(self.part_len(part))?;
        if let Err(error) = self.map(part, piece, PAGE_EXECUTE_READWRITE) {
            // SAFETY: the handle was made above, and nothing else has it.
            unsafe { CloseHandle(piece.section) };
            return Err(error);
        }
        pieces.insert(part, piece);
        Ok(())
    }

    /// Shows the `len` bytes of `code` from byte `from` at `at`, a whole part that has no piece
    /// yet, for running and for writing as a copy.
    pub(crate) fn show_code(
        &self,
        at: u64,
        code: &crate::code::host::Code,
        from: u64,
        len: u64,
    ) -> Result<()> {
        let part = at / PART;
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        let mut pieces = self.pieces();
        if at % PART != 0 || len != self.part_len(part) || pieces.contains_key(&part) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "the image file is shown in a whole part that has no piece",
            ));
        }
        let at = self.at(part);
        match split(at, len as usize) {
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        // SAFETY: the placeholder is the part's, and the bytes are inside the file's section.
        unsafe {
            replace(
                code.section(),
                at,
                from,
                len as usize,
                PAGE_EXECUTE_WRITECOPY,
            )?
        };
        pieces.insert(
            part,
            Piece {
                section: std::ptr::null_mut(),
                made: 0,
                shown: true,
                file: true,
            },
        );
        Ok(())
    }

    /// Of the pages of the image file's views in the `len` bytes from `at`, those in this
    /// process's working set: shared ones are the host's cache of the file, private ones were
    /// written and are this process's own.
    pub(crate) fn code_pages(&self, at: u64, len: u64) -> Result<crate::CodePages> {
        let shown: Vec<u64> = (self.pieces().iter())
            .filter(|(&part, piece)| piece.file && part * PART < at + len && at < (part + 1) * PART)
            .map(|(&part, _)| part)
            .collect();
        let mut pages = crate::CodePages::default();
        for part in shown {
            let from = (part * PART).max(at);
            let to = ((part + 1) * PART).min(at + len);
            let mut asked: Vec<PSAPI_WORKING_SET_EX_INFORMATION> = (from..to)
                .step_by(PAGE as usize)
                .map(|page| PSAPI_WORKING_SET_EX_INFORMATION {
                    // SAFETY: inside the pool's addresses; only asked about.
                    VirtualAddress: unsafe { self.base.add(page as usize) }.cast(),
                    // SAFETY: zeros are a value of the type, and the call fills it.
                    VirtualAttributes: unsafe { std::mem::zeroed() },
                })
                .collect();
            // SAFETY: the records are this function's, of the size given.
            let told = unsafe {
                QueryWorkingSetEx(
                    GetCurrentProcess(),
                    asked.as_mut_ptr().cast(),
                    (asked.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
                )
            };
            if told == 0 {
                return Err(Error::last_os_error());
            }
            for page in &asked {
                // SAFETY: the call wrote the record; every bit pattern is a value of it.
                let flags = unsafe { page.VirtualAttributes.Flags };
                // Bit 0: the page is in the working set. Bit 15: it can be shared.
                match (flags & 1 != 0, flags & 1 << 15 != 0) {
                    (true, true) => pages.cached += PAGE,
                    (true, false) => pages.own += PAGE,
                    _ => {}
                }
            }
        }
        Ok(pages)
    }

    pub(crate) fn parts(&self) -> *const u64 {
        self.ready
            .as_ref()
            .map_or(std::ptr::null(), |ready| ready.as_ptr().cast())
    }

    /// Where this process shows pieces of the pool, and how long each is: every piece it has a
    /// view of, but those of the kernel's image file.
    pub(crate) fn shown_parts(&self) -> Vec<(u64, u64)> {
        (self.pieces().iter())
            .filter(|(_, piece)| piece.shown && !piece.file)
            .map(|(&part, _)| (part * PART, self.part_len(part)))
            .collect()
    }

    /// Each piece of the pool this process has, by its number: where it begins.
    pub(crate) fn made_places(&self) -> std::collections::HashMap<u64, u64> {
        (self.pieces().iter())
            .filter(|(_, piece)| !piece.file)
            .map(|(&part, piece)| (piece.made, part * PART))
            .collect()
    }

    /// Where each committed piece begins, for the maker.
    pub(crate) fn committed_pieces(&self) -> Vec<u64> {
        let Some(ready) = &self.ready else {
            return Vec::new();
        };
        (0..self.len.div_ceil(PART))
            .filter(|&part| is_ready(ready, part))
            .map(|part| part * PART)
            .collect()
    }

    /// How many bytes are committed, for the maker.
    pub(crate) fn committed(&self) -> u64 {
        let parts = self.ready.iter().flatten();
        let parts: u32 = parts
            .map(|it| it.load(Ordering::Acquire).count_ones())
            .sum();
        (u64::from(parts) * PART).min(self.len)
    }

    /// Whether a read or a write of the byte at `at`, which the host refused, can be done now.
    pub(crate) fn touched(&self, at: u64) -> bool {
        if self.commit(at - at % PAGE, PAGE).is_err() {
            return false;
        }
        // Another thread may have committed it since, or the page is shut.
        let _pieces = self.pieces();
        // SAFETY: zeros are a value of the type, and the call fills it.
        let mut about: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: the address is inside the pool, as `Pool` checked, and is only asked about.
        let told = unsafe {
            VirtualQuery(
                self.base.add(at as usize).cast(),
                &mut about,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        told != 0 && about.State == MEM_COMMIT && about.Protect != PAGE_NOACCESS
    }

    /// Calls `each` for every part of the `len` bytes from `at`, with the bytes in it.
    fn each_part(
        &self,
        at: u64,
        len: u64,
        mut each: impl FnMut(u64, u64, u64) -> Result<()>,
    ) -> Result<()> {
        let mut done = at;
        while done < at + len {
            let part = done / PART;
            let to = ((part + 1) * PART).min(at + len);
            each(part, done, to - done)?;
            done = to;
        }
        Ok(())
    }
}

impl Section {
    pub(crate) fn allow_code(&self, at: u64, len: u64) -> Result<()> {
        if !self.code {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only the process that made the pool runs code in it",
            ));
        }
        self.each_part(at, len, |_, at, len| {
            // SAFETY: the range is inside one view, committed, as `Pool` and its caller answer
            // for; the pages keep their contents.
            protect(
                unsafe { self.base.add(at as usize) },
                len,
                PAGE_EXECUTE_READWRITE,
            )
            .map(drop)
        })
    }

    pub(crate) fn shut(&self, at: u64, len: u64, shut: bool) -> Result<()> {
        self.commit(at, len)?;
        let _pieces = self.pieces();
        let access = if shut { PAGE_NOACCESS } else { PAGE_READWRITE };
        self.each_part(at, len, |_, at, len| {
            // SAFETY: as in `allow_code`. A touch that the new access does not allow is a fault,
            // which is the caller's to answer for.
            protect(unsafe { self.base.add(at as usize) }, len, access).map(drop)
        })
    }

    /// Gives the host back the memory of the whole pages from `at` for `len` bytes. A piece
    /// they cover whole goes, with what the host set aside for it; of the others, the host
    /// takes the memory and keeps the place. Returns the parts whose pieces went, each with the
    /// number of its piece.
    pub(crate) fn discard(&self, at: u64, len: u64) -> Result<Vec<(u64, u64)>> {
        let mut gone = Vec::new();
        let Some(ready) = &self.ready else {
            return Ok(gone);
        };
        self.each_part(at, len, |part, at, len| {
            if !is_ready(ready, part) {
                // What was never committed has no memory to give back.
                return Ok(());
            }
            // A view of a piece is a range of its own, so this costs the same wherever it is.
            // The pages go first, also from the piece itself: a page of the kernel's that is
            // shown a second time ([`crate::Window`]) or attached to a compartment holds the
            // piece, but not its memory.
            // SAFETY: the range is inside one committed view; the call drops the pages'
            // contents and nothing else.
            let error =
                unsafe { DiscardVirtualMemory(self.base.add(at as usize).cast(), len as usize) };
            if error != 0 {
                return Err(Error::from_raw_os_error(error as i32));
            }
            // A piece that is free as a whole goes, and the host has back what it set aside.
            if len == self.part_len(part) {
                if let Some(made) = self.take(at)? {
                    gone.push((part * PART, made));
                }
            }
            Ok(())
        })?;
        Ok(gone)
    }

    pub(crate) fn let_go(&self, at: u64, len: u64) {
        let _ = self.each_part(at, len, |_, at, len| {
            // Unlocking pages that are not locked takes them out of the process's working set.
            // The call then says they were not locked, which is no failure here.
            // SAFETY: the range is inside one view, as `Pool` checked; the pages stay readable
            // and keep their contents.
            unsafe { VirtualUnlock(self.base.add(at as usize).cast(), len as usize) };
            Ok(())
        });
    }
}

/// A new piece of `len` bytes, committed: the host sets aside memory for all of it now, and has
/// it back when the piece goes.
///
/// A piece is a section, not memory private to the kernel's process, also where it holds only
/// the kernel's own data (slab, page tables, stacks) that no guest process is ever given. The
/// kernel shows such pages at a second address of its own: a large allocation made of pages
/// that are not in order (vmalloc), and the records of the pages (vmemmap). Windows shows
/// memory at a second address only as a view of a section; memory private to a process has one
/// address and no other. A piece that no guest process was given is mapped by the kernel's
/// process alone, so the host counts it as that process's and trims it with that process's
/// working set. The guests report it as the kernel's own, apart from the pieces they share.
fn make(len: u64) -> Result<Piece> {
    make_section(len, PAGE_EXECUTE_READWRITE)
}

/// A piece whose pages are only reserved: the host sets nothing aside for one of them before it
/// is committed in the section.
fn make_reserved(len: u64) -> Result<Piece> {
    make_section(len, PAGE_EXECUTE_READWRITE | SEC_RESERVE)
}

fn make_section(len: u64, protect: u32) -> Result<Piece> {
    // No name that another program could open, and not inherited: a guest process is given a
    // handle of its own.
    // SAFETY: the call takes plain values; no attributes and no name are passed.
    let section = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            protect,
            0,
            len as u32,
            std::ptr::null(),
        )
    };
    if section.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(Piece {
        section,
        made: MADE.fetch_add(1, Ordering::Relaxed) + 1,
        shown: true,
        file: false,
    })
}

/// Gives the `len` bytes of committed pages at `at`, inside one view, another access, and returns
/// the first one's access before. They keep their contents.
fn protect(at: *mut u8, len: u64, access: u32) -> Result<u32> {
    let mut before = 0;
    // SAFETY: the callers answer for the range being theirs.
    let done = unsafe { VirtualProtect(at.cast(), len as usize, access, &mut before) };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(before)
}

fn no_parts(len: u64) -> Vec<AtomicU64> {
    let words = len.div_ceil(PART).div_ceil(64);
    (0..words).map(|_| AtomicU64::new(0)).collect()
}

fn is_ready(ready: &[AtomicU64], part: u64) -> bool {
    ready[(part / 64) as usize].load(Ordering::Acquire) & 1 << (part % 64) != 0
}

/// Makes the first `len` bytes of the placeholder at `at` a placeholder of their own.
fn split(at: *mut u8, len: usize) -> Result<()> {
    // SAFETY: the call changes placeholders only, and fails for anything else.
    let done = unsafe { VirtualFree(at.cast(), len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) };
    if done == 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Puts a view of `section` in place of the placeholder at `at`, which is exactly the whole
/// pages that `len` bytes take. The host refuses a length past the end of the section, also
/// within the last page, so the last bytes of a file are asked for as they are.
///
/// # Safety
///
/// `section` is a handle of a section. Nobody uses the addresses for anything else.
unsafe fn replace(section: HANDLE, at: *mut u8, from: u64, len: usize, access: u32) -> Result<()> {
    // SAFETY: the caller's contract; the call fails where there is no such placeholder.
    let view = unsafe {
        MapViewOfFile3(
            section,
            GetCurrentProcess(),
            at.cast(),
            from,
            len,
            MEM_REPLACE_PLACEHOLDER,
            access,
            std::ptr::null_mut(),
            0,
        )
    };
    if view.Value.is_null() {
        return Err(Error::last_os_error());
    }
    Ok(())
}

// SAFETY: the room is raw addresses reached through pointers the callers answer for, and what
// is shown there is changed under the lock.
unsafe impl Send for Room {}
// SAFETY: as above.
unsafe impl Sync for Room {}

impl Room {
    fn show(&self, piece: u64, file: u32, from: u64, len: usize, write: bool) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        self.clear(&mut shown, piece)?;
        // SAFETY: the piece is inside the room, as `Pool` checked.
        let at = unsafe { self.base.add(piece as usize) };
        let pages = len.next_multiple_of(PAGE as usize);
        // The view needs a placeholder of exactly its own size: the piece's, or the part of it
        // that the file has.
        match split(at, VIEW as usize) {
            // It is exactly a piece already: it was shown before, or is all that is left.
            Err(error) if error.raw_os_error() == Some(ERROR_INVALID_ADDRESS as i32) => {}
            done => done?,
        }
        if pages != VIEW as usize {
            split(at, pages)?;
        }
        let access = if write { PAGE_READWRITE } else { PAGE_READONLY };
        // SAFETY: `file` is the handle of a file's memory, which `Pool` was given.
        if let Err(error) = unsafe { replace(file as usize as HANDLE, at, from, len, access) } {
            self.join(&shown, piece, pages)?;
            return Err(error);
        }
        shown.insert(piece, pages);
        Ok(())
    }

    fn hide(&self, piece: u64) -> Result<()> {
        let mut shown = self.shown.lock().unwrap_or_else(|held| held.into_inner());
        self.clear(&mut shown, piece)
    }

    /// Takes away the view at `piece`, if there is one.
    fn clear(&self, shown: &mut BTreeMap<u64, usize>, piece: u64) -> Result<()> {
        let Some(&len) = shown.get(&piece) else {
            return Ok(());
        };
        // SAFETY: the piece is inside the room, and a view of this room begins there.
        let at = unsafe { self.base.add(piece as usize) };
        // SAFETY: as above.
        let done = unsafe {
            UnmapViewOfFile2(
                GetCurrentProcess(),
                MEMORY_MAPPED_VIEW_ADDRESS { Value: at.cast() },
                MEM_PRESERVE_PLACEHOLDER,
            )
        };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        shown.remove(&piece);
        self.join(shown, piece, len)
    }

    /// Makes `piece`, which has no view any more, one placeholder with what is free around it.
    /// A view that was shorter than the piece, with its `len` bytes of pages, left two of it.
    fn join(&self, shown: &BTreeMap<u64, usize>, piece: u64, len: usize) -> Result<()> {
        let before = shown.range(..piece).next_back();
        let from = before.map_or(0, |(&other, _)| other + VIEW);
        let after = shown.range(piece..).next();
        let to = after.map_or(self.len as u64, |(&other, _)| other);
        if to - from == VIEW && len == VIEW as usize {
            return Ok(());
        }
        // SAFETY: the range is this room's, and begins and ends where a piece does, or the room.
        let at = unsafe { self.base.add(from as usize) };
        // SAFETY: only placeholders are in the range.
        let done = unsafe { VirtualFree(at.cast(), (to - from) as usize, MEM_RELEASE | COALESCE) };
        if done == 0 {
            return Err(Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let shown = self
            .shown
            .get_mut()
            .unwrap_or_else(|held| held.into_inner());
        let pieces: Vec<u64> = shown.keys().copied().collect();
        let mut shown = std::mem::take(shown);
        for piece in pieces {
            let _ = self.clear(&mut shown, piece);
        }
        // SAFETY: the range is this value's own: placeholders only, joined and then released.
        unsafe {
            VirtualFree(self.base.cast(), self.len, MEM_RELEASE | COALESCE);
            VirtualFree(self.base.cast(), 0, MEM_RELEASE);
        }
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        let mut left = std::mem::take(
            self.pieces
                .get_mut()
                .unwrap_or_else(|held| held.into_inner()),
        );
        let parts: Vec<u64> = left.keys().copied().collect();
        for part in parts {
            if let Some(piece) = left.remove(&part) {
                if piece.shown {
                    let _ = self.unmap(&left, part);
                }
                if !piece.file {
                    // SAFETY: the handle is this value's own, and its view is gone.
                    unsafe { CloseHandle(piece.section) };
                }
            }
        }
        // SAFETY: the pool's addresses are one placeholder again, this value's own.
        unsafe { VirtualFree(self.base.cast(), 0, MEM_RELEASE) };
    }
}
