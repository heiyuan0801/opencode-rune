//! An owned folder picker for Windows setup.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::HSTRING;

/// Lets the user select or create the exact installation folder. Cancelling keeps the previous path.
pub fn choose_install_folder(owner: *mut c_void, initial: &Path) -> Result<Option<PathBuf>, String> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: balances a successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }

    fn show(owner: *mut c_void, initial: &Path) -> windows::core::Result<Option<PathBuf>> {
        // SAFETY: the dialog and its shell items stay on this thread, inside the COM apartment.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let _apartment = Apartment;
            let picker: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            picker.SetTitle(&HSTRING::from("Choose the WeiLai installation folder"))?;
            picker.SetOptions(picker.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)?;
            let start = initial.ancestors().find(|dir| dir.is_dir()).unwrap_or(initial);
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None) {
                let _ = picker.SetFolder(&folder);
            }
            match picker.Show(Some(HWND(owner))) {
                Err(error) if error.code().0 == 0x800704C7u32 as i32 => return Ok(None),
                result => result?,
            }
            let path = picker.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let selected = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
            CoTaskMemFree(Some(path.0.cast()));
            Ok(Some(selected))
        }
    }

    show(owner, initial).map_err(|error| format!("Couldn't choose an installation folder: {error}"))
}
