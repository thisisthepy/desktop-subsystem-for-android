//! A guest process in a host process of its own, and the kernel's side in this one: the code's
//! system calls and faults cross to the kernel's process, and what the kernel decides about
//! memory is what the code sees.
//!
//! These need the computer's hypervisor. Where it is off, each test says so and passes without
//! running.
#![cfg(all(windows, target_arch = "x86_64"))]

use dsx_memory::{Access, Change, Pool, PAGE};
use dsx_process::kernel::Guest;
use dsx_syscall::x86_64::{FRAME_FS_BASE, FRAME_RFLAGS, FRAME_RIP};
use dsx_syscall::{Call, Compartment, Frame, Reply, Request};
use std::path::Path;
use std::sync::Arc;

const HOST: &str = env!("CARGO_BIN_EXE_dsx-process-host");
const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;
const GETPID: u64 = 39;
const EXIT: u64 = 60;
const CLONE: u64 = 56;
const GETTID: u64 = 186;
const EXIT_GROUP: u64 = 231;
const SECOND_AT: u64 = CODE_AT + 0x40;
const MARK: u64 = 0x0BAD_CAFE_F00D_D00D;

/// A process of two threads, both waiting in the kernel: the first made the second with
/// `clone`, went on with the new thread's number (77) and asked `getpid` with it; the second
/// read the mark through its thread pointer and asked `gettid` with it. Returns the process,
/// the second thread's channel and the pool.
fn two_threads() -> (Guest, Arc<dsx_syscall::Channel>, Arc<Pool>) {
    // mov eax, 56; syscall; mov edi, eax; mov eax, 39; syscall; mov eax, 231; syscall
    let first = [
        0xB8, 0x38, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0xC7, 0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F,
        0x05, 0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // mov rdi, fs:[0]; mov eax, 186; syscall; mov eax, 60; syscall
    let second = [
        0x64, 0x48, 0x8B, 0x3C, 0x25, 0x00, 0x00, 0x00, 0x00, 0xB8, 0xBA, 0x00, 0x00, 0x00, 0x0F,
        0x05, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(text, &first).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &second).unwrap();
    pool.write(data, &MARK.to_le_bytes()).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();

    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    assert!(guest.changes.push(map(DATA_AT, data, Access::READ)));
    channel.reply(Reply::SetFrame(entry()));

    // The first thread asks for a second one. The kernel makes its channel, the process
    // starts the thread, and the thread asks for its registers on its own channel.
    assert_eq!(number_and_first(channel.next()).0, CLONE);
    let second = guest.thread().unwrap();
    started(second.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    frame[FRAME_FS_BASE] = DATA_AT;
    second.reply(Reply::SetFrame(frame));
    channel.reply(Reply::Return(77));

    // Both run at once, each to its next call.
    assert_eq!(number_and_first(second.next()), (GETTID, MARK));
    assert_eq!(number_and_first(channel.next()), (GETPID, 77));
    (guest, second, pool)
}

fn hypervisor() -> bool {
    if !Compartment::available() {
        eprintln!("skipped: this computer's hypervisor is off");
    }
    Compartment::available()
}

fn map(guest: u64, at: u64, access: Access) -> Change {
    Change::Map {
        guest,
        pages: 1,
        at,
        access,
    }
}

/// The frame a thread starts with: at the code, with a stack pointer and clean flags.
fn entry() -> Frame {
    let mut frame: Frame = [0; dsx_syscall::channel::FRAME];
    frame[FRAME_RIP] = CODE_AT;
    frame[FRAME_RFLAGS] = 0x2;
    frame
}

/// The call with one argument whose next instruction is at `next`.
fn syscall(number: u64, first: u64, next: u64) -> Request {
    let mut arguments = [0; 6];
    arguments[0] = first;
    Request::Syscall(Call {
        number,
        arguments,
        next,
    })
}

/// The place a new thread says it runs in, with its first request.
fn started(request: Option<Request>) -> u32 {
    match request {
        Some(Request::Start { place }) => place,
        other => panic!("a new thread was expected, not {other:?}"),
    }
}

/// A system call's number and first argument, whatever the other registers hold.
fn number_and_first(request: Option<Request>) -> (u64, u64) {
    match request {
        Some(Request::Syscall(call)) => (call.number, call.arguments[0]),
        other => panic!("a system call was expected, not {other:?}"),
    }
}

#[test]
fn fr48_a_thread_starts_while_every_other_thread_of_the_process_runs_its_code() {
    if !hypervisor() {
        return;
    }
    // jmp $: the first thread runs its code and never asks the kernel for anything, as a
    // thread on another processor does.
    let spin = [0xEB, 0xFE];
    // mov edi, 5; mov eax, 231; syscall
    let second = [
        0xBF, 0x05, 0x00, 0x00, 0x00, 0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &spin).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &second).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // No thread of the process waits in the kernel, and a second one starts all the same.
    let second = guest.thread().unwrap();
    started(second.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    second.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(second.next()), (EXIT_GROUP, 5));
    second.reply(Reply::Exit(5));
    assert_eq!(guest.wait().unwrap().code(), Some(5));
}

#[test]
fn fr48_a_guest_process_runs_code_whose_calls_and_faults_reach_the_kernel_process() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; mov [DATA_AT], eax; mov edi, [DATA_AT]; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x8B,
        0x3C, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // Pool pages: the queue of changes, the code, and one page of data handed out later.
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let (channel, changes) = (guest.channel.clone(), &guest.changes);

    // The thread asks for its registers; the kernel maps the code and gives them.
    started(channel.next());
    assert!(changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // The first system call. The kernel looks at the whole frame before it answers, and
    // answers by setting the whole frame, as it does when a signal handler returns.
    assert_eq!(number_and_first(channel.next()), (GETPID, 0));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(mut frame)) = channel.next() else {
        panic!("the frame was expected");
    };
    assert_eq!(frame[0], GETPID, "rax holds the call's number");
    assert_eq!(
        frame[FRAME_RIP],
        CODE_AT + 7,
        "the code stands behind its call"
    );
    frame[0] = 1234;
    channel.reply(Reply::SetFrame(frame));

    // The store goes to an address with nothing behind it. The kernel hands out a page.
    assert_eq!(
        channel.next(),
        Some(Request::Memory {
            address: DATA_AT,
            write: true,
            execute: false
        })
    );
    pool.commit(data, PAGE).unwrap();
    assert!(changes.push(map(DATA_AT, data, Access::READ_WRITE)));
    channel.reply(Reply::Resume);

    // The code read back what it stored and ends with it as its first argument.
    assert_eq!(
        channel.next(),
        Some(syscall(EXIT, 1234, CODE_AT + code.len() as u64))
    );
    channel.reply(Reply::Exit(7));
    assert_eq!(guest.wait().unwrap().code(), Some(7));
    let mut stored = [0; 4];
    pool.read(data, &mut stored).unwrap();
    assert_eq!(u32::from_le_bytes(stored), 1234);
}

