//! The host's memory for each user's Android: its kernel's process, the processes of its apps
//! and the user's window processes, as Task Manager counts them.
//!
//! - The guest: Android's kernel (`dsa-kernel.exe`) and each of its processes
//!   (`dsa-process.exe`) are programs of this host, run as the user whose Android it is. They
//!   hold the guest's memory as their own.
//! - The window manager (`dsa-wm.exe`), the graphics renderer it starts (`dsa-gfx.exe`, which
//!   holds the guest's GPU resources) and the app window hosts (`dsa-app-window.exe`, and each
//!   app's own copy under `%LOCALAPPDATA%\DSA\apps\`) run in the user's session, under the
//!   user's own account, and so does the settings app (`DsaSettings.exe`) while it is open.
//! - The service (`dsa-hostd.exe`) runs once for the machine, as SYSTEM, and is listed for
//!   every user.
//!
//! The service runs as SYSTEM, which may open every one of them for a memory query. The
//! rules that pick the processes are plain functions, tested on every platform; reading the
//! processes is Windows only.
//!
//! These processes share memory: the guest's kernel lends its memory to its processes and to
//! the renderer and the window manager, and every one of them maps the same program and library
//! files. A working set counts a shared page in every process that has it, so a sum of working
//! sets counts it again for each. The report counts each page once instead ([`count_once`]),
//! from each process's working set as Windows lists it page by page (`QueryWorkingSet`). Windows
//! says of a page only whether it is shared and by how many (at most seven), not which page it
//! is, so what each shared page is comes from the processes that map it:
//!
//! - A page only this process has is its own.
//! - A page of a program or library file is the same page in every process that maps that file
//!   (one section per file), so it is counted once, in the first process that has it, by the
//!   file and the page's offset in it.
//! - A page of the kernel's memory, or of a file the kernel or a guest process shows, is the one
//!   the process that maps it says it is ([`MemoryViewAnswerers`]): the kernel's process says
//!   it for itself and for every guest process, and the window manager and the renderer for the
//!   memory the kernel lent them. Each is counted once, by the place in the kernel's memory, or
//!   by the file and the place in it.
//! - Any other shared page is one no process of the guest made: a section Windows, a driver or
//!   another program made and lets these processes map (the graphics driver's shared
//!   allocations, the system's locale and font data), or a page of a process that could not say
//!   (it was ending). Which page it is cannot be read, so it is counted as the share Windows
//!   gives it: one part in as many as the processes that have it, at most seven.
//!
//! Each process's report then says what it counts: its own memory and its share of shared
//! memory ([`HostProcessMemory::own_kb`]), the file pages it counts (`mapped_kb`, which the host
//! can drop and read again), and what another process counts (`section_kb`). Summed over the
//! processes, those are the user's Android's memory with each page once, memory apart from
//! file pages.

use std::collections::HashSet;

use dsa_host_core::memory::{HostProcessMemory, HostRole, MemoryViewAnswerers};
use dsa_protocol::host_api::types::{MemoryView, MemoryViewKind, ProcessMemoryViews};

use crate::host_config::{GUEST_PROGRAM, KERNEL_PROGRAM};

/// The window manager's program file.
pub const WINDOW_MANAGER_EXE: &str = "dsa-wm.exe";
/// The graphics renderer's program file, which the window manager starts.
pub const RENDERER_EXE: &str = "dsa-gfx.exe";
/// The app window host as installed; each app runs a copy of it named after the app.
pub const APP_WINDOW_EXE: &str = "dsa-app-window.exe";
/// The settings app's program file.
pub const SETTINGS_EXE: &str = "DsaSettings.exe";
/// The service's program file.
pub const SERVICE_EXE: &str = "dsa-hostd.exe";

