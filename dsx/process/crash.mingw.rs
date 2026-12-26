//! A program that ends wrongly on Windows: it says so and sleeps, and the starter writes a
//! minidump of it with the system's own writer. The job the program runs in ends with the
//! starter, so nothing sleeps after it.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Error, ErrorKind, Result, Seek};
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    MemoryCallback, MiniDumpWithThreadInfo, MiniDumpWithUnloadedModules,
    SetUnhandledExceptionFilter, EXCEPTION_POINTERS, MINIDUMP_CALLBACK_INFORMATION,
    MINIDUMP_CALLBACK_INPUT, MINIDUMP_CALLBACK_OUTPUT, MINIDUMP_CALLBACK_OUTPUT_0_0,
    MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MINIDUMP_USER_STREAM_INFORMATION,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Memory::{
    VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, Sleep, INFINITE, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_INFORMATION, PROCESS_TERMINATE, PROCESS_VM_READ,
};

use super::Fallen;
use crate::contain::Contained;

pub(super) const DUMP: Option<&str> = Some("dmp");
pub(super) const REPORTS: Option<&str> = None;

/// How much of a stack that is not a thread's own goes into the dump.
const STACK: u64 = 64 << 10;

/// Goes on with the search for a handler: the system then ends the process.
const CONTINUE_SEARCH: i32 = 0;

pub(super) fn follow() {
    // SAFETY: the function lives as long as the program.
    unsafe { SetUnhandledExceptionFilter(Some(unhandled)) };
}

/// The guest process's memory is not its host process's, so its host process may know the word.
pub(super) fn for_guests(word: &'static str) -> &'static str {
    word
}

pub(super) fn follow_kernel(given: &[u8]) {
    if let Ok(word) = given.try_into() {
        let _ = super::STARTER.set(word);
        follow();
    }
}

unsafe extern "system" fn unhandled(exception: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system gives the exception it could find no handler for.
    let code = unsafe { (*(*exception).ExceptionRecord).ExceptionCode };
    super::fall(code as u32, exception as u64, 0);
    CONTINUE_SEARCH
}

/// Nobody watches, and nothing is to do before the process ends.
pub(super) fn fall_unsaid() {}

pub(super) fn thread() -> u32 {
    // SAFETY: a plain call.
    unsafe { GetCurrentThreadId() }
}

pub(super) fn print(line: &[u8]) {
    // SAFETY: the call only answers which handle that is.
    let output = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    // In a guest process a call with a handle that is none ends it before it says anything.
    if output.is_null() || output == INVALID_HANDLE_VALUE {
        return;
    }
    let mut written = 0;
    // SAFETY: the bytes live for the call, which the handle waits for.
    unsafe {
        WriteFile(
            output,
            line.as_ptr(),
            line.len() as u32,
            &mut written,
            null_mut(),
        )
    };
}

pub(super) fn wait(_code: u32) {
    loop {
        // SAFETY: a plain call.
        unsafe { Sleep(INFINITE) };
    }
}

/// A process the kernel's process started, opened by the number it said.
struct Opened(HANDLE);

impl Opened {
    fn of(fallen: &Fallen, kernel: &Contained) -> Result<Opened> {
        // SAFETY: plain values; the handle is this value's own.
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION
                    | PROCESS_VM_READ
                    | PROCESS_DUP_HANDLE
                    | PROCESS_TERMINATE,
                0,
                fallen.process,
            )
        };
        if process.is_null() {
            return Err(Error::last_os_error());
        }
        let opened = Opened(process);
        // The number is what a program in the container says: it may name no other's.
        match kernel.0.holds(process)? {
            true => Ok(opened),
            false => Err(Error::new(
                ErrorKind::PermissionDenied,
                "the process does not run in the container of the kernel's",
            )),
        }
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) fn end(fallen: &Fallen, kernel: &Contained) -> Result<()> {
    let process = Opened::of(fallen, kernel)?;
    // It said that it cannot go on.
    // SAFETY: the handle is open.
    unsafe { crate::ended::host::end_other(process.0, fallen.code) }
}

/// `MiniDumpWriteDump` of the system's `dbghelp.dll`.
type WriteDump = unsafe extern "system" fn(
    HANDLE,
    u32,
    HANDLE,
    MINIDUMP_TYPE,
    *const MINIDUMP_EXCEPTION_INFORMATION,
    *const MINIDUMP_USER_STREAM_INFORMATION,
    *const MINIDUMP_CALLBACK_INFORMATION,
) -> i32;