#[test]
fn fr44_a_process_writes_to_a_page_of_its_own_and_the_kernel_has_it_brought() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; mov [DATA_AT], eax; mov edi, [DATA_AT]; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x89, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0x8B,
        0x3C, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    let (queue, text, data) = (0, 2 * PAGE, 3 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 4 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let (channel, changes) = (guest.channel.clone(), &guest.changes);
    started(channel.next());
    assert!(changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()), (GETPID, 0));
    channel.reply(Reply::Return(1234));
    assert!(matches!(channel.next(), Some(Request::Memory { .. })));
    assert!(changes.push(Change::MapOwn {
        guest: DATA_AT,
        pages: 1,
        at: data,
        own: data,
        access: Access::READ_WRITE,
    }));
    channel.reply(Reply::Resume);
    assert_eq!(number_and_first(channel.next()), (EXIT, 1234));
    let mut there = [0; 4];
    pool.read(data, &mut there).unwrap();
    assert_eq!(there, [0; 4], "the pool has nothing of the page");

    // No thread of the process has to wait in the kernel for it.
    assert!(changes.push(Change::Bring {
        guest: DATA_AT,
        pages: 1,
        at: data,
        own: data,
    }));
    assert!(guest.settle());
    pool.read(data, &mut there).unwrap();
    assert_eq!(there, 1234u32.to_le_bytes());
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_two_guest_processes_share_a_page_until_each_writes_to_it() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; add [DATA_AT], al; mov eax, 60; syscall
    let code = [
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x00, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00, 0xB8,
        0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05,
    ];
    // Pool pages: a queue for each process, the code and one data page both share, and a
    // private copy of the data for each.
    let (text, shared) = (4 * PAGE, 5 * PAGE);
    let copies = [6 * PAGE, 7 * PAGE];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    pool.write(shared, &[40]).unwrap();

    // As after a fork: both processes have the same pages, the data read-only.
    let guests: Vec<Guest> = [0, 2 * PAGE]
        .into_iter()
        .map(|queue| Guest::start(Path::new(HOST), &pool, queue, 2).unwrap())
        .collect();
    for guest in &guests {
        started(guest.channel.next());
        assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
        assert!(guest.changes.push(map(DATA_AT, shared, Access::READ)));
        guest.channel.reply(Reply::SetFrame(entry()));
    }
    // Each gets its own answer, and each then writes to the page both still share.
    for (guest, answer) in guests.iter().zip([1, 2]) {
        assert_eq!(number_and_first(guest.channel.next()), (GETPID, 0));
        guest.channel.reply(Reply::Return(answer));
        assert_eq!(
            guest.channel.next(),
            Some(Request::Memory {
                address: DATA_AT,
                write: true,
                execute: false
            })
        );
    }
    // Both stand at their write, with the page attached to both compartments. The kernel
    // gives each a copy of its own.
    for (guest, copy) in guests.iter().zip(copies) {
        pool.copy(shared, copy, PAGE).unwrap();
        assert!(guest.changes.push(map(DATA_AT, copy, Access::READ_WRITE)));
        guest.channel.reply(Reply::Resume);
        assert_eq!(number_and_first(guest.channel.next()).0, EXIT);
        guest.channel.reply(Reply::Exit(0));
    }
    for guest in guests {
        assert_eq!(guest.wait().unwrap().code(), Some(0));
    }
    let byte = |at| {
        let mut byte = [0];
        pool.read(at, &mut byte).unwrap();
        byte[0]
    };
    assert_eq!(byte(copies[0]), 41);
    assert_eq!(byte(copies[1]), 42);
    assert_eq!(byte(shared), 40, "the shared page is as it was");
}

