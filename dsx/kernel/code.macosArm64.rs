// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! macOS has a program bring instructions it wrote to the processors with one call of its own,
//! which cleans the data cache and forgets the old instructions at every processor.

extern "C" {
    fn sys_icache_invalidate(start: *mut std::ffi::c_void, length: usize);
}

pub(super) fn written(at: usize, length: usize) {
    // SAFETY: the call only cleans and forgets cache lines of the process's own memory.
    unsafe { sys_icache_invalidate(at as *mut std::ffi::c_void, length) };
}
