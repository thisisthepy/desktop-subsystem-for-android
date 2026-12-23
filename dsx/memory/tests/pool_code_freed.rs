//! The kernel's code that runs only while it starts, on a host that never lets memory be written
//! and run at once: it runs from its file, and once freed it is the pool's memory again, written
//! and read as any other page, so the memory it held returns with the rest.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use dsx_memory::{CodeFile, Pool, VIEW};

/// `mov w0, #42; ret`
const CODE: [u8; 8] = [0x40, 0x05, 0x80, 0x52, 0xc0, 0x03, 0x5f, 0xd6];

#[test]
fn fr48_code_freed_after_the_start_becomes_the_pools_memory_again() {
    let mut bytes = vec![0u8; 2 * VIEW as usize];
    bytes[VIEW as usize..VIEW as usize + CODE.len()].copy_from_slice(&CODE);
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pool-code-freed");
    std::fs::write(&path, &bytes).unwrap();
    let file = CodeFile::open(&path).unwrap();

    let pool = Pool::create(4 * VIEW).unwrap();
    pool.show_code(VIEW, &file, VIEW, VIEW).unwrap();
    pool.seal_code(VIEW, VIEW).unwrap();
    // SAFETY: the page holds a whole function that takes nothing and returns a number.
    let code: extern "C" fn() -> u32 = unsafe { std::mem::transmute(pool.address(VIEW)) };
    assert_eq!(code(), 42);

    // The image's part of code freed after the start is whole pieces, so whole host pages.
    pool.free_code(VIEW, VIEW).unwrap();
    pool.write(VIEW, &[7; 16]).unwrap();
    let mut read = [0u8; 16];
    pool.read(VIEW, &mut read).unwrap();
    assert_eq!(read, [7; 16]);
    // What was written is the pool's memory, which the pool gives back as any other page.
    pool.discard(VIEW, VIEW).unwrap();
    pool.read(VIEW, &mut read).unwrap();
    assert_eq!(read, [0; 16]);
    drop(pool);
    drop(file);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "the file is not written"
    );
}
