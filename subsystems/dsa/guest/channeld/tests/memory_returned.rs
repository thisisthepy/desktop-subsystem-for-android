//! The guest keeps no memory policy of its own. Its programs' memory is the host's own, which
//! the host compresses and pages out itself, and its files are in the host's cache, which the
//! host trims by its own rule. So the daemon starts no reclaim, no pageout and no zram writeback,
//! and tells the host its memory only when the kernel or an app's exit moves it.
//!
//! What reads the kernel's controls runs only in an Android guest, so this checks the daemon's
//! own source.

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

#[test]
fn nfr1_the_daemon_reports_its_memory_when_the_kernel_moves_it() {
    let daemon = daemon().split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        daemon.contains("KernelEvents::new(trigger, exits, &MEMORY_REPORTS)")
            && daemon.contains("router.to_host(report.frame());"),
        "the memory reports must follow the kernel's stalls and the apps' exits"
    );
}
