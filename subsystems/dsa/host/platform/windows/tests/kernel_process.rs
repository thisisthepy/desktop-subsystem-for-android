//! Android's kernel as a program of this host, started and followed by the session's launcher.
//!
//! The program here is this test itself, which does not know the kernel's arguments: it says so
//! and ends, as a kernel does that cannot start.
#![cfg(windows)]

use std::sync::mpsc;
use std::time::Duration;

use dsa_host_core::session::{GuestExit, GuestLauncher};
use dsa_host_core::start_failure::{virtualization_off, FailureSide};
use dsa_host_windows::console_log::ConsoleFile;
use dsa_host_windows::folder_access::access_list;
use dsa_host_windows::guest_address::{kernel_container, GuestAddress};
use dsa_host_windows::host_config::{KernelProcess, GUEST_PROGRAM, KERNEL_PROGRAM};
use dsa_host_windows::kernel_process::{KernelBoot, KernelFolder, KernelGuest, KernelLauncher};
use dsa_protocol::auth::BootSecret;
use dsx_process::contain::Container;
use dsx_process::hypervisor::Unusable;

fn kept(path: std::path::PathBuf) -> ConsoleFile {
    ConsoleFile {
        path,
        user_folder: None,
    }
}

#[test]
fn nfr5_a_kernel_that_ends_is_told_with_what_it_printed() {
    let folder = std::env::temp_dir().join(format!("dsa-kernel-process-{}", std::process::id()));
    let (disks, boots) = (folder.join("disks"), folder.join("boots"));
    std::fs::create_dir_all(&disks).unwrap();
    std::fs::write(disks.join("content"), "one of Android's files").unwrap();
    let content = disks.join("content");
    std::fs::write(folder.join("vmlinux"), "kernel").unwrap();
    std::fs::write(folder.join("initrd"), "first files").unwrap();
    let vm = KernelGuest {
        kernel: folder.join("vmlinux"),
        initrd: Some(folder.join("initrd")),
        kernel_cmdline: String::new(),
        memory_mb: 1024,
        processors: 2,
        image_version: None,
        addons: Default::default(),
    };
    let console = folder.join("console.log");
    let mut launcher = KernelLauncher::new(
        "test",
        &dsa_host_windows::pipe::current_user_sid().unwrap(),
        &KernelProcess {
            program: std::env::current_exe().unwrap(),
        },
        kept(console.clone()),
        boots.clone(),
        Box::new(move || {
            Ok(KernelBoot {
                guest: vm.clone(),
                folders: vec![KernelFolder {
                    name: "user",
                    path: disks.clone(),
                    writable: true,
                }],
                bootconfig: String::new(),
                properties: None,
            })
        }),
        Box::new(|_| String::new()),
    )
    // The kernel here is no program that needs one.
    .with_hypervisor(|| Ok(()));
    let guest = launcher.vm_id_slot();
    let mut addresses = Vec::new();
    let mut lists = Vec::new();
    for _ in 0..2 {
        launcher.start(&BootSecret::generate().unwrap()).unwrap();
        let address = guest.get().expect("whoever listens is told where it is");
        let GuestAddress::Kernel(_, session) = address;
        assert_eq!(session, dsa_host_windows::compositor::current_session());
        assert_eq!(launcher.vm_id(), Some(address.to_string()));
        addresses.push(address);
        let (tell, told) = mpsc::channel();
        assert!(launcher.notify_exit(GuestExit::new(move || tell.send(()).unwrap())));
        told.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(launcher.exited().unwrap().contains("ended by itself"));
        launcher.stop(Duration::from_secs(10)).unwrap();
        assert_eq!(guest.get(), None);
        assert_eq!(launcher.exited(), None);
        let said = launcher.diagnostics().unwrap();
        // The first of the kernel's options names the program of Android's processes.
        assert!(
            said.contains("Unrecognized option: 'guest-program'"),
            "{said}"
        );
        // Nothing of the boot's secret stays.
        assert_eq!(std::fs::read_dir(&boots).unwrap().count(), 0);
        lists.push(access_list(&content).unwrap());
    }
    // The kernel stays let into the user's disk folder: letting it in and out writes to each of
    // Android's files, which are many, at every start and every stop.
    let user = dsa_host_windows::pipe::current_user_sid().unwrap();
    let container = Container::identity(&kernel_container(&user)).unwrap();
    let kernel = Container::kernel_of(&container).unwrap();
    assert!(lists[0].contains(&kernel), "{}", lists[0]);
    // Android's own processes are not.
    assert!(!lists[0].contains(&container), "{}", lists[0]);
    assert_eq!(lists[0], lists[1]);
    assert_ne!(addresses[0], addresses[1]);
    let console = std::fs::read_to_string(console).unwrap();
    assert!(console.contains("maxcpus="), "{console}");
    std::fs::remove_dir_all(&folder).unwrap();
}

