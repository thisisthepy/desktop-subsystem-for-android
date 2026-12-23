//! The guest keeps no memory policy of its own. Its programs' memory is the host's own, which
//! the host compresses and pages out itself, and its files are in the host's cache, which the
//! host trims by its own rule. So the daemon starts no reclaim, no pageout and no zram writeback,
//! and tells the host its memory only when the kernel or an app's exit moves it.
//!
//! That the daemon names none of the removed policy is checked in its own source; when it reports
//! is checked by running what it runs.

/// The daemon's source with its line ends as git stores them. A Windows checkout
/// (`core.autocrlf`) ends every line with CR LF, and the searches below look for whole lines.
fn daemon() -> String {
    include_str!("../src/main.rs").replace("\r\n", "\n")
}

#[test]
fn nfr2_the_daemon_starts_no_reclaim_pageout_or_zram_writeback() {
    let daemon = daemon();
    for gone in [
        "reclaim_idle_memory",
        "page_out_after_wakes",
        "write_back_cold_zram",
        "vendor.dsa.memory.reclaim",
        "vendor.dsa.memory.writeback",
        "zram",
        "MADV_PAGEOUT",
    ] {
        assert!(
            !daemon.contains(gone),
            "the daemon must keep no memory policy of its own, but it names {gone}"
        );
    }
}

/// What the daemon tells the host as the kernel wakes it. The kernel's own files are Android's
/// alone, so a socket's urgent byte stands for the stall trigger (both wake a poll with
/// `POLLPRI`), and a plain folder for the apps' groups (both tell inotify of a removed folder).
#[cfg(target_os = "linux")]
mod reports {
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::path::Path;
    use std::time::Duration;

    use dsa_guest_channeld::app_cgroups::system::AppCgroups;
    use dsa_guest_channeld::pressure::system::{report, KernelEvents};
    use dsa_guest_channeld::pressure::{PressureEvents, PressureWake};
    use dsa_guest_channeld::router::Router;
    use dsa_protocol::control::envelope::Body;
    use dsa_protocol::control::{GuestMemoryPressure, MemoryReportReason};

    /// Long enough for a busy computer; nothing waits for it when all is well.
    const SOON: Duration = Duration::from_secs(20);
    /// How long nothing is waited for.
    const A_WHILE: Duration = Duration::from_millis(300);

    fn report_in(frame: &[u8]) -> GuestMemoryPressure {
        match dsa_protocol::decode(frame).expect("a frame").body {
            Some(Body::GuestMemoryPressure(report)) => report,
            other => panic!("not a memory report: {other:?}"),
        }
    }

    #[test]
    fn nfr1_the_host_hears_the_guests_memory_at_the_start_and_when_the_kernel_says_it_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let kernel = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (trigger, _) = listener.accept().unwrap();
        let heard = trigger.try_clone().unwrap();
        let (to_host, host) = dsa_guest_channeld::to_host::channel();
        std::thread::spawn(move || {
            let router = Router::new(to_host, |_| Ok(()));
            report(&router, Some(OwnedFd::from(trigger)), None);
        });

        let first = report_in(&host.recv_timeout(SOON).expect("a report at the start"));
        assert_eq!(first.reason, MemoryReportReason::Started as i32);
        assert!(first.mem_total_kb > 0 && !first.stalled);
        assert!(
            host.recv_timeout(A_WHILE).is_err(),
            "a guest whose memory is calm says nothing more"
        );

        // SAFETY: one byte of this frame's, over a socket of this test's.
        let sent =
            unsafe { libc::send(kernel.as_raw_fd(), [1u8].as_ptr().cast(), 1, libc::MSG_OOB) };
        assert_eq!(sent, 1);
        let stall = report_in(&host.recv_timeout(SOON).expect("a report of the stall"));
        assert_eq!(stall.reason, MemoryReportReason::Stall as i32);
        assert!(stall.stalled);
        // The kernel's trigger fires once for a stall; the urgent byte waits until it is read.
        let mut byte = 0u8;
        // SAFETY: room for the one byte.
        unsafe {
            libc::recv(
                heard.as_raw_fd(),
                std::ptr::from_mut(&mut byte).cast(),
                1,
                libc::MSG_OOB,
            )
        };
    }

    #[test]
    fn nfr1_an_apps_exit_wakes_the_memory_report_and_a_start_does_not() {
        let root = std::env::temp_dir().join(format!("dsa-app-groups-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("uid_10123");
        std::fs::create_dir_all(app.join("pid_77")).unwrap();
        let exits = AppCgroups::open_in(&[root.as_path(), Path::new("/no/such/groups")]).unwrap();
        let mut events = KernelEvents::new(None, Some(exits));

        std::fs::create_dir(app.join("pid_78")).unwrap();
        assert_eq!(events.wait(Some(A_WHILE)), Some(PressureWake::Timeout));
        std::fs::remove_dir(app.join("pid_77")).unwrap();
        assert_eq!(events.wait(Some(SOON)), Some(PressureWake::Exited));
        assert_eq!(events.wait(Some(A_WHILE)), Some(PressureWake::Timeout));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
