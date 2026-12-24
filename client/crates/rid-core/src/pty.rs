//! Runs a command in a pseudo console. WinGet tells how far a download is only to a console, never to a pipe.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Console::COORD;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, PWSTR, s, w};

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut isize) -> HRESULT;
type Close = unsafe extern "system" fn(isize);

const PSEUDOCONSOLE: usize = 0x0002_0016;
/// Wide enough that no address is broken into two lines.
const SIZE: COORD = COORD { X: 500, Y: 60 };

/// Ends the console with everything still attached to it when dropped.
pub struct Console {
    handle: isize,
    close: Close,
    /// Its input. Nothing is typed, but a console without one ends.
    _input: io::PipeWriter,
}

impl Drop for Console {
    fn drop(&mut self) {
        let (handle, close) = (self.handle, self.close);
        // Waits, on older versions of Windows, until its output has been read: not on the thread that reads it.
        // SAFETY: the handle came from CreatePseudoConsole and is closed exactly once.
        std::thread::spawn(move || unsafe { close(handle) });
    }
}

pub struct Started {
    pub process: OwnedHandle,
    /// The process waits, suspended, until this is resumed.
    pub thread: OwnedHandle,
    pub pid: u32,
    pub output: io::PipeReader,
    pub console: Console,
}

/// Windows has these since 10 1809; looked up at run time, so that RID starts on older ones as well.
fn functions() -> Option<(Create, Close)> {
    // SAFETY: kernel32 is always loaded, and both signatures are the documented ones.
    unsafe {
        let kernel = GetModuleHandleW(w!("kernel32.dll")).ok()?;
        let create = GetProcAddress(kernel, s!("CreatePseudoConsole"))?;
        let close = GetProcAddress(kernel, s!("ClosePseudoConsole"))?;
        Some((std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create), std::mem::transmute::<unsafe extern "system" fn() -> isize, Close>(close)))
    }
}

/// This process's environment with `extra` in it, as CreateProcess takes it.
fn environment(extra: &[(String, OsString)]) -> Vec<u16> {
    let mut all: Vec<(OsString, OsString)> = std::env::vars_os().filter(|(name, _)| !extra.iter().any(|(e, _)| name.eq_ignore_ascii_case(e))).collect();
    all.extend(extra.iter().map(|(name, value)| (name.into(), value.clone())));
    all.sort_by_key(|(name, _)| name.to_ascii_uppercase());
    let mut block = Vec::new();
    for (name, value) in all {
        block.extend(name.encode_wide().chain([u16::from(b'=')]).chain(value.encode_wide()).chain([0]));
    }
    block.push(0);
    block
}

/// Starts `line` suspended. `None` where Windows has no pseudo consoles.
pub fn start(program: &Path, line: &str, env: &[(String, OsString)], dir: Option<&Path>) -> Option<io::Result<Started>> {
    let functions = functions()?;
    Some(start_with(functions, program, line, env, dir))
}

fn start_with((create, close): (Create, Close), program: &Path, line: &str, env: &[(String, OsString)], dir: Option<&Path>) -> io::Result<Started> {
    let (console_in, input) = io::pipe()?;
    let (output, console_out) = io::pipe()?;
    let mut handle = 0isize;
    // SAFETY: both pipe ends are open; the console duplicates them, so they may be closed afterwards.
    unsafe { create(SIZE, HANDLE(console_in.as_raw_handle()), HANDLE(console_out.as_raw_handle()), 0, &mut handle) }.ok().map_err(io::Error::other)?;
    let console = Console { handle, close, _input: input };
    drop((console_in, console_out));

    let environment = environment(env);
    let mut command: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let program = HSTRING::from(program);
    let dir = dir.map(HSTRING::from);
    let mut size = 0;
    // SAFETY: the first call only asks for the size. The attribute list lives in `list`, which outlives
    // CreateProcessW, as do all strings; the handles returned are owned below.
    let started = unsafe {
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        // Pointers go in, so it is aligned like them.
        let mut list = vec![0usize; size.div_ceil(size_of::<usize>())];
        let attributes = LPPROC_THREAD_ATTRIBUTE_LIST(list.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(attributes), 1, None, &mut size).map_err(io::Error::other)?;
        let mut startup = STARTUPINFOEXW { lpAttributeList: attributes, ..Default::default() };
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        // With none of its own the process takes the console's, not those RID may have been started with.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        let mut info = PROCESS_INFORMATION::default();
        let result = UpdateProcThreadAttribute(attributes, 0, PSEUDOCONSOLE, Some(handle as *const _), size_of::<isize>(), None, None).and_then(|()| {
            CreateProcessW(
                &program,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                Some(environment.as_ptr().cast()),
                dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                &raw const startup.StartupInfo,
                &mut info,
            )
        });
        DeleteProcThreadAttributeList(attributes);
        result.map(|()| info)
    };
    let info = started.map_err(io::Error::other)?;
    // SAFETY: both handles are new and belong to nobody else.
    let (process, thread) = unsafe { (OwnedHandle::from_raw_handle(info.hProcess.0), OwnedHandle::from_raw_handle(info.hThread.0)) };
    Ok(Started { process, thread, pid: info.dwProcessId, output, console })
}
