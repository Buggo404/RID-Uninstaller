//! Where Rid keeps its own files, and small filesystem helpers.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Preferences. A file named `portable` next to the executable keeps everything beside it
/// instead of in the user profile.
pub fn data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    if let Some(dir) = exe_dir.filter(|d| d.join("portable").is_file()) {
        return dir.join("data");
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Rid Uninstaller")
}

/// The portable edition: a file named `portable` sits beside the executable.
pub fn is_portable() -> bool {
    data_dir().file_name().is_some_and(|n| n == "data")
}

/// Removes everyone but administrators and the system from the writers of `dir`.
///
/// Rid runs elevated and later acts on what it finds in its own folders (it restores files,
/// imports registry exports, deletes traced items). If an unprivileged process could write
/// there, it could have Rid do those things on its behalf.
///
/// `contents` also takes over everything already inside, for folders that hold only Rid's
/// own records. It must stay off for the quarantine, whose files are the user's and have to
/// come back from it with the owner and permissions they went in with.
///
/// This talks to Windows itself. `icacls` reported success when it had failed on a file, and on
/// some machines did not run at all (#43).
pub fn lock_down(dir: &Path, contents: bool) -> io::Result<()> {
    let failed = |at: &Path, e: io::Error| {
        io::Error::new(e.kind(), format!("could not restrict access to {} (administrator rights are required): {}: {e}", dir.display(), at.display()))
    };
    // A link planted under this name would send the records, and these permissions, somewhere else.
    if fs::symlink_metadata(dir).map_err(|e| failed(dir, e))?.file_type().is_symlink() {
        return Err(failed(dir, io::Error::other("it is a link to another place")));
    }
    // FAT and exFAT drives keep no permissions; there is nothing to restrict there.
    if !acl::keeps_permissions(dir) {
        return Ok(());
    }
    acl::enable_privileges();
    // Well-known SIDs: Administrators own it and, like SYSTEM, may do anything; Users may read.
    acl::Descriptor::new("O:BAD:(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)")
        .and_then(|own| own.apply(dir, false))
        .map_err(|e| failed(dir, e))?;
    if contents {
        // Whatever is inside (possibly planted before Rid first ran) becomes administrator-owned
        // and takes its permissions from the folder alone.
        let inherited = acl::Descriptor::new("O:BAD:").map_err(|e| failed(dir, e))?;
        take_over(dir, &inherited).map_err(|(at, e)| failed(&at, e))?;
    }
    Ok(())
}

/// Applies `inherited` to everything below `dir`. Links are removed, never followed: Rid makes none
/// in its records, and following one would change the permissions of whatever it points at.
fn take_over(dir: &Path, inherited: &acl::Descriptor) -> Result<(), (PathBuf, io::Error)> {
    // Another Rid may be writing here; what disappears meanwhile needs nothing done.
    let gone = |at: &Path, e: io::Error| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err((at.to_path_buf(), e)) };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return gone(dir, e),
    };
    for entry in entries {
        let path = entry.map_err(|e| (dir.to_path_buf(), e))?.path();
        let kind = match fs::symlink_metadata(&path) {
            Ok(found) => found.file_type(),
            Err(e) => {
                gone(&path, e)?;
                continue;
            }
        };
        if kind.is_symlink() {
            fs::remove_dir(&path).or_else(|_| fs::remove_file(&path)).or_else(|e| gone(&path, e))?;
            continue;
        }
        if let Err(e) = inherited.apply(&path, true) {
            gone(&path, e)?;
        } else if kind.is_dir() {
            take_over(&path, inherited)?;
        }
    }
    Ok(())
}

mod acl {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, AdjustTokenPrivileges, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, LUID_AND_ATTRIBUTES,
        LookupPrivilegeValueW, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{BOOL, HSTRING, PCWSTR, w};

    /// `path` as a terminated string that may be longer than 260 characters.
    fn long(path: &Path) -> Vec<u16> {
        let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let plain = full.as_os_str().to_string_lossy().starts_with(r"\\");
        let prefix = if plain { "" } else { r"\\?\" };
        prefix.encode_utf16().chain(full.as_os_str().encode_wide()).chain([0]).collect()
    }

    /// Whether the drive of `path` keeps permissions at all. Assumed so when it cannot be asked.
    pub fn keeps_permissions(path: &Path) -> bool {
        const FILE_PERSISTENT_ACLS: u32 = 0x8;
        let mut root = [0u16; 261];
        let mut flags = 0u32;
        // SAFETY: the path is terminated and both outputs are buffers of the sizes the calls take.
        let asked = unsafe {
            GetVolumePathNameW(&HSTRING::from(path), &mut root)
                .and_then(|()| GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, Some(&mut flags), None))
        };
        asked.is_err() || flags & FILE_PERSISTENT_ACLS != 0
    }

