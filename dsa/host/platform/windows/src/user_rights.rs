//! What a user may do to a file, who need not be signed in.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_INSUFFICIENT_BUFFER, HANDLE, LUID};
use windows_sys::Win32::Security::Authorization::{
    AuthzAccessCheck, AuthzFreeContext, AuthzFreeResourceManager, AuthzInitializeContextFromSid,
    AuthzInitializeResourceManager, ConvertStringSidToSidW, AUTHZ_ACCESS_REPLY,
    AUTHZ_ACCESS_REQUEST, AUTHZ_CLIENT_CONTEXT_HANDLE, AUTHZ_RESOURCE_MANAGER_HANDLE,
    AUTHZ_RM_FLAG_NO_AUDIT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetKernelObjectSecurity, GetSecurityDescriptorOwner, DACL_SECURITY_INFORMATION,
    GROUP_SECURITY_INFORMATION, OBJECT_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};

/// The owner and access list of a file as they are stored with it. `GetSecurityInfo` gives a list
/// of its own instead: it looks at the folder the file is in, and marks and orders the entries by
/// which of them that folder has now.
pub(crate) struct Stored(Vec<u64>);

impl Stored {
    /// What `parts` names of `file`, which is open with `READ_CONTROL`.
    pub(crate) fn of(file: &File, parts: OBJECT_SECURITY_INFORMATION) -> io::Result<Self> {
        let mut room = vec![0u64; 64];
        loop {
            let size = std::mem::size_of_val(room.as_slice()) as u32;
            let mut needed = 0;
            // SAFETY: an open handle, and room of the size given, aligned for a descriptor.
            let read = unsafe {
                GetKernelObjectSecurity(
                    file.as_raw_handle() as HANDLE,
                    parts,
                    room.as_mut_ptr().cast(),
                    size,
                    &mut needed,
                )
            };
            if read != 0 {
                return Ok(Self(room));
            }
            let why = io::Error::last_os_error();
            if why.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed <= size {
                return Err(why);
            }
            room.resize((needed as usize).div_ceil(8), 0);
        }
    }

    pub(crate) fn descriptor(&self) -> PSECURITY_DESCRIPTOR {
        self.0.as_ptr().cast_mut().cast()
    }

    /// The owner, which lies in this.
    pub(crate) fn owner(&self) -> io::Result<PSID> {
        let (mut owner, mut by_default): (PSID, _) = (std::ptr::null_mut(), 0);
        // SAFETY: a valid descriptor, and room for the two answers.
        match unsafe { GetSecurityDescriptorOwner(self.descriptor(), &mut owner, &mut by_default) }
        {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(owner),
        }
    }
}

/// What the files of this computer allow a user, who need not be signed in.
pub(crate) struct Rights {
    sid: Sid,
    manager: AUTHZ_RESOURCE_MANAGER_HANDLE,
    context: AUTHZ_CLIENT_CONTEXT_HANDLE,
}

/// A SID Windows made from its text.
struct Sid(PSID);

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: made by ConvertStringSidToSidW, freed once.
        unsafe { LocalFree(self.0) };
    }
}

