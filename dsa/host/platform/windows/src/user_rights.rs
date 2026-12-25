//! What a user may do to a file, who need not be signed in.

use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, LUID};
use windows_sys::Win32::Security::Authorization::{
    AuthzAccessCheck, AuthzFreeContext, AuthzFreeResourceManager, AuthzInitializeContextFromSid,
    AuthzInitializeResourceManager, ConvertStringSidToSidW, GetSecurityInfo, AUTHZ_ACCESS_REPLY,
    AUTHZ_ACCESS_REQUEST, AUTHZ_CLIENT_CONTEXT_HANDLE, AUTHZ_RESOURCE_MANAGER_HANDLE,
    AUTHZ_RM_FLAG_NO_AUDIT, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};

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
        let mut owner: PSID = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: an open handle; the descriptor is freed below, and `owner` points into it.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if code != ERROR_SUCCESS {
            return Err(format!(
                "reading who may change a file: {}",
                io::Error::from_raw_os_error(code as i32)
            ));
        }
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
        let result = unsafe {
            if !owner.is_null() && EqualSid(owner, self.sid.0) != 0 {
                Ok(true)
            } else if AuthzAccessCheck(
                0,
                self.context,
                &request,
                std::ptr::null_mut(),
                descriptor,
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
        };
        // SAFETY: allocated by GetSecurityInfo, freed once.
        unsafe { LocalFree(descriptor) };
        result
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