    /// Lets an elevated process take over what it was given no rights to. Without elevation this
    /// does nothing, and setting the permissions then fails with the reason.
    pub fn enable_privileges() {
        let mut token = HANDLE::default();
        // SAFETY: the token handle is opened here, used with a structure holding one privilege, and closed.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token).is_err() {
                return;
            }
            for name in [w!("SeTakeOwnershipPrivilege"), w!("SeRestorePrivilege")] {
                let mut one = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Attributes: SE_PRIVILEGE_ENABLED, ..Default::default() }] };
                if LookupPrivilegeValueW(None, name, &mut one.Privileges[0].Luid).is_ok() {
                    let _ = AdjustTokenPrivileges(token, false, Some(&one), 0, None, None);
                }
            }
            let _ = CloseHandle(token);
        }
    }

    /// An owner and a list of permissions, parsed from their text form (SDDL).
    pub struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Descriptor {
        pub fn new(sddl: &str) -> io::Result<Descriptor> {
            let mut parsed = PSECURITY_DESCRIPTOR::default();
            // SAFETY: the text is terminated; the result is freed when the value is dropped.
            unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut parsed, None) }
                .map_err(io::Error::other)?;
            Ok(Descriptor(parsed))
        }

        /// Sets the owner and permissions of `path`. `inherit`: what the folders above grant applies
        /// besides what is listed; otherwise only the list does.
        pub fn apply(&self, path: &Path, inherit: bool) -> io::Result<()> {
            let (mut owner, mut list): (PSID, *mut ACL) = (PSID::default(), std::ptr::null_mut());
            let (mut present, mut defaulted) = (BOOL::default(), BOOL::default());
            // SAFETY: owner and list point into the descriptor, which lives as long as `self`.
            unsafe {
                GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted).map_err(io::Error::other)?;
                GetSecurityDescriptorDacl(self.0, &mut present, &mut list, &mut defaulted).map_err(io::Error::other)?;
            }
            // Text without "D:" has no list at all, which Windows would read as "everyone may do anything".
            let mut empty = ACL { AclRevision: 2, AclSize: size_of::<ACL>() as u16, ..Default::default() };
            if !present.as_bool() || list.is_null() {
                list = &mut empty;
            }
            let protection = if inherit { UNPROTECTED_DACL_SECURITY_INFORMATION } else { PROTECTED_DACL_SECURITY_INFORMATION };
            let name = long(path);
            // SAFETY: the name is terminated, and owner and list are valid for the duration of the call.
            let result = unsafe {
                SetNamedSecurityInfoW(
                    PCWSTR(name.as_ptr()),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | protection,
                    Some(owner),
                    None,
                    Some(list),
                    None,
                )
            };
            if result.0 == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result.0 as i32)) }
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: allocated by the conversion above with LocalAlloc.
            unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
        }
    }
}

#[cfg(test)]
mod lock_down_tests {
    use super::*;
    use std::process::Command;

