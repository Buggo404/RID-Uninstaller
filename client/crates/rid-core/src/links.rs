//! Resolves `.lnk` shortcuts.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::ApplicationInstallationAndServicing::MsiGetShortcutTargetW;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    STGM_READ, STGM_READWRITE,
};
use windows::Win32::UI::Shell::{IShellLinkW, SHGetNameFromIDList, SIGDN_DESKTOPABSOLUTEPARSING, SLGP_RAWPATH, ShellLink};
use windows::core::{HSTRING, Interface, PWSTR};

use crate::safety::norm;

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

/// Makes the shortcuts directly in `dirs` that lead to `old` lead to `new`, and leaves everything else about
/// them. Returns how many there were.
pub fn repoint(dirs: &[PathBuf], old: &Path, new: &Path) -> usize {
    let _com = Com::init();
    let wanted = norm(old);
    let links = dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path());
    links
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .filter(|p| wanted.is_some() && target(p).and_then(|t| norm(&t)) == wanted)
        .filter(|p| {
            // SAFETY: plain COM calls on an object owned by this block.
            unsafe {
                (|| {
                    let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    let file = link.cast::<IPersistFile>()?;
                    let name = HSTRING::from(p.as_os_str());
                    file.Load(&name, STGM_READWRITE)?;
                    link.SetPath(&HSTRING::from(new.as_os_str()))?;
                    file.Save(&name, true)
                })()
            }
            .is_ok()
        })
        .count()
}

/// The product code (`{GUID}`) of the Windows Installer product an "advertised" shortcut
/// belongs to. Such shortcuts carry no file path; Installer resolves them when clicked.
pub fn msi_product(lnk: &Path) -> Option<String> {
    let mut code = [0u16; 39];
    // SAFETY: `code` has the 39 characters (GUID + NUL) the API documents for a product code.
    let status = unsafe { MsiGetShortcutTargetW(&HSTRING::from(lnk.as_os_str()), Some(PWSTR(code.as_mut_ptr())), None, None) };
    (status == 0).then(|| String::from_utf16_lossy(&code[..38]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::Sandbox;

    #[test]
    fn shortcuts_follow_a_renamed_program() {
        let s = Sandbox::new("repoint");
        let dir = s.dir("Pinned");
        let (old, new, other) = (s.0.join(r"App\rid-app.exe"), s.file(r"App\Rid Uninstaller.exe"), s.file(r"App\rid.exe"));
        let _com = Com::init();
        for (name, to) in [("RID", &old), ("Other", &other)] {
            // SAFETY: plain COM calls on an object owned by this block.
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(to.as_os_str())).unwrap();
                link.SetArguments(&HSTRING::from("--startup")).unwrap();
                link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(dir.join(format!("{name}.lnk")).as_os_str()), true).unwrap();
            }
        }
        assert_eq!(repoint(std::slice::from_ref(&dir), &old, &new), 1);
        assert_eq!(target(&dir.join("RID.lnk")).and_then(|t| norm(&t)), norm(&new));
        assert_eq!(target(&dir.join("Other.lnk")).and_then(|t| norm(&t)), norm(&other));
        assert_eq!(repoint(&[dir], &old, &new), 0);
    }
}
