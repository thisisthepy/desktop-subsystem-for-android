//! A container on Windows: an app container with the capabilities that let a program reach the
//! hypervisor and the network. Without the first no program inside could make a compartment, and
//! without the others the guest's programs would reach nobody. Who of the guest may use the
//! network is for the guest's kernel to say.

#[path = "contain/reach.mingw.rs"]
mod reach;

use crate::tie::host::Tie;
use dsx_base::user::{current_user_sid, text_of_sid, token_user_sid, user_token, OwnedHandle};
use std::ffi::c_void;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, ERROR_ALREADY_EXISTS,
    ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
    GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    DeriveCapabilitySidsFromName, DuplicateTokenEx, FreeSid, ImpersonateLoggedOnUser, RevertToSelf,
    SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, ACL,
    DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_ALL_ACCESS,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList,
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessId,
    InitializeProcThreadAttributeList, ReleaseMutex, ResumeThread, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// The capabilities of the programs inside: the one the hypervisor's device admits, those for
/// connections out, for connections in, and for either with the local network, and those that
/// let the guest's microphone and cameras be the host's. With the last two, Windows asks its own
/// privacy settings each time a device is opened, as for any other program: a device the user
/// turned off for desktop apps stays off, and Windows shows that the device is in use.
/// The guest's sound, its video codecs and its sensors need none.
const CAPABILITIES: [&str; 6] = [
    "hypervisorPlatform",
    "internetClient",
    "internetClientServer",
    "privateNetworkClientServer",
    "microphone",
    "webcam",
];
/// The attribute of a capability that is in force (`SE_GROUP_ENABLED`).
const ENABLED: u32 = 4;

/// What programs inside may do in a folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    None,
    Read,
    Write,
}

pub(crate) use reach::Reachable;

pub(crate) struct Container {
    /// The container's identifier, freed with `FreeSid`.
    this: PSID,
    granted: Vec<Capability>,
    /// Who programs inside run as, where that is not this process's user.
    user: Option<User>,
}

/// Another user, for this process's own session.
pub(crate) struct User(OwnedHandle);

impl User {
    /// The user with the SID `sid`, who is signed in to some session.
    ///
    /// A program started with their token runs in the session the token is of, and the host hands
    /// no handle to a program of another session, so it would have no input and no output. It
    /// runs in this process's session instead, where the user signing out does not end it either.
    fn signed_in(sid: &str) -> Result<Self> {
        let theirs = user_token(sid)?;
        let mut token = null_mut();
        let mut session = 0;
        // SAFETY: an open token, and out pointers that outlive the calls.
        unsafe {
            if DuplicateTokenEx(
                theirs.0,
                TOKEN_ALL_ACCESS,
                null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut token,
            ) == 0
            {
                return Err(Error::last_os_error());
            }
            let token = OwnedHandle(token);
            if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0
                || SetTokenInformation(
                    token.0,
                    TokenSessionId,
                    (&session as *const u32).cast(),
                    size_of::<u32>() as u32,
                ) == 0
            {
                return Err(Error::last_os_error());
            }
            Ok(Self(token))
        }
    }

    /// Does `work` as the user, on this thread.
    pub(crate) fn act<T>(&self, work: impl FnOnce() -> T) -> Result<T> {
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                // SAFETY: this thread took the user's rights below.
                if unsafe { RevertToSelf() } == 0 {
                    // Going on as somebody else would give every later call the wrong rights.
                    std::process::abort();
                }
            }
        }
        // SAFETY: an open token.
        if unsafe { ImpersonateLoggedOnUser(self.0 .0) } == 0 {
            return Err(Error::last_os_error());
        }
        let _back = Back;
        Ok(work())
    }

    /// The variables programs of this user start with.
    fn environment(&self) -> Result<Environment> {
        let mut block = null_mut();
        // SAFETY: an open token and an out pointer.
        if unsafe { CreateEnvironmentBlock(&mut block, self.0 .0, 0) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(Environment(block))
    }
}

struct Environment(*mut c_void);

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: the host made the block for this value alone.
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

// SAFETY: both identifiers are memory this value owns and never changes.
unsafe impl Send for Container {}
// SAFETY: as above.
unsafe impl Sync for Container {}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// An error of a call that answers with an `HRESULT`.
fn failed(result: i32) -> Error {
    Error::from_raw_os_error(result)
}