/// One process as the system lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Its program file's full path, or its file name when the path cannot be read.
    pub image: String,
    /// Its account's SID (`S-1-...`).
    pub account: String,
    pub working_set_kb: u64,
    pub private_kb: u64,
    /// The private working set (Task Manager's "Memory" column), `None` where Windows does
    /// not count it (before Windows 10 1809).
    pub private_working_set_kb: Option<u64>,
}

fn file_name(image: &str) -> &str {
    image.rsplit(['\\', '/']).next().unwrap_or(image)
}

/// What `process` does for the Android of the user `user_sid`. `None` for any other process,
/// and for another user's.
pub fn role_of(process: &ProcessInfo, user_sid: &str) -> Option<HostRole> {
    let name = file_name(&process.image);
    // One service for the machine, whoever asks.
    if name.eq_ignore_ascii_case(SERVICE_EXE) {
        return Some(HostRole::Service);
    }
    if !process.account.eq_ignore_ascii_case(user_sid) {
        return None;
    }
    if name.eq_ignore_ascii_case(KERNEL_PROGRAM) || name.eq_ignore_ascii_case(GUEST_PROGRAM) {
        return Some(HostRole::Vm);
    }
    if name.eq_ignore_ascii_case(WINDOW_MANAGER_EXE) {
        return Some(HostRole::WindowManager);
    }
    if name.eq_ignore_ascii_case(RENDERER_EXE) {
        return Some(HostRole::Renderer);
    }
    if name.eq_ignore_ascii_case(SETTINGS_EXE) {
        return Some(HostRole::Settings);
    }
    let in_apps_folder = process
        .image
        .to_ascii_lowercase()
        .replace('/', "\\")
        .contains("\\dsa\\apps\\");
    let app_window = name.eq_ignore_ascii_case(APP_WINDOW_EXE) || in_apps_folder;
    app_window.then_some(HostRole::AppWindow)
}

/// The processes of the user's Android among `processes`: the guest's first (its kernel and its
/// processes), then the window manager, the graphics renderer, the app windows, the settings
/// app and the service.
pub fn select(processes: &[ProcessInfo], user_sid: &str) -> Vec<HostProcessMemory> {
    let mut found: Vec<HostProcessMemory> = processes
        .iter()
        .filter_map(|p| {
            Some(HostProcessMemory {
                role: role_of(p, user_sid)?,
                pid: p.pid,
                working_set_kb: p.working_set_kb,
                private_kb: p.private_kb,
                mapped_kb: 0,
                private_working_set_kb: p.private_working_set_kb.map(|kb| kb.min(p.working_set_kb)),
                section_kb: 0,
            })
        })
        .collect();
    found.sort_by_key(|p| (p.role.rank(), p.pid));
    found
}

/// One page of a process's working set, as [`count_once`] needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// No other process has it.
    Own,
    /// A page of the program or library file `file` (a number the walk gives each file) at
    /// `offset` in its image: the same page in every process that maps that file.
    Image { file: u32, offset: u64 },
    /// The page of the kernel's memory at `offset`, as the process that maps it says: the same
    /// page in every process that shows that place.
    Kernel { offset: u64 },
    /// The page of the file `file` (a number the walk gives each file) at `offset`, as the
    /// process that maps it says: the same page in every process that shows that place of it.
    File { file: u32, offset: u64 },
    /// Shared with other processes, `sharers` of them in all as Windows counts them (at most
    /// seven), and no process said which page it is: with `file`, a view of a data file.
    Shared { file: bool, sharers: u8 },
}

/// Which page a page is, for [`count_once`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Identity {
    Image(u32, u64),
    File(u32, u64),
    Kernel(u64),
}

/// What a reported view says of the page at `address`, `None` outside it: the place in the
/// kernel's memory, or the place in the view's file. `views` is in address order.
pub fn reported(views: &[MemoryView], address: u64) -> Option<(MemoryViewKind, u64)> {
    let at = views.partition_point(|view| view.address + view.length <= address);
    let view = views.get(at).filter(|view| view.address <= address)?;
    let kind = MemoryViewKind::try_from(view.kind).ok()?;
    Some((kind, view.offset + (address - view.address)))
}

