//! On Linux a guest's code runs in an ordinary process whose system calls the host's kernel
//! hands over: no hypervisor is asked for, so none can be missing.

use super::Unusable;

pub fn usable() -> Result<(), Unusable> {
    Ok(())
}

pub fn how(_why: Unusable) -> Option<&'static str> {
    None
}