    fn icacls(args: &[&std::ffi::OsStr]) -> String {
        let out = Command::new(crate::ops::system32("icacls.exe")).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Setting an owner needs an administrator, as the real callers are; skipped otherwise.
    #[test]
    fn takes_over_what_was_planted_and_follows_no_link() {
        if !crate::elevation::is_elevated() {
            return;
        }
        let base = std::env::temp_dir().join(format!("rid-lock-{}", std::process::id()));
        let (store, outside) = (base.join("store"), base.join("outside"));
        fs::create_dir_all(store.join("rules")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let planted = store.join("rules").join("planted.json");
        let deep = store.join("rules").join(format!("{}.json", "ab".repeat(120)));
        let kept = outside.join("kept.txt");
        for file in [&planted, &deep, &kept] {
            fs::write(file, "x").unwrap();
        }
        let everyone = std::ffi::OsStr::new("*S-1-1-0:(F)");
        icacls(&[planted.as_os_str(), "/grant".as_ref(), everyone]);
        icacls(&[kept.as_os_str(), "/grant".as_ref(), everyone]);
        let link = store.join("elsewhere");
        let made = Command::new(crate::ops::system32("cmd.exe")).args(["/c", "mklink", "/J"]).arg(&link).arg(&outside).output().unwrap();
        assert!(made.status.success());
        let before = icacls(&[kept.as_os_str()]);

        lock_down(&store, true).unwrap();

        // "(F)" for Everyone is gone from the planted file; the language of the group names varies.
        let after = icacls(&[planted.as_os_str()]);
        assert!(!after.contains("Everyone"), "{after}");
        assert_eq!(after.matches("(I)").count(), 3, "{after}");
        assert!(fs::symlink_metadata(&link).is_err(), "the link is removed");
        assert_eq!(icacls(&[kept.as_os_str()]), before, "what it pointed at is untouched");
        assert!(lock_down(&base.join("absent"), true).is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}

/// Which of Rid's two record stores something belongs in.
///
/// What a user may change without an administrator (their own profile folders, `HKEY_CURRENT_USER`)
/// is recorded in a folder of theirs. What only an administrator may change is recorded in a folder
/// only administrators can write: an elevated Rid acts on what it finds there (restores files,
/// imports registry exports), so nobody else may be able to plant anything in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    User,
    Machine,
}

#[cfg(test)]
thread_local! {
    /// Redirects both stores into a test's own folder (each test runs on its own thread).
    pub(crate) static TEST_STORE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// The folder of the user's own records: `%LOCALAPPDATA%\Rid Uninstaller`, or `data\records` beside a
/// portable copy. An elevated helper working for a user writes no user records; it is not asked to.
pub fn user_store() -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(base) = TEST_STORE.with(|b| b.borrow().clone()) {
        let dir = base.join("user");
        fs::create_dir_all(&dir)?;
        return Ok(dir);
    }
    let dir = if is_portable() {
        data_dir().join("records")
    } else {
        let local = crate::elevation::acting_for()
            .map(|u| u.local.clone())
            .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
            .ok_or_else(|| io::Error::other("LOCALAPPDATA is not set"))?;
        local.join("Rid Uninstaller")
    };
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The administrators-only folder: `ProgramData\Rid Uninstaller`. A portable copy gets a subfolder of its
/// own there, named after where it lives, so two portable copies never share or mix up records.
/// Creating or locking it needs administrator rights; reading it does not.
pub fn machine_store(create: bool) -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(base) = TEST_STORE.with(|b| b.borrow().clone()) {
        let dir = base.join("machine");
        fs::create_dir_all(&dir)?;
        return Ok(dir);
    }
    let base = PathBuf::from(std::env::var_os("ProgramData").ok_or_else(|| io::Error::other("ProgramData is not set"))?).join("Rid Uninstaller");
    let dir = if is_portable() { base.join("portable").join(portable_tag()) } else { base.clone() };
    if !create {
        return Ok(dir);
    }
    static LOCKED: OnceLock<Result<(), String>> = OnceLock::new();
    LOCKED
        .get_or_init(|| {
            fs::create_dir_all(&base).map_err(|e| e.to_string())?;
            // Every start, not only on creation: the folder may have been planted before Rid first ran.
            lock_down(&base, true).map_err(|e| e.to_string())
        })
        .clone()
        .map_err(io::Error::other)?;
    // Below the locked folder, so it inherits its protection.
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The store for `scope`. The machine store is created (and locked) on the way, which only works elevated.
pub fn store(scope: Scope) -> io::Result<PathBuf> {
    match scope {
        Scope::User => user_store(),
        Scope::Machine => machine_store(true),
    }
}

/// A stable name for where this portable copy lives: a hash of its folder, lower-cased.
fn portable_tag() -> String {
    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
    let text = dir.to_string_lossy().to_lowercase();
    // FNV-1a: stable across versions and builds, unlike the standard library's hasher.
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}")
}

/// Where 0.2 and earlier kept a portable copy's records: the `data` folder beside it, which anyone who
/// can write there could have changed. Shown, never trusted (see `ops::legacy`).
pub fn legacy_portable_store() -> Option<PathBuf> {
    let dir = data_dir();
    (is_portable() && dir.join("quarantine").is_dir()).then_some(dir)
}

/// Total size of the files under `dir`, in KB. Junctions and symlinks are not followed,
/// so a link to another volume or back to a parent is neither counted nor looped on.
pub fn dir_size_kb(dir: &Path) -> u64 {
    fn walk(dir: &Path) -> u64 {
        let Ok(entries) = fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_symlink() => 0,
                Ok(t) if t.is_dir() => walk(&e.path()),
                Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => 0,
            })
            .sum()
    }
    walk(dir).div_ceil(1024)
}
