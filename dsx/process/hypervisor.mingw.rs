//! Windows gives programs its hypervisor through the feature Windows Hypervisor Platform. Hyper-V
//! or the Virtual Machine Platform, which WSL turns on, start the hypervisor without it.
//!
//! `WinHvPlatform.dll` is on a computer only once the feature was on, so it is looked for and
//! never linked: the service has to start without it.

use super::Unusable;
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

/// `WHvCapabilityCodeHypervisorPresent`.
const PRESENT: i32 = 0;
/// `WHvCapabilityCodeExtendedVmExits`.
const EXITS: i32 = 2;
/// In [`EXITS`]: each `hvc` can leave a partition for its host, through which a guest's code
/// leaves on ARM64.
const HYPERCALL_EXIT: u64 = 1 << 5;

type GetCapability = unsafe extern "system" fn(i32, *mut c_void, u32, *mut u32) -> i32;
type Export = unsafe extern "system" fn() -> isize;

/// The feature's library while it is asked.
struct Library(HMODULE);

impl Library {
    fn load() -> Option<Library> {
        let name: Vec<u16> = "WinHvPlatform.dll\0".encode_utf16().collect();
        // SAFETY: a name with its end, looked up among Windows' own files only.
        let library = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!library.is_null()).then_some(Library(library))
    }

    /// The capability `code`, whose value has `size` bytes, 8 at most.
    fn capability(&self, code: i32, size: u32) -> Option<u64> {
        // SAFETY: a loaded library, and the name with its end.
        let ask = unsafe { GetProcAddress(self.0, c"WHvGetCapability".as_ptr().cast()) }?;
        // SAFETY: the export of that name has this signature.
        let ask = unsafe { std::mem::transmute::<Export, GetCapability>(ask) };
        let (mut value, mut written) = (0u64, 0u32);
        // SAFETY: the value has room for the size said.
        let answer = unsafe { ask(code, (&raw mut value).cast(), size, &mut written) };
        (answer >= 0).then_some(value)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: loaded above, and nothing of it is used past this.
        unsafe { FreeLibrary(self.0) };
    }
}

pub fn usable() -> Result<(), Unusable> {
    let library = Library::load();
    let present = library.as_ref().and_then(|it| it.capability(PRESENT, 4));
    let exits = library.as_ref().and_then(|it| it.capability(EXITS, 8));
    judge(running(), present == Some(1), exits)
}

/// What the user turns on, where a setting is why.
pub fn how(why: Unusable) -> Option<&'static str> {
    match why {
        Unusable::NotRunning => Some(
            "turn on virtualization in the computer's firmware (UEFI) settings and Windows Hypervisor \
             Platform under \"Turn Windows features on or off\", then restart the computer",
        ),
        Unusable::NotForPrograms if cfg!(target_arch = "x86_64") => Some(
            "turn on Windows Hypervisor Platform under \"Turn Windows features on or off\", then \
             restart the computer",
        ),
        // Its processor does not say whether one runs, so it may be either.
        Unusable::NotForPrograms => Some(
            "turn on Windows Hypervisor Platform under \"Turn Windows features on or off\", and \
             virtualization in the computer's firmware (UEFI) settings if it is off there, then restart \
             the computer",
        ),
        Unusable::HostTooOld => None,
    }
}

/// Whether a hypervisor runs, as the processor says; `None` where it has nothing that says it.
fn running() -> Option<bool> {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: every x86_64 processor has this leaf. Newer toolchains take the call as safe.
    #[allow(unused_unsafe)]
    return Some(unsafe { std::arch::x86_64::__cpuid(1) }.ecx & (1 << 31) != 0);
    #[cfg(not(target_arch = "x86_64"))]
    None
}

/// What the answers mean. `exits` matters on ARM64 alone.
fn judge(running: Option<bool>, present: bool, exits: Option<u64>) -> Result<(), Unusable> {
    if !present {
        return Err(match running {
            Some(false) => Unusable::NotRunning,
            _ => Unusable::NotForPrograms,
        });
    }
    let leaves = exits.is_some_and(|exits| exits & HYPERCALL_EXIT != 0);
    if cfg!(target_arch = "aarch64") && !leaves {
        return Err(Unusable::HostTooOld);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr1_a_hypervisor_programs_may_not_use_is_told_from_none() {
        let every = Some(u64::MAX);
        assert_eq!(judge(Some(true), true, every), Ok(()));
        assert_eq!(judge(None, true, every), Ok(()));
        // Hyper-V on and Windows Hypervisor Platform off, as with WSL alone.
        assert_eq!(
            judge(Some(true), false, None),
            Err(Unusable::NotForPrograms)
        );
        // ARM64, whose processor does not say whether one runs.
        assert_eq!(judge(None, false, None), Err(Unusable::NotForPrograms));
        assert_eq!(judge(Some(false), false, None), Err(Unusable::NotRunning));
    }

    #[test]
    fn fr1_a_windows_that_keeps_a_guests_calls_is_told_on_arm64() {
        let answer = judge(None, true, Some(0));
        match cfg!(target_arch = "aarch64") {
            true => assert_eq!(answer, Err(Unusable::HostTooOld)),
            false => assert_eq!(answer, Ok(())),
        }
    }

    #[test]
    fn fr1_each_setting_that_is_off_has_a_way_to_turn_it_on() {
        for off in [Unusable::NotRunning, Unusable::NotForPrograms] {
            let how = how(off).expect("a setting");
            assert!(how.contains("Windows Hypervisor Platform"), "{how}");
        }
        assert_eq!(how(Unusable::HostTooOld), None);
    }

    #[test]
    fn fr1_this_computer_answers_whatever_it_has_on() {
        assert_eq!(usable(), usable());
    }
}