/// Each process's reported views by its number, each list in address order.
pub fn views_by_process(
    processes: Vec<ProcessMemoryViews>,
) -> std::collections::HashMap<u32, Vec<MemoryView>> {
    let mut by_process: std::collections::HashMap<u32, Vec<MemoryView>> =
        std::collections::HashMap::new();
    for process in processes {
        by_process
            .entry(process.pid)
            .or_default()
            .extend(process.views);
    }
    for views in by_process.values_mut() {
        views.sort_by_key(|view| view.address);
    }
    by_process
}

/// A process's working set, page by page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walk {
    pub pid: u32,
    pub pages: Vec<Page>,
}

/// What a process counts when every page is counted once ([`count_once`]), in KiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counted {
    pub pid: u32,
    /// Every page of its working set.
    pub working_set_kb: u64,
    /// Its own pages and its share of the shared pages that are not file pages.
    pub own_kb: u64,
    /// The file pages it counts: its share of a data file's, and the program and library
    /// pages no process before it counted.
    pub file_kb: u64,
}

/// The size of a page of a working set, in KiB.
const PAGE_KB: u64 = 4;

/// The parts a page is cut into for a share: every share of one to seven processes is a whole
/// number of them (the least common multiple of 1 to 7), so the shares add up exactly.
const PARTS: u64 = 420;

/// Counts each page of `walks` once: what each process counts of its working set, in the order
/// of `walks`. A page that is known (a program or library page, or one a process said) goes to
/// the first process in `walks` that has it.
pub fn count_once(walks: &[Walk]) -> Vec<Counted> {
    let mut seen: HashSet<Identity> = HashSet::new();
    walks
        .iter()
        .map(|walk| {
            let (mut own, mut file) = (0u64, 0u64);
            for page in &walk.pages {
                match *page {
                    Page::Own => own += PARTS,
                    Page::Image { file: id, offset } => {
                        if seen.insert(Identity::Image(id, offset)) {
                            file += PARTS;
                        }
                    }
                    Page::File { file: id, offset } => {
                        if seen.insert(Identity::File(id, offset)) {
                            file += PARTS;
                        }
                    }
                    Page::Kernel { offset } => {
                        if seen.insert(Identity::Kernel(offset)) {
                            own += PARTS;
                        }
                    }
                    Page::Shared {
                        file: is_file,
                        sharers,
                    } => {
                        let share = PARTS / u64::from(sharers.clamp(1, 7));
                        if is_file {
                            file += share;
                        } else {
                            own += share;
                        }
                    }
                }
            }
            Counted {
                pid: walk.pid,
                working_set_kb: walk.pages.len() as u64 * PAGE_KB,
                own_kb: own * PAGE_KB / PARTS,
                file_kb: file * PAGE_KB / PARTS,
            }
        })
        .collect()
}

/// Gives each of `found` what [`count_once`] counted for it: its working set as walked, the
/// file pages it counts as `mapped_kb`, and the pages another process counts as `section_kb`.
/// A process that could not be walked keeps what its counters said, every page its own.
pub fn apply_counts(found: &mut [HostProcessMemory], counted: &[Counted]) {
    for process in found.iter_mut() {
        let Some(count) = counted.iter().find(|c| c.pid == process.pid) else {
            continue;
        };
        process.working_set_kb = count.working_set_kb;
        process.mapped_kb = count.file_kb;
        process.section_kb = count
            .working_set_kb
            .saturating_sub(count.own_kb)
            .saturating_sub(count.file_kb);
        process.private_working_set_kb = process
            .private_working_set_kb
            .map(|kb| kb.min(count.working_set_kb));
    }
}

