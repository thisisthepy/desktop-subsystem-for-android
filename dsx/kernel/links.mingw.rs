//! A connection over a named pipe of Windows.
//!
//! The host's own pool of threads says when something ended, so no thread waits for a
//! connection.
//!
//! A program of the host that starts again says so by opening a pipe of this process's once
//! ([`super::listens_name`]): Windows tells nobody when a named pipe is made, so the program
//! tells. This process waits for that with one connect under way on each such pipe, which the
//! pool of threads hears end; no thread of its own waits, and nothing looks on a timer. Only the
//! program's keeper may open the pipe, which Windows sees to: the pipe lets in that user (or the
//! host's service) alone, to read, and nobody to make another of it. A program inside this
//! process's container is not let in, since the pipe names no container.
//!
//! A program of the host that connects to a socket of the guest ([`super::Reach`]) opens a pipe
//! of this process's, `\\.\pipe\LOCAL\<place>`. One instance of it waits for a program at a
//! time, which the pool of threads hears connect, and the next is made then. Windows checks who
//! opens it: the pipe lets in this process's user and the host's service, to read and write, and
//! nobody to make another instance of it.

use super::{Carrier, Keeper, Link, Presence, Program, Shared};
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    AddAccessAllowedAce, CreateWellKnownSid, EqualSid, GetKernelObjectSecurity,
    GetSecurityDescriptorOwner, GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor,
    IsWellKnownSid, RevertToSelf, SetSecurityDescriptorDacl, TokenAppContainerSid, TokenOwner,
    TokenUser, WinLocalSystemSid, OWNER_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
    SECURITY_DESCRIPTOR, TOKEN_APPCONTAINER_INFORMATION, TOKEN_OWNER, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_APPEND_DATA, FILE_FLAG_FIRST_PIPE_INSTANCE,
    FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, ImpersonateNamedPipeClient,
    WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES,
};
use windows_sys::Win32::System::Threading::{
    CancelThreadpoolIo, CloseThreadpoolIo, CreateThreadpoolIo, GetCurrentProcess, OpenProcessToken,
    StartThreadpoolIo, TrySubmitThreadpoolCallback, PTP_CALLBACK_INSTANCE, PTP_IO,
};
use windows_sys::Win32::System::IO::{CancelIoEx, OVERLAPPED};

/// Reading and writing. All of writing to a file would ask, of a pipe, to serve it too
/// (`FILE_CREATE_PIPE_INSTANCE`, which is the same bit), and a service gives that to nobody.
const USE: u32 = (FILE_GENERIC_READ | FILE_GENERIC_WRITE) & !FILE_APPEND_DATA;

/// Reading, writing and making another instance of a pipe (`FILE_CREATE_PIPE_INSTANCE`), which
/// Windows asks all of when this process makes the next instance of its own pipe.
const SERVE: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE;

/// How long a program that has all its pipes in use may take to have another.
const BUSY_MS: u32 = 5000;

struct Asked {
    link: Arc<Link>,
    place: Vec<u16>,
    keeper: Keeper,
}

/// Opens the pipe of `program` for `link`, on a thread of the host's pool: one whose program has
/// no pipe free is waited for, which no processor of the kernel does.
pub(super) fn carry(link: &Arc<Link>, program: &Program, _: Option<&Returns>) {
    let asked = Box::into_raw(Box::new(Asked {
        link: link.clone(),
        place: (program.place.encode_utf16())
            .chain(std::iter::once(0))
            .collect(),
        keeper: program.keeper,
    }));
    // SAFETY: the call back gets `asked` once, or never when this says so.
    if unsafe { TrySubmitThreadpoolCallback(Some(open), asked.cast(), std::ptr::null()) } == 0 {
        // SAFETY: nobody else has it.
        unsafe { Box::from_raw(asked) }.link.refused();
    }
}

/// What carries a connection over `pipe`, which it closes.
pub(super) fn over(pipe: usize) -> io::Result<Box<dyn Carrier>> {
    // SAFETY: the caller gives the pipe away, which was opened to be used so.
    let pipe = unsafe { Busy::new(pipe as HANDLE, close_pipe) }?;
    Ok(Box::new(Pipe(pipe)))
}

