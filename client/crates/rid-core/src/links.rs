//! Resolves `.lnk` shortcuts.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::ApplicationInstallationAndServicing::MsiGetShortcutTargetW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING, SLGP_RAWPATH, ShellLink};
use windows::core::{HSTRING, Interface, PWSTR};

/// COM stays initialised on this thread for as long as the value lives.
pub struct Com(bool);

impl Com {
    pub fn init() -> Com {
        // SAFETY: paired with CoUninitialize in Drop, only when this call succeeded.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx above, on the same thread.
            unsafe { CoUninitialize() }
        }
    }
}

/// What a shortcut leads to.
pub struct Link {
    /// The file or folder, possibly written with `%VARIABLES%`.
    pub path: Option<PathBuf>,
    /// Without a path: the shell's name for the item, such as a Store app in the Apps folder.
    pub item: Option<String>,
}

/// Reads a shortcut; `None` when it cannot be read. Requires COM on the calling thread (see [`Com`]).
pub fn read(lnk: &Path) -> Option<Link> {
    // SAFETY: plain COM calls on objects owned by this function; `buf` outlives GetPath, and the
    // item list and name the shell allocated are each freed once, after their last use.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let read = link.GetPath(&mut buf, std::ptr::null_mut::<WIN32_FIND_DATAW>(), SLGP_RAWPATH.0 as u32);
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        if read.is_ok() && len > 0 {
            return Some(Link { path: Some(PathBuf::from(String::from_utf16_lossy(&buf[..len]))), item: None });
        }
        let mut item = None;
        if let Ok(list) = link.GetIDList()
            && !list.is_null()
        {
            if let Ok(name) = SHGetNameFromIDList(list, SIGDN_DESKTOPABSOLUTEPARSING) {
                item = name.to_string().ok();
                CoTaskMemFree(Some(name.0.cast()));
            }
            CoTaskMemFree(Some(list.cast()));
        }
        Some(Link { path: None, item })
    }
}

/// The file a shortcut points to. Requires COM on the calling thread (see [`Com`]).
pub fn target(lnk: &Path) -> Option<PathBuf> {
    read(lnk)?.path
}

/// The product code (`{GUID}`) of the Windows Installer product an "advertised" shortcut
/// belongs to. Such shortcuts carry no file path; Installer resolves them when clicked.
pub fn msi_product(lnk: &Path) -> Option<String> {
    let mut code = [0u16; 39];
    // SAFETY: `code` has the 39 characters (GUID + NUL) the API documents for a product code.
    let status = unsafe { MsiGetShortcutTargetW(&HSTRING::from(lnk.as_os_str()), Some(PWSTR(code.as_mut_ptr())), None, None) };
    (status == 0).then(|| String::from_utf16_lossy(&code[..38]))
}