impl Rights {
    pub(crate) fn of(sid: &str) -> Result<Rights, String> {
        const AUTHZ_SKIP_TOKEN_GROUPS: u32 = 2;
        let failed = |doing: &str| {
            format!(
                "finding what {sid} may change: {doing}: {}",
                io::Error::last_os_error()
            )
        };
        let text: Vec<u16> = sid.encode_utf16().chain(Some(0)).collect();
        let mut user: PSID = std::ptr::null_mut();
        // SAFETY: a NUL-terminated SID; what it makes is freed by `Sid`.
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut user) } == 0 {
            return Err(failed("reading the SID"));
        }
        let mut rights = Rights {
            sid: Sid(user),
            manager: std::ptr::null_mut(),
            context: std::ptr::null_mut(),
        };
        // SAFETY: no callbacks and no name; the manager is freed when `rights` is dropped.
        if unsafe {
            AuthzInitializeResourceManager(
                AUTHZ_RM_FLAG_NO_AUDIT,
                None,
                None,
                None,
                std::ptr::null(),
                &mut rights.manager,
            )
        } == 0
        {
            return Err(failed("starting"));
        }
        // With the user's groups. Away from their domain Windows cannot say which those are, and
        // then only what is given to the user themselves counts.
        let known = [0, AUTHZ_SKIP_TOKEN_GROUPS].into_iter().any(|flags| {
            // SAFETY: the SID and the manager above; the context is freed with `rights`.
            unsafe {
                AuthzInitializeContextFromSid(
                    flags,
                    rights.sid.0,
                    rights.manager,
                    std::ptr::null(),
                    LUID {
                        LowPart: 0,
                        HighPart: 0,
                    },
                    std::ptr::null(),
                    &mut rights.context,
                ) != 0
            }
        });
        if !known {
            return Err(failed("reading the account"));
        }
        Ok(rights)
    }

    /// Whether the user has the right `wanted` to `file`, which is open with `READ_CONTROL`, or
    /// owns it and so can give it to themselves.
    pub(crate) fn allow(&self, file: &File, wanted: u32) -> Result<bool, String> {
        const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
        let failed = |why| format!("reading who may change a file: {why}");
        let stored = Stored::of(
            file,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        )
        .map_err(failed)?;
        let owner = stored.owner().map_err(failed)?;
        let request = AUTHZ_ACCESS_REQUEST {
            DesiredAccess: MAXIMUM_ALLOWED,
            ..Default::default()
        };
        let (mut granted, mut error) = (0u32, 0u32);
        let mut reply = AUTHZ_ACCESS_REPLY {
            ResultListLength: 1,
            GrantedAccessMask: &mut granted,
            SaclEvaluationResults: std::ptr::null_mut(),
            Error: &mut error,
        };
        // SAFETY: the context of this user, the descriptor read above, and a reply with room for
        // the one result asked for.
        unsafe {
            if !owner.is_null() && EqualSid(owner, self.sid.0) != 0 {
                Ok(true)
            } else if AuthzAccessCheck(
                0,
                self.context,
                &request,
                std::ptr::null_mut(),
                stored.descriptor(),
                std::ptr::null(),
                0,
                &mut reply,
                std::ptr::null_mut(),
            ) == 0
            {
                Err(format!(
                    "finding who may change a file: {}",
                    io::Error::last_os_error()
                ))
            } else {
                Ok(granted & wanted == wanted)
            }
        }
    }
}

impl Drop for Rights {
    fn drop(&mut self) {
        // SAFETY: made in `of`, each freed once; what was not made is null.
        unsafe {
            if !self.context.is_null() {
                AuthzFreeContext(self.context);
            }
            if !self.manager.is_null() {
                AuthzFreeResourceManager(self.manager);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SetKernelObjectSecurity;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL, WRITE_DAC,
    };

    fn open(path: &Path) -> File {
        std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }

    fn give(path: &Path, list: &str) {
        let text: Vec<u16> = list.encode_utf16().chain(Some(0)).collect();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: NUL-terminated text and an open handle; the descriptor is freed once.
        unsafe {
            assert_ne!(
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    std::ptr::null_mut(),
                ),
                0
            );
            let file = open(path);
            let handle = file.as_raw_handle() as HANDLE;
            assert_ne!(
                SetKernelObjectSecurity(handle, DACL_SECURITY_INFORMATION, descriptor),
                0
            );
            LocalFree(descriptor);
        }
    }

    fn list(path: &Path) -> String {
        let stored = Stored::of(&open(path), DACL_SECURITY_INFORMATION).unwrap();
        let mut text = std::ptr::null_mut();
        // SAFETY: a valid descriptor; the text is NUL-terminated and freed once.
        unsafe {
            assert_ne!(
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    stored.descriptor(),
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    std::ptr::null_mut(),
                ),
                0
            );
            let length = (0..).take_while(|at| *text.add(*at) != 0).count();
            let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            copy
        }
    }

    #[test]
    fn nfr5_a_files_access_list_is_read_as_it_is_stored_whatever_its_folder_has() {
        let folder = std::env::temp_dir().join(format!("dsa-stored-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("file");
        std::fs::write(&file, b"file").unwrap();
        // Everyone may use both, so the test can remove them. More entries than the first room
        // has place for, of which the folder gives some and not others.
        let many: String = (0..40)
            .map(|user| format!("(A;;FR;;;S-1-5-21-1-2-3-{})", 1000 + user))
            .collect();
        let given = format!("D:(A;;FA;;;WD){many}(A;;FA;;;SY)");
        give(&file, &given);
        assert_eq!(list(&file), given);
        give(&folder, "D:(A;OICI;FA;;;WD)");
        assert_eq!(list(&file), given);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