/// Where Windows Hypervisor Platform is off, no program is started that could only fail: the
/// user is told what to turn on, and no image is blamed.
#[test]
fn fr1_fr14_no_kernel_starts_where_programs_may_not_use_the_hypervisor() {
    let folder = std::env::temp_dir().join(format!("dsa-kernel-refused-{}", std::process::id()));
    let mut launcher = KernelLauncher::new(
        "test",
        &dsa_host_windows::pipe::current_user_sid().unwrap(),
        &KernelProcess {
            program: std::env::current_exe().unwrap(),
        },
        kept(folder.join("console.log")),
        folder.join("boots"),
        Box::new(|| panic!("nothing of a boot is made")),
        Box::new(|_| String::new()),
    )
    .with_hypervisor(|| Err(Unusable::NotForPrograms));
    let why = launcher
        .start(&BootSecret::generate().unwrap())
        .unwrap_err();
    assert!(virtualization_off(&why), "{why}");
    assert_eq!(launcher.failure_side(), FailureSide::Host);
    assert!(!folder.exists());
}

/// A start that fails as the program is to run, which is its last step, leaves nothing: no
/// address for the programs that listen, no file with the boot's secret, no running guest.
#[test]
fn fr2_a_start_that_fails_leaves_nothing_and_the_next_one_works() {
    let folder = std::env::temp_dir().join(format!("dsa-kernel-half-{}", std::process::id()));
    let (disks, boots) = (folder.join("disks"), folder.join("boots"));
    std::fs::create_dir_all(&disks).unwrap();
    std::fs::write(folder.join("vmlinux"), "kernel").unwrap();
    std::fs::write(folder.join("initrd"), "first files").unwrap();
    // The program is no program until the second start.
    let program = folder.join("bin/dsa-kernel.exe");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::write(&program, "not a program").unwrap();
    let vm = KernelGuest {
        kernel: folder.join("vmlinux"),
        initrd: Some(folder.join("initrd")),
        kernel_cmdline: String::new(),
        memory_mb: 1024,
        processors: 2,
        image_version: None,
        addons: Default::default(),
    };
    let mut launcher = KernelLauncher::new(
        "half",
        &dsa_host_windows::pipe::current_user_sid().unwrap(),
        &KernelProcess {
            program: program.clone(),
        },
        kept(folder.join("console.log")),
        boots.clone(),
        Box::new(move || {
            Ok(KernelBoot {
                guest: vm.clone(),
                folders: vec![KernelFolder {
                    name: "user",
                    path: disks.clone(),
                    writable: true,
                }],
                bootconfig: String::new(),
                properties: None,
            })
        }),
        Box::new(|_| String::new()),
    )
    // The programs started here are none of Android's, so they run without a hypervisor.
    .with_hypervisor(|| Ok(()));
    let guest = launcher.vm_id_slot();
    let secret = BootSecret::generate().unwrap();
    let why = launcher.start(&secret).unwrap_err();
    assert!(why.contains("dsa-kernel.exe could not be started"), "{why}");
    assert_eq!(guest.get(), None);
    assert_eq!(launcher.vm_id(), None);
    assert!(!launcher.can_power_off(), "no guest runs");
    assert_eq!(std::fs::read_dir(&boots).unwrap().count(), 0);

    std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
    launcher.start(&secret).unwrap();
    assert!(guest.get().is_some());
    launcher.stop(Duration::from_secs(10)).unwrap();
    drop(launcher);
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn fr48_the_kernel_starts_dsas_own_program_for_androids_processes() {
    assert_eq!(KERNEL_PROGRAM, "dsa-kernel.exe");
    assert_eq!(GUEST_PROGRAM, "dsa-process.exe");
    let installed = std::path::Path::new(r"C:\Program Files\DSA");
    let process = KernelProcess {
        program: installed.join(KERNEL_PROGRAM),
    };
    assert_eq!(process.guest_program(), installed.join("dsa-process.exe"));
}