unsafe extern "system" fn open(_: PTP_CALLBACK_INSTANCE, asked: *mut c_void) {
    // SAFETY: what `carry` handed over, once.
    let asked = unsafe { Box::from_raw(asked.cast::<Asked>()) };
    match Pipe::open(&asked.place, asked.keeper) {
        Ok(pipe) => asked.link.answered(Box::new(pipe)),
        Err(_) => asked.link.refused(),
    }
}

/// Room for what the host says of a user, aligned for any of it.
type Told = [u64; 64];

/// Whether the pipe belongs to `keeper`, by the host's own word. A user's program cannot make
/// another user its pipe's owner.
fn kept_by(pipe: HANDLE, keeper: Keeper) -> bool {
    let mut told: Told = [0; 64];
    let mut owner: PSID = std::ptr::null_mut();
    let (mut needed, mut by_default) = (0, 0);
    // SAFETY: an open pipe, and room of the size given; the owner lies in that room.
    let known = unsafe {
        GetKernelObjectSecurity(
            pipe,
            OWNER_SECURITY_INFORMATION,
            told.as_mut_ptr().cast(),
            size_of::<Told>() as u32,
            &mut needed,
        ) != 0
            && GetSecurityDescriptorOwner(told.as_mut_ptr().cast(), &mut owner, &mut by_default)
                != 0
            && !owner.is_null()
    };
    known
        && match keeper {
            // SAFETY: the owner was just read.
            Keeper::Service => unsafe { IsWellKnownSid(owner, WinLocalSystemSid) != 0 },
            Keeper::User => is_this_user(owner),
        }
}

/// Whether `owner` is who runs this process, or whom the host makes the owner of what this
/// process makes: for an administrator's process those are all administrators.
fn is_this_user(owner: PSID) -> bool {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token, closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let same = [TokenUser, TokenOwner].into_iter().any(|which| {
        let mut told: Told = [0; 64];
        let mut length = 0;
        let size = size_of::<Told>() as u32;
        // SAFETY: room of the size given, aligned for what is asked, which starts with the SID's
        // address: that lies in the same room.
        unsafe {
            if GetTokenInformation(token, which, told.as_mut_ptr().cast(), size, &mut length) == 0 {
                return false;
            }
            let who = if which == TokenUser {
                (*told.as_ptr().cast::<TOKEN_USER>()).User.Sid
            } else {
                (*told.as_ptr().cast::<TOKEN_OWNER>()).Owner
            };
            EqualSid(owner, who) != 0
        }
    });
    // SAFETY: opened above.
    unsafe { CloseHandle(token) };
    same
}

/// How something that was started for a `T` ended: the host's error number, 0 for none, and how
/// many bytes it was.
pub(crate) type Ended<T> = fn(&Arc<T>, u32, usize);

/// What is under way, as the host hands it back: the first field's address.
#[repr(C)]
struct Under {
    overlapped: OVERLAPPED,
    /// Takes the whole, whose beginning this is.
    done: unsafe fn(*mut Under, u32, usize),
}

/// One thing under way for a `T`, which it keeps.
#[repr(C)]
struct UnderFor<T> {
    under: Under,
    whose: Arc<T>,
    ended: Ended<T>,
}

/// # Safety
///
/// `under` is the beginning of an `UnderFor<T>` that was let go as a box, and is taken once.
unsafe fn ended<T>(under: *mut Under, result: u32, count: usize) {
    // SAFETY: the caller's contract.
    let under = unsafe { Box::from_raw(under.cast::<UnderFor<T>>()) };
    (under.ended)(&under.whose, result, count);
}

/// An open pipe or socket, and what is under way on it.
pub(crate) struct Busy {
    /// The handle, until it is closed.
    handle: Mutex<Option<HANDLE>>,
    io: PTP_IO,
    over: AtomicBool,
    /// How the host closes such a handle.
    shut: unsafe fn(HANDLE),
}

// SAFETY: the handles are the host's, for any thread to use.
unsafe impl Send for Busy {}
// SAFETY: as above.
unsafe impl Sync for Busy {}

impl Busy {
    /// # Safety
    ///
    /// `handle` is open for such use and the caller's, who gives it away: `shut` closes it, also
    /// when this fails.
    pub(crate) unsafe fn new(handle: HANDLE, shut: unsafe fn(HANDLE)) -> io::Result<Self> {
        // SAFETY: the caller's contract.
        let io = unsafe {
            CreateThreadpoolIo(handle, Some(done), std::ptr::null_mut(), std::ptr::null())
        };
        if io == 0 {
            let error = io::Error::last_os_error();
            // SAFETY: as above.
            unsafe { shut(handle) };
            return Err(error);
        }
        Ok(Self {
            handle: Mutex::new(Some(handle)),
            io,
            over: AtomicBool::new(false),
            shut,
        })
    }