/// The names of the libraries in the host processes this process started, in lower case.
fn libraries_of_guests() -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
        MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
    };
    let (mut started, mut libraries) = (Vec::new(), Vec::new());
    // SAFETY: each entry says its own size, and each list is closed once it was read.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert_ne!(list, INVALID_HANDLE_VALUE);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut entry);
        while more != 0 {
            if entry.th32ParentProcessID == std::process::id() {
                started.push(entry.th32ProcessID);
            }
            more = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
        for process in started {
            let list = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, process);
            // One of another test that begins or ends right now has no list.
            if list == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut entry: MODULEENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<MODULEENTRY32W>() as u32;
            let mut more = Module32FirstW(list, &mut entry);
            while more != 0 {
                let name = entry.szModule.split(|&unit| unit == 0).next().unwrap();
                libraries.push(String::from_utf16_lossy(name).to_lowercase());
                more = Module32NextW(list, &mut entry);
            }
            CloseHandle(list);
        }
    }
    libraries
}

/// The processes this process started.
fn guests_started() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut started = Vec::new();
    // SAFETY: each entry says its own size, and the list is closed once it was read.
    unsafe {
        let list = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        assert_ne!(list, INVALID_HANDLE_VALUE);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(list, &mut entry);
        while more != 0 {
            if entry.th32ParentProcessID == std::process::id() {
                started.push(entry.th32ProcessID);
            }
            more = Process32NextW(list, &mut entry);
        }
        CloseHandle(list);
    }
    started
}

#[test]
fn fr48_a_guest_process_starts_without_connecting_to_a_console() {
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    if !hypervisor() {
        return;
    }
    let (guest, _second, _pool) = two_threads();
    let mut attached = vec![0u32; 4096];
    // SAFETY: the list holds as many entries as its length says.
    let count = unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
    attached.truncate(count.min(attached.len() as u32) as usize);
    let started = guests_started();
    assert!(!started.is_empty(), "a guest process runs");
    for process in started {
        assert!(
            !attached.contains(&process),
            "guest process {process} is attached to this process's console"
        );
    }
    drop(guest);
}

