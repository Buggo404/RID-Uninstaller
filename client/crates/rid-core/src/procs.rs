//! Running processes that belong to a program (their executable lives in its folder).

use std::io;
use std::path::Path;

use serde::Serialize;
use windows::Wdk::System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS};
use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_ALL_ASSIGNED, FILETIME, GetLastError, HANDLE, UNICODE_STRING};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
    TOKEN_PRIVILEGES_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::QueryDosDeviceW;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::core::{HSTRING, PWSTR};

use crate::safety::{norm, within};

#[derive(Serialize, Debug)]
pub struct Proc {
    pub pid: u32,
    pub path: String,
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by a successful open call and is closed exactly once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) fn image_path(pid: u32) -> Option<String> {
    // SAFETY: `buf` is valid for `len` UTF-16 units; the handle is owned by `Handle`.
    unsafe {
        let process = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// Like `image_path`, also for processes this one may not open: without administrator rights those are the
/// services and all that runs as the system. Windows names their file by device, not by drive.
fn any_image_path(pid: u32) -> Option<String> {
    image_path(pid).or_else(|| drive_path(&device_image_path(pid)?))
}

/// `\Device\HarddiskVolume3\Windows\System32\svchost.exe`
fn device_image_path(pid: u32) -> Option<String> {
    /// SYSTEM_PROCESS_ID_INFORMATION
    #[repr(C)]
    struct Query {
        pid: usize,
        name: UNICODE_STRING,
    }
    const SYSTEM_PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(88);
    let mut buf = [0u16; 1024];
    let name = UNICODE_STRING { Length: 0, MaximumLength: size_of_val(&buf) as u16, Buffer: PWSTR(buf.as_mut_ptr()) };
    let mut query = Query { pid: pid as usize, name };
    // SAFETY: `query` has the layout this class asks for and outlives the call, as does the buffer its name
    // points to, whose size is given in bytes.
    let status = unsafe {
        NtQuerySystemInformation(SYSTEM_PROCESS_ID_INFORMATION, (&raw mut query).cast(), size_of::<Query>() as u32, std::ptr::null_mut())
    };
    let len = query.name.Length as usize / 2;
    (status.is_ok() && len > 0).then(|| String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

/// The same path with the letter of the drive the device stands for.
fn drive_path(path: &str) -> Option<String> {
    ('A'..='Z').find_map(|letter| {
        let drive = format!("{letter}:");
        let mut buf = [0u16; 512];
        // SAFETY: the name is a valid string for the duration of the call, which knows the buffer's length.
        let len = unsafe { QueryDosDeviceW(&HSTRING::from(&drive), Some(&mut buf)) } as usize;
        // A list of names, the current one first, each ended by a zero.
        let device = String::from_utf16_lossy(buf[..len].split(|&c| c == 0).next()?);
        let rest = path.strip_prefix(&device).filter(|r| !device.is_empty() && r.starts_with('\\'))?;
        Some(format!("{drive}{rest}"))
    })
}

fn runs_in(pid: u32, dir: &str) -> Option<String> {
    let path = any_image_path(pid)?;
    within(&norm(Path::new(&path))?, dir).then_some(path)
}

/// Processes whose executable is inside `dir`. The few without a file of their own are skipped.
pub fn running_in(dir: &Path) -> Vec<Proc> {
    let Some(dir) = norm(dir) else { return Vec::new() };
    let mut out = Vec::new();
    // SAFETY: `entry.dwSize` is set as the API requires; the snapshot handle is owned by `Handle`.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snapshot = Handle(snapshot);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot.0, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            if pid != std::process::id()
                && let Some(path) = runs_in(pid, &dir)
            {
                out.push(Proc { pid, path });
            }
            more = Process32NextW(snapshot.0, &mut entry).is_ok();
        }
    }
    out
}

/// Every process whose executable path can be queried.
pub fn all() -> Vec<Proc> {
    let mut out = Vec::new();
    // SAFETY: `entry.dwSize` is set as the API requires; the snapshot handle is owned by `Handle`.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snapshot = Handle(snapshot);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot.0, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            out.extend(any_image_path(pid).map(|path| Proc { pid, path }));
            more = Process32NextW(snapshot.0, &mut entry).is_ok();
        }
    }
    out
}

/// Executable paths of all processes that can be queried.
pub fn all_images() -> Vec<String> {
    all().into_iter().map(|p| p.path).collect()
}

/// Terminates `pid`, but only if it (still) runs from `dir`: process ids are reused, and the
/// caller's list may be stale.
pub fn kill(pid: u32, dir: &Path) -> io::Result<()> {
    let dir = norm(dir).ok_or_else(|| io::Error::other("not a folder path"))?;
    runs_in(pid, &dir).ok_or_else(|| io::Error::other("the process does not run from this program's folder"))?;
    let end = || -> windows::core::Result<()> {
        // SAFETY: the handle is owned by `Handle` for the duration of the call.
        unsafe {
            let process = Handle(OpenProcess(PROCESS_TERMINATE, false, pid)?);
            TerminateProcess(process.0, 1)
        }
    };
    // Those running as the system admit administrators only with this privilege, which is held for this one call.
    let result = match end() {
        Err(_) if debug_privilege(true).is_ok() => {
            let result = end();
            let _ = debug_privilege(false);
            result
        }
        result => result,
    };
    result.map_err(io::Error::other)
}