    pub(crate) fn handle(&self) -> Option<HANDLE> {
        *self.handle.lock().unwrap_or_else(|held| held.into_inner())
    }

    /// Starts something with `begin`, which says as the host's calls do whether it did. `ended`
    /// is called once then.
    pub(crate) fn start<T: Send + Sync + 'static>(
        &self,
        whose: &Arc<T>,
        told: Ended<T>,
        begin: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<()> {
        let handle = self.handle().ok_or(io::ErrorKind::NotConnected)?;
        let under = Box::into_raw(Box::new(UnderFor {
            under: Under {
                // SAFETY: zeros are a fresh one.
                overlapped: unsafe { std::mem::zeroed() },
                done: ended::<T>,
            },
            whose: whose.clone(),
            ended: told,
        }));
        // SAFETY: the pool is told before each one that it is to hear of, and told otherwise
        // when there is none after all.
        unsafe { StartThreadpoolIo(self.io) };
        if begin(handle, under.cast()) != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            return Ok(());
        }
        // SAFETY: the host did not take it, so it is this function's again.
        unsafe {
            CancelThreadpoolIo(self.io);
            drop(Box::from_raw(under));
        }
        Err(error)
    }

    pub(super) fn read(
        &self,
        link: &Arc<Link>,
        ended: Ended<Link>,
        to: *mut u8,
        room: usize,
    ) -> io::Result<()> {
        // SAFETY: the memory is the link's, which what is under way keeps.
        self.start(link, ended, |handle, under| unsafe {
            ReadFile(handle, to, room as u32, std::ptr::null_mut(), under)
        })
    }

    pub(super) fn write(
        &self,
        link: &Arc<Link>,
        ended: Ended<Link>,
        from: *const u8,
        length: usize,
    ) -> io::Result<()> {
        // SAFETY: as above.
        self.start(link, ended, |handle, under| unsafe {
            WriteFile(handle, from, length as u32, std::ptr::null_mut(), under)
        })
    }

    pub(crate) fn cancel(&self) {
        if let Some(handle) = self.handle() {
            // SAFETY: the handle is open.
            unsafe { CancelIoEx(handle, std::ptr::null()) };
        }
    }

    /// Closes the handle at once, and what is under way on it ends as given up. [`Busy::close`]
    /// is still to be called when it has.
    pub(crate) fn abandon(&self) {
        let open = (self.handle.lock())
            .unwrap_or_else(|held| held.into_inner())
            .take();
        if let Some(handle) = open {
            // SAFETY: the one owner closes it, once.
            unsafe { (self.shut)(handle) };
        }
    }

    pub(crate) fn close(&self) {
        self.abandon();
        if !self.over.swap(true, Ordering::AcqRel) {
            // SAFETY: nothing is under way, and it is done once.
            unsafe { CloseThreadpoolIo(self.io) };
        }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe extern "system" fn done(
    _: PTP_CALLBACK_INSTANCE,
    _: *mut c_void,
    overlapped: *mut c_void,
    result: u32,
    count: usize,
    _: PTP_IO,
) {
    let under = overlapped.cast::<Under>();
    // SAFETY: what `start` handed over, once.
    unsafe { ((*under).done)(under, result, count) };
}

unsafe fn close_pipe(pipe: HANDLE) {
    // SAFETY: the caller's contract.
    unsafe { CloseHandle(pipe) };
}

struct Pipe(Busy);

/// Opens the pipe at `place` for this process's own use, as a connection of the guest's is
/// opened: for overlapped reads and writes, and only when the pipe belongs to `keeper`.
pub fn open_own(place: &str, keeper: Keeper) -> io::Result<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    let place: Vec<u16> = place.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = opened(&place, keeper)?;
    // SAFETY: opened above, and nobody else has it.
    Ok(unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) })
}