#[test]
fn nfr1_a_guest_process_loads_what_reaches_the_network_when_it_first_does() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    let has = |library: &str| libraries_of_guests().iter().any(|name| name == library);
    assert!(has("winhvplatform.dll"), "the process runs its code");
    assert!(!has("ws2_32.dll"), "it has asked for no socket");
    let kind = dsx_syscall::channel::Socket {
        ipv6: false,
        datagrams: false,
        echoes: false,
    };
    let socket = guest.socket(&second, kind).unwrap();
    assert_ne!(socket, 0);
    assert!(has("ws2_32.dll"));
    assert!(!has("dnsapi.dll"), "it has asked for no name");
}

#[test]
fn fr28_a_guest_process_answers_names_with_the_resolver_of_the_host() {
    use dsx_names::wire::{self, Name, Rcode, Rdata, TYPE_A};
    use std::io::{Read, Write};
    if !hypervisor() {
        return;
    }
    let (guest, _second, _pool) = two_threads();
    // Both at once, and while neither of the guest's threads asks for anything.
    let pipes = [true, false].map(|datagrams| guest.names(datagrams).unwrap());
    for (number, pipe) in (1..).zip(pipes) {
        let mut pipe = std::fs::File::from(pipe);
        // More than one, one after the other.
        for id in [number, number + 10] {
            let name = Name::from_dotted("localhost").unwrap();
            let query = wire::encode(&wire::query(id, &name, TYPE_A));
            let length = u16::try_from(query.len()).unwrap().to_be_bytes();
            pipe.write_all(&[&length, &query[..]].concat()).unwrap();
            let mut length = [0; 2];
            pipe.read_exact(&mut length).unwrap();
            let mut answer = vec![0; u16::from_be_bytes(length).into()];
            pipe.read_exact(&mut answer).unwrap();
            let answer = wire::parse(&answer).unwrap();
            assert_eq!((answer.id, answer.rcode), (id, Rcode::NoError));
            let here = Rdata::Raw(vec![127, 0, 0, 1]);
            assert!(answer.answers.iter().any(|one| one.data == here));
        }
    }
    // The process runs on as ever.
    guest.channel.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_a_guest_process_runs_a_second_thread_and_outlives_it() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // The second thread ends. The process does not: the first thread runs on.
    second.reply(Reply::Return(0));
    assert_eq!(number_and_first(second.next()).0, EXIT);
    second.reply(Reply::End);
    guest.channel.reply(Reply::Return(0));
    assert_eq!(number_and_first(guest.channel.next()).0, EXIT_GROUP);
    guest.channel.reply(Reply::Exit(9));
    assert_eq!(guest.wait().unwrap().code(), Some(9));
}

#[test]
fn fr48_a_thread_starts_in_a_process_whose_other_threads_have_all_ended() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // Both end. The kernel made a third before that, and starts it here only now.
    guest.channel.reply(Reply::End);
    second.reply(Reply::End);
    std::thread::sleep(std::time::Duration::from_millis(100));
    let third = guest.thread().unwrap();
    started(third.next());
    let mut frame = entry();
    frame[FRAME_RIP] = SECOND_AT;
    frame[FRAME_FS_BASE] = DATA_AT;
    third.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(third.next()), (GETTID, MARK));
    third.reply(Reply::Exit(4));
    assert_eq!(guest.wait().unwrap().code(), Some(4));
}

