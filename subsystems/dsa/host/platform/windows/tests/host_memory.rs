//! Which host processes belong to a user's Android, for `dsa memory` and the service's log.

use dsa_host_core::memory::HostRole;
use dsa_host_windows::host_memory::{
    apply_counts, count_once, reported, role_of, select, views_by_process, Counted, Page,
    ProcessInfo, Walk,
};
use dsa_protocol::host_api::types::{MemoryView, MemoryViewKind, ProcessMemoryViews};

const USER: &str = "S-1-5-21-1000-2000-3000-1001";
const OTHER_USER: &str = "S-1-5-21-1000-2000-3000-1002";
const KERNEL: &str = r"C:\Program Files\DSA\dsa-kernel.exe";
const GUEST_PROCESS: &str = r"C:\Program Files\DSA\dsa-process.exe";
const WINDOW_MANAGER: &str = r"C:\Program Files\DSA\dsa-wm.exe";
const TEMPLATE: &str = r"C:\Program Files\DSA\dsa-app-window.exe";
const CLOCK: &str = r"C:\Users\me\AppData\Local\DSA\apps\a\Clock.exe";
const SETTINGS: &str = r"C:\Users\me\AppData\Local\DSA\apps\b\Settings.exe";
const EXPLORER: &str = r"C:\Windows\explorer.exe";

fn process(pid: u32, image: &str, account: &str, mib: u64) -> ProcessInfo {
    ProcessInfo {
        pid,
        image: image.into(),
        account: account.into(),
        working_set_kb: mib * 1024,
        private_kb: mib * 512,
        private_working_set_kb: Some(mib * 256),
    }
}

#[test]
fn nfr1_the_window_processes_are_the_users_own() {
    assert_eq!(
        role_of(&process(10, WINDOW_MANAGER, USER, 508), USER),
        Some(HostRole::WindowManager)
    );
    assert_eq!(
        role_of(&process(11, TEMPLATE, USER, 53), USER),
        Some(HostRole::AppWindow)
    );
    assert_eq!(
        role_of(&process(12, SETTINGS, USER, 53), USER),
        Some(HostRole::AppWindow)
    );
    assert_eq!(
        role_of(&process(13, WINDOW_MANAGER, OTHER_USER, 508), USER),
        None
    );
    assert_eq!(role_of(&process(14, EXPLORER, USER, 100), USER), None);
}

#[test]
fn nfr1_the_processes_are_listed_guest_first_then_window_manager_then_app_windows() {
    let processes = [
        process(30, CLOCK, USER, 53),
        process(20, WINDOW_MANAGER, USER, 508),
        process(12, SETTINGS, USER, 53),
        process(4, KERNEL, USER, 2444),
        process(9, EXPLORER, USER, 100),
    ];
    let found = select(&processes, USER);
    let order: Vec<(HostRole, u32)> = found.iter().map(|p| (p.role, p.pid)).collect();
    assert_eq!(
        order,
        [
            (HostRole::Vm, 4),
            (HostRole::WindowManager, 20),
            (HostRole::AppWindow, 12),
            (HostRole::AppWindow, 30),
        ]
    );
    assert_eq!(found[0].working_set_kb, 2444 * 1024);
}

#[test]
fn nfr5_the_renderers_memory_shows_under_its_own_process() {
    const RENDERER: &str = r"C:\Program Files\DSA\dsa-gfx.exe";
    assert_eq!(
        role_of(&process(21, RENDERER, USER, 310), USER),
        Some(HostRole::Renderer)
    );
    // Another user's renderer is not this user's.
    assert_eq!(role_of(&process(22, RENDERER, OTHER_USER, 310), USER), None);
    let processes = [
        process(30, CLOCK, USER, 53),
        process(21, RENDERER, USER, 310),
        process(20, WINDOW_MANAGER, USER, 40),
    ];
    let order: Vec<(HostRole, u32)> = select(&processes, USER)
        .iter()
        .map(|p| (p.role, p.pid))
        .collect();
    assert_eq!(
        order,
        [
            (HostRole::WindowManager, 20),
            (HostRole::Renderer, 21),
            (HostRole::AppWindow, 30),
        ]
    );
}