/// The pipe at `place`, opened when it belongs to `keeper`.
fn opened(place: &[u16], keeper: Keeper) -> io::Result<HANDLE> {
    let handle = loop {
        // SAFETY: the name ends with a zero. The other side may learn who this process
        // is, and may not act as it.
        let handle = unsafe {
            CreateFileW(
                place.as_ptr(),
                USE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            break handle;
        }
        let error = io::Error::last_os_error();
        // SAFETY: as above. It returns when a pipe is free, which another may take first.
        if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32)
            || unsafe { WaitNamedPipeW(place.as_ptr(), BUSY_MS) } == 0
        {
            return Err(error);
        }
    };
    if !kept_by(handle, keeper) {
        // SAFETY: opened above, and nobody else has it.
        unsafe { CloseHandle(handle) };
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(handle)
}

impl Pipe {
    fn open(place: &[u16], keeper: Keeper) -> io::Result<Self> {
        let handle = opened(place, keeper)?;
        // SAFETY: the handle was just opened for such use, and nobody else has it.
        unsafe { Busy::new(handle, close_pipe) }.map(Self)
    }
}

// A pipe that is gone tells it as an end: the host's program is done.
fn came(link: &Arc<Link>, result: u32, count: usize) {
    link.came(if result == 0 { count } else { 0 });
}

fn went(link: &Arc<Link>, result: u32, count: usize) {
    link.went(if result == 0 { count } else { 0 });
}

impl Carrier for Pipe {
    fn read(&self, link: &Arc<Link>, to: *mut u8, room: usize) -> Result<(), i32> {
        self.0.read(link, came, to, room).map_err(|_| 0)
    }

    fn write(&self, link: &Arc<Link>, from: *const u8, length: usize) -> Result<(), i32> {
        self.0.write(link, went, from, length).map_err(|_| 0)
    }

    fn cancel(&self) {
        self.0.cancel();
    }

    fn close(&self) {
        self.0.close();
    }
}

/// `SECURITY_DESCRIPTOR_REVISION` and `ACL_REVISION`.
const DESCRIPTOR_REVISION: u32 = 1;
const LIST_REVISION: u32 = 2;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The container this process runs in (its AppContainer SID), written in `room`, where the
/// result points. `None` when it runs in none.
fn own_container_sid(room: &mut Told) -> io::Result<Option<PSID>> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token, closed below.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut length = 0;
    // SAFETY: room of the size given, aligned for the answer, whose SID lies in the same room.
    let told = unsafe {
        GetTokenInformation(
            token,
            TokenAppContainerSid,
            room.as_mut_ptr().cast(),
            size_of::<Told>() as u32,
            &mut length,
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: opened above.
    unsafe { CloseHandle(token) };
    if told == 0 {
        return Err(error);
    }
    // SAFETY: what was just written.
    let sid =
        unsafe { (*room.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer };
    Ok((!sid.is_null()).then_some(sid))
}

/// Who `keeper` is, written in `room`, where the result points.
fn keeper_sid(keeper: Keeper, room: &mut Told) -> Option<PSID> {
    let mut size = size_of::<Told>() as u32;
    match keeper {
        Keeper::Service => {
            // SAFETY: room of the size given.
            let made = unsafe {
                CreateWellKnownSid(
                    WinLocalSystemSid,
                    std::ptr::null_mut(),
                    room.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            (made != 0).then(|| room.as_mut_ptr().cast())
        }
        Keeper::User => {
            let mut token: HANDLE = std::ptr::null_mut();
            // SAFETY: this process's own token, closed below.
            if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
                return None;
            }
            let mut length = 0;
            // SAFETY: room of the size given, aligned for a TOKEN_USER, whose SID lies in the
            // same room.
            let told = unsafe {
                GetTokenInformation(
                    token,
                    TokenUser,
                    room.as_mut_ptr().cast(),
                    size,
                    &mut length,
                )
            };
            // SAFETY: opened above.
            unsafe { CloseHandle(token) };
            // SAFETY: what was just written.
            (told != 0).then(|| unsafe { (*room.as_ptr().cast::<TOKEN_USER>()).User.Sid })
        }
    }
}

/// Makes this process's pipe at `place`, the one instance there may be, which only `keeper`
/// may open, and only to read.
fn listens_pipe(place: &[u16], keeper: Keeper) -> io::Result<HANDLE> {
    let mut room: Told = [0; 64];
    let who = keeper_sid(keeper, &mut room).ok_or_else(io::Error::last_os_error)?;
    let mut list = [0u64; 32];
    // SAFETY: zeros are what is made below.
    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let descriptor_at = std::ptr::from_mut(&mut descriptor).cast();
    // SAFETY: the list's room is of the size given and aligned, and the SID was just read. The
    // descriptor and the list outlive the pipe's making, which copies them.
    let made = unsafe {
        InitializeAcl(
            list.as_mut_ptr().cast(),
            size_of_val(&list) as u32,
            LIST_REVISION,
        ) != 0
            && AddAccessAllowedAce(
                list.as_mut_ptr().cast(),
                LIST_REVISION,
                FILE_GENERIC_READ,
                who,
            ) != 0
            && InitializeSecurityDescriptor(descriptor_at, DESCRIPTOR_REVISION) != 0
            && SetSecurityDescriptorDacl(descriptor_at, 1, list.as_ptr().cast(), 0) != 0
    };
    if !made {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor_at,
        bInheritHandle: 0,
    };
    // SAFETY: the name ends with a zero, and the attributes are whole. It fails when somebody
    // has a pipe of that name already, and there is never a second instance.
    let pipe = unsafe {
        CreateNamedPipeW(
            place.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            0,
            0,
            &attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(pipe)
}

/// Hears one program of the host say that it listens again, as long as it lives.
pub(super) struct Returns(Arc<Heard>);

struct Heard {
    pipe: Busy,
    presence: Arc<Presence>,
}

impl Drop for Returns {
    fn drop(&mut self) {
        // The connect under way ends as given up, and nothing waits again.
        self.0.pipe.abandon();
    }
}

impl Heard {
    /// Somebody opened the pipe: the program listens. The pipe is let go of, for the next time.
    fn came(&self) {
        if let Some(pipe) = self.pipe.handle() {
            // SAFETY: the open pipe, which nothing else uses now.
            unsafe { DisconnectNamedPipe(pipe) };
        }
        self.presence.listens();
    }
}

/// Waits for `program` to say that it listens again, which `presence` hears. `None`, after
/// saying why, when the host cannot.
pub(super) fn returns(program: &Program, presence: &Arc<Presence>) -> Option<Returns> {
    let name = super::listens_name(&program.place)?;
    let place = wide(&format!(r"\\.\pipe\LOCAL\{name}"));
    let made = listens_pipe(&place, program.keeper)
        // SAFETY: the pipe was just made for such use, and nobody else has it.
        .and_then(|pipe| unsafe { Busy::new(pipe, close_pipe) });
    let pipe = match made {
        Ok(pipe) => pipe,
        Err(why) => {
            eprintln!(
                "the guest is not told when {} listens again, only when it connects: {why}",
                program.name
            );
            return None;
        }
    };
    let heard = Arc::new(Heard {
        pipe,
        presence: presence.clone(),
    });
    wait(&heard);
    Some(Returns(heard))
}

/// Has the pool of threads say when somebody opens the pipe next.
fn wait(heard: &Arc<Heard>) {
    loop {
        // SAFETY: the open pipe, and what is under way, which stays until it has ended.
        let started = heard.pipe.start(heard, someone_came, |pipe, under| unsafe {
            ConnectNamedPipe(pipe, under)
        });
        match started.map_err(|why| why.raw_os_error().map(|code| code as u32)) {
            Ok(()) => return,
            // Somebody opened it before it was waited for, and may have closed it again.
            Err(Some(ERROR_PIPE_CONNECTED | ERROR_NO_DATA)) => heard.came(),
            // It was closed: nothing is heard any more.
            Err(_) => return,
        }
    }
}

fn someone_came(heard: &Arc<Heard>, result: u32, _: usize) {
    // Closed meanwhile: the program is not waited for any more.
    if heard.pipe.handle().is_none() {
        return;
    }
    match result {
        0 | ERROR_PIPE_CONNECTED | ERROR_NO_DATA => {
            heard.came();
            wait(heard);
        }
        _ => {
            eprintln!("the guest is not told any more when a program listens again: error {result}")
        }
    }
}

/// Where the kernel's process runs, for a program of the host that tells it it listens again.
#[derive(Debug, Clone, Copy)]
pub struct Inside<'a> {
    /// The host's session it runs in.
    pub session: u32,
    /// The SID of the host's container it runs in.
    pub container: &'a str,
}

/// Tells the kernel's process that the program that serves the guest at `place` listens (again):
/// opens its pipe for that once and closes it, as the program's keeper. With `inside` the kernel
/// runs in that container, whose pipes others reach by the session and the container's SID;
/// without, it runs as this process does. An error when no kernel's process has such a pipe,
/// which is so when none runs: its guest then connects when it starts.
pub fn listening_again(place: &str, inside: Option<Inside<'_>>) -> io::Result<()> {
    let name = super::listens_name(place).ok_or(io::ErrorKind::InvalidInput)?;
    let path = wide(&match inside {
        Some(Inside { session, container }) => {
            format!(r"\\.\pipe\Sessions\{session}\AppContainerNamedObjects\{container}\{name}")
        }
        None => format!(r"\\.\pipe\LOCAL\{name}"),
    });
    loop {
        // SAFETY: the name ends with a zero. The kernel's process may learn who this is, and
        // may not act as it.
        let pipe = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_GENERIC_READ,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if pipe != INVALID_HANDLE_VALUE {
            // SAFETY: opened above, and nobody else has it. Closing it is the whole word.
            unsafe { CloseHandle(pipe) };
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // The kernel's process hears another program of the same place this very moment: the
        // host says when the pipe is free again.
        // SAFETY: as above.
        if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32)
            || unsafe { WaitNamedPipeW(path.as_ptr(), BUSY_MS) } == 0
        {
            return Err(error);
        }
    }
}

/// Connects to the guest's socket that the kernel's process gives programs of the host at `place`
/// ([`super::Reach`]). With `inside` the kernel runs in that container, whose pipes others reach
/// by the session and the container's SID; without, it runs as this process does. The kernel's
/// process says who may: this process's user and the host's service. An error when no kernel's
/// process has such a place, which is so when none runs.
pub fn reach(place: &str, inside: Option<Inside<'_>>) -> io::Result<std::fs::File> {
    use std::os::windows::io::FromRawHandle;
    let path = wide(&match inside {
        Some(Inside { session, container }) => {
            format!(r"\\.\pipe\Sessions\{session}\AppContainerNamedObjects\{container}\{place}")
        }
        None => format!(r"\\.\pipe\LOCAL\{place}"),
    });
    loop {
        // SAFETY: the name ends with a zero. The kernel's process may learn who this is, and
        // may not act as it.
        let pipe = unsafe {
            CreateFileW(
                path.as_ptr(),
                FILE_GENERIC_READ | FILE_GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if pipe != INVALID_HANDLE_VALUE {
            // SAFETY: opened above, and the file's alone.
            return Ok(unsafe { std::fs::File::from_raw_handle(pipe) });
        }
        let error = io::Error::last_os_error();
        // Another program came this very moment, and the kernel's process makes the next
        // instance: the host says when there is one.
        // SAFETY: as above.
        if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32)
            || unsafe { WaitNamedPipeW(path.as_ptr(), BUSY_MS) } == 0
        {
            return Err(error);
        }
    }
}

/// Makes an instance of this process's pipe at `place`, which the host's service may open to
/// read and write. The `first` is the only pipe of that name: it fails when somebody has one
/// already.
///
/// Windows makes each later instance only for whom the pipe's list allows to read, write and
/// serve it (`FILE_CREATE_PIPE_INSTANCE`), so the list allows that to this process: its user, and
/// its container where it runs in one, for Windows asks both of a program in a container. The
/// user's other programs, which Windows cannot tell from this process by the list, may open the
/// pipe too; for a door [`Keeper::Service`] keeps, this process ends their connections at once
/// ([`Doorway::lets_in`]).
fn door_pipe(place: &[u16], first: bool) -> io::Result<HANDLE> {
    let (mut user, mut service, mut container): (Told, Told, Told) = ([0; 64], [0; 64], [0; 64]);
    let user = keeper_sid(Keeper::User, &mut user).ok_or_else(io::Error::last_os_error)?;
    let service = keeper_sid(Keeper::Service, &mut service).ok_or_else(io::Error::last_os_error)?;
    let container = own_container_sid(&mut container)?;
    let mut list = [0u64; 64];
    // SAFETY: zeros are what is made below.
    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let descriptor_at = std::ptr::from_mut(&mut descriptor).cast();
    // SAFETY: the list's room is of the size given and aligned, and the SIDs were just read. The
    // descriptor and the list outlive the pipe's making, which copies them.
    let made = unsafe {
        InitializeAcl(
            list.as_mut_ptr().cast(),
            size_of_val(&list) as u32,
            LIST_REVISION,
        ) != 0
            && AddAccessAllowedAce(list.as_mut_ptr().cast(), LIST_REVISION, SERVE, user) != 0
            && container.is_none_or(|container| {
                AddAccessAllowedAce(list.as_mut_ptr().cast(), LIST_REVISION, SERVE, container) != 0
            })
            && AddAccessAllowedAce(list.as_mut_ptr().cast(), LIST_REVISION, USE, service) != 0
            && InitializeSecurityDescriptor(descriptor_at, DESCRIPTOR_REVISION) != 0
            && SetSecurityDescriptorDacl(descriptor_at, 1, list.as_ptr().cast(), 0) != 0
    };
    if !made {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor_at,
        bInheritHandle: 0,
    };
    let only = if first {
        FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        0
    };
    // SAFETY: the name ends with a zero, and the attributes are whole.
    let pipe = unsafe {
        CreateNamedPipeW(
            place.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | only,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            super::ROOM as u32,
            super::ROOM as u32,
            0,
            &attributes,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(pipe)
}

/// Takes the connections of programs of the host to one socket of the guest, as long as it
/// lives.
pub(super) struct Door(Arc<Doorway>);

struct Doorway {
    /// The socket's place among them.
    index: usize,
    place: Vec<u16>,
    /// Who may open the pipe besides the host's service.
    keeper: Keeper,
    links: Weak<Shared>,
    /// The instance that waits for the next program, until one comes.
    waiting: Mutex<Option<Busy>>,
    over: AtomicBool,
}

impl Drop for Door {
    fn drop(&mut self) {
        self.0.over.store(true, Ordering::Release);
        // The connect under way ends as given up, and nothing waits again.
        let waiting = self
            .0
            .waiting
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        if let Some(pipe) = waiting.as_ref() {
            pipe.abandon();
        }
    }
}

/// Takes the connections to the guest's socket `index` at `\\.\pipe\LOCAL\<place>`, which this
/// process makes and those `keeper` lets in may open. An error when it cannot, or when somebody
/// has a pipe of that name.
pub(super) fn door(
    index: usize,
    place: &str,
    keeper: Keeper,
    links: &Arc<Shared>,
) -> io::Result<Door> {
    let doorway = Arc::new(Doorway {
        index,
        keeper,
        place: wide(&format!(r"\\.\pipe\LOCAL\{place}")),
        links: Arc::downgrade(links),
        waiting: Mutex::new(None),
        over: AtomicBool::new(false),
    });
    doorway.wait(true)?;
    Ok(Door(doorway))
}

impl Doorway {
    /// Makes the next instance of the pipe, and has the pool of threads say when a program opens
    /// it.
    fn wait(self: &Arc<Self>, mut first: bool) -> io::Result<()> {
        loop {
            let pipe = door_pipe(&self.place, std::mem::take(&mut first))?;
            // SAFETY: the pipe was just made for such use, and nobody else has it.
            let pipe = unsafe { Busy::new(pipe, close_pipe) }?;
            let mut waiting = self.waiting.lock().unwrap_or_else(|held| held.into_inner());
            if self.over.load(Ordering::Acquire) {
                return Ok(());
            }
            // Kept before it is waited on: the pool may say it ended before this goes on.
            let pipe = waiting.insert(pipe);
            // SAFETY: the open pipe, and what is under way, which stays until it has ended.
            let started = pipe.start(self, came_in, |pipe, under| unsafe {
                ConnectNamedPipe(pipe, under)
            });
            match started.map_err(|why| (why.raw_os_error().map(|code| code as u32), why)) {
                Ok(()) => return Ok(()),
                // A program opened it before it was waited for. The next instance waits before
                // this one goes to the guest, so the next program finds one free.
                Err((Some(ERROR_PIPE_CONNECTED), _)) => {
                    let pipe = waiting.take();
                    drop(waiting);
                    let next = self.wait(false);
                    if let Some(pipe) = pipe {
                        self.enter(pipe);
                    }
                    return next;
                }
                // It came and went again.
                Err((Some(ERROR_NO_DATA), _)) => {
                    waiting.take();
                }
                Err((_, why)) => {
                    waiting.take();
                    return Err(why);
                }
            }
        }
    }

    /// A program opened `pipe`: the guest's kernel connects it to its socket, when the door lets
    /// that program in. One it does not is closed at once.
    fn enter(&self, pipe: Busy) {
        if !self.lets_in(&pipe) {
            return;
        }
        if let Some(links) = self.links.upgrade() {
            links.reached(self.index, Box::new(Pipe(pipe)));
        }
    }

    /// Whether the program at the other end of `pipe` may reach the guest's socket: anyone the
    /// pipe's list let open it, for a door [`Keeper::User`] keeps, and the host's service alone
    /// for one [`Keeper::Service`] keeps. Windows names who opened the pipe while this thread
    /// stands for it a moment; the host's programs open it so that Windows says so at once
    /// ([`reach`]), and one Windows names nobody for is not let in.
    fn lets_in(&self, pipe: &Busy) -> bool {
        if self.keeper == Keeper::User {
            return true;
        }
        let Some(handle) = pipe.handle() else {
            return false;
        };
        let mut room: Told = [0; 64];
        // SAFETY: what client_user wrote into the room, which lives on.
        client_user(handle, &mut room)
            .is_some_and(|user| unsafe { IsWellKnownSid(user, WinLocalSystemSid) } != 0)
    }
}

/// The user of the program at the client end of the connected pipe `pipe`, read into `room`.
///
/// This process stands for the client only to learn who it is. The host's service opens the pipe
/// with SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, and Windows lets any process take on a
/// client at that level, an AppContainer's too: it needs no SeImpersonatePrivilege. The token is
/// then read through the thread's effective-token pseudo-handle, which has TOKEN_QUERY without
/// opening the token: an identification token cannot be used to open an object, and the
/// client's token does not let this process's user in.
fn client_user(pipe: HANDLE, room: &mut Told) -> Option<PSID> {
    // SAFETY: a connected pipe; standing for the client ends below on every path.
    if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
        return None;
    }
    let mut length = 0;
    // SAFETY: the thread's own token as it stands for the client, which a thread may always
    // read through this handle; room of the size given, aligned for the answer.
    let told = unsafe {
        GetTokenInformation(
            THREAD_EFFECTIVE_TOKEN,
            TokenUser,
            room.as_mut_ptr().cast(),
            size_of::<Told>() as u32,
            &mut length,
        )
    };
    // SAFETY: ends what began above.
    unsafe { RevertToSelf() };
    // SAFETY: what was just written, when it was.
    (told != 0).then(|| unsafe { (*room.as_ptr().cast::<TOKEN_USER>()).User.Sid })
}

/// The token the calling thread works with (`GetCurrentThreadEffectiveToken`): the one it stands
/// for a client with, while it does.
const THREAD_EFFECTIVE_TOKEN: HANDLE = -6isize as HANDLE;

fn came_in(doorway: &Arc<Doorway>, result: u32, _: usize) {
    let pipe = (doorway.waiting.lock())
        .unwrap_or_else(|held| held.into_inner())
        .take();
    // Given up: nothing waits again.
    if doorway.over.load(Ordering::Acquire) {
        return;
    }
    // The next instance waits before this one goes to the guest, so the next program finds one
    // free.
    let next = doorway.wait(false);
    match (result, pipe) {
        (0 | ERROR_PIPE_CONNECTED, Some(pipe)) => doorway.enter(pipe),
        // It came and went again, or nothing was waited on.
        (ERROR_NO_DATA, _) | (_, None) => {}
        (error, Some(_)) => eprintln!("a program of the host could not connect: error {error}"),
    }
    if let Err(why) = next {
        eprintln!("programs of the host cannot reach the guest's socket any more: {why}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host's service opens a guest socket's pipe at identification level, and the kernel's
    /// process learns from that alone who opened it: the user here, as this test runs as one.
    #[test]
    fn pr1_the_kernel_learns_who_opened_its_pipe_at_identification_level() {
        let place = format!("dsx-test-{}-who", std::process::id());
        let pipe = door_pipe(&wide(&format!(r"\\.\pipe\LOCAL\{place}")), true).unwrap();
        // Opened as the host's service opens it, and connected already.
        let client = reach(&place, None).unwrap();
        // SAFETY: the instance made above, which the client holds the other end of.
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) };
        assert!(
            connected != 0
                || io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32)
        );
        let (mut room, mut own): (Told, Told) = ([0; 64], [0; 64]);
        let user = client_user(pipe, &mut room).expect("the client's user could not be read");
        let own = keeper_sid(Keeper::User, &mut own).unwrap();
        // SAFETY: both SIDs lie in rooms that live on.
        assert!(unsafe { EqualSid(user, own) } != 0);
        drop(client);
        // SAFETY: made above, and closed once.
        unsafe { CloseHandle(pipe) };
    }
}
