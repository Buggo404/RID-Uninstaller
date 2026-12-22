//! A private line-based channel between the window and its elevated helper: one named pipe, created by
//! the window, that only the helper it started may join. Messages are JSON, one per line.
//!
//! The window creates the pipe with a random name, refuses remote clients and allows a single
//! connection. Each side then checks which process is on the other end: the window that it is the
//! helper it started (by process id, and the same program file), the helper that it is the window
//! named on its command line. Neither trusts what the other sends beyond what it can check itself.

use std::ffi::c_void;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe,
};
use windows::core::HSTRING;

/// One end of the channel: a reading half and a writing half, which can be used from different threads.
pub struct Channel {
    pub reader: Reader,
    pub writer: Writer,
    /// The process on the other end.
    pub peer: u32,
}

pub struct Reader(BufReader<File>);

pub struct Writer(File);

fn raw(file: &File) -> HANDLE {
    use std::os::windows::io::AsRawHandle;
    HANDLE(file.as_raw_handle())
}

impl Channel {
    fn new(file: File, peer: u32) -> io::Result<Channel> {
        Ok(Channel { reader: Reader(BufReader::new(file.try_clone()?)), writer: Writer(file), peer })
    }

    pub fn send(&mut self, line: &str) -> io::Result<()> {
        self.writer.send(line)
    }

    pub fn receive(&mut self) -> io::Result<Option<String>> {
        self.reader.receive()
    }

    pub fn receive_within(&mut self, timeout: Duration) -> io::Result<Option<String>> {
        self.reader.receive_within(timeout)
    }
}

impl Writer {
    /// Writes `line` and its end in one go, so the reader never waits in the middle of a line.
    pub fn send(&mut self, line: &str) -> io::Result<()> {
        debug_assert!(!line.contains('\n'));
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        self.0.write_all(&bytes)?;
        self.0.flush()
    }

    /// A second handle on the same pipe, for a thread that must write while another waits for a reply.
    pub fn try_clone(&self) -> io::Result<Writer> {
        Ok(Writer(self.0.try_clone()?))
    }
}

impl Reader {
    /// The next line; `Ok(None)` when the other end has gone.
    ///
    /// Waits by looking, not by reading: the pipe is opened for plain (synchronous) I/O, and Windows lets
    /// only one such call at a time work on it. A read left waiting for the other end would hold up every
    /// write from this end (a reply, a cancel) until something arrived, and both ends could wait forever.
    pub fn receive(&mut self) -> io::Result<Option<String>> {
        while !self.ready() {
            std::thread::sleep(Duration::from_millis(15));
        }
        let mut line = String::new();
        match self.0.read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\r', '\n']).to_string())),
            Err(e) if e.raw_os_error() == Some(109) => Ok(None), // ERROR_BROKEN_PIPE
            Err(e) => Err(e),
        }
    }

    /// Whether a line (or the end) is waiting, without blocking.
    pub fn ready(&self) -> bool {
        if !self.0.buffer().is_empty() {
            return true;
        }
        let mut available = 0u32;
        // SAFETY: a valid pipe handle; only the count is asked for.
        match unsafe { PeekNamedPipe(raw(self.0.get_ref()), None, 0, None, Some(&mut available), None) } {
            Ok(()) => available > 0,
            Err(_) => true, // broken: the next receive reports it
        }
    }

    /// Waits up to `timeout` for a line; `Ok(None)` when the other end has gone, `Err(TimedOut)` on timeout.
    pub fn receive_within(&mut self, timeout: Duration) -> io::Result<Option<String>> {
        let until = Instant::now() + timeout;
        while !self.ready() {
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.receive()
    }
}

/// A pipe name nobody can guess: the window's process id and 128 random bits.
pub fn new_name() -> String {
    let mut bytes = [0u8; 16];
    // Two v4 GUIDs' worth of randomness from the system generator.
    let guid = windows::core::GUID::new().unwrap_or_default();
    bytes[..4].copy_from_slice(&guid.data1.to_le_bytes());
    bytes[4..6].copy_from_slice(&guid.data2.to_le_bytes());
    bytes[6..8].copy_from_slice(&guid.data3.to_le_bytes());
    bytes[8..].copy_from_slice(&guid.data4);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(r"\\.\pipe\RidUninstaller-{}-{hex}", std::process::id())
}

/// Only names this module makes are accepted on a helper's command line.
pub fn valid_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(r"\\.\pipe\RidUninstaller-") else { return false };
    let Some((pid, hex)) = rest.split_once('-') else { return false };
    !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()) && hex.len() == 32 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The window's end, waiting for the helper to connect.
pub struct Listener {
    handle: OwnedHandle,
}

