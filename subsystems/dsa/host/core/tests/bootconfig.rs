//! Handing the guest kernel a bootconfig appended to its initrd.

use dsa_host_core::bootconfig::{append, CMDLINE_FLAG};
use dsa_protocol::auth::{bootconfig_entry, secret_from_bootconfig, BootSecret};

/// Reads the trailer the kernel looks for at the end of the initrd, the way the kernel
/// does: magic, then the checksum and the size before it, then the data before those.
fn kernel_reads(initrd: &[u8]) -> Option<(usize, String)> {
    let magic = b"#BOOTCONFIG\n";
    let end = initrd.len().checked_sub(magic.len())?;
    if &initrd[end..] != magic {
        return None;
    }
    let size = u32::from_le_bytes(initrd[end - 8..end - 4].try_into().unwrap()) as usize;
    let checksum = u32::from_le_bytes(initrd[end - 4..end].try_into().unwrap());
    let start = end - 8 - size;
    let data = &initrd[start..end - 8];
    let sum = data.iter().fold(0u32, |sum, &b| sum.wrapping_add(b as u32));
    assert_eq!(sum, checksum, "checksum");
    assert_eq!(size % 4, 0, "the data is padded to 4 bytes");
    let text = std::str::from_utf8(data).unwrap().trim_end_matches('\0');
    Some((start, text.to_string()))
}

#[test]
fn pr6_the_secret_reaches_the_guest_kernel_as_bootconfig() {
    let initrd = b"\x1f\x8b compressed ramdisk".to_vec();
    let secret = BootSecret::from_bytes([0xab; 32]);
    let with_config = append(&initrd, &bootconfig_entry(&secret));

    let (start, text) = kernel_reads(&with_config).expect("a bootconfig trailer");
    // The ramdisk itself is untouched, so the kernel unpacks the same files.
    assert_eq!(start, initrd.len());
    assert_eq!(&with_config[..start], &initrd[..]);
    // What the guest later reads back from /proc/bootconfig.
    assert_eq!(secret_from_bootconfig(&text), Some(secret));
    // The kernel only reads a bootconfig when its command line asks for one.
    assert_eq!(CMDLINE_FLAG, "bootconfig");
}

#[test]
fn pr6_padding_keeps_the_trailer_aligned_for_any_length() {
    for extra in 0..8 {
        let text = format!("dsa.x = \"{}\"\n", "y".repeat(extra));
        let (_, read) = kernel_reads(&append(b"rd", &text)).expect("a trailer");
        assert_eq!(read, text);
    }
}

#[test]
fn fr32_a_boots_bootconfig_names_the_computers_memory_and_no_add_ons_when_none_are_attached() {
    use dsa_host_core::bootconfig::for_boot;
    use dsa_host_core::settings::MemorySettings;
    let store = MemorySettings::default();
    let text = for_boot(
        &store,
        "user",
        None,
        &[],
        &Facts(Some(16 * 1024 * 1024), None),
        Some(16 * 1024),
    );
    assert!(
        text.contains("kernel.dsa_host_memory.total_kb = \"16777216\"\n"),
        "{text}"
    );
    assert!(!text.contains("androidboot.dsa.addon_disk"), "{text}");
    let unknown = for_boot(&store, "user", None, &[], &Facts(None, None), None);
    assert!(!unknown.contains("total_kb"), "{unknown}");
}

#[test]
fn fr32_a_boots_bootconfig_names_the_memory_the_computer_is_installed_with() {
    use dsa_host_core::bootconfig::for_boot;
    use dsa_host_core::settings::MemorySettings;
    let store = MemorySettings::default();
    let text = for_boot(
        &store,
        "user",
        None,
        &[],
        &Facts(Some(33_043_084), Some(32 * 1024 * 1024)),
        None,
    );
    assert!(
        text.contains(
            "androidboot.dsa.host_installed_kb = \"33554432\"
"
        ),
        "{text}"
    );
}

/// A host that reads its memory both ways.
struct Facts(Option<u64>, Option<u64>);

impl dsa_host_core::host_facts::HostFacts for Facts {
    fn physical_memory_kb(&self) -> Option<u64> {
        self.0
    }

    fn installed_memory_kb(&self) -> Option<u64> {
        self.1
    }
}

#[test]
fn fr17_the_bootconfig_still_ends_an_initrd_with_the_identity_file() {
    let overlay = dsa_host_core::device_identity::ramdisk_overlay("ro.product.model=My tablet\n");
    let initrd = b"\x1f\x8b gzip of seven".to_vec();
    let combined = dsa_host_core::device_identity::append_overlay(&initrd, &overlay);
    // The bootconfig still ends the initrd, where the kernel looks for it.
    let booted = append(&combined, "androidboot.example = \"1\"");
    assert!(booted.ends_with(b"#BOOTCONFIG\n"));
    assert_eq!(&booted[..combined.len()], &combined[..]);
}
