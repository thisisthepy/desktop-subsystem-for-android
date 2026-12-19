//! Whether a Windows account has a sign-in lock, for [`dsa_host_core::host_lock`].
//!
//! A domain account, a Microsoft Entra ID account and a local account linked to a Microsoft
//! account always sign in with a check of the person, so they are locked. A plain local
//! account is locked when Windows Hello or a PIN is enrolled for it, and has no lock
//! otherwise. Enrolment is asked through the public `KeyCredentialManager.IsSupportedAsync`,
//! which Windows answers only for the user who asks, so the service asks it through the
//! window program started in that user's session
//! ([`crate::root_approval::hello_enrolled`]). No logon is tried, because a failed logon
//! counts toward the account's lockout, and the account database is not read. When the
//! answer cannot be had, the account counts as locked: a wrong "no lock" would open the
//! user's Android data without a check.

use dsa_host_core::host_lock::HostSignIn;

/// The sign-in lock of the account with SID `sid`.
pub struct WindowsSignIn {
    sid: String,
}

impl WindowsSignIn {
    pub fn new(sid: &str) -> WindowsSignIn {
        WindowsSignIn {
            sid: sid.to_string(),
        }
    }
}

impl HostSignIn for WindowsSignIn {
    fn secured(&self) -> Result<bool, String> {
        let (domain, name) = account_of(&self.sid)?;
        let local = domain.eq_ignore_ascii_case(&computer_name()?);
        let linked = local && linked_to_microsoft_account(&name)?;
        let hello = if local && !linked {
            Some(crate::root_approval::hello_enrolled(&self.sid)?)
        } else {
            None
        };
        Ok(locked(local, linked, hello))
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The account's domain (the computer's name for a local account) and its name.
fn account_of(sid: &str) -> Result<(String, String), String> {
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
    use windows_sys::Win32::Security::{LookupAccountSidW, PSID};
    let text = wide(sid);
    let mut binary: PSID = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string; the SID is freed below.
    if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut binary) } == 0 {
        return Err(format!(
            "{sid} is no SID: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut name = [0u16; 256];
    let mut domain = [0u16; 256];
    let (mut name_len, mut domain_len, mut kind) = (256u32, 256u32, 0);
    // SAFETY: a valid SID and buffers of the sizes given.
    let found = unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            binary,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut kind,
        )
    } != 0;
    let error = std::io::Error::last_os_error();
    // SAFETY: the SID ConvertStringSidToSidW allocated, freed once.
    unsafe { LocalFree(binary as HLOCAL) };
    if !found {
        return Err(format!("Windows cannot name the account {sid}: {error}"));
    }
    let text = |buffer: &[u16], len: u32| {
        String::from_utf16_lossy(&buffer[..(len as usize).min(buffer.len())])
    };
    Ok((text(&domain, domain_len), text(&name, name_len)))
}

/// The computer's NetBIOS name, which is the domain of its local accounts.
fn computer_name() -> Result<String, String> {
    use windows_sys::Win32::System::SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW};
    let mut buffer = [0u16; 64];
    let mut len = buffer.len() as u32;
    // SAFETY: a buffer of the size given.
    if unsafe { GetComputerNameExW(ComputerNameNetBIOS, buffer.as_mut_ptr(), &mut len) } == 0 {
        return Err(format!(
            "the computer's name cannot be read: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(String::from_utf16_lossy(
        &buffer[..(len as usize).min(buffer.len())],
    ))
}

/// Whether the local account `name` signs in with a Microsoft account (USER_INFO_24).
fn linked_to_microsoft_account(name: &str) -> Result<bool, String> {
    use windows_sys::Win32::NetworkManagement::NetManagement::{
        NetApiBufferFree, NetUserGetInfo, USER_INFO_24,
    };
    let user = wide(name);
    let mut buffer: *mut u8 = std::ptr::null_mut();
    // SAFETY: a NUL-terminated name; the buffer is freed below.
    let status = unsafe { NetUserGetInfo(std::ptr::null(), user.as_ptr(), 24, &mut buffer) };
    if status != 0 || buffer.is_null() {
        return Err(format!(
            "Windows cannot read the account {name} (status {status})"
        ));
    }
    // SAFETY: level 24 fills a USER_INFO_24.
    let linked = unsafe { (*(buffer as *const USER_INFO_24)).usri24_internet_identity } != 0;
    // SAFETY: the buffer NetUserGetInfo allocated, freed once.
    unsafe { NetApiBufferFree(buffer as *const _) };
    Ok(linked)
}

/// Whether an account is locked: always when it is not local (a domain or Entra ID account)
/// or is linked to a Microsoft account; otherwise when Windows Hello or a PIN is enrolled.
/// An unknown enrolment counts as locked.
fn locked(local: bool, linked: bool, hello_enrolled: Option<bool>) -> bool {
    !local || linked || hello_enrolled.unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::locked;

    #[test]
    fn fr36_the_host_sign_in_decides_whether_android_is_secured_without_a_logon() {
        // Domain, Entra ID and Microsoft accounts are locked whatever Hello says.
        assert!(locked(false, false, Some(false)));
        assert!(locked(false, false, None));
        assert!(locked(true, true, Some(false)));
        // A local account follows its Windows Hello or PIN enrolment.
        assert!(locked(true, false, Some(true)));
        assert!(!locked(true, false, Some(false)));
        // An enrolment that cannot be read is not taken as "no lock".
        assert!(locked(true, false, None));
    }
}