/// One program at a time changes who may use a folder, for as long as this is held. The host has
/// no call that adds to a folder's list or takes from it: the list is read, changed and written
/// whole. Two kernels that start or end at once, each in a container of its own, share the folder
/// their programs are in, and one would write the list back without what the other had changed.
struct Turn(HANDLE);

impl Turn {
    fn take() -> Result<Self> {
        let name = wide("Local\\dsx.rights-to-folders".as_ref());
        // SAFETY: the name ends with a zero, and no attributes are given.
        let turn = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if turn.is_null() {
            return Err(Error::last_os_error());
        }
        // SAFETY: the handle was made above. One that a program left as it ended is free too, and
        // the list it may have left is whole.
        match unsafe { WaitForSingleObject(turn, INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(turn)),
            _ => {
                let why = Error::last_os_error();
                // SAFETY: the handle is this function's own.
                unsafe { CloseHandle(turn) };
                Err(why)
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own, and this thread took the turn: the value is
        // never sent to another.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

impl Container {
    pub(crate) fn open(name: &str) -> Result<Self> {
        let granted = CAPABILITIES
            .into_iter()
            .map(Capability::named)
            .collect::<Result<_>>()?;
        Ok(Self {
            this: Self::profile(name)?,
            granted,
            user: None,
        })
    }

    pub(crate) fn open_for(name: &str, user: &str) -> Result<Self> {
        if current_user_sid()? == user {
            return Self::open(name);
        }
        let user = User::signed_in(user)?;
        // The host keeps containers for each user apart. A start finds the container among those
        // of the user who starts the program, and the program's own folders are in the one of
        // the user it runs as.
        user.act(|| Self::open(name))??;
        let mut container = Self::open(name)?;
        container.user = Some(user);
        Ok(container)
    }

    /// The identifier of the container `name`, which this thread's user has from now on.
    fn profile(name: &str) -> Result<PSID> {
        let name = wide(name.as_ref());
        let mut this: PSID = null_mut();
        // SAFETY: the name ends with a zero and is given as the display name and the
        // description too; no capability is stored with the profile.
        let made = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut this,
            )
        };
        if made == (0x8007_0000u32 | ERROR_ALREADY_EXISTS) as i32 {
            // SAFETY: the name ends with a zero.
            let known =
                unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut this) };
            if known != 0 {
                return Err(failed(known));
            }
        } else if made != 0 {
            return Err(failed(made));
        }
        Ok(this)
    }

    /// Whom programs inside run as, for another thread to act as, where that is not this
    /// process's user.
    pub(crate) fn acting(&self) -> Result<Option<User>> {
        let Some(user) = &self.user else {
            return Ok(None);
        };
        let mut token = null_mut();
        // SAFETY: an open token of this process, and the copy is owned by what is returned.
        unsafe {
            if DuplicateHandle(
                GetCurrentProcess(),
                user.0 .0,
                GetCurrentProcess(),
                &mut token,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(Error::last_os_error());
            }
        }
        Ok(Some(User(OwnedHandle(token))))
    }

    /// The container's identifier, as the host writes it.
    pub(crate) fn sid(&self) -> Result<String> {
        // SAFETY: the container's own identifier, freed only when it is dropped.
        unsafe { text_of_sid(self.this) }
    }

    /// Lets programs of the host reach sockets inside over the host's own addresses, while what is
    /// returned is kept.
    pub(crate) fn reachable(&self) -> Result<Reachable> {
        Reachable::open(self.this)
    }

    /// Whom programs inside run as, as the host writes a user's identifier.
    pub(crate) fn user(&self) -> Result<String> {
        match &self.user {
            Some(user) => token_user_sid(&user.0),
            None => current_user_sid(),
        }
    }

