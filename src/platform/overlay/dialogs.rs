//! The folder picker behind "Change" on the Settings tab.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH,
};
use windows::core::{HSTRING, w};

/// Shows the standard folder picker, owned by `owner`, and returns the
/// chosen folder. None if cancelled or if the dialog couldn't be shown.
///
/// The dialog is modal and runs its own message loop; the caller marks the
/// overlay as "in a modal" first so losing activation to the dialog doesn't
/// close the overlay.
pub fn pick_folder(owner: HWND, initial: Option<&str>) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = match CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("overlay: folder picker: {e}");
                return None;
            }
        };
        let options = dialog.GetOptions().unwrap_or_default();
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        let _ = dialog.SetTitle(w!("Choose the clips folder"));
        if let Some(dir) = initial
            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(dir), None::<&IBindCtx>)
        {
            let _ = dialog.SetFolder(&item);
        }
        // Cancel comes back as an error HRESULT.
        dialog.Show(Some(owner)).ok()?;
        let item = dialog.GetResult().ok()?;
        let path = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let folder = path.to_string().ok();
        CoTaskMemFree(Some(path.0 as *const _));
        folder
    }
}