/// Has this process (the window manager or the renderer, which map memory the kernel lent
/// them) answer the service at the local API `pipe_name`, whenever it counts the user's memory,
/// with where this process shows that memory, until `stop`. A thread of its own waits in a read
/// for the question, and for the service to start again when it went away.
#[cfg(windows)]
pub fn answer_from_this_process(
    pipe_name: String,
    build: &'static str,
    stop: dsa_transport::Stop,
    log: Box<dyn Fn(&str) + Send>,
) {
    let spawned = std::thread::Builder::new()
        .name("dsa-memory-views".into())
        .spawn(move || {
            let mut connector = crate::pipe::NamedPipeConnector { name: pipe_name };
            let mut starts = crate::scm::ServiceStartWatch::new(crate::scm::SERVICE_NAME);
            dsx_process::memory_views::offer(&mut connector, &mut starts, build, &stop, &*log);
        });
    if let Err(why) = spawned {
        eprintln!("memory views: no thread to answer the service: {why}");
    }
}

/// The processes of each user's Android that say where they show shared memory: the kernel's
/// process connects to the service's channel for it, and the window processes to the local API.
pub static ANSWERERS: MemoryViewAnswerers = MemoryViewAnswerers::new();

/// Measures the processes of each user's Android from the system's process list.
#[cfg(windows)]
pub struct WindowsHostMemory;

#[cfg(windows)]
impl dsa_host_core::memory::HostMemory for WindowsHostMemory {
    fn take_views_answerer(&self, user: &str, connection: Box<dyn dsa_transport::Connection>) {
        ANSWERERS.add(user, connection);
    }

    fn processes(&self, user: &str, _guest: Option<&str>) -> Vec<HostProcessMemory> {
        let mut found = match system::processes() {
            Ok(list) => select(&list, user),
            Err(error) => {
                eprintln!("memory: cannot list the host's processes: {error}");
                return Vec::new();
            }
        };
        // Asked, and walked, only when a report is asked for: a walk reads every page entry of
        // each process.
        let answered = ANSWERERS.ask(user);
        for why in &answered.unanswered {
            eprintln!(
                "memory: a process of {user}'s Android did not say where it shows shared memory, \
                 so the shared pages it has count as Windows shares them: {why}"
            );
        }
        let reported = views_by_process(answered.processes);
        let mut files = std::collections::HashMap::new();
        let walks: Vec<Walk> = found
            .iter()
            .filter_map(|p| {
                let views = reported.get(&p.pid).map_or(&[][..], Vec::as_slice);
                match system::walk(p.pid, views, &mut files) {
                    Ok(pages) => Some(Walk { pid: p.pid, pages }),
                    Err(error) => {
                        eprintln!(
                            "memory: cannot walk the working set of process {}, so its shared \
                             pages count as its own: {error}",
                            p.pid
                        );
                        None
                    }
                }
            })
            .collect();
        apply_counts(&mut found, &count_once(&walks));
        found
    }
}

#[cfg(windows)]
mod system {
    use std::io;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Security::TOKEN_QUERY;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    use std::collections::HashMap;

    use windows_sys::Win32::Foundation::ERROR_BAD_LENGTH;
    use windows_sys::Win32::System::Memory::{
        VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, MEM_MAPPED,
    };
    use windows_sys::Win32::System::ProcessStatus::{K32GetMappedFileNameW, K32QueryWorkingSet};
    use windows_sys::Win32::System::Threading::PROCESS_QUERY_INFORMATION;

    use super::{file_name, reported, Page, ProcessInfo};
    use crate::pipe::{token_user_sid, OwnedHandle};
    use dsa_protocol::host_api::types::{MemoryView, MemoryViewKind};

    /// The access a memory query needs. A protected process may grant only the first part,
    /// which is tried next.
    const ACCESS: u32 = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ;

    fn wide_to_string(wide: &[u16]) -> String {
        let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        String::from_utf16_lossy(&wide[..len])
    }

    /// Whether a process of this file name may be one this module reports: a program (an app's
    /// window host has the app's name). Anything else is passed over without being opened.
    fn interesting(name: &str) -> bool {
        name.to_ascii_lowercase().ends_with(".exe")
    }