    pub(crate) fn named(name: &str) -> Result<Self> {
        let name = wide(name.as_ref());
        let mut this: PSID = null_mut();
        // SAFETY: the name ends with a zero.
        match unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut this) } {
            0 => Ok(Container {
                this,
                granted: Vec::new(),
                user: None,
            }),
            result => Err(failed(result)),
        }
    }

    pub(crate) fn identity(name: &str) -> Result<String> {
        let name = wide(name.as_ref());
        let mut this: PSID = null_mut();
        // SAFETY: the name ends with a zero.
        match unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut this) } {
            0 => {}
            result => return Err(failed(result)),
        }
        // SAFETY: the identifier was made above, nothing else holds it, and it is freed once.
        unsafe {
            let text = text_of_sid(this);
            FreeSid(this);
            text
        }
    }

    pub(crate) fn remove(name: &str) -> Result<()> {
        let name = wide(name.as_ref());
        // SAFETY: the name ends with a zero.
        match unsafe { DeleteAppContainerProfile(name.as_ptr()) } {
            0 => Ok(()),
            result => Err(failed(result)),
        }
    }

    pub(crate) fn admit(&self, folder: &Path, right: Right) -> Result<()> {
        let folder = wide(folder.as_os_str());
        let _turn = Turn::take()?;
        let mut list: *mut ACL = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: the path ends with a zero, and only the access list is asked for.
        let read = unsafe {
            GetNamedSecurityInfoW(
                folder.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            )
        };
        if read != ERROR_SUCCESS {
            return Err(Error::from_raw_os_error(read as i32));
        }
        // The file rights themselves, not GENERIC_*: Windows keeps an inheritable entry with
        // generic rights as two (the rights mapped for the folder, and the generic ones for what
        // is below), so the list read back never equals the one asked for and every start would
        // write it again.
        let reads = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        let entry = |rights, inheritance| EXPLICIT_ACCESS_W {
            grfAccessPermissions: rights,
            grfAccessMode: if right == Right::None {
                REVOKE_ACCESS
            } else {
                GRANT_ACCESS
            },
            grfInheritance: inheritance,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: self.this.cast(),
            },
        };
        let below = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        // What is below the folder may be removed, and the folder itself not. The host asks for
        // a right both of the user and of the container, and a user who may change a folder may
        // remove what is in it by a right to each file, not by one to the folder.
        let entries = match right {
            Right::Write => &[
                entry(reads | FILE_GENERIC_WRITE, below),
                entry(DELETE, below | INHERIT_ONLY_ACE),
            ][..],
            _ => &[entry(reads, below)],
        };
        let mut changed: *mut ACL = null_mut();
        // SAFETY: as many entries are given as said, and `list` is the folder's list read above.
        let mut done =
            unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), list, &mut changed) };
        // A folder that already lets the container in as asked is not written again: writing its
        // list passes it down to every file below, which for a user's own folder is a walk of
        // all their files.
        // SAFETY: both lists are whole lists the calls above made or read, each `AclSize` long.
        if done == ERROR_SUCCESS && unsafe { same_list(list, changed) } {
            // SAFETY: both were allocated by the calls above, and `list` points into `descriptor`.
            unsafe {
                LocalFree(changed.cast());
                LocalFree(descriptor);
            }
            return Ok(());
        }
        if done == ERROR_SUCCESS {
            // SAFETY: the path ends with a zero and `changed` is the list made above.
            done = unsafe {
                SetNamedSecurityInfoW(
                    folder.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    changed,
                    null_mut(),
                )
            };
        }
        // SAFETY: both were allocated by the calls above, and `list` points into `descriptor`.
        unsafe {
            LocalFree(changed.cast());
            LocalFree(descriptor);
        }
        if done == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(Error::from_raw_os_error(done as i32))
        }
    }

    pub(crate) fn start(
        &self,
        program: &Path,
        arguments: &[&str],
        told: Option<(&File, &File)>,
    ) -> Result<Contained> {
        let user = match &self.user {
            Some(user) => Some((user, user.environment()?)),
            None => None,
        };
        let mut line = quoted(&program.to_string_lossy())?;
        for argument in arguments {
            line.push(' ');
            line.push_str(&quoted(argument)?);
        }
        let mut line = wide(line.as_ref());
        let mut granted: Vec<_> = (self.granted.iter())
            .map(|capability| SID_AND_ATTRIBUTES {
                Sid: capability.0,
                Attributes: ENABLED,
            })
            .collect();
        let container = SECURITY_CAPABILITIES {
            AppContainerSid: self.this,
            Capabilities: granted.as_mut_ptr(),
            CapabilityCount: granted.len() as u32,
            Reserved: 0,
        };
        let streams = match told {
            None => [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(Stream::of),
            Some((input, output)) => {
                let output = output.as_raw_handle().cast();
                [
                    Stream::copy(input.as_raw_handle().cast()),
                    Stream::copy(output),
                    Stream::copy(output),
                ]
            }
        };
        // Only handles that exist may be in the list, and an empty list is refused.
        let handed: Vec<HANDLE> = streams
            .iter()
            .map(|stream| stream.0)
            .filter(|handle| !handle.is_null())
            .collect();
        let count = if handed.is_empty() { 1 } else { 2 };
        let mut size = 0;
        // SAFETY: with no list the call only says how large a list of that many is.
        unsafe { InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size) };
        // Words, so that the list is aligned as its pointers need.
        let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
        let attributes = list.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: the buffer is at least `size` bytes, and `container`, what it points to and
        // `handed` outlive the list.
        let listed = unsafe {
            InitializeProcThreadAttributeList(attributes, count, 0, &mut size) != 0
                && UpdateProcThreadAttribute(
                    attributes,
                    0,
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                    (&container as *const SECURITY_CAPABILITIES).cast(),
                    size_of::<SECURITY_CAPABILITIES>(),
                    null_mut(),
                    null(),
                ) != 0
                && (handed.is_empty()
                    || UpdateProcThreadAttribute(
                        attributes,
                        0,
                        PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                        handed.as_ptr().cast(),
                        size_of_val(handed.as_slice()),
                        null_mut(),
                        null(),
                    ) != 0)
        };
        if !listed {
            return Err(Error::last_os_error());
        }
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.StartupInfo.hStdInput = streams[0].0;
        start.StartupInfo.hStdOutput = streams[1].0;
        start.StartupInfo.hStdError = streams[2].0;
        start.lpAttributeList = attributes;
        // A program started as a user from a service would get the service's window station,
        // which the user may not open: its user32 then fails to start (0xC0000142) before it
        // runs anything. It gets the user's interactive desktop instead.
        let mut desktop: Vec<u16> = "winsta0\\default"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if user.is_some() {
            start.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        }
        let mut made = PROCESS_INFORMATION::default();
        let hands = i32::from(!handed.is_empty());
        let mut flags = EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED;
        // A program told where its input and output are needs no console. Started from a
        // service, which has none, it would otherwise get a console host of its own, and every
        // program it starts would connect to that host.
        if told.is_some() {
            flags |= DETACHED_PROCESS;
        }
        // SAFETY: the line ends with a zero and may be written to, the start information is
        // the extended one the flag announces, and only the handles in its list are inherited.
        // A user's token and variables are open while they are used.
        let (started, error) = unsafe {
            let started = match &user {
                None => CreateProcessW(
                    null(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    hands,
                    flags,
                    null(),
                    null(),
                    &start.StartupInfo,
                    &mut made,
                ),
                Some((user, variables)) => CreateProcessAsUserW(
                    user.0 .0,
                    null(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    hands,
                    flags | CREATE_UNICODE_ENVIRONMENT,
                    variables.0,
                    null(),
                    &start.StartupInfo,
                    &mut made,
                ),
            };
            (started, Error::last_os_error())
        };
        // SAFETY: the list was initialized above.
        unsafe { DeleteProcThreadAttributeList(attributes) };
        if started == 0 {
            return Err(error);
        }
        // It runs nothing before it is tied, so that it cannot outlive this process.
        // SAFETY: both handles are this function's own, with every right, and open.
        let tied = unsafe { Tie::of_process(made.hProcess) }.and_then(|tie| {
            // SAFETY: as above.
            match unsafe { ResumeThread(made.hThread) } {
                u32::MAX => Err(Error::last_os_error()),
                _ => Ok(tie),
            }
        });
        // SAFETY: the thread's handle is not needed any more. A process that could not be tied
        // or started has run nothing, and nothing else holds its handle.
        unsafe {
            CloseHandle(made.hThread);
            if tied.is_err() {
                TerminateProcess(made.hProcess, 1);
                CloseHandle(made.hProcess);
            }
        }
        Ok(Contained {
            process: made.hProcess,
            _tie: tied?,
        })
    }
}

/// A copy of one of this process's input and outputs that a new process may inherit, or null
/// when this process has none.
struct Stream(HANDLE);

impl Stream {
    fn of(which: u32) -> Self {
        // SAFETY: the call only answers which handle that is.
        Self::copy(unsafe { GetStdHandle(which) })
    }

    fn copy(own: HANDLE) -> Self {
        let mut copy = null_mut();
        if own.is_null() || own == INVALID_HANDLE_VALUE {
            return Self(null_mut());
        }
        // SAFETY: the handle is this process's, and the copy is made into this process too.
        unsafe {
            let this = GetCurrentProcess();
            if DuplicateHandle(this, own, this, &mut copy, 0, 1, DUPLICATE_SAME_ACCESS) == 0 {
                return Self(null_mut());
            }
        }
        Self(copy)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle is this value's own.
            unsafe { CloseHandle(self.0) };
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the identifier is this value's own, freed the way its maker says.
        unsafe { FreeSid(self.this) };
    }
}

/// The identifier of a capability, freed with `LocalFree`.
struct Capability(PSID);

impl Capability {
    fn named(name: &str) -> Result<Self> {
        let name = wide(name.as_ref());
        let (mut groups, mut group_count) = (null_mut::<PSID>(), 0);
        let (mut capabilities, mut count) = (null_mut::<PSID>(), 0);
        // SAFETY: the name ends with a zero, and the four results are this function's to free.
        let derived = unsafe {
            DeriveCapabilitySidsFromName(
                name.as_ptr(),
                &mut groups,
                &mut group_count,
                &mut capabilities,
                &mut count,
            )
        };
        if derived == 0 {
            return Err(Error::last_os_error());
        }
        let mut found = null_mut();
        // SAFETY: each array holds as many identifiers as its count says, and each identifier and
        // each array was allocated for this function. The first capability is kept.
        unsafe {
            for index in 0..group_count as usize {
                LocalFree(*groups.add(index));
            }
            for index in 0..count as usize {
                if index == 0 {
                    found = *capabilities;
                } else {
                    LocalFree(*capabilities.add(index));
                }
            }
            LocalFree(groups.cast());
            LocalFree(capabilities.cast());
        }
        if found.is_null() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "the host knows no such capability",
            ));
        }
        Ok(Self(found))
    }
}