/// Administrators have it, switched off.
fn debug_privilege(on: bool) -> windows::core::Result<()> {
    // SAFETY: the token is owned by `Handle`; `state` is valid for the call and holds the one entry it counts.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token)?;
        let token = Handle(token);
        let mut state = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        LookupPrivilegeValueW(None, SE_DEBUG_NAME, &mut state.Privileges[0].Luid)?;
        state.Privileges[0].Attributes = if on { SE_PRIVILEGE_ENABLED } else { TOKEN_PRIVILEGES_ATTRIBUTES(0) };
        AdjustTokenPrivileges(token.0, false, Some(&state), 0, None, None)?;
        // Succeeds as well when the token does not have the privilege.
        if GetLastError() == ERROR_NOT_ALL_ASSIGNED { Err(ERROR_NOT_ALL_ASSIGNED.into()) } else { Ok(()) }
    }
}

fn started(process: &Handle) -> Option<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is open for queries and all four times are valid for writing.
    unsafe { GetProcessTimes(process.0, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Ends what `root` started, and what that started, and waits a moment for it to be gone. For programs a job
/// object does not hold: Windows starts packaged ones (`winget`) outside their parent's job. The caller keeps
/// a handle to `root`, so its id still means the same process. Elevated processes are out of reach.
pub(crate) fn kill_descendants(root: u32) {
    const ACCESS: u32 = PROCESS_QUERY_LIMITED_INFORMATION.0 | PROCESS_TERMINATE.0 | PROCESS_SYNCHRONIZE.0;
    let open = |pid: u32| {
        // SAFETY: the returned handle is owned by `Handle`.
        unsafe { OpenProcess(windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS(ACCESS), false, pid) }.ok().map(Handle)
    };
    let mut pairs = Vec::new();
    // SAFETY: `entry.dwSize` is set as the API requires; the snapshot handle is owned by `Handle`.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let snapshot = Handle(snapshot);
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot.0, &mut entry).is_ok();
        while more {
            pairs.push((entry.th32ParentProcessID, entry.th32ProcessID));
            more = Process32NextW(snapshot.0, &mut entry).is_ok();
        }
    }
    let Some(root_time) = open(root).as_ref().and_then(started) else { return };
    let mut parents = vec![(root, root_time)];
    let mut found = Vec::new();
    while let Some((parent, parent_time)) = parents.pop() {
        for &(_, pid) in pairs.iter().filter(|(p, pid)| *p == parent && *pid != parent && *pid != std::process::id()) {
            let Some(process) = open(pid) else { continue };
            // A parent's id can have been used before by another process, whose children are older than it.
            let Some(time) = started(&process).filter(|t| *t >= parent_time) else { continue };
            parents.push((pid, time));
            found.push(process);
        }
    }
    for process in &found {
        // SAFETY: a handle opened for termination and owned by `found`.
        unsafe {
            let _ = TerminateProcess(process.0, 1);
        }
    }
    for process in &found {
        // SAFETY: the same handle, opened for waiting too.
        unsafe {
            WaitForSingleObject(process.0, 2000);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_and_refuses_by_folder() {
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(crate::ops::system32("ping.exe"))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let system32 = crate::ops::system32("");
        assert!(running_in(&system32).iter().any(|p| p.pid == child.id()));
        // The test process is never listed (Rid must not offer to kill itself), nor is ping under another folder.
        assert!(running_in(exe.parent().unwrap()).iter().all(|p| p.pid != child.id()));
        assert!(kill(child.id(), exe.parent().unwrap()).is_err());
        assert!(child.try_wait().unwrap().is_none(), "must still be running after a refused kill");
        kill(child.id(), &system32).unwrap();
        assert!(!child.wait().unwrap().success());
    }

    #[test]
    fn a_path_is_known_without_opening_the_process() {
        let own = std::process::id();
        let by_device = device_image_path(own).and_then(|p| drive_path(&p)).unwrap();
        assert_eq!(by_device.to_lowercase(), image_path(own).unwrap().to_lowercase());
        // Runs as the system, protected: not even an administrator may open it for more than this.
        assert!(all().iter().any(|p| p.path.to_lowercase().ends_with(r"\system32\services.exe")));
        assert_eq!(device_image_path(u32::MAX - 3), None);
    }

    #[test]
    fn descendants_end_without_a_job() {
        let mut child = std::process::Command::new(crate::ops::system32("cmd.exe"))
            .args(["/d", "/c", "cmd /d /c ping -n 47 127.0.0.1 >nul"])
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(700));
        let begun = std::time::Instant::now();
        kill_descendants(child.id());
        // The outer one only waited for the others.
        child.wait().unwrap();
        assert!(begun.elapsed() < std::time::Duration::from_secs(5));
    }
}