#[test]
fn fr48_a_guest_process_runs_another_program_with_nothing_of_the_first_left() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall
    let first = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05];
    // mov eax, 186; syscall; mov al, [DATA_AT]
    let second = [
        0xB8, 0xBA, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x8A, 0x04, 0x25, 0x00, 0x00, 0x60, 0x00,
    ];
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 8 * PAGE).unwrap();
    pool.write(2 * PAGE, &first).unwrap();
    pool.write(4 * PAGE, &second).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    // Three pages side by side, each from elsewhere: they go together.
    for (page, at) in [(0, 2), (1, 5), (2, 3)] {
        let change = map(CODE_AT + page * PAGE, at * PAGE, Access::READ_EXECUTE);
        assert!(guest.changes.push(change));
    }
    assert!(guest
        .changes
        .push(map(DATA_AT, 3 * PAGE, Access::READ_WRITE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The call brings another program, whose changes come through a queue of its own. The
    // old queue's pages are something else by then.
    channel.reply(Reply::Renew {
        changes_at: 6 * PAGE,
        changes_pages: 2,
    });
    assert_eq!(channel.next(), Some(Request::Renewed));
    pool.write(0, &[0xFF; 64]).unwrap();
    let changes = dsx_memory::Changes::new(pool.clone(), 6 * PAGE, 2);
    channel.reply(Reply::End);
    let thread = guest.thread().unwrap();
    started(thread.next());
    assert!(changes.push(map(CODE_AT, 4 * PAGE, Access::READ_EXECUTE)));
    thread.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(thread.next()).0, GETTID);
    thread.reply(Reply::Return(0));
    // The first program's data is not there for the second.
    assert_eq!(
        thread.next(),
        Some(Request::Memory {
            address: DATA_AT,
            write: false,
            execute: false
        })
    );
    thread.reply(Reply::Exit(6));
    assert_eq!(guest.wait().unwrap().code(), Some(6));
}

#[test]
fn fr48_a_guest_process_ends_when_one_thread_is_told_so_whatever_the_others_do() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // The first thread still waits for its answer when the second ends the process.
    second.reply(Reply::Exit(3));
    assert_eq!(guest.channel.next(), None);
    assert_eq!(second.next(), None);
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_the_kernel_side_stops_waiting_when_a_guest_process_ends() {
    if !hypervisor() {
        return;
    }
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    pool.commit(0, 2 * PAGE).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, 0, 2).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    channel.reply(Reply::Exit(3));
    // The process is gone, so no request comes, and the wait for one ends.
    assert_eq!(channel.next(), None);
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_a_guest_process_ends_when_the_kernel_side_lets_go_of_it() {
    if !hypervisor() {
        return;
    }
    // jmp to itself: a process that would run for ever.
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &[0xEB, 0xFE]).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();
    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // Nothing tells the process to end. The kernel's side drops it, as it also does when the
    // kernel's process ends, and the wait for the thread's next request ends with it.
    drop(guest);
    let (send, ended) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(channel.next());
    });
    assert_eq!(
        ended.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(None),
        "the guest process outlived the kernel's side"
    );
}

#[test]
fn fr48_a_guest_process_that_rests_goes_on_when_the_kernel_changes_its_memory() {
    if !hypervisor() {
        return;
    }
    let (guest, second, _pool) = two_threads();
    // Both threads wait in the kernel for longer than a process keeps its compartment for, and
    // what is made again to apply a change is made on the thread of the control channel.
    std::thread::sleep(std::time::Duration::from_secs(35));
    assert!(guest.changes.push(Change::Unmap {
        guest: DATA_AT,
        pages: 1,
    }));
    assert!(
        guest.settle(),
        "the process ended instead: {:?}",
        guest.wait()
    );
    second.reply(Reply::Exit(3));
    assert_eq!(guest.wait().unwrap().code(), Some(3));
}

#[test]
fn fr48_a_program_that_cannot_be_started_is_an_error_not_a_wait() {
    let pool = Arc::new(Pool::create(4 * PAGE).unwrap());
    assert!(Guest::start(Path::new("no-such-program.exe"), &pool, 0, 2).is_err());
}

