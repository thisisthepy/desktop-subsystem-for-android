//! Windows' own file dialog, for the key map editor's import and export.

use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND as WinHwnd;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog,
    SIGDN_FILESYSPATH,
};
use windows_sys::Win32::Foundation::HWND;

/// Shows the file dialog over `owner`, to save (`save`) under a name the user picks, `name`
/// first, or to open a file; the path picked, or `None` when the user cancelled. Key map files
/// come first in its list of types.
///
/// # Safety
///
/// `owner` is a live window of this thread, which has COM started.
pub unsafe fn pick(owner: HWND, name: Option<&str>, save: bool) -> Option<PathBuf> {
    let types = [
        COMDLG_FILTERSPEC {
            pszName: w!("Key map (*.json)"),
            pszSpec: w!("*.json"),
        },
        COMDLG_FILTERSPEC {
            pszName: w!("*.*"),
            pszSpec: w!("*.*"),
        },
    ];
    let dialog: IFileDialog = if save {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        windows::core::Interface::cast(&dialog).ok()?
    } else {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        windows::core::Interface::cast(&dialog).ok()?
    };
    dialog.SetFileTypes(&types).ok()?;
    dialog.SetDefaultExtension(w!("json")).ok()?;
    if let Some(name) = name {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        dialog.SetFileName(PCWSTR(wide.as_ptr())).ok()?;
    }
    // Cancelling is an error from Show: nothing was picked.
    dialog.Show(Some(WinHwnd(owner))).ok()?;
    let item = dialog.GetResult().ok()?;
    let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let picked = path.to_string().ok().map(PathBuf::from);
    CoTaskMemFree(Some(path.0 as *const _));
    picked
}