#[test]
fn nfr1_dsa_memory_lists_the_settings_app_and_the_service() {
    const SETTINGS_APP: &str = r"C:\Program Files\DSA\settings\DsaSettings.exe";
    const SERVICE: &str = r"C:\Program Files\DSA\dsa-hostd.exe";
    // The service runs as SYSTEM, once for the machine, and is listed for every user.
    let service = process(2, SERVICE, "S-1-5-18", 31);
    assert_eq!(role_of(&service, USER), Some(HostRole::Service));
    assert_eq!(role_of(&service, OTHER_USER), Some(HostRole::Service));
    // The settings app is the user's own.
    assert_eq!(
        role_of(&process(40, SETTINGS_APP, USER, 324), USER),
        Some(HostRole::Settings)
    );
    assert_eq!(
        role_of(&process(41, SETTINGS_APP, OTHER_USER, 324), USER),
        None
    );
    let processes = [
        service,
        process(40, SETTINGS_APP, USER, 324),
        process(30, CLOCK, USER, 53),
        process(4, KERNEL, USER, 2278),
    ];
    let order: Vec<HostRole> = select(&processes, USER).iter().map(|p| p.role).collect();
    assert_eq!(
        order,
        [
            HostRole::Vm,
            HostRole::AppWindow,
            HostRole::Settings,
            HostRole::Service
        ]
    );
}

#[test]
fn nfr1_each_process_reports_its_private_working_set() {
    let mut settings = process(40, r"C:\Program Files\DSA\DsaSettings.exe", USER, 324);
    settings.private_working_set_kb = Some(250 * 1024);
    let mut older = process(41, WINDOW_MANAGER, USER, 111);
    older.private_working_set_kb = None;
    let found = select(&[settings, older], USER);
    assert_eq!(found[0].role, HostRole::WindowManager);
    assert_eq!(found[0].private_working_set_kb, None);
    assert_eq!(found[1].private_working_set_kb, Some(250 * 1024));
}

#[test]
fn nfr1_the_guests_memory_is_its_kernels_process_and_each_of_its_processes() {
    assert_eq!(
        role_of(&process(4, KERNEL, USER, 60), USER),
        Some(HostRole::Vm)
    );
    assert_eq!(
        role_of(&process(5, GUEST_PROCESS, USER, 45), USER),
        Some(HostRole::Vm)
    );
    // Another user's Android is not this user's.
    assert_eq!(role_of(&process(6, KERNEL, OTHER_USER, 60), USER), None);
    assert_eq!(
        role_of(&process(7, GUEST_PROCESS, OTHER_USER, 45), USER),
        None
    );
    let found = select(
        &[
            process(20, WINDOW_MANAGER, USER, 40),
            process(5, GUEST_PROCESS, USER, 45),
            process(4, KERNEL, USER, 60),
        ],
        USER,
    );
    let order: Vec<(HostRole, u32)> = found.iter().map(|p| (p.role, p.pid)).collect();
    assert_eq!(
        order,
        [
            (HostRole::Vm, 4),
            (HostRole::Vm, 5),
            (HostRole::WindowManager, 20),
        ]
    );
    // Its memory is its own private memory: nothing of it is a disk it maps or a section it
    // shares.
    assert!(found.iter().all(|p| p.mapped_kb == 0 && p.section_kb == 0));
}

/// `n` pages of `page`.
fn pages(n: usize, page: Page) -> Vec<Page> {
    vec![page; n]
}

#[test]
fn nfr1_each_page_the_guests_processes_share_is_counted_once() {
    // The kernel and two of its processes: each has pages of its own, the three share 3 pages
    // of memory the kernel lends, and all map the same 5 pages of one library.
    let lent = Page::Shared {
        file: false,
        sharers: 3,
    };
    let library = |offset: u64| Page::Image { file: 0, offset };
    let walk = |pid: u32, own: usize| {
        let mut p = pages(own, Page::Own);
        p.extend(pages(3, lent));
        p.extend((0..5).map(|i| library(i * 4096)));
        Walk { pid, pages: p }
    };
    let walks = [walk(1, 100), walk(2, 10), walk(3, 20)];
    let counted = count_once(&walks);
    // Every working set holds 8 shared pages; summed, they would count 24 pages.
    let working_sets: u64 = counted.iter().map(|c| c.working_set_kb).sum();
    assert_eq!(working_sets, (130 + 3 * 8) * 4);
    // Counted once: the own pages, the lent pages once and the library's pages once.
    let own: u64 = counted.iter().map(|c| c.own_kb).sum();
    let file: u64 = counted.iter().map(|c| c.file_kb).sum();
    assert_eq!(own, (130 + 3) * 4);
    assert_eq!(file, 5 * 4);
    // The library's pages go to the first process that has them.
    assert_eq!(counted[0].file_kb, 20);
    assert_eq!(counted[1].file_kb, 0);
}

#[test]
fn nfr1_a_data_files_shared_pages_count_as_file_pages_by_share() {
    let view = Page::Shared {
        file: true,
        sharers: 2,
    };
    let counted = count_once(&[
        Walk {
            pid: 1,
            pages: pages(10, view),
        },
        Walk {
            pid: 2,
            pages: pages(10, view),
        },
    ]);
    assert_eq!(counted[0].file_kb + counted[1].file_kb, 10 * 4);
    assert_eq!(counted[0].own_kb + counted[1].own_kb, 0);
}