impl Drop for Capability {
    fn drop(&mut self) {
        // SAFETY: the identifier is this value's own.
        unsafe { LocalFree(self.0) };
    }
}

/// `text` as one argument of a command line.
fn quoted(text: &str) -> Result<String> {
    if text.contains(['"', '\0']) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "an argument holds a quotation mark or a zero",
        ));
    }
    // A backslash before the closing mark would take the mark for itself, so those are doubled.
    let ending = text.len() - text.trim_end_matches('\\').len();
    Ok(format!("\"{text}{}\"", "\\".repeat(ending)))
}

pub(crate) struct Contained {
    process: HANDLE,
    _tie: Tie,
}

// SAFETY: the handle is of a kernel object any thread may use.
unsafe impl Send for Contained {}
// SAFETY: as above.
unsafe impl Sync for Contained {}

impl Contained {
    pub(crate) fn id(&self) -> u32 {
        // SAFETY: the handle is this value's own and open.
        unsafe { GetProcessId(self.process) }
    }

    pub(crate) fn end(&self) -> Result<()> {
        // SAFETY: the handle is this value's own and open. Programs it started are tied to it.
        if unsafe { TerminateProcess(self.process, 1) } == 0 {
            let refused = Error::last_os_error();
            // One that has ended already is refused too.
            // SAFETY: as above.
            if unsafe { WaitForSingleObject(self.process, 0) } != WAIT_OBJECT_0 {
                return Err(refused);
            }
        }
        Ok(())
    }

    pub(crate) fn wait(&self) -> Result<u32> {
        let mut code = 0;
        // SAFETY: the handle is this value's own and open.
        let ended = unsafe {
            WaitForSingleObject(self.process, INFINITE) == WAIT_OBJECT_0
                && GetExitCodeProcess(self.process, &mut code) != 0
        };
        if ended {
            Ok(code)
        } else {
            Err(Error::last_os_error())
        }
    }
}

impl Drop for Contained {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own.
        unsafe { CloseHandle(self.process) };
    }
}

/// Whether two access lists are the same, byte for byte.
///
/// # Safety
///
/// Each is null or a whole access list, `AclSize` bytes long.
unsafe fn same_list(one: *const ACL, other: *const ACL) -> bool {
    if one.is_null() || other.is_null() {
        return one == other;
    }
    // SAFETY: as the caller says.
    let (one_size, other_size) = unsafe { ((*one).AclSize, (*other).AclSize) };
    one_size == other_size
        // SAFETY: as the caller says, each is that many bytes.
        && unsafe {
            std::slice::from_raw_parts(one.cast::<u8>(), usize::from(one_size))
                == std::slice::from_raw_parts(other.cast::<u8>(), usize::from(other_size))
        }
}
