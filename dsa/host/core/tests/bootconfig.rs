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
fn fr56_the_add_ons_in_use_are_those_a_boot_is_told_of() {
    use dsa_host_core::addon_disk::Addon;
    use dsa_host_core::arm_translation::Package;
    use dsa_host_core::bootconfig::addons_in_use;
    use dsa_host_core::gapps::{GappsPackage, IMAGE_FORMAT};
    use dsa_host_core::settings::{MemorySettings, Settings, SettingsStore};
    let store = MemorySettings::default();
    let used = || addons_in_use(&store, "user").unwrap();
    assert!(used().is_empty());
    let mut gapps: GappsPackage = serde_json::from_value(serde_json::json!({
        "variant": "core", "version": "20261101", "android_version": "17.0", "sdk": 37,
        "arch": "x86_64", "file": "a.zip", "source": "https://example.invalid", "md5": "",
        "image_format": IMAGE_FORMAT,
    }))
    .unwrap();
    store.set_gapps("user", Some(&gapps)).unwrap();
    let translator = Package {
        name: "Translator".into(),
        version: "1".into(),
        library: "libberberis_arm64.so".into(),
        abis: vec!["arm64-v8a".into()],
        license: String::new(),
    };
    store
        .set_arm_translation("user", Some(&translator))
        .unwrap();
    assert_eq!(used(), [Addon::Gapps, Addon::ArmTranslation]);
    // Turned off by the user, or of a format no boot takes.
    let off = Settings {
        arm_translation: false,
        ..store.get("user").unwrap()
    };
    store.set("user", &off).unwrap();
    assert_eq!(used(), [Addon::Gapps]);
    gapps.image_format = IMAGE_FORMAT - 1;
    store.set_gapps("user", Some(&gapps)).unwrap();
    assert!(used().is_empty());
}