#[test]
fn nfr1_the_report_says_what_each_process_counts_of_its_working_set() {
    let mut found = select(
        &[
            process(1, KERNEL, USER, 1),
            process(2, GUEST_PROCESS, USER, 1),
            process(3, WINDOW_MANAGER, USER, 1),
        ],
        USER,
    );
    let counted = [
        Counted {
            pid: 1,
            working_set_kb: 400,
            own_kb: 300,
            file_kb: 40,
        },
        Counted {
            pid: 2,
            working_set_kb: 200,
            own_kb: 120,
            file_kb: 0,
        },
    ];
    apply_counts(&mut found, &counted);
    let kernel = found.iter().find(|p| p.pid == 1).unwrap();
    assert_eq!(kernel.working_set_kb, 400);
    assert_eq!(kernel.mapped_kb, 40);
    assert_eq!(kernel.section_kb, 60);
    assert_eq!(kernel.own_kb(), 300);
    let guest = found.iter().find(|p| p.pid == 2).unwrap();
    assert_eq!(guest.section_kb, 80);
    assert_eq!(guest.own_kb(), 120);
    // A process that was not walked keeps its counters, every page its own.
    let wm = found.iter().find(|p| p.pid == 3).unwrap();
    assert_eq!(wm.working_set_kb, 1024);
    assert_eq!((wm.mapped_kb, wm.section_kb), (0, 0));
}

#[test]
fn nfr1_a_page_of_the_kernels_memory_counts_once_however_many_processes_map_it() {
    // The kernel, eight of its processes and the renderer map the same 3 pages of the kernel's
    // memory: more processes than Windows counts sharers of, so a share would miss some.
    let lent = |offset: u64| Page::Kernel { offset };
    let walks: Vec<Walk> = (1..=10)
        .map(|pid| {
            let mut p = pages(4, Page::Own);
            p.extend((0..3).map(|i| lent(0x10_0000 + i * 4096)));
            Walk { pid, pages: p }
        })
        .collect();
    let counted = count_once(&walks);
    let own: u64 = counted.iter().map(|c| c.own_kb).sum();
    assert_eq!(own, (10 * 4 + 3) * 4, "each page of the kernel's once");
    // The first process that has them counts them: the guest's come first.
    assert_eq!(counted[0].own_kb, (4 + 3) * 4);
    assert_eq!(counted[1].own_kb, 4 * 4);
    assert!(counted.iter().all(|c| c.file_kb == 0));
}

#[test]
fn nfr1_a_page_of_a_file_a_process_said_counts_once_as_a_file_page() {
    let page = |file: u32, offset: u64| Page::File { file, offset };
    let counted = count_once(&[
        Walk {
            pid: 1,
            pages: vec![page(0, 0), page(0, 4096), page(1, 0)],
        },
        Walk {
            pid: 2,
            // The same two pages of file 0, and another page of file 1.
            pages: vec![page(0, 4096), page(0, 0), page(1, 8192)],
        },
    ]);
    assert_eq!(counted[0].file_kb, 3 * 4);
    assert_eq!(counted[1].file_kb, 4, "only the page no process before had");
    assert_eq!(counted[0].own_kb + counted[1].own_kb, 0);
}

#[test]
fn nfr1_what_a_process_said_tells_which_page_an_address_is() {
    let view = |address: u64, length: u64, kind: MemoryViewKind, offset: u64| MemoryView {
        address,
        length,
        kind: kind as i32,
        offset,
    };
    let by_process = views_by_process(vec![
        ProcessMemoryViews {
            pid: 7,
            views: vec![
                view(0x30_0000, 0x1_0000, MemoryViewKind::File, 0x5000),
                view(0x10_0000, 0x2_0000, MemoryViewKind::KernelMemory, 0x40_0000),
            ],
            unanswered: String::new(),
        },
        // The kernel's process says for a guest process too, in an answer of its own.
        ProcessMemoryViews {
            pid: 7,
            views: vec![view(0x20_0000, 0x1000, MemoryViewKind::KernelMemory, 0)],
            unanswered: String::new(),
        },
    ]);
    let said = &by_process[&7];
    assert_eq!(said.len(), 3);
    assert_eq!(
        reported(said, 0x11_2000),
        Some((MemoryViewKind::KernelMemory, 0x41_2000))
    );
    assert_eq!(
        reported(said, 0x20_0000),
        Some((MemoryViewKind::KernelMemory, 0))
    );
    assert_eq!(
        reported(said, 0x30_3000),
        Some((MemoryViewKind::File, 0x8000))
    );
    // Outside every view, nothing is said.
    assert_eq!(reported(said, 0x12_0000), None);
    assert_eq!(reported(said, 0x0_f000), None);
    assert_eq!(reported(said, 0x31_0000), None);
}