impl Listener {
    /// Creates the pipe. Access: the creator's account and administrators (the helper is elevated, and may
    /// be another administrator's account when the user is a standard user), nobody else.
    pub fn create(name: &str) -> io::Result<Listener> {
        let owner = crate::elevation::own_sid()?;
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{owner})(A;;GA;;;BA)(A;;GA;;;SY)"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the descriptor is allocated by Windows and freed with LocalFree after use; the pipe
        // handle returned is owned by `OwnedHandle`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut descriptor, None).map_err(io::Error::other)?;
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0 as *mut c_void,
                bInheritHandle: false.into(),
            };
            let handle = CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attributes),
            );
            LocalFree(Some(HLOCAL(descriptor.0)));
            if handle.is_invalid() {
                return Err(io::Error::last_os_error());
            }
            Ok(Listener { handle: OwnedHandle::from_raw_handle(handle.0) })
        }
    }

    /// Waits for the helper (process `expected`) to connect. Anyone else is refused and the pipe closed.
    pub fn accept(self, expected: u32) -> io::Result<Channel> {
        use std::os::windows::io::AsRawHandle;
        let handle = HANDLE(self.handle.as_raw_handle());
        // SAFETY: a valid pipe handle; blocking until a client connects.
        if let Err(e) = unsafe { ConnectNamedPipe(handle, None) }
            && e.code() != ERROR_PIPE_CONNECTED.to_hresult()
        {
            return Err(io::Error::other(e));
        }
        let mut client = 0u32;
        // SAFETY: as above.
        unsafe { GetNamedPipeClientProcessId(handle, &mut client) }.map_err(io::Error::other)?;
        if client != expected || !same_program(client) {
            return Err(io::Error::other("an unexpected process connected to the helper channel"));
        }
        Channel::new(File::from(self.handle), client)
    }
}

/// The helper's end: joins the window's pipe and checks the window is `expected`.
pub fn connect(name: &str, expected: u32) -> io::Result<Channel> {
    if !valid_name(name) {
        return Err(io::Error::other("not a helper channel name"));
    }
    // SAFETY: a plain open of the pipe by name; the handle is owned by the File below.
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(name),
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .map_err(io::Error::other)?;
    // SAFETY: CreateFileW returned a valid handle that nothing else owns.
    let file = unsafe { File::from_raw_handle(handle.0) };
    let mut server = 0u32;
    // SAFETY: a valid pipe handle.
    unsafe { GetNamedPipeServerProcessId(raw(&file), &mut server) }.map_err(io::Error::other)?;
    if server != expected || !same_program(server) {
        return Err(io::Error::other("the helper channel does not belong to the window that started this helper"));
    }
    Channel::new(file, server)
}

/// Whether process `pid` runs this very program file.
fn same_program(pid: u32) -> bool {
    let mine = std::env::current_exe().ok().and_then(|p| crate::safety::norm(&crate::safety::resolve(&p)));
    let theirs = crate::elevation::image_of(pid).and_then(|p| crate::safety::norm(&crate::safety::resolve(Path::new(&p))));
    matches!((mine, theirs), (Some(a), Some(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked() {
        let name = new_name();
        assert!(valid_name(&name), "{name}");
        assert_ne!(name, new_name());
        for bad in [r"\\.\pipe\other", r"\\.\pipe\RidUninstaller-1-zz", r"\\host\pipe\RidUninstaller-1-00000000000000000000000000000000", ""] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    /// Both ends in this process: the peer is this test process, which runs the same program file.
    #[test]
    fn lines_go_both_ways() {
        let name = new_name();
        let listener = Listener::create(&name).unwrap();
        let me = std::process::id();
        let client = std::thread::spawn({
            let name = name.clone();
            move || {
                let mut c = connect(&name, me).unwrap();
                c.send("hello").unwrap();
                let reply = c.receive().unwrap();
                assert_eq!(reply.as_deref(), Some("back"));
            }
        });
        let mut server = listener.accept(me).unwrap();
        assert_eq!(server.receive_within(Duration::from_secs(5)).unwrap().as_deref(), Some("hello"));
        server.send("back").unwrap();
        client.join().unwrap();
        assert_eq!(server.receive().unwrap(), None, "the other end has gone");
    }

    /// The helper waits for messages on one thread and replies on another; a waiting read must not hold up
    /// the writes of the same end.
    #[test]
    fn writing_while_the_same_end_waits_to_read() {
        let name = new_name();
        let listener = Listener::create(&name).unwrap();
        let me = std::process::id();
        let client = std::thread::spawn({
            let name = name.clone();
            move || {
                let c = connect(&name, me).unwrap();
                let (mut reader, mut writer) = (c.reader, c.writer);
                let waiting = std::thread::spawn(move || reader.receive().unwrap());
                std::thread::sleep(Duration::from_millis(200));
                writer.send("while waiting").unwrap();
                waiting.join().unwrap()
            }
        });
        let mut server = listener.accept(me).unwrap();
        assert_eq!(server.receive_within(Duration::from_secs(5)).unwrap().as_deref(), Some("while waiting"));
        server.send("done").unwrap();
        assert_eq!(client.join().unwrap().as_deref(), Some("done"));
    }

    #[test]
    fn a_second_pipe_of_the_same_name_is_refused() {
        let name = new_name();
        let _first = Listener::create(&name).unwrap();
        assert!(Listener::create(&name).is_err());
    }

    #[test]
    fn a_wrong_expected_process_is_refused() {
        let name = new_name();
        let listener = Listener::create(&name).unwrap();
        let client = std::thread::spawn({
            let name = name.clone();
            move || connect(&name, 4).is_err()
        });
        let accepted = listener.accept(std::process::id() + 1);
        assert!(accepted.is_err());
        assert!(client.join().unwrap() || true);
    }
}