#[test]
fn fr48_the_kernel_stops_a_thread_whose_code_asks_for_nothing_and_sends_it_elsewhere() {
    if !hypervisor() {
        return;
    }
    // jmp to itself. At SECOND_AT: mov eax, 60; syscall
    let (spins, leaves) = ([0xEB, 0xFE], [0xB8, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05]);
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &spins).unwrap();
    pool.write(text + (SECOND_AT - CODE_AT), &leaves).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();

    let place = started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));

    // The code runs and never asks for anything. The kernel stops it, reads where it stood,
    // and has it go on somewhere else: what handing a signal to a running thread takes.
    guest.stop(place);
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(mut frame)) = channel.next() else {
        panic!("the thread's frame was expected");
    };
    assert_eq!(frame[FRAME_RIP], CODE_AT);
    frame[FRAME_RIP] = SECOND_AT;
    channel.reply(Reply::SetFrame(frame));
    assert_eq!(number_and_first(channel.next()).0, EXIT);
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_the_kernel_reads_and_replaces_a_threads_vector_registers() {
    if !hypervisor() {
        return;
    }
    // mov rax, 0x1122334455667788; movq xmm0, rax; mov eax, 39; syscall;
    // movq rdi, xmm0; mov eax, 60; syscall
    let code = [
        0x48, 0xB8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x66, 0x48, 0x0F, 0x6E, 0xC0,
        0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x66, 0x48, 0x0F, 0x7E, 0xC7, 0xB8, 0x3C, 0x00,
        0x00, 0x00, 0x0F, 0x05,
    ];
    // XMM0 in the area's first part, as `fxsave` lays it out.
    const XMM0: usize = 160;
    let (queue, text, area_at) = (0, 2 * PAGE, 4 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 6 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();

    started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The thread waits in the kernel with its value in XMM0. The kernel has the state
    // written into its memory, as for a signal's frame.
    channel.reply(Reply::WantExtended {
        at: area_at,
        len: 2 * PAGE,
    });
    let Some(Request::Extended { len, features }) = channel.next() else {
        panic!("the thread's extended state was expected");
    };
    // The legacy part and the header at least, with x87 and SSE among the parts.
    assert!((576..=2 * PAGE).contains(&len), "{len} bytes");
    assert_eq!(features & 3, 3);
    let mut area = vec![0; len as usize];
    pool.read(area_at, &mut area).unwrap();
    assert_eq!(area[XMM0..XMM0 + 8], 0x1122_3344_5566_7788u64.to_le_bytes());

    // A place too small for the area gets nothing.
    channel.reply(Reply::WantExtended {
        at: area_at,
        len: 64,
    });
    assert!(matches!(
        channel.next(),
        Some(Request::Extended { len: 0, .. })
    ));

    // An area that is none is not taken, and the thread is as it was.
    channel.reply(Reply::SetExtended {
        at: area_at,
        len: 64,
    });
    assert_eq!(channel.next(), Some(Request::ExtendedSet { taken: false }));

    // The kernel gives the state back with another value, as a handler's return does.
    area[XMM0..XMM0 + 8].copy_from_slice(&MARK.to_le_bytes());
    pool.write(area_at, &area).unwrap();
    channel.reply(Reply::SetExtended { at: area_at, len });
    assert_eq!(channel.next(), Some(Request::ExtendedSet { taken: true }));
    channel.reply(Reply::Return(0));
    assert_eq!(number_and_first(channel.next()), (EXIT, MARK));
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}

#[test]
fn fr48_a_stop_asked_of_a_thread_that_waits_in_the_kernel_is_not_lost() {
    if !hypervisor() {
        return;
    }
    // mov eax, 39; syscall; jmp to itself
    let code = [0xB8, 0x27, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xEB, 0xFE];
    let (queue, text) = (0, 2 * PAGE);
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    pool.write(text, &code).unwrap();
    let guest = Guest::start(Path::new(HOST), &pool, queue, 2).unwrap();
    let channel = guest.channel.clone();

    let place = started(channel.next());
    assert!(guest.changes.push(map(CODE_AT, text, Access::READ_EXECUTE)));
    channel.reply(Reply::SetFrame(entry()));
    assert_eq!(number_and_first(channel.next()).0, GETPID);

    // The thread waits for the call's answer when the stop is asked. The answer comes, and
    // then the thread says it stopped, behind the call and with its result.
    guest.stop(place);
    channel.reply(Reply::Return(5));
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::WantFrame);
    let Some(Request::Frame(frame)) = channel.next() else {
        panic!("the thread's frame was expected");
    };
    assert_eq!((frame[0], frame[FRAME_RIP]), (5, CODE_AT + 7));

    // It runs on, and a second stop is a stop of its own.
    channel.reply(Reply::Resume);
    guest.stop(place);
    assert_eq!(channel.next(), Some(Request::Stopped));
    channel.reply(Reply::Exit(0));
    assert_eq!(guest.wait().unwrap().code(), Some(0));
}
