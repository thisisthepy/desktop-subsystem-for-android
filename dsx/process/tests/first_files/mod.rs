//! The guest's first files for the tests that run a kernel image: a `newc` cpio archive with one
//! program as `/init`, the kernel's first program.

/// One file of a `newc` cpio archive.
fn cpio_entry(archive: &mut Vec<u8>, name: &str, mode: u32, data: &[u8]) {
    let fields = [
        1,
        mode,
        0,
        0,
        1,
        0,
        data.len() as u32,
        0,
        0,
        0,
        0,
        name.len() as u32 + 1,
        0,
    ];
    archive.extend(b"070701");
    for field in fields {
        archive.extend(format!("{field:08x}").as_bytes());
    }
    archive.extend(name.as_bytes());
    archive.push(0);
    archive.resize(archive.len().next_multiple_of(4), 0);
    archive.extend(data);
    archive.resize(archive.len().next_multiple_of(4), 0);
}

/// The guest's first files: `program` as `/init`.
pub fn with_init(program: &[u8]) -> Vec<u8> {
    let mut archive = Vec::new();
    cpio_entry(&mut archive, "init", 0o100_755, program);
    cpio_entry(&mut archive, "TRAILER!!!", 0, &[]);
    archive
}
