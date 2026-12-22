//! Running processes that belong to a program (their executable lives in its folder).

use std::io;
use std::path::Path;

use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::core::PWSTR;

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

fn runs_in(pid: u32, dir: &str) -> Option<String> {
    let path = image_path(pid)?;
    within(&norm(Path::new(&path))?, dir).then_some(path)
}

/// Processes whose executable is inside `dir`. System processes that cannot be opened are skipped.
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
            out.extend(image_path(pid).map(|path| Proc { pid, path }));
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
    // SAFETY: the handle is owned by `Handle` for the duration of the call.
    unsafe {
        let process = Handle(OpenProcess(PROCESS_TERMINATE, false, pid).map_err(io::Error::other)?);
        TerminateProcess(process.0, 1).map_err(io::Error::other)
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
