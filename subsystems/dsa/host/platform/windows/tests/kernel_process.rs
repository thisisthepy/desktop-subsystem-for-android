//! Android's kernel as a program of this host, started and followed by the session's launcher.
//!
//! The program here is this test itself, which does not know the kernel's arguments: it says so
//! and ends, as a kernel does that cannot start.
#![cfg(windows)]

use std::sync::mpsc;
use std::time::Duration;

use dsa_host_core::session::{GuestExit, GuestLauncher};
use dsa_host_windows::guest_address::GuestAddress;
use dsa_host_windows::host_config::{KernelProcess, GUEST_PROGRAM, KERNEL_PROGRAM};
use dsa_host_windows::kernel_process::{KernelBoot, KernelFolder, KernelGuest, KernelLauncher};
use dsa_protocol::auth::BootSecret;

#[test]
fn nfr5_a_kernel_that_ends_is_told_with_what_it_printed() {
    let folder = std::env::temp_dir().join(format!("dsa-kernel-process-{}", std::process::id()));
    let (disks, boots) = (folder.join("disks"), folder.join("boots"));
    std::fs::create_dir_all(&disks).unwrap();
    std::fs::write(folder.join("vmlinux"), "kernel").unwrap();
    std::fs::write(folder.join("initrd"), "first files").unwrap();
    let vm = KernelGuest {
        kernel: folder.join("vmlinux"),
        initrd: Some(folder.join("initrd")),
        kernel_cmdline: String::new(),
        memory_mb: 1024,
        processors: 2,
        image_version: None,
    };
    let console = folder.join("console.log");
    let mut launcher = KernelLauncher::new(
        "test",
        &dsa_host_windows::pipe::current_user_sid().unwrap(),
        &KernelProcess {
            program: std::env::current_exe().unwrap(),
        },
        console.clone(),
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
    );
    let guest = launcher.vm_id_slot();
    let mut addresses = Vec::new();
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
    }
    assert_ne!(addresses[0], addresses[1]);
    let console = std::fs::read_to_string(console).unwrap();
    assert!(console.contains("maxcpus="), "{console}");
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
