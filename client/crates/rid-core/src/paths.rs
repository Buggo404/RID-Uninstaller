//! Where Rid keeps its own files, and small filesystem helpers.

use std::fs;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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
pub fn lock_down(dir: &Path, contents: bool) -> io::Result<()> {
    let icacls = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32").join("icacls.exe");
    let run = |target: &std::ffi::OsStr, args: &[&str]| -> io::Result<()> {
        let out = Command::new(&icacls).arg(target).args(args).creation_flags(0x0800_0000).output()?;
        if out.status.success() {
            return Ok(());
        }
        Err(io::Error::other(format!(
            "could not restrict access to {} (administrator rights are required): {}",
            dir.display(),
            String::from_utf8_lossy(&out.stdout).trim()
        )))
    };
    // Well-known SIDs, so this works on every display language: Administrators, SYSTEM, Users.
    run(dir.as_os_str(), &["/setowner", "*S-1-5-32-544", "/C", "/Q"])?;
    run(dir.as_os_str(), &["/inheritance:r", "/grant:r", "*S-1-5-32-544:(OI)(CI)F", "*S-1-5-18:(OI)(CI)F", "*S-1-5-32-545:(OI)(CI)RX", "/C", "/Q"])?;
    if contents && fs::read_dir(dir)?.next().is_some() {
        // Whatever is inside (possibly planted before Rid first ran) becomes administrator-owned
        // and takes its permissions from the folder alone.
        let inside = dir.join("*");
        run(inside.as_os_str(), &["/setowner", "*S-1-5-32-544", "/T", "/C", "/Q"])?;
        run(inside.as_os_str(), &["/reset", "/T", "/C", "/Q"])?;
    }
    Ok(())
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
