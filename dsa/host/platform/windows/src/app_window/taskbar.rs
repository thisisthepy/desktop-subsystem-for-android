//! What a window of Android does in the Windows taskbar beyond what its styles say: it comes or
//! goes while it is open, and it may stand on a button of its own.

use windows_sys::Win32::Foundation::HWND;

use crate::compositor::widgets::png::with_com;

/// Puts the open window `hwnd` in the taskbar (`listed`) or takes it out. The taskbar reads a
/// window's styles only when the window is shown. A window whose styles change while it is open
/// says so here instead of being hidden and shown again, which would flicker and lose the focus.
///
/// # Safety
///
/// `hwnd` is a live top level window of the calling thread.
pub unsafe fn list(hwnd: HWND, listed: bool) -> Result<(), String> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{ITaskbarList, TaskbarList};
    with_com(|| {
        let window = windows::Win32::Foundation::HWND(hwnd);
        let taskbar: ITaskbarList = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        if listed {
            taskbar.AddTab(window)
        } else {
            taskbar.DeleteTab(window)
        }
    })
    .map_err(|e: windows::core::Error| format!("the taskbar did not take the window: {e}"))
}

/// Puts the window `hwnd` on a taskbar button of its own, the one of the AppUserModelID `id`,
/// and keeps that button from being pinned, as nothing could be started from it. `None` clears
/// both, which the shell asks of a window before it is destroyed.
///
/// # Safety
///
/// `hwnd` is a live top level window of the calling thread.
pub unsafe fn own_item(hwnd: HWND, id: Option<&str>) -> Result<(), String> {
    use std::mem::ManuallyDrop;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{PROPERTYKEY, VARIANT_BOOL};
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows::Win32::System::Variant::{VARENUM, VT_BOOL, VT_LPWSTR};
    use windows::Win32::UI::Shell::PropertiesSystem::{
        IPropertyStore, SHGetPropertyStoreForWindow,
    };
    /// `System.AppUserModel.ID` and `System.AppUserModel.PreventPinning`.
    const FORMAT: windows::core::GUID =
        windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3);
    const ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: FORMAT,
        pid: 5,
    };
    const PREVENT_PINNING: PROPERTYKEY = PROPERTYKEY {
        fmtid: FORMAT,
        pid: 9,
    };
    // A value that borrows what it points at: never cleared, so nothing it borrows is freed.
    fn value(vt: VARENUM, inner: PROPVARIANT_0_0_0) -> ManuallyDrop<PROPVARIANT> {
        ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: inner,
                }),
            },
        })
    }
    let id: Option<Vec<u16>> = id.map(|id| id.encode_utf16().chain(std::iter::once(0)).collect());
    let fail = |what: &str, e: windows::core::Error| format!("{what}: {e}");
    with_com(|| {
        // Each value borrows `id`, which outlives the calls, and the store keeps copies.
        let store: IPropertyStore =
            SHGetPropertyStoreForWindow(windows::Win32::Foundation::HWND(hwnd))
                .map_err(|e| fail("the window's properties", e))?;
        match &id {
            // Pinning is ruled out before the ID is given, as the shell asks.
            Some(id) => {
                let pinning = value(
                    VT_BOOL,
                    PROPVARIANT_0_0_0 {
                        boolVal: VARIANT_BOOL(-1),
                    },
                );
                store
                    .SetValue(&PREVENT_PINNING, &*pinning)
                    .map_err(|e| fail("the button's pinning", e))?;
                let id = value(
                    VT_LPWSTR,
                    PROPVARIANT_0_0_0 {
                        pwszVal: PWSTR(id.as_ptr() as *mut u16),
                    },
                );
                store
                    .SetValue(&ID, &*id)
                    .map_err(|e| fail("the window's app ID", e))
            }
            None => {
                let empty = PROPVARIANT::default();
                store
                    .SetValue(&ID, &empty)
                    .map_err(|e| fail("the window's app ID", e))?;
                store
                    .SetValue(&PREVENT_PINNING, &empty)
                    .map_err(|e| fail("the button's pinning", e))
            }
        }
    })
}