    fn measure(pid: u32, exe: &str) -> Option<ProcessInfo> {
        // SAFETY: opening a process by ID for queries only; closed by OwnedHandle.
        let mut handle: HANDLE = unsafe { OpenProcess(ACCESS, 0, pid) };
        if handle.is_null() {
            // SAFETY: as above.
            handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        }
        if handle.is_null() {
            return None;
        }
        let process = OwnedHandle(handle);
        let mut path = [0u16; 1024];
        let mut path_len = path.len() as u32;
        // SAFETY: a valid buffer of the size given.
        let named = unsafe {
            QueryFullProcessImageNameW(
                process.0,
                PROCESS_NAME_WIN32,
                path.as_mut_ptr(),
                &mut path_len,
            )
        };
        let image = if named != 0 {
            String::from_utf16_lossy(&path[..path_len as usize])
        } else {
            exe.to_string()
        };
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the process's token, opened for query only.
        let opened = unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) } != 0;
        let account = if opened {
            token_user_sid(&OwnedHandle(token)).unwrap_or_default()
        } else {
            String::new()
        };
        let (working_set, private, private_working_set) = counters(&process)?;
        Some(ProcessInfo {
            pid,
            image,
            account,
            working_set_kb: working_set / 1024,
            private_kb: private / 1024,
            private_working_set_kb: private_working_set.map(|own| own / 1024),
        })
    }

    /// The working set, the private commit and, where Windows counts it (Windows 10 1809
    /// and later), the private working set of the process, in bytes.
    fn counters(process: &OwnedHandle) -> Option<(u64, u64, Option<u64>)> {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX2 {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
            ..Default::default()
        };
        let counters_ptr = std::ptr::addr_of_mut!(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: the counters' size is passed with them.
        if unsafe { K32GetProcessMemoryInfo(process.0, counters_ptr, counters.cb) } != 0 {
            return Some((
                counters.WorkingSetSize as u64,
                counters.PrivateUsage as u64,
                Some(counters.PrivateWorkingSetSize as u64),
            ));
        }
        // SAFETY: plain counters, zero until filled.
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let counters_ptr = std::ptr::addr_of_mut!(counters).cast::<PROCESS_MEMORY_COUNTERS>();
        // SAFETY: the counters' size is passed with them.
        if unsafe { K32GetProcessMemoryInfo(process.0, counters_ptr, counters.cb) } == 0 {
            return None;
        }
        Some((
            counters.WorkingSetSize as u64,
            counters.PrivateUsage as u64,
            None,
        ))
    }

    /// A committed region of a view of a file or a program image in a process.
    struct View {
        base: usize,
        end: usize,
        allocation: usize,
        image: bool,
        /// The file's number in the walk's table, `None` for a view of memory.
        file: Option<u32>,
    }

    /// The views of files and images in `process`, in address order.
    fn views(process: &OwnedHandle, files: &mut HashMap<String, u32>) -> Vec<View> {
        let mut views = Vec::new();
        let mut names: HashMap<usize, Option<u32>> = HashMap::new();
        let mut address = 0usize;
        loop {
            // SAFETY: plain data, filled by the call.
            let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: the buffer's size is passed with it.
            let size = unsafe {
                VirtualQueryEx(
                    process.0,
                    address as *const _,
                    &mut info,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if size == 0 || info.RegionSize == 0 {
                break;
            }
            let base = info.BaseAddress as usize;
            let end = base.saturating_add(info.RegionSize);
            if info.State == MEM_COMMIT && (info.Type == MEM_IMAGE || info.Type == MEM_MAPPED) {
                let allocation = info.AllocationBase as usize;
                let file = *names.entry(allocation).or_insert_with(|| {
                    let mut name = [0u16; 1024];
                    // SAFETY: a buffer of the size given; the address is in the view.
                    let len = unsafe {
                        K32GetMappedFileNameW(
                            process.0,
                            allocation as *const _,
                            name.as_mut_ptr(),
                            name.len() as u32,
                        )
                    } as usize;
                    (len > 0).then(|| {
                        let name = String::from_utf16_lossy(&name[..len]).to_ascii_lowercase();
                        let next = files.len() as u32;
                        *files.entry(name).or_insert(next)
                    })
                });
                views.push(View {
                    base,
                    end,
                    allocation,
                    image: info.Type == MEM_IMAGE,
                    file,
                });
            }
            if end <= address {
                break;
            }
            address = end;
        }
        views
    }

    /// The pages of `pid`'s working set, each as [`super::count_once`] counts it. `files`
    /// numbers the files the walks of one report find, so the same file has the same number in
    /// every process.
    ///
    /// `said` is where the process said it shows shared memory, in address order: a shared page
    /// there is the page it said.
    pub fn walk(
        pid: u32,
        said: &[MemoryView],
        files: &mut HashMap<String, u32>,
    ) -> Result<Vec<Page>, String> {
        // SAFETY: opening a process by ID for queries only; closed by OwnedHandle.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) };
        if handle.is_null() {
            return Err(io::Error::last_os_error().to_string());
        }
        let process = OwnedHandle(handle);
        // The list: its count, then one entry per page. It may grow between two calls.
        let mut entries = vec![0usize; 1 + 4096];
        loop {
            let bytes = (entries.len() * std::mem::size_of::<usize>()) as u32;
            // SAFETY: a buffer of the size given.
            if unsafe { K32QueryWorkingSet(process.0, entries.as_mut_ptr().cast(), bytes) } != 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_BAD_LENGTH as i32) {
                return Err(error.to_string());
            }
            entries.resize(1 + entries[0] + entries[0] / 8 + 1024, 0);
        }
        let count = entries[0].min(entries.len() - 1);
        let views = views(&process, files);
        Ok(entries[1..=count]
            .iter()
            .map(|&entry| {
                // Bits 5 to 7: how many processes share the page; bit 8: whether it is shared;
                // from bit 12: its address.
                if entry & (1 << 8) == 0 {
                    return Page::Own;
                }
                let sharers = ((entry >> 5) & 0b111) as u8;
                let address = entry & !0xFFF;
                let at = views.partition_point(|view| view.end <= address);
                let view = views.get(at).filter(|view| view.base <= address);
                match reported(said, address as u64) {
                    Some((MemoryViewKind::KernelMemory, offset)) => {
                        return Page::Kernel { offset };
                    }
                    // The file is the one Windows names for the view the page is in.
                    Some((MemoryViewKind::File, offset)) => {
                        if let Some(file) = view.and_then(|view| view.file) {
                            return Page::File { file, offset };
                        }
                    }
                    _ => {}
                }
                match view {
                    Some(View {
                        image: true,
                        file: Some(file),
                        allocation,
                        ..
                    }) => Page::Image {
                        file: *file,
                        offset: (address - allocation) as u64,
                    },
                    Some(view) => Page::Shared {
                        file: view.file.is_some(),
                        sharers,
                    },
                    None => Page::Shared {
                        file: false,
                        sharers,
                    },
                }
            })
            .collect())
    }

    /// Every process that may be one of a user's Android, measured.
    pub fn processes() -> io::Result<Vec<ProcessInfo>> {
        // SAFETY: a process snapshot, closed below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let mut found = Vec::new();
        // SAFETY: plain data, zero until filled; its size is set as the API needs.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        // SAFETY: a valid snapshot and entry.
        let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
        while more {
            let exe = wide_to_string(&entry.szExeFile);
            if interesting(file_name(&exe)) {
                if let Some(info) = measure(entry.th32ProcessID, &exe) {
                    found.push(info);
                }
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
        }
        // SAFETY: the snapshot handle, closed once.
        unsafe { CloseHandle(snapshot) };
        Ok(found)
    }
}