/// What the library says, `ERROR_BAD_LENGTH` as an `HRESULT`, when the list of the process's modules grew as it
/// read it: the process loads one. Windows has the caller ask again then (`CreateToolhelp32Snapshot`).
const GREW: i32 = 0x8007_0018_u32 as i32;
/// How often it is asked in all: a process loads no more modules than that one after the other.
const ASKED: usize = 100;

/// The library takes one call at a time.
static WRITER: Mutex<()> = Mutex::new(());

pub(super) fn dump(fallen: &Fallen, kernel: &Contained, into: &File) -> Result<()> {
    match fallen.kernel {
        true => write(kernel.0.handle(), kernel.id(), fallen, into),
        false => {
            let process = Opened::of(fallen, kernel)?;
            write(process.0, fallen.process, fallen, into)
        }
    }
}

fn write(process: HANDLE, id: u32, fallen: &Fallen, into: &File) -> Result<()> {
    let _one = WRITER.lock().unwrap_or_else(|held| held.into_inner());
    let name: Vec<u16> = "dbghelp.dll\0".encode_utf16().collect();
    // Only a crash loads the library, and only the system's own.
    // SAFETY: the name ends with a zero.
    let library =
        unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if library.is_null() {
        return Err(Error::last_os_error());
    }
    // SAFETY: the library is loaded and the name ends with a zero.
    let found = unsafe { GetProcAddress(library, c"MiniDumpWriteDump".as_ptr().cast()) };
    let done = match found {
        None => Err(Error::last_os_error()),
        Some(found) => {
            // SAFETY: the function of that name has this type.
            let write: WriteDump = unsafe { std::mem::transmute(found) };
            let exception = MINIDUMP_EXCEPTION_INFORMATION {
                ThreadId: fallen.thread,
                ExceptionPointers: fallen.exception as *mut _,
                // The record is in the memory of the process the dump is of.
                ClientPointers: 1,
            };
            let once = || {
                let mut stack = readable(process, fallen.stack);
                let more = MINIDUMP_CALLBACK_INFORMATION {
                    CallbackRoutine: Some(asked),
                    CallbackParam: std::ptr::from_mut(&mut stack).cast(),
                };
                // SAFETY: the process and the file are open, and the rest lives for the call.
                let written = unsafe {
                    write(
                        process,
                        id,
                        into.as_raw_handle() as HANDLE,
                        MiniDumpWithThreadInfo | MiniDumpWithUnloadedModules,
                        match fallen.exception {
                            0 => null(),
                            _ => &exception,
                        },
                        null(),
                        &more,
                    )
                };
                match written {
                    0 => Err(Error::last_os_error()),
                    _ => Ok(()),
                }
            };
            let mut done = once();
            for _ in 1..ASKED {
                match &done {
                    Err(why) if why.raw_os_error() == Some(GREW) => {}
                    _ => break,
                }
                // What the last one wrote of a dump is no part of the next.
                let mut file = into;
                done = (file.set_len(0).and_then(|()| file.rewind())).and_then(|()| once());
            }
            done
        }
    };
    // SAFETY: nothing of the library is used any more.
    unsafe { FreeLibrary(library) };
    done
}

/// Where the memory from `at` can be read, and how far, up to [`STACK`]. Nothing at 0.
fn readable(process: HANDLE, at: u64) -> (u64, u32) {
    // SAFETY: a plain structure the call fills.
    let mut region: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the process is open and the structure is as long as said.
    let known = at != 0
        && unsafe {
            VirtualQueryEx(
                process,
                at as *const c_void,
                &mut region,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        } != 0
        && region.State == MEM_COMMIT
        && region.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0;
    match known {
        true => {
            let end = region.BaseAddress as u64 + region.RegionSize as u64;
            (at, (end - at).min(STACK) as u32)
        }
        false => (0, 0),
    }
}

/// What the writer asks while it writes: the memory to add. Everything else is as it does it.
unsafe extern "system" fn asked(
    stack: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> i32 {
    // SAFETY: the writer gives its own structures, and `stack` is what `write` gave it.
    unsafe {
        if (*input).CallbackType == MemoryCallback as u32 {
            // Asked again until there is none.
            let (at, len) = std::mem::take(&mut *stack.cast::<(u64, u32)>());
            (*output).Anonymous.Anonymous1 = MINIDUMP_CALLBACK_OUTPUT_0_0 {
                MemoryBase: at,
                MemorySize: len,
            };
        }
    }
    1
}
