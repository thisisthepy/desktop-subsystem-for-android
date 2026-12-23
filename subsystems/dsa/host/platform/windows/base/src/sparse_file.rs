//! Sparse files: a file whose ranges nothing was written to take no room on the volume.

use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::IO::DeviceIoControl;

/// `FSCTL_SET_SPARSE`: marks a file sparse (no input buffer means "sparse").
const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;

/// Makes `file` an NTFS sparse file, so the ranges the guest discards leave the volume. Space
/// the file already holds stays until the guest discards it or the file is compacted; clearing
/// the flag again would allocate every hole.
pub fn make_sparse(file: &Path) -> Result<(), String> {
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(file)
        .map_err(|e| format!("opening {} to make it sparse: {e}", file.display()))?;
    let mut returned = 0u32;
    // SAFETY: an open file handle; no input buffer (which means sparse) and no output buffer.
    let ok = unsafe {
        DeviceIoControl(
            handle.as_raw_handle() as HANDLE,
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(format!(
            "making {} a sparse file: {}",
            file.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// The size in bytes of the volume that holds `file`, which a user's sparse disk is made as
/// large as.
pub fn volume_bytes(file: &Path) -> Result<u64, String> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let folder = file.parent().unwrap_or(file);
    let path = crate::folder_access::wide(folder);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: a NUL-terminated path and three out pointers to u64.
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(format!(
            "reading the size of the volume that holds {}: {}",
            file.display(),
            io::Error::last_os_error()
        ));
    }
    Ok(total)
}
